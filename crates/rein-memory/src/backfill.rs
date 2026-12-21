//! The derived retrieval data of a note (ADR-241), and the backfill that
//! fills it in for notes written before `0004_retrieval.sql`.
//!
//! Every write derives a note's `search_text` (tokens.rs) and anchors
//! (anchors.rs) from its title, body and tags, in the note's own write
//! transaction. The anchors go in first, so the trigram trigger sees them
//! when the note row changes.
//!
//! Notes that existed before the migration have neither. The backfill walks
//! them in `seq` order, a batch per write transaction, and records the last
//! `seq` it finished in `memory_meta`. An interrupted run resumes after that
//! row; a finished one records the version and never runs again. Each batch
//! rewrites what it derives, so running a batch twice is harmless.

use std::collections::HashMap;

use rein_protocol::{MemoryId, MemoryScopeKind};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection};

use crate::MemoryError;
use crate::anchors::{self, Anchor, AnchorKind};
use crate::store::{MemoryStore, store_error};

/// The version of the derived data. Raising it re-runs the backfill over
/// every note (for a change to tokens.rs or anchors.rs).
pub const VERSION: i64 = 1;
/// `memory_meta` key: the version the backfill finished.
pub const VERSION_KEY: &str = "retrieval_version";
/// `memory_meta` key: the last `seq` a running backfill finished.
pub const PROGRESS_KEY: &str = "retrieval_backfill_seq";
/// Notes per backfill transaction.
pub const BATCH: i64 = 200;

/// What a note's text derives to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Derived {
    /// For the `search_text` column.
    pub search_text: String,
    /// For `memory_anchors`.
    pub anchors: Vec<Anchor>,
}

/// Derives `search_text` and anchors from a note's text.
pub fn derive(title: &str, body: &str, tags: &[String]) -> Derived {
    let tags = tags.join(" ");
    Derived {
        search_text: crate::tokens::search_text([title, body, tags.as_str()]),
        anchors: anchors::extract(&format!("{title}\n{body}\n{tags}")),
    }
}

/// Replaces a note's anchor rows.
pub(crate) async fn write_anchors(
    conn: &mut SqliteConnection,
    id: &MemoryId,
    anchors: &[Anchor],
) -> Result<(), MemoryError> {
    sqlx::query("DELETE FROM memory_anchors WHERE memory_id = ?")
        .bind(id.as_str())
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    for anchor in anchors {
        sqlx::query(
            "INSERT OR IGNORE INTO memory_anchors (memory_id, kind, value, value_lc) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(id.as_str())
        .bind(anchor.kind.as_str())
        .bind(&anchor.value)
        .bind(anchor.value_lc())
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    }
    Ok(())
}

/// The stored anchors of some notes.
pub(crate) async fn anchors_of(
    conn: &mut SqliteConnection,
    ids: &[MemoryId],
) -> Result<HashMap<MemoryId, Vec<Anchor>>, MemoryError> {
    let mut out: HashMap<MemoryId, Vec<Anchor>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let mut builder: QueryBuilder<'_, Sqlite> =
        QueryBuilder::new("SELECT memory_id, kind, value FROM memory_anchors WHERE memory_id IN (");
    let mut separated = builder.separated(", ");
    for id in ids {
        separated.push_bind(id.as_str().to_owned());
    }
    separated.push_unseparated(")");
    let rows = builder
        .build()
        .fetch_all(&mut *conn)
        .await
        .map_err(store_error)?;
    for row in rows {
        let Some(kind) = AnchorKind::parse(&row.get::<String, _>("kind")) else {
            continue;
        };
        out.entry(MemoryId::new(row.get::<String, _>("memory_id")))
            .or_default()
            .push(Anchor {
                kind,
                value: row.get("value"),
            });
    }
    Ok(out)
}

/// Live notes in one scope that share an anchor with `anchors`, most shared
/// first: the near-duplicate check's second candidate source.
pub(crate) async fn anchor_neighbours(
    conn: &mut SqliteConnection,
    kind: MemoryScopeKind,
    scope_id: &str,
    anchors: &[Anchor],
    except: Option<&MemoryId>,
    limit: i64,
) -> Result<Vec<MemoryId>, MemoryError> {
    if anchors.is_empty() {
        return Ok(Vec::new());
    }
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
        "SELECT m.id AS id, COUNT(*) AS shared FROM memory_anchors a \
         JOIN memories m ON m.id = a.memory_id WHERE m.scope_kind = ",
    );
    builder.push_bind(kind.as_str());
    builder.push(" AND m.scope_id = ");
    builder.push_bind(scope_id.to_owned());
    builder.push(
        " AND m.status IN ('active', 'suggested') \
         AND (m.proposal_json IS NULL OR json_extract(m.proposal_json, '$.kind') = 'create') \
         AND m.id <> ",
    );
    builder.push_bind(except.map_or(String::new(), |id| id.as_str().to_owned()));
    builder.push(" AND (0");
    for anchor in anchors {
        builder.push(" OR (a.kind = ");
        builder.push_bind(anchor.kind.as_str());
        builder.push(" AND a.value_lc = ");
        builder.push_bind(anchor.value_lc());
        builder.push(")");
    }
    builder.push(") GROUP BY m.id ORDER BY shared DESC, m.id ASC LIMIT ");
    builder.push_bind(limit);
    let rows = builder
        .build()
        .fetch_all(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(rows
        .iter()
        .map(|row| MemoryId::new(row.get::<String, _>("id")))
        .collect())
}

async fn meta(conn: &mut SqliteConnection, key: &str) -> Result<Option<i64>, MemoryError> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(value.and_then(|value| value.parse().ok()))
}

