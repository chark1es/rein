//! Withdrawals: what a conversation was shown that is no longer true
//! (ADR-243, DESIGN §6.4).
//!
//! Every note a turn delivered is a row in `memory_injections`. For one
//! thread's current conversation (the rows since it last started fresh,
//! P1's `delivery = session` rows included), a note that has since been
//! deleted, archived, superseded, turned into a suggestion, dropped out of
//! core, or now trips a secret check is **withdrawn**; one whose title,
//! body or kind changed is **replaced** with its new text (a pin or an
//! accept bumps the revision but changes nothing the agent read). The daemon sends those lines
//! in a `<rein_memory_update>` block on the thread's next plain prompt and
//! records each one as an `update` row, so a line goes once per
//! conversation: a later session of the same conversation still has it in
//! its history.
//!
//! This module also holds the other delivery queries the bundle needs: who
//! holds a note (for Start them fresh) and the person's "Not relevant"
//! feedback. The title index is `retrieve::title_index`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rein_core::secrets::LiveSecrets;
use rein_protocol::{Memory, MemoryId, MemoryScopeKind, MemoryStatus, MemoryTier, ThreadId};
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::store::{Access, COLUMNS, push_access, row_to_memory, store_error, ts};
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
    /// The latest revision it was shown, by any row (a replacement line
    /// included).
    revision: u32,
    /// The tier of the latest row that delivered the note itself (core,
    /// index, relevant): a replacement line does not change where it sits.
    delivered: Option<MemoryTier>,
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
/// before ADR-243: every row of the thread counts). Only the latest row per
/// note is read, so the scan stays one grouped query however long the
/// thread is. A note whose latest row is a withdrawal is settled. A note a
/// later row delivered again is judged against that latest revision, and
/// only a change to its words or kind counts as an edit: pinning or
/// accepting it bumps the revision without changing what the agent read.
///
/// `access` is what the thread may read **now**, with the same scope and
/// alias predicates retrieval uses: a note moved to another project, or
/// otherwise out of reach, is withdrawn without its text, never replaced
/// with what it says there. The older side of an open pair and a note
/// whose newer version was quarantined are withdrawn rather than replaced:
/// no tier sends them.
pub async fn pending(
    store: &MemoryStore,
    thread_id: &ThreadId,
    since: Option<DateTime<Utc>>,
    access: &Access,
    live: &dyn LiveSecrets,
) -> Result<Vec<Withdrawal>, MemoryError> {
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
        "SELECT i.memory_id AS memory_id, i.revision AS revision, i.tier AS tier, \
         (SELECT d.tier FROM memory_injections d WHERE d.id = g.last_delivery) AS delivered \
         FROM (SELECT memory_id, MAX(id) AS last, \
         MAX(CASE WHEN tier != 'update' THEN id END) AS last_delivery \
         FROM memory_injections WHERE thread_id = ",
    );
    builder.push_bind(thread_id.as_str().to_owned());
    if let Some(since) = since {
        builder.push(" AND at >= ");
        builder.push_bind(ts(since));
    }
    builder
        .push(" GROUP BY memory_id) g JOIN memory_injections i ON i.id = g.last ORDER BY g.last");
    let rows = builder
        .build()
        .fetch_all(store.pool())
        .await
        .map_err(store_error)?;
    let mut order: Vec<MemoryId> = Vec::new();
    let mut shown: HashMap<MemoryId, Shown> = HashMap::new();
    for row in rows {
        let id = MemoryId::new(row.get::<String, _>("memory_id"));
        let tier = MemoryTier::parse(&row.get::<String, _>("tier")).unwrap_or(MemoryTier::Relevant);
        let revision = u32::try_from(row.get::<i64, _>("revision")).unwrap_or(0);
        // A withdrawal line is recorded at revision 0, which no note has
        // (a delete clears every row's reasons, so they cannot tell).
        if tier == MemoryTier::Update && revision == 0 {
            continue;
        }
        let delivered = row
            .get::<Option<String>, _>("delivered")
            .and_then(|tier| MemoryTier::parse(&tier));
        order.push(id.clone());
        shown.insert(
            id,
            Shown {
                revision,
                delivered,
            },
        );
    }
    if order.is_empty() {
        return Ok(Vec::new());
    }
    let current = load(store, &order).await?;
    let reach = reachable(store, access, &order).await?;
    let now = Utc::now();
    let mut out = Vec::new();
    for id in order {
        let Some(seen) = shown.get(&id) else {
            continue;
        };
        let change = match (current.get(&id), reach.get(&id)) {
            // Gone, or out of the thread's reach now (moved to another
            // project): withdrawn, and its text there never shown here.
            (None, _) | (_, None) => Some(Change::Withdrawn),
            (
                Some(_),
                Some(
                    Reach { older: true, .. }
                    | Reach {
                        quarantined: true, ..
                    },
                ),
            ) => Some(Change::Withdrawn),
            (Some(memory), Some(_)) => match judge(memory, seen, now, live) {
                Judged::Withdrawn => Some(Change::Withdrawn),
                Judged::Unchanged => None,
                Judged::Newer => {
                    edited(store, memory, seen.revision)
                        .await?
                        .then(|| Change::Replaced {
                            title: memory.title.clone(),
                            body: memory.body.clone(),
                            revision: memory.revision,
                        })
                }
            },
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

/// How a delivered note stands for the thread now.
struct Reach {
    /// It is the older side of an open conflict pair.
    older: bool,
    /// A newer version from another computer was quarantined.
    quarantined: bool,
}

/// The notes among `ids` the thread may read now, by the same access and
/// alias predicates retrieval uses ([`crate::store::push_access`]).
async fn reachable(
    store: &MemoryStore,
    access: &Access,
    ids: &[MemoryId],
) -> Result<HashMap<MemoryId, Reach>, MemoryError> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(200) {
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
            "SELECT m.id AS id, {} AS older, {} AS quarantined FROM memories m WHERE m.id IN (",
            crate::retrieve::OLDER_SIDE_SQL,
            crate::retrieve::QUARANTINED_SQL,
        ));
        let mut separated = builder.separated(", ");
        for id in chunk {
            separated.push_bind(id.as_str().to_owned());
        }
        separated.push_unseparated(")");
        push_access(&mut builder, access);
        let rows = builder
            .build()
            .fetch_all(store.pool())
            .await
            .map_err(store_error)?;
        for row in &rows {
            out.insert(
                MemoryId::new(row.get::<String, _>("id")),
                Reach {
                    older: row.get::<i64, _>("older") != 0,
                    quarantined: row.get::<i64, _>("quarantined") != 0,
                },
            );
        }
    }
    Ok(out)
}