async fn set_meta(conn: &mut SqliteConnection, key: &str, value: i64) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value.to_string())
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// What one backfill call did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Notes derived.
    pub notes: u64,
    /// Whether the backfill is finished (now or before).
    pub done: bool,
}

/// Runs the backfill to the end, or for at most `max_batches` batches.
///
/// Derived data is bookkeeping: it never changes what a prepared block
/// holds, so the batches do not move the store's content generation.
pub async fn run(store: &MemoryStore, max_batches: Option<u32>) -> Result<Progress, MemoryError> {
    let mut progress = Progress::default();
    let mut batches = 0u32;
    loop {
        let mut tx = store.begin_write().await?;
        if meta(&mut tx, VERSION_KEY).await? >= Some(VERSION) {
            tx.commit_bookkeeping().await?;
            progress.done = true;
            return Ok(progress);
        }
        if max_batches.is_some_and(|max| batches >= max) {
            tx.commit_bookkeeping().await?;
            return Ok(progress);
        }
        let after = meta(&mut tx, PROGRESS_KEY).await?.unwrap_or(0);
        let rows = sqlx::query(
            "SELECT seq, id, title, body, tags_json FROM memories WHERE seq > ? \
             ORDER BY seq ASC LIMIT ?",
        )
        .bind(after)
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await
        .map_err(store_error)?;
        let Some(last) = rows.last().map(|row| row.get::<i64, _>("seq")) else {
            set_meta(&mut tx, VERSION_KEY, VERSION).await?;
            sqlx::query("DELETE FROM memory_meta WHERE key = ?")
                .bind(PROGRESS_KEY)
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
            tx.commit_bookkeeping().await?;
            store.forget_term_stats();
            progress.done = true;
            return Ok(progress);
        };
        for row in &rows {
            let id = MemoryId::new(row.get::<String, _>("id"));
            let tags: Vec<String> =
                serde_json::from_str(&row.get::<String, _>("tags_json")).unwrap_or_default();
            let derived = derive(
                &row.get::<String, _>("title"),
                &row.get::<String, _>("body"),
                &tags,
            );
            write_anchors(&mut tx, &id, &derived.anchors).await?;
            // Writing search_text fires both index triggers: the word row
            // and the trigram row (which reads the anchors just written).
            sqlx::query("UPDATE memories SET search_text = ? WHERE seq = ?")
                .bind(&derived.search_text)
                .bind(row.get::<i64, _>("seq"))
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
            progress.notes += 1;
        }
        set_meta(&mut tx, PROGRESS_KEY, last).await?;
        tx.commit_bookkeeping().await?;
        batches += 1;
    }
}