/// What became of a note the conversation was shown.
enum Judged {
    Withdrawn,
    Unchanged,
    /// At a newer revision: an edit only if its words or kind changed.
    Newer,
}

fn judge(memory: &Memory, seen: &Shown, now: DateTime<Utc>, live: &dyn LiveSecrets) -> Judged {
    let gone = memory.status != MemoryStatus::Active
        || memory.valid_to.is_some()
        || memory.expires_at.is_some_and(|at| at <= now);
    // Unpinned (or otherwise no longer core) after it went out as core,
    // whether or not a replacement line went since.
    let left_core = seen.delivered == Some(MemoryTier::Core) && !core_eligible(memory, now);
    // A note that now holds a secret is never repeated, not even to retract
    // its words.
    let secret = crate::secrets::memory_holds_secret(memory, live);
    if gone || left_core || secret {
        Judged::Withdrawn
    } else if memory.revision > seen.revision {
        Judged::Newer
    } else {
        Judged::Unchanged
    }
}

/// Whether `memory` reads differently from the revision the conversation
/// was shown: its title, body or kind. A revision whose snapshot is gone
/// counts as different.
async fn edited(store: &MemoryStore, memory: &Memory, shown: u32) -> Result<bool, MemoryError> {
    let row = sqlx::query(
        "SELECT json_extract(snapshot_json, '$.title') AS title, \
         json_extract(snapshot_json, '$.body') AS body, \
         json_extract(snapshot_json, '$.kind') AS kind \
         FROM memory_revisions WHERE memory_id = ? AND revision = ?",
    )
    .bind(memory.id.as_str())
    .bind(i64::from(shown))
    .fetch_optional(store.pool())
    .await
    .map_err(store_error)?;
    let Some(row) = row else {
        return Ok(true);
    };
    let title: Option<String> = row.get("title");
    let body: Option<String> = row.get("body");
    let kind: Option<String> = row.get("kind");
    Ok(title.as_deref() != Some(memory.title.as_str())
        || body.as_deref() != Some(memory.body.as_str())
        || kind.as_deref() != memory.kind.map(|kind| kind.as_str()))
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
    use rein_protocol::{MemoryDelivery, MemoryKind, MemoryOrigin, TurnId};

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
        pending(
            store,
            &ThreadId::new("t1"),
            since,
            &Access::Everything,
            &NoLiveSecrets,
        )
        .await
        .unwrap()
    }

    fn project_access(key: &str) -> Access {
        Access::Scoped(ScopeSet {
            global: true,
            project: Some(key.into()),
            aliases: Vec::new(),
            threads: Vec::new(),
        })
    }

    async fn edit_body(store: &MemoryStore, memory: &Memory, body: &str) {
        store
            .update(
                &memory.id,
                Edit {
                    body: Some(body.into()),
                    ..Edit::default()
                },
                &Actor::User,
                "",
                None,
            )
            .await
            .unwrap();
    }

    /// A note moved to another project and edited there is withdrawn in a
    /// thread of the first project, never replaced with its new text; the
    /// same with the move alone (B3).
    #[tokio::test]
    async fn a_note_moved_away_is_withdrawn_without_its_new_text() {
        for edit_after_move in [true, false] {
            let (_dir, store) = store().await;
            let moved = store
                .insert(
                    new(MemoryScopeKind::Project, "git:a", "Deploy with make ship"),
                    &Actor::User,
                    "written in rein",
                )
                .await
                .unwrap();
            store
                .record_injections(&[record(&moved, MemoryTier::Core, MemoryDelivery::Prompt)])
                .await
                .unwrap();
            sqlx::query("UPDATE memories SET scope_id = 'git:b' WHERE id = ?")
                .bind(moved.id.as_str())
                .execute(store.pool())
                .await
                .unwrap();
            if edit_after_move {
                edit_body(&store, &moved, "the b project deploys with a secret plan").await;
            }
            let lines = pending(
                &store,
                &ThreadId::new("t1"),
                None,
                &project_access("git:a"),
                &NoLiveSecrets,
            )
            .await
            .unwrap();
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert_eq!(lines[0].change, Change::Withdrawn, "{lines:?}");
            assert!(!lines[0].line().contains("secret plan"));
        }
    }

    /// The older side of an open pair, edited after it was shown, is
    /// withdrawn rather than replaced; a quarantined note is withdrawn
    /// (B9, B13).
    #[tokio::test]
    async fn an_older_side_or_a_quarantined_note_is_withdrawn() {
        let (_dir, store) = store().await;
        let older = note(&store, "Ship on Fridays").await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let newer = note(&store, "Ship on Mondays").await;
        let stale = note(&store, "Ship from the release branch").await;
        store
            .record_injections(&[
                record(&older, MemoryTier::Core, MemoryDelivery::Prompt),
                record(&stale, MemoryTier::Core, MemoryDelivery::Prompt),
            ])
            .await
            .unwrap();
        for (from, to) in [(&older, &newer), (&newer, &older)] {
            sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
                .bind(to.id.as_str())
                .bind(from.id.as_str())
                .execute(store.pool())
                .await
                .unwrap();
        }
        edit_body(&store, &older, "Fridays, edited").await;
        sqlx::query("UPDATE memories SET sync_state = 'quarantined' WHERE id = ?")
            .bind(stale.id.as_str())
            .execute(store.pool())
            .await
            .unwrap();
        let lines = owed(&store, None).await;
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines.iter().all(|line| line.change == Change::Withdrawn),
            "{lines:?}"
        );
    }

    /// A native fork inherits what its source's conversation was shown in
    /// the turns it copied, and nothing of a later turn: membership is the
    /// row's turn, not its time, so a delivery recorded after the copied
    /// turn's last item still counts. A delete then withdraws the inherited
    /// note in the fork, and the fork holds it (B7).
    #[tokio::test]
    async fn a_native_fork_inherits_deliveries_of_the_turns_it_copied() {
        let (_dir, store) = store().await;
        let before = note(&store, "Shown before the fork").await;
        let after = note(&store, "Shown after the fork").await;
        let accepted = note(&store, "Shown as the copied turn was interrupted").await;
        let untagged = note(&store, "Shown by an older version").await;
        let start = Utc::now() - chrono::TimeDelta::seconds(60);
        // The last copied item's time: the interrupted turn's prompt.
        let fork_point = Utc::now() - chrono::TimeDelta::seconds(30);
        let (first, copied_turn, later) = (
            TurnId::new("tu_first"),
            TurnId::new("tu_copied"),
            TurnId::new("tu_later"),
        );
        let in_turn = |memory: &Memory, turn: Option<&TurnId>, at: DateTime<Utc>| InjectionRecord {
            turn_id: turn.cloned(),
            at,
            ..record(memory, MemoryTier::Relevant, MemoryDelivery::Prompt)
        };
        let rows = [
            // An earlier conversation of the source: not the fork's.
            in_turn(&after, Some(&first), start - chrono::TimeDelta::seconds(5)),
            in_turn(
                &before,
                Some(&first),
                fork_point - chrono::TimeDelta::seconds(5),
            ),
            // Recorded after the harness took the prompt: later than the
            // prompt item, but the copied turn's own delivery.
            in_turn(
                &accepted,
                Some(&copied_turn),
                fork_point + chrono::TimeDelta::milliseconds(200),
            ),
            // A turn the fork did not copy, however close in time.
            in_turn(
                &after,
                Some(&later),
                fork_point - chrono::TimeDelta::seconds(1),
            ),
            // No turn recorded: the fork point decides.
            in_turn(&untagged, None, fork_point - chrono::TimeDelta::seconds(2)),
            in_turn(&after, None, fork_point + chrono::TimeDelta::seconds(5)),
        ];
        store.record_injections(&rows).await.unwrap();
        let child = ThreadId::new("t_fork");
        let copied = store
            .inherit_injections(
                &ThreadId::new("t1"),
                &child,
                Some(start),
                &[first.clone(), copied_turn.clone()],
                fork_point,
            )
            .await
            .unwrap();
        assert_eq!(
            copied, 3,
            "the copied turns' rows inside the conversation, and the untagged one before the fork"
        );
        let held = deliveries(&store, &accepted.id).await.unwrap();
        assert!(
            held.iter().any(|(thread, _)| *thread == child),
            "the interrupted turn's delivery is inherited: {held:?}"
        );
        let held = deliveries(&store, &untagged.id).await.unwrap();
        assert!(held.iter().any(|(thread, _)| *thread == child), "{held:?}");
        let held = deliveries(&store, &after.id).await.unwrap();
        assert!(
            held.iter().all(|(thread, _)| *thread != child),
            "nothing of a later turn, an earlier conversation or after the fork: {held:?}"
        );
        store.delete(&accepted.id, &Actor::User).await.unwrap();
        store.delete(&untagged.id, &Actor::User).await.unwrap();
        store.delete(&before.id, &Actor::User).await.unwrap();
        store.delete(&after.id, &Actor::User).await.unwrap();
        let lines = pending(
            &store,
            &child,
            Some(start),
            &Access::Everything,
            &NoLiveSecrets,
        )
        .await
        .unwrap();
        let mut withdrawn: Vec<&MemoryId> = lines.iter().map(|line| &line.memory_id).collect();
        withdrawn.sort();
        let mut expected = vec![&before.id, &accepted.id, &untagged.id];
        expected.sort();
        assert_eq!(withdrawn, expected, "{lines:?}");
        assert!(
            lines.iter().all(|line| line.change == Change::Withdrawn),
            "{lines:?}"
        );
        let holders = deliveries(&store, &before.id).await.unwrap();
        assert!(
            holders.iter().any(|(thread, _)| *thread == child),
            "{holders:?}"
        );
    }

    /// Council B7 round 3: a fork's copy is retried until it is complete,
    /// so it must be idempotent, and it carries the withdrawal lines of the
    /// copied turns as well as their deliveries. A withdrawal the source
    /// recorded in a copied turn after the first copy is picked up by the
    /// retry and settles the note for the fork; one in a later turn is not
    /// the fork's, which still owes it.
    #[tokio::test]
    async fn a_retried_fork_copy_adds_only_missing_rows_withdrawals_included() {
        let (_dir, store) = store().await;
        let settled = note(&store, "Withdrawn inside the copied turns").await;
        let owed_note = note(&store, "Withdrawn after the fork point").await;
        let start = Utc::now() - chrono::TimeDelta::seconds(60);
        let fork_point = Utc::now() - chrono::TimeDelta::seconds(10);
        let (shown, withdrew, later) = (
            TurnId::new("tu_shown"),
            TurnId::new("tu_withdrew"),
            TurnId::new("tu_later"),
        );
        let at = |seconds: i64| start + chrono::TimeDelta::seconds(seconds);
        let delivered = |memory: &Memory, seconds: i64| InjectionRecord {
            turn_id: Some(shown.clone()),
            at: at(seconds),
            ..record(memory, MemoryTier::Core, MemoryDelivery::Prompt)
        };
        let withdrawal = |memory: &Memory, turn: &TurnId, seconds: i64| InjectionRecord {
            revision: 0,
            reasons: vec![WITHDRAWN.to_owned()],
            turn_id: Some(turn.clone()),
            at: at(seconds),
            ..record(memory, MemoryTier::Update, MemoryDelivery::Prompt)
        };
        store
            .record_injections(&[delivered(&settled, 1), delivered(&owed_note, 2)])
            .await
            .unwrap();
        let (source, child) = (ThreadId::new("t1"), ThreadId::new("t_fork"));
        let turns = [shown.clone(), withdrew.clone()];
        let copy = async || {
            store
                .inherit_injections(&source, &child, Some(start), &turns, fork_point)
                .await
                .unwrap()
        };
        assert_eq!(copy().await, 2, "both deliveries");
        // The copied turn's withdrawal line is written late, and a later
        // turn's line belongs to the source alone.
        store
            .record_injections(&[
                withdrawal(&settled, &withdrew, 20),
                withdrawal(&owed_note, &later, 40),
            ])
            .await
            .unwrap();
        assert_eq!(copy().await, 1, "only the missing withdrawal line");
        assert_eq!(copy().await, 0, "nothing twice");
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memory_injections WHERE thread_id = ?")
                .bind(child.as_str())
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(rows, 3);

        store.delete(&settled.id, &Actor::User).await.unwrap();
        store.delete(&owed_note.id, &Actor::User).await.unwrap();
        let lines = pending(
            &store,
            &child,
            Some(start),
            &Access::Everything,
            &NoLiveSecrets,
        )
        .await
        .unwrap();
        let withdrawn: Vec<&MemoryId> = lines.iter().map(|line| &line.memory_id).collect();
        assert_eq!(
            withdrawn,
            [&owed_note.id],
            "the inherited line settles one note; the later turn's is still owed: {lines:?}"
        );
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

    async fn agent_note(store: &MemoryStore, title: &str, pinned: bool) -> Memory {
        let mut agent = new(MemoryScopeKind::Global, "global", title);
        agent.origin = MemoryOrigin::AgentProposed;
        agent.accepted = false;
        agent.pinned = pinned;
        store.insert(agent, &Actor::User, "test").await.unwrap()
    }

    async fn change(store: &MemoryStore, id: &MemoryId, edit: Edit) -> Memory {
        store
            .update(id, edit, &Actor::User, "test", None)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn pinning_or_accepting_a_delivered_note_is_not_a_replacement() {
        let (_dir, store) = store().await;
        let pinned = agent_note(&store, "Agent note", false).await;
        let accepted = agent_note(&store, "Another agent note", false).await;
        store
            .record_injections(&[
                record(&pinned, MemoryTier::Relevant, MemoryDelivery::Prompt),
                record(&accepted, MemoryTier::Relevant, MemoryDelivery::Prompt),
            ])
            .await
            .unwrap();
        let bumped = change(
            &store,
            &pinned.id,
            Edit {
                pinned: Some(true),
                ..Edit::default()
            },
        )
        .await;
        assert!(
            bumped.revision > pinned.revision,
            "the pin bumped the revision"
        );
        change(
            &store,
            &accepted.id,
            Edit {
                accepted: Some(true),
                ..Edit::default()
            },
        )
        .await;
        assert!(owed(&store, None).await.is_empty());
        // A change to its words still counts.
        change(
            &store,
            &pinned.id,
            Edit {
                body: Some("new words".into()),
                ..Edit::default()
            },
        )
        .await;
        let lines = owed(&store, None).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0]
                .line()
                .ends_with("replaced: Agent note — new words")
        );
    }

    #[tokio::test]
    async fn an_edited_then_unpinned_core_note_is_withdrawn() {
        let (_dir, store) = store().await;
        let note = agent_note(&store, "Pinned agent note", true).await;
        store
            .record_injections(&[record(&note, MemoryTier::Core, MemoryDelivery::Prompt)])
            .await
            .unwrap();
        let edited = change(
            &store,
            &note.id,
            Edit {
                body: Some("new body".into()),
                ..Edit::default()
            },
        )
        .await;
        let lines = owed(&store, None).await;
        assert!(matches!(lines[0].change, Change::Replaced { .. }));
        // The replacement line went out.
        store
            .record_injections(&[InjectionRecord {
                revision: edited.revision,
                reasons: vec![REPLACED.into()],
                ..record(&note, MemoryTier::Update, MemoryDelivery::Prompt)
            }])
            .await
            .unwrap();
        assert!(owed(&store, None).await.is_empty());
        change(
            &store,
            &note.id,
            Edit {
                pinned: Some(false),
                ..Edit::default()
            },
        )
        .await;
        let lines = owed(&store, None).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].change, Change::Withdrawn);
    }

    /// A long thread: thousands of rows, one grouped query.
    #[tokio::test]
    async fn the_scan_reads_only_the_latest_row_of_each_note() {
        let (_dir, store) = store().await;
        let notes = [
            note(&store, "Kept").await,
            note(&store, "Deleted later").await,
        ];
        let rows: Vec<InjectionRecord> = (0..5_000)
            .map(|n| record(&notes[n % 2], MemoryTier::Relevant, MemoryDelivery::Prompt))
            .collect();
        for chunk in rows.chunks(500) {
            store.record_injections(chunk).await.unwrap();
        }
        store.delete(&notes[1].id, &Actor::User).await.unwrap();
        let started = std::time::Instant::now();
        let lines = owed(&store, None).await;
        let took = started.elapsed();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].memory_id, notes[1].id);
        // Generous for a loaded machine; the point is no per-row work.
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    #[tokio::test]
    async fn who_holds_a_note_and_the_persons_feedback() {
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
        }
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
