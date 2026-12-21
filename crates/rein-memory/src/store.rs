//! `memory.db`: the memory store.
//!
//! Its own SQLite file in WAL mode with its own pool, so memory never blocks
//! the thread journal (the same rule as the meter ledger). Every change writes
//! a revision row in the same transaction; a delete removes the row (the FTS
//! row goes with it by trigger), its evidence and revisions, and writes a
//! tombstone, all in one transaction. Injection rows keep only the memory id,
//! so the audit survives a delete without keeping the deleted text.
//!
//! Model v2 (ADR-240) adds kinds, `accepted`, conflict pairs, `valid_to`,
//! `last_used_at` and the external-context flag as additive columns; the
//! phase-1 category is still written, from the kind.
//!
//! The store knows nothing about threads, harnesses or settings: callers pass
//! an [`Access`] that the daemon resolved, and every query applies it in its
//! SQL `WHERE` before ranking or paging, never as a filter afterwards.

use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use rein_core::secrets::{LiveSecrets, NoLiveSecrets};
use rein_protocol::{
    HarnessKind, Memory, MemoryAuthor, MemoryDelivery, MemoryFilter, MemoryId, MemoryKind,
    MemoryOrigin, MemoryProposal, MemoryRevision, MemoryScope, MemoryScopeKind, MemoryStatus,
    MemoryTier, ThreadId, TurnId,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow};
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::MemoryError;
use crate::retrieve::{Delta, TermStats};

mod authorized;

pub use authorized::{
    AgentChange, AgentWrite, ForgetAs, Refusal, Review, Reviewed, WriteAuthority,
};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Which scopes a caller may read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// The person in rein: every scope.
    Everything,
    /// An agent, a turn or an outside client: only these scopes.
    Scoped(ScopeSet),
}

impl Access {
    /// Nothing at all (memory off for the caller).
    pub fn nothing() -> Self {
        Self::Scoped(ScopeSet::default())
    }

    /// Whether `scope_kind`/`scope_id` is inside this access.
    pub fn contains(&self, kind: MemoryScopeKind, id: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Scoped(set) => set.contains(kind, id),
        }
    }
}

/// The scopes one caller may see. Empty means nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeSet {
    /// The person's global notes.
    pub global: bool,
    /// One project key: the alias head (ADR-247).
    pub project: Option<String>,
    /// Projects merged into `project` (its read-through aliases): their
    /// notes are read as `project`'s, and a note whose text the set already
    /// holds in another of its projects is shown once (ADR-247).
    pub aliases: Vec<String>,
    /// Thread ids whose legacy working memory is visible (own thread and
    /// ancestors). Read only: model v2 writes no thread notes (ADR-240).
    pub threads: Vec<String>,
}

impl ScopeSet {
    /// Whether the set reaches nothing.
    pub fn is_empty(&self) -> bool {
        !self.global && self.project.is_none() && self.threads.is_empty()
    }

    /// Whether one scope is inside the set. The legacy machine scope is in
    /// none: its rows became global notes.
    pub fn contains(&self, kind: MemoryScopeKind, id: &str) -> bool {
        match kind {
            MemoryScopeKind::Global => self.global,
            MemoryScopeKind::Project => {
                self.project.as_deref() == Some(id) || self.aliases.iter().any(|alias| alias == id)
            }
            MemoryScopeKind::Thread => self.threads.iter().any(|thread| thread == id),
            MemoryScopeKind::Machine => false,
        }
    }
}

/// Who made a change, for the revision log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    /// The person, in rein.
    User,
    /// An agent rein runs.
    Agent {
        /// Its harness.
        harness: HarnessKind,
        /// Its thread.
        thread_id: ThreadId,
    },
    /// An outside agent, by its client name.
    Outside {
        /// The name it registered with.
        client: String,
    },
    /// rein itself (retention).
    System(&'static str),
}

impl Actor {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::User => "you".into(),
            Self::Agent { harness, .. } => harness_label(*harness).into(),
            Self::Outside { client } => format!("outside agent {client}"),
            Self::System(what) => format!("rein ({what})"),
        }
    }

    pub(crate) fn thread(&self) -> Option<&ThreadId> {
        match self {
            Self::Agent { thread_id, .. } => Some(thread_id),
            _ => None,
        }
    }
}

/// A harness's display name.
pub fn harness_label(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::ClaudeCode => "Claude Code",
        HarnessKind::Codex => "Codex",
        HarnessKind::Opencode => "OpenCode",
        HarnessKind::Antigravity => "Antigravity",
        HarnessKind::Acp => "ACP agent",
    }
}

/// Everything a new memory needs. Content must already be cleaned.
///
/// Importance, priority and verification are frozen (ADR-240): an insert
/// writes their defaults.
#[derive(Clone, Debug)]
pub struct NewMemory {
    /// Kind; `None` only for a legacy thread note.
    pub kind: Option<MemoryKind>,
    /// Scope kind.
    pub scope_kind: MemoryScopeKind,
    /// Scope id.
    pub scope_id: String,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
    /// Structured details.
    pub details: Option<serde_json::Value>,
    /// Tags.
    pub tags: Vec<String>,
    /// Origin.
    pub origin: MemoryOrigin,
    /// Status.
    pub status: MemoryStatus,
    /// Pinned.
    pub pinned: bool,
    /// The person stands behind it (their own notes always).
    pub accepted: bool,
    /// Never leaves this computer.
    pub local_only: bool,
    /// Written in a turn that saw external content.
    pub external_ctx: bool,
    /// The model that wrote it, when an agent did and said.
    pub origin_model: Option<String>,
    /// What accepting a suggestion does.
    pub proposal: Option<MemoryProposal>,
    /// The harness that wrote it.
    pub source_harness: Option<HarnessKind>,
    /// The thread it came from.
    pub source_thread_id: Option<ThreadId>,
    /// The turn it came from.
    pub source_turn_id: Option<TurnId>,
    /// When it stops being used.
    pub expires_at: Option<DateTime<Utc>>,
}

/// A content or flag change to one memory. Absent fields are kept.
#[derive(Clone, Debug, Default)]
pub struct Change {
    /// New title (cleaned).
    pub title: Option<String>,
    /// New body (cleaned).
    pub body: Option<String>,
    /// New kind.
    pub kind: Option<MemoryKind>,
    /// New tags (cleaned).
    pub tags: Option<Vec<String>>,
    /// New status.
    pub status: Option<MemoryStatus>,
    /// New pin.
    pub pinned: Option<bool>,
    /// The person accepted (or no longer stands behind) it.
    pub accepted: Option<bool>,
    /// Keep it on this computer only, or let it sync.
    pub local_only: Option<bool>,
    /// Change the proposal (`Some(None)` clears it).
    pub proposal: Option<Option<MemoryProposal>>,
    /// Change the origin.
    pub origin: Option<MemoryOrigin>,
    /// Set or clear the replacement (`Some(None)` clears it).
    pub superseded_by: Option<Option<MemoryId>>,
    /// Set or clear the other side of a conflict pair.
    pub conflicts_with: Option<Option<MemoryId>>,
    /// Set or clear when it stopped being true.
    pub valid_to: Option<Option<DateTime<Utc>>>,
    /// Mark that its text now comes from a turn that read external content
    /// (the rank prior's penalty and the tools' `external` flag).
    pub external_ctx: Option<bool>,
}

impl Change {
    /// Whether nothing but the fields a proposed change carries (title,
    /// body, kind, tags) changes.
    pub fn only_proposal_fields(&self) -> bool {
        self.status.is_none()
            && self.pinned.is_none()
            && self.accepted.is_none()
            && self.local_only.is_none()
            && self.proposal.is_none()
            && self.origin.is_none()
            && self.superseded_by.is_none()
            && self.conflicts_with.is_none()
            && self.valid_to.is_none()
            && self.external_ctx.is_none()
    }
}

/// One memory handed to a turn, before it is stored.
#[derive(Clone, Debug)]
pub struct InjectionRecord {
    /// The thread.
    pub thread_id: ThreadId,
    /// Thread id plus session generation: what the dedupe keys on.
    pub session_key: String,
    /// The memory.
    pub memory_id: MemoryId,
    /// The revision sent.
    pub revision: u32,
    /// Tier.
    pub tier: MemoryTier,
    /// Delivery.
    pub delivery: MemoryDelivery,
    /// Estimated tokens.
    pub tokens: u32,
    /// Why it was picked.
    pub reasons: Vec<String>,
    /// The turn it went with.
    pub turn_id: Option<TurnId>,
    /// When.
    pub at: DateTime<Utc>,
}

/// A stored project row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRow {
    /// Key.
    pub key: String,
    /// Name.
    pub display_name: String,
    /// Last resolved path.
    pub last_path: String,
    /// Root commit, when a repository.
    pub root_commit: Option<String>,
    /// Excluded from memory.
    pub excluded: bool,
}

/// Which memories a bulk delete removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteScope {
    /// All of them.
    All,
    /// One scope.
    Scope(MemoryScopeKind, String),
    /// Every global memory.
    Global,
}

/// Counts by status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusCounts {
    /// Active.
    pub active: u32,
    /// Suggested.
    pub suggested: u32,
    /// Archived.
    pub archived: u32,
    /// Superseded.
    pub superseded: u32,
    /// Proposals and active notes in an open conflict pair.
    pub needs_review: u32,
}

/// The memory store.
#[derive(Clone)]
pub struct MemoryStore {
    pool: SqlitePool,
    path: Option<PathBuf>,
    /// One writer at a time. SQLite allows one write transaction anyway; two
    /// deferred transactions that both read and then try to write deadlock
    /// into `SQLITE_BUSY`, so writers queue here instead.
    writer: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// Moves on with every committed write that can change what a prepared
    /// memory block holds. See [`WriteTx`].
    generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The secret values rein holds now (ADR-240): every write refuses
    /// text containing one. Shared by every clone of the store.
    live: Arc<RwLock<Arc<dyn LiveSecrets>>>,
    /// Per-scope document frequencies for retrieval's IDF (ADR-241), kept
    /// current by every committed write.
    pub(crate) stats: Arc<TermStats>,
    /// A test's hold on the next agent write.
    #[cfg(test)]
    pause: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<authorized::WritePause>>>>,
}

/// The only way into a write: the writer lock and one SQLite transaction.
///
/// Every store mutation begins here ([`MemoryStore::begin_write`]) and ends
/// in [`WriteTx::commit`], which moves the store's content generation on.
/// A memory block prepared for a turn remembers the generation it was read
/// under and is not sent once it moved, so a new write path cannot forget to
/// invalidate prepared blocks: committing does it. Only writes that never
/// change what a block holds (injection counts, read times, project rows)
/// commit with [`WriteTx::commit_bookkeeping`], and say so where they do.
pub(crate) struct WriteTx<'s> {
    tx: sqlx::Transaction<'static, Sqlite>,
    generation: &'s std::sync::atomic::AtomicU64,
    /// The live secret values, read once per transaction.
    pub(crate) live: Arc<dyn LiveSecrets>,
    /// Retrieval's document frequencies, and what this transaction changes
    /// in them (applied on commit, still under the writer lock).
    stats: &'s TermStats,
    deltas: Vec<Delta>,
    notes_touched: bool,
    /// A bookkeeping write changed which notes a block may hold (a note
    /// entered quarantine): [`Self::commit_bookkeeping`] then moves the
    /// generation on too, so a block prepared with the note is not sent
    /// (final council B13).
    eligibility_changed: bool,
    _writer: tokio::sync::MutexGuard<'s, ()>,
}

impl WriteTx<'_> {
    /// Commits a change to memory content, scope, status or who receives it.
    pub(crate) async fn commit(self) -> Result<(), MemoryError> {
        // A content commit that went around insert/update/delete leaves the
        // counts unknown: they are forgotten rather than guessed.
        self.stats.begin(&self.deltas, self.notes_touched);
        let committed = self.tx.commit().await;
        self.stats
            .finish(&self.deltas, self.notes_touched, committed.is_ok());
        committed.map_err(store_error)?;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Records how a note's change moves the document frequencies.
    pub(crate) fn note_changed(&mut self, before: Option<&Memory>, after: Option<&Memory>) {
        self.notes_touched = true;
        for (memory, sign) in [(before, -1), (after, 1)] {
            if let Some(memory) = memory.filter(|memory| memory.status == MemoryStatus::Active) {
                self.deltas.push(Delta::of(memory, sign));
            }
        }
    }

    /// Marks a write that leaves every note's text, status and scope alone
    /// but changes whether one may reach a model (it entered quarantine).
    /// Retrieval's counts stay; prepared blocks are invalidated on commit.
    pub(crate) fn eligibility_changed(&mut self) {
        self.eligibility_changed = true;
    }

    /// Commits bookkeeping that no prepared block depends on, or, after
    /// [`Self::eligibility_changed`], one that only changes who may be sent
    /// a note: the generation moves on with it.
    pub(crate) async fn commit_bookkeeping(self) -> Result<(), MemoryError> {
        let eligibility_changed = self.eligibility_changed;
        let generation = self.generation;
        self.tx.commit().await.map_err(store_error)?;
        if eligibility_changed {
            generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }

    /// Opens a savepoint: what follows can be undone alone with
    /// [`Self::rollback_to`] while the transaction goes on (the vault applies
    /// each pulled record under one, so one record that cannot be written
    /// never aborts its page; final council round 2, C15). Not nested.
    pub(crate) async fn savepoint(&mut self) -> Result<Savepoint, MemoryError> {
        sqlx::query("SAVEPOINT vault_record")
            .execute(&mut *self.tx)
            .await
            .map_err(store_error)?;
        Ok(Savepoint {
            deltas: self.deltas.len(),
        })
    }

    /// Keeps what was written since `savepoint`.
    pub(crate) async fn release(&mut self, _savepoint: Savepoint) -> Result<(), MemoryError> {
        sqlx::query("RELEASE vault_record")
            .execute(&mut *self.tx)
            .await
            .map_err(store_error)?;
        Ok(())
    }

    /// Undoes what was written since `savepoint`, the document-frequency
    /// changes it recorded included.
    pub(crate) async fn rollback_to(&mut self, savepoint: Savepoint) -> Result<(), MemoryError> {
        for statement in ["ROLLBACK TO vault_record", "RELEASE vault_record"] {
            sqlx::query(statement)
                .execute(&mut *self.tx)
                .await
                .map_err(store_error)?;
        }
        self.deltas.truncate(savepoint.deltas);
        Ok(())
    }
}

/// An open savepoint of a [`WriteTx`].
pub(crate) struct Savepoint {
    deltas: usize,
}

impl std::ops::Deref for WriteTx<'_> {
    type Target = sqlx::Transaction<'static, Sqlite>;

    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}

impl std::ops::DerefMut for WriteTx<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tx
    }
}

pub(crate) fn ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn parse_ts(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn parse_opt_ts(value: Option<String>) -> Option<DateTime<Utc>> {
    value.as_deref().map(parse_ts)
}

fn harness_name(harness: HarnessKind) -> String {
    serde_json::to_value(harness)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn parse_harness(value: Option<String>) -> Option<HarnessKind> {
    value.and_then(|name| serde_json::from_value(serde_json::Value::String(name)).ok())
}

fn bad_row(what: &str) -> MemoryError {
    MemoryError::Store(format!("memory.db holds an unknown {what}"))
}

/// The columns every memory read selects, prefixed with `m.`.
pub(crate) const COLUMNS: &str = "m.id, m.kind, m.scope_kind, m.scope_id, m.title, m.body, \
    m.details_json, m.tags_json, m.origin, m.status, m.verification, m.importance, m.priority, \
    m.pinned, m.accepted, m.local_only, m.conflicts_with, m.valid_to, m.last_used_at, \
    m.external_ctx, m.files_missing_at, m.expires_at, m.superseded_by, m.proposal_json, \
    m.source_harness, m.source_thread_id, m.source_turn_id, m.created_at, m.updated_at, \
    m.last_accessed_at, m.injected_count, m.useful_count, m.not_useful_count, m.revision, \
    m.content_hash";

/// Who stands behind a row: the person for their own origins, an outside
/// agent for a write with neither a harness nor a thread (only the outside
/// surface writes those), an agent otherwise.
fn author_of(
    origin: MemoryOrigin,
    harness: Option<HarnessKind>,
    thread: Option<&str>,
) -> MemoryAuthor {
    if origin.is_from_person() {
        MemoryAuthor::Person
    } else if harness.is_none() && thread.is_none() {
        MemoryAuthor::Outside
    } else {
        MemoryAuthor::Agent
    }
}

/// The SQL condition for one author, over `m.`.
fn author_sql(author: MemoryAuthor) -> &'static str {
    match author {
        MemoryAuthor::Person => "m.origin IN ('user_authored', 'user_requested')",
        MemoryAuthor::Outside => {
            "(m.origin NOT IN ('user_authored', 'user_requested') \
             AND m.source_harness IS NULL AND m.source_thread_id IS NULL)"
        }
        MemoryAuthor::Agent => {
            "(m.origin NOT IN ('user_authored', 'user_requested') \
             AND (m.source_harness IS NOT NULL OR m.source_thread_id IS NOT NULL))"
        }
    }
}

/// What needs the person's review: proposed changes and deletes, and the
/// active sides of open conflict pairs.
pub(crate) const NEEDS_REVIEW_SQL: &str = "((m.status = 'suggested' AND m.proposal_json IS NOT NULL \
    AND json_extract(m.proposal_json, '$.kind') IN ('update', 'forget')) \
    OR (m.status = 'active' AND m.conflicts_with IS NOT NULL))";

/// Midnight UTC today: `last_used_at` keeps day granularity, so it syncs
/// at most daily.
pub(crate) fn today() -> DateTime<Utc> {
    let now = Utc::now();
    now.date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|at| at.and_utc())
        .unwrap_or(now)
}

pub(crate) fn row_to_memory(row: &SqliteRow) -> Result<(Memory, String), MemoryError> {
    let kind: Option<String> = row.get("kind");
    let scope_kind: String = row.get("scope_kind");
    let origin: String = row.get("origin");
    let status: String = row.get("status");
    let verification: String = row.get("verification");
    let tags: String = row.get("tags_json");
    let details: Option<String> = row.get("details_json");
    let proposal: Option<String> = row.get("proposal_json");
    let id = MemoryId::new(row.get::<String, _>("id"));
    let origin = MemoryOrigin::parse(&origin).ok_or_else(|| bad_row("origin"))?;
    let source_harness = parse_harness(row.get("source_harness"));
    let source_thread: Option<String> = row.get("source_thread_id");
    let memory = Memory {
        handle: crate::handles::handle(&id),
        id,
        kind: kind.as_deref().and_then(MemoryKind::parse),
        scope: MemoryScope {
            kind: MemoryScopeKind::parse(&scope_kind).ok_or_else(|| bad_row("scope"))?,
            id: row.get("scope_id"),
            label: String::new(),
        },
        title: row.get("title"),
        body: row.get("body"),
        details: details.and_then(|json| serde_json::from_str(&json).ok()),
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        author: author_of(origin, source_harness, source_thread.as_deref()),
        origin,
        status: MemoryStatus::parse(&status).ok_or_else(|| bad_row("status"))?,
        verification: rein_protocol::MemoryVerification::parse(&verification)
            .ok_or_else(|| bad_row("verification"))?,
        importance: u8::try_from(row.get::<i64, _>("importance")).unwrap_or(3),
        priority: u8::try_from(row.get::<i64, _>("priority")).unwrap_or(0),
        pinned: row.get::<i64, _>("pinned") != 0,
        accepted: row.get::<i64, _>("accepted") != 0,
        local_only: row.get::<i64, _>("local_only") != 0,
        conflicts_with: row
            .get::<Option<String>, _>("conflicts_with")
            .map(MemoryId::new),
        valid_to: parse_opt_ts(row.get("valid_to")),
        last_used_at: parse_opt_ts(row.get("last_used_at")),
        external_ctx: row.get::<i64, _>("external_ctx") != 0,
        files_missing_at: parse_opt_ts(row.get("files_missing_at")),
        expires_at: parse_opt_ts(row.get("expires_at")),
        superseded_by: row
            .get::<Option<String>, _>("superseded_by")
            .map(MemoryId::new),
        proposal: proposal.and_then(|json| serde_json::from_str(&json).ok()),
        source_harness,
        source_thread_id: source_thread.map(ThreadId::new),
        source_thread_title: None,
        source_turn_id: row
            .get::<Option<String>, _>("source_turn_id")
            .map(TurnId::new),
        created_at: parse_ts(&row.get::<String, _>("created_at")),
        updated_at: parse_ts(&row.get::<String, _>("updated_at")),
        last_accessed_at: parse_opt_ts(row.get("last_accessed_at")),
        injected_count: u32::try_from(row.get::<i64, _>("injected_count")).unwrap_or(0),
        useful_count: u32::try_from(row.get::<i64, _>("useful_count")).unwrap_or(0),
        not_useful_count: u32::try_from(row.get::<i64, _>("not_useful_count")).unwrap_or(0),
        revision: u32::try_from(row.get::<i64, _>("revision")).unwrap_or(1),
    };
    Ok((memory, row.get("content_hash")))
}

/// Appends `AND (<scope filter>)` for `access` to a query.
pub(crate) fn push_access(builder: &mut QueryBuilder<'_, Sqlite>, access: &Access) {
    let Access::Scoped(set) = access else {
        return;
    };
    builder.push(" AND (0");
    if set.global {
        builder.push(" OR m.scope_kind = 'global'");
    }
    if let Some(project) = &set.project {
        if set.aliases.is_empty() {
            builder.push(" OR (m.scope_kind = 'project' AND m.scope_id = ");
            builder.push_bind(project.clone());
            builder.push(")");
        } else {
            push_alias_set(builder, project, &set.aliases);
        }
    }
    if !set.threads.is_empty() {
        builder.push(" OR (m.scope_kind = 'thread' AND m.scope_id IN (");
        let mut separated = builder.separated(", ");
        for thread in &set.threads {
            separated.push_bind(thread.clone());
        }
        separated.push_unseparated("))");
    }
    builder.push(")");
}

/// ` OR (<a project note in the alias set, not hidden by an equal note>)`.
///
/// Equal text (`content_hash`) in two projects of the set is one note: the
/// head's copy is kept, else the lowest id. Only notes in the same status
/// collapse, so an archived copy never hides an active one. No row is
/// rewritten (ADR-247).
pub(crate) fn push_alias_set(
    builder: &mut QueryBuilder<'_, Sqlite>,
    head: &str,
    aliases: &[String],
) {
    let members = |builder: &mut QueryBuilder<'_, Sqlite>| {
        builder.push("(");
        let mut separated = builder.separated(", ");
        separated.push_bind(head.to_owned());
        for alias in aliases {
            separated.push_bind(alias.clone());
        }
        separated.push_unseparated(")");
    };
    builder.push(" OR (m.scope_kind = 'project' AND m.scope_id IN ");
    members(builder);
    builder.push(
        " AND NOT EXISTS (SELECT 1 FROM memories d WHERE d.content_hash = m.content_hash \
         AND d.scope_kind = 'project' AND d.status = m.status AND d.scope_id <> m.scope_id \
         AND d.scope_id IN ",
    );
    members(builder);
    builder.push(" AND ((d.scope_id = ");
    builder.push_bind(head.to_owned());
    builder.push(" AND m.scope_id <> ");
    builder.push_bind(head.to_owned());
    builder.push(") OR ((d.scope_id = ");
    builder.push_bind(head.to_owned());
    builder.push(") = (m.scope_id = ");
    builder.push_bind(head.to_owned());
    builder.push(") AND d.id < m.id))))");
}

/// Appends the filter's conditions.
pub(crate) fn push_filter(builder: &mut QueryBuilder<'_, Sqlite>, filter: &MemoryFilter) {
    if !filter.scopes.is_empty() {
        builder.push(" AND m.scope_kind IN (");
        let mut separated = builder.separated(", ");
        for scope in &filter.scopes {
            separated.push_bind(scope.as_str());
        }
        separated.push_unseparated(")");
    }
    if let Some(project) = &filter.project_key {
        builder.push(" AND m.scope_kind = 'project' AND m.scope_id = ");
        builder.push_bind(project.clone());
    }
    if !filter.kinds.is_empty() {
        builder.push(" AND m.kind IN (");
        let mut separated = builder.separated(", ");
        for kind in &filter.kinds {
            separated.push_bind(kind.as_str());
        }
        separated.push_unseparated(")");
    }
    if !filter.authors.is_empty() {
        builder.push(" AND (0");
        for author in &filter.authors {
            builder.push(" OR ");
            builder.push(author_sql(*author));
        }
        builder.push(")");
    }
    if filter.out_of_date {
        builder.push(" AND m.files_missing_at IS NOT NULL");
    }
    if filter.needs_review {
        builder.push(" AND ");
        builder.push(NEEDS_REVIEW_SQL);
    } else {
        let statuses: Vec<MemoryStatus> = if filter.statuses.is_empty() {
            vec![MemoryStatus::Active]
        } else {
            filter.statuses.clone()
        };
        builder.push(" AND m.status IN (");
        let mut separated = builder.separated(", ");
        for status in statuses {
            separated.push_bind(status.as_str());
        }
        separated.push_unseparated(")");
    }
    if let Some(thread) = &filter.source_thread_id {
        builder.push(" AND m.source_thread_id = ");
        builder.push_bind(thread.as_str().to_owned());
    }
}

/// A keyset cursor over `(pinned, updated_at, id)`, all descending.
fn encode_cursor(memory: &Memory) -> String {
    format!(
        "{}|{}|{}",
        u8::from(memory.pinned),
        ts(memory.updated_at),
        memory.id
    )
}

fn decode_cursor(cursor: &str) -> Result<(i64, String, String), MemoryError> {
    let mut parts = cursor.splitn(3, '|');
    let pinned = parts
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| MemoryError::Invalid("that cursor is not one rein issued".into()))?;
    let updated = parts
        .next()
        .ok_or_else(|| MemoryError::Invalid("that cursor is not one rein issued".into()))?;
    let id = parts
        .next()
        .ok_or_else(|| MemoryError::Invalid("that cursor is not one rein issued".into()))?;
    Ok((pinned, updated.to_owned(), id.to_owned()))
}

/// The versions of every migration this build knows. A store that has one
/// applied that is not listed was written by a newer rein.
pub fn migration_versions() -> Vec<i64> {
    MIGRATOR.iter().map(|migration| migration.version).collect()
}

impl MemoryStore {
    /// Opens (or creates) `memory.db` and applies migrations.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, MemoryError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| MemoryError::Store(error.to_string()))?;
        }
        let options = rein_core::wal_store_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .busy_timeout(std::time::Duration::from_secs(5))
                .foreign_keys(true),
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(store_error)?;
        MIGRATOR
            .run(&pool)
            .await
            .map_err(|error| MemoryError::Store(format!("could not migrate memory.db: {error}")))?;
        // Refresh the planner's statistics once per open (ADR-209).
        rein_core::optimize_sqlite_on_open(&pool).await;
        let store = Self {
            pool,
            path: Some(path.to_path_buf()),
            writer: std::sync::Arc::default(),
            generation: std::sync::Arc::default(),
            live: Arc::new(RwLock::new(Arc::new(NoLiveSecrets))),
            stats: Arc::default(),
            #[cfg(test)]
            pause: std::sync::Arc::default(),
        };
        crate::backfill::run(&store, None).await?;
        Ok(store)
    }

    /// An in-memory store for tests.
    pub async fn in_memory() -> Result<Self, MemoryError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .map_err(store_error)?;
        MIGRATOR
            .run(&pool)
            .await
            .map_err(|error| MemoryError::Store(format!("could not migrate memory.db: {error}")))?;
        let store = Self {
            pool,
            path: None,
            writer: std::sync::Arc::default(),
            generation: std::sync::Arc::default(),
            live: Arc::new(RwLock::new(Arc::new(NoLiveSecrets))),
            stats: Arc::default(),
            #[cfg(test)]
            pause: std::sync::Arc::default(),
        };
        crate::backfill::run(&store, None).await?;
        Ok(store)
    }

    /// Names the live secret values every write is checked against
    /// (ADR-240): the daemon's redactor.
    pub fn set_live_secrets(&self, live: Arc<dyn LiveSecrets>) {
        *self
            .live
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = live;
    }

    /// The live secret values, for checks outside a write (injection).
    pub fn live_secrets(&self) -> Arc<dyn LiveSecrets> {
        self.live
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The pool: reads outside a write (retrieval, the crate's read-only
    /// delivery queries in `withdraw`, the project registry, ADR-247), and tests
    /// that write rows another computer would.
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// The pool, for other crates' tests that seed rows no public API
    /// writes (the daemon's real-relay vault test). Not for production use.
    #[doc(hidden)]
    pub fn pool_for_tests(&self) -> &SqlitePool {
        &self.pool
    }

    /// Forgets the cached document frequencies (the next query recounts).
    pub(crate) fn forget_term_stats(&self) {
        self.stats.clear();
    }

    /// Phase 1's migrations alone, for a migration test's fixture.
    #[cfg(test)]
    pub(crate) fn phase_one_migrator() -> sqlx::migrate::Migrator {
        sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(
                MIGRATOR
                    .iter()
                    .filter(|migration| migration.version < 3)
                    .cloned()
                    .collect(),
            ),
            ..sqlx::migrate::Migrator::DEFAULT
        }
    }

    /// Closes the pool.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Takes the writer lock and opens the write transaction.
    ///
    /// The transaction is `BEGIN IMMEDIATE`: it takes SQLite's write lock up
    /// front, while `busy_timeout` still applies. A deferred `BEGIN` reads
    /// first and asks for the write lock later, and SQLite answers that
    /// upgrade with `SQLITE_BUSY` at once, without waiting, whenever another
    /// connection holds the lock. The writer mutex does not rule that out: a
    /// write that fails after writing drops its transaction, and sqlx only
    /// queues the rollback, so the next writer can start while the previous
    /// connection still holds the lock for a moment. Another process with
    /// `memory.db` open (a backup, the sqlite3 shell) does the same.
    pub(crate) async fn begin_write(&self) -> Result<WriteTx<'_>, MemoryError> {
        let writer = self.writer.lock().await;
        let tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(store_error)?;
        Ok(WriteTx {
            tx,
            generation: &self.generation,
            live: self.live_secrets(),
            stats: &self.stats,
            deltas: Vec::new(),
            notes_touched: false,
            eligibility_changed: false,
            _writer: writer,
        })
    }

    /// The content generation: it moves on with every committed write that
    /// can change what a prepared memory block holds.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Inserts a memory and its first revision, as the person or rein.
    ///
    /// Agents and outside clients write through [`Self::agent_insert`], which
    /// checks their scope, tombstones and duplicates in the same transaction.
    pub async fn insert(
        &self,
        new: NewMemory,
        actor: &Actor,
        reason: &str,
    ) -> Result<Memory, MemoryError> {
        let mut tx = self.begin_write().await?;
        let memory = Self::insert_in(&mut tx, new, actor, reason).await?;
        tx.commit().await?;
        Ok(memory)
    }

    /// The insert itself, inside the caller's write transaction.
    pub(crate) async fn insert_in(
        tx: &mut WriteTx<'_>,
        new: NewMemory,
        actor: &Actor,
        reason: &str,
    ) -> Result<Memory, MemoryError> {
        guard_new(&new, tx.live.as_ref())?;
        guard_live([reason], tx.live.as_ref())?;
        let id = MemoryId::generate();
        let now = Utc::now();
        let hash = crate::model::content_hash(&new.title, &new.body);
        // Anchors first: the trigram trigger reads them (ADR-241).
        let derived = crate::backfill::derive(&new.title, &new.body, &new.tags);
        crate::backfill::write_anchors(tx, &id, &derived.anchors).await?;
        // The phase-1 category, written from the kind for phase-1 paths.
        let category = match new.kind {
            Some(kind) => kind.category(),
            None => rein_protocol::MemoryCategory::Working,
        };
        let verification = if new.origin.is_from_person() {
            "user_stated"
        } else {
            "unverified"
        };
        sqlx::query(
            "INSERT INTO memories (id, category, kind, scope_kind, scope_id, title, body, \
             details_json, tags_json, tags_text, origin, status, verification, importance, \
             priority, pinned, accepted, local_only, external_ctx, origin_model, expires_at, \
             proposal_json, source_harness, source_thread_id, source_turn_id, created_at, \
             updated_at, revision, content_hash, search_text) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 3, 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
             ?, 1, ?, ?)",
        )
        .bind(id.as_str())
        .bind(category.as_str())
        .bind(new.kind.map(MemoryKind::as_str))
        .bind(new.scope_kind.as_str())
        .bind(&new.scope_id)
        .bind(&new.title)
        .bind(&new.body)
        .bind(new.details.as_ref().map(serde_json::Value::to_string))
        .bind(serde_json::to_string(&new.tags).unwrap_or_else(|_| "[]".into()))
        .bind(new.tags.join(" "))
        .bind(new.origin.as_str())
        .bind(new.status.as_str())
        .bind(verification)
        .bind(i64::from(u8::from(new.pinned)))
        .bind(i64::from(u8::from(new.accepted)))
        .bind(i64::from(u8::from(new.local_only)))
        .bind(i64::from(u8::from(new.external_ctx)))
        .bind(new.origin_model.as_deref())
        .bind(new.expires_at.map(ts))
        .bind(
            new.proposal
                .as_ref()
                .and_then(|proposal| serde_json::to_string(proposal).ok()),
        )
        .bind(new.source_harness.map(harness_name))
        .bind(
            new.source_thread_id
                .as_ref()
                .map(|id| id.as_str().to_owned()),
        )
        .bind(new.source_turn_id.as_ref().map(|id| id.as_str().to_owned()))
        .bind(ts(now))
        .bind(ts(now))
        .bind(&hash)
        .bind(&derived.search_text)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
        if let (Some(thread), Some(harness)) = (&new.source_thread_id, new.source_harness) {
            sqlx::query(
                "INSERT INTO memory_evidence (memory_id, thread_id, turn_id, harness, role, at) \
                 VALUES (?, ?, ?, ?, 'tool', ?)",
            )
            .bind(id.as_str())
            .bind(thread.as_str())
            .bind(new.source_turn_id.as_ref().map(|id| id.as_str().to_owned()))
            .bind(harness_name(harness))
            .bind(ts(now))
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        }
        let memory = Self::read_in(tx, &id)
            .await?
            .ok_or_else(|| MemoryError::Store("a memory vanished inside its own insert".into()))?;
        Self::write_revision(tx, &memory, actor, reason, now).await?;
        tx.note_changed(None, Some(&memory));
        Ok(memory)
    }

    pub(crate) async fn read_in(
        tx: &mut sqlx::Transaction<'_, Sqlite>,
        id: &MemoryId,
    ) -> Result<Option<Memory>, MemoryError> {
        let row = sqlx::query(&format!("SELECT {COLUMNS} FROM memories m WHERE m.id = ?"))
            .bind(id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(store_error)?;
        row.as_ref()
            .map(row_to_memory)
            .transpose()
            .map(|found| found.map(|(memory, _)| memory))
    }

    pub(crate) async fn write_revision(
        tx: &mut sqlx::Transaction<'_, Sqlite>,
        memory: &Memory,
        actor: &Actor,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), MemoryError> {
        // The revision log keeps the reason and who wrote it next to the
        // snapshot, and an export carries all three.
        guard_texts([reason, actor.label().as_str()])?;
        sqlx::query(
            "INSERT OR REPLACE INTO memory_revisions (memory_id, revision, snapshot_json, actor, \
             actor_thread_id, reason, at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(memory.id.as_str())
        .bind(i64::from(memory.revision))
        .bind(serde_json::to_string(memory).map_err(|error| MemoryError::Store(error.to_string()))?)
        .bind(actor.label())
        .bind(actor.thread().map(|id| id.as_str().to_owned()))
        .bind(reason)
        .bind(ts(at))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        Ok(())
    }

    /// Reads one memory inside `access`. An id outside it is "not found".
    pub async fn get(&self, id: &MemoryId, access: &Access) -> Result<Option<Memory>, MemoryError> {
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new(format!("SELECT {COLUMNS} FROM memories m WHERE m.id = "));
        builder.push_bind(id.as_str().to_owned());
        push_access(&mut builder, access);
        let row = builder
            .build()
            .fetch_optional(&self.pool)
            .await
            .map_err(store_error)?;
        row.as_ref()
            .map(row_to_memory)
            .transpose()
            .map(|found| found.map(|(memory, _)| memory))
    }

    /// Applies a change, bumping the revision. `expected_revision` makes a
    /// stale edit a conflict.
    pub async fn update(
        &self,
        id: &MemoryId,
        change: Change,
        actor: &Actor,
        reason: &str,
        expected_revision: Option<u32>,
    ) -> Result<Memory, MemoryError> {
        let mut tx = self.begin_write().await?;
        let memory = Self::update_in(&mut tx, id, change, actor, reason, expected_revision).await?;
        tx.commit().await?;
        Ok(memory)
    }

    /// The update itself, inside the caller's write transaction.
    pub(crate) async fn update_in(
        tx: &mut WriteTx<'_>,
        id: &MemoryId,
        change: Change,
        actor: &Actor,
        reason: &str,
        expected_revision: Option<u32>,
    ) -> Result<Memory, MemoryError> {
        guard_change(&change, tx.live.as_ref())?;
        guard_live([reason], tx.live.as_ref())?;
        let now = Utc::now();
        let current = Self::read_in(tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        if let Some(expected) = expected_revision
            && expected != current.revision
        {
            return Err(MemoryError::Conflict(format!(
                "this memory changed since you opened it (revision {} is newer than {expected}); \
                 reload it and edit again",
                current.revision
            )));
        }
        let title = change
            .title
            .clone()
            .unwrap_or_else(|| current.title.clone());
        let body = change.body.clone().unwrap_or_else(|| current.body.clone());
        let tags = change.tags.clone().unwrap_or_else(|| current.tags.clone());
        let hash = crate::model::content_hash(&title, &body);
        // Anchors first: the trigram trigger reads them (ADR-241).
        let derived = crate::backfill::derive(&title, &body, &tags);
        crate::backfill::write_anchors(tx, id, &derived.anchors).await?;
        let proposal = match &change.proposal {
            Some(next) => next.clone(),
            None => current.proposal.clone(),
        };
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new("UPDATE memories SET ");
        let mut set = builder.separated(", ");
        set.push("title = ").push_bind_unseparated(title.clone());
        set.push("body = ").push_bind_unseparated(body.clone());
        set.push("tags_json = ")
            .push_bind_unseparated(serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into()));
        set.push("tags_text = ")
            .push_bind_unseparated(tags.join(" "));
        set.push("content_hash = ").push_bind_unseparated(hash);
        set.push("search_text = ")
            .push_bind_unseparated(derived.search_text);
        set.push("proposal_json = ").push_bind_unseparated(
            proposal
                .as_ref()
                .and_then(|proposal| serde_json::to_string(proposal).ok()),
        );
        if let Some(kind) = change.kind {
            set.push("kind = ").push_bind_unseparated(kind.as_str());
            set.push("category = ")
                .push_bind_unseparated(kind.category().as_str());
        }
        if let Some(accepted) = change.accepted {
            set.push("accepted = ")
                .push_bind_unseparated(i64::from(u8::from(accepted)));
        }
        if let Some(external) = change.external_ctx {
            set.push("external_ctx = ")
                .push_bind_unseparated(i64::from(u8::from(external)));
        }
        if let Some(local_only) = change.local_only {
            set.push("local_only = ")
                .push_bind_unseparated(i64::from(u8::from(local_only)));
        }
        if let Some(superseded_by) = &change.superseded_by {
            set.push("superseded_by = ")
                .push_bind_unseparated(superseded_by.as_ref().map(|id| id.as_str().to_owned()));
        }
        // A note that stops being in use leaves its conflict pair, on both
        // sides, so nothing is left under Needs review (ADR-240).
        let leaves_pair = change
            .status
            .is_some_and(|status| status != MemoryStatus::Active)
            && current.conflicts_with.is_some();
        if let Some(conflicts_with) = &change.conflicts_with {
            set.push("conflicts_with = ")
                .push_bind_unseparated(conflicts_with.as_ref().map(|id| id.as_str().to_owned()));
        } else if leaves_pair {
            set.push("conflicts_with = NULL");
        }
        if let Some(valid_to) = change.valid_to {
            set.push("valid_to = ")
                .push_bind_unseparated(valid_to.map(ts));
        }
        if let Some(status) = change.status {
            set.push("status = ").push_bind_unseparated(status.as_str());
        }
        if let Some(pinned) = change.pinned {
            set.push("pinned = ")
                .push_bind_unseparated(i64::from(u8::from(pinned)));
        }
        if let Some(origin) = change.origin {
            set.push("origin = ").push_bind_unseparated(origin.as_str());
        }
        set.push("updated_at = ").push_bind_unseparated(ts(now));
        set.push("revision = revision + 1");
        builder.push(" WHERE id = ");
        builder.push_bind(id.as_str().to_owned());
        builder
            .build()
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        if leaves_pair && let Some(other) = &current.conflicts_with {
            sqlx::query(
                "UPDATE memories SET conflicts_with = NULL WHERE id = ? AND conflicts_with = ?",
            )
            .bind(other.as_str())
            .bind(id.as_str())
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        }
        let memory = Self::read_in(tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        Self::write_revision(tx, &memory, actor, reason, now).await?;
        tx.note_changed(Some(&current), Some(&memory));
        Ok(memory)
    }

    /// Deletes one memory with its evidence and revisions, and writes a
    /// tombstone, in one transaction. Returns the memory as it was.
    pub async fn delete(&self, id: &MemoryId, actor: &Actor) -> Result<Memory, MemoryError> {
        self.delete_checked(id, actor, |_| Ok(true))
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))
    }

    /// Deletes one memory only if `check`, run on the row as it is inside the
    /// write transaction, still says so: `Ok(false)` leaves it (`None`), an
    /// error refuses. A background task (retention) decides on a list it read
    /// earlier; the row may have been edited, pinned or restored since, and
    /// this is where that is seen.
    pub async fn delete_checked(
        &self,
        id: &MemoryId,
        actor: &Actor,
        check: impl FnOnce(&Memory) -> Result<bool, MemoryError>,
    ) -> Result<Option<Memory>, MemoryError> {
        let mut tx = self.begin_write().await?;
        let row = sqlx::query(&format!("SELECT {COLUMNS} FROM memories m WHERE m.id = ?"))
            .bind(id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(store_error)?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        let (memory, hash) = row_to_memory(&row)?;
        if !check(&memory)? {
            return Ok(None);
        }
        Self::delete_rows(&mut tx, &memory, &hash, actor, true).await?;
        tx.commit().await?;
        Ok(Some(memory))
    }

    /// Applies a change only if `check`, run on the row as it is inside the
    /// write transaction, returns one (with the reason for the revision log).
    /// `Ok(None)` changes nothing and returns the row as it is; an error
    /// refuses. Every person-side flag change (pin, archive, restore) and
    /// retention's archive decide here, against the row they change.
    pub async fn update_checked(
        &self,
        id: &MemoryId,
        actor: &Actor,
        check: impl FnOnce(&Memory) -> Result<Option<(Change, String)>, MemoryError>,
    ) -> Result<(Memory, bool), MemoryError> {
        let mut tx = self.begin_write().await?;
        let current = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        let Some((change, reason)) = check(&current)? else {
            return Ok((current, false));
        };
        let memory =
            Self::update_in(&mut tx, id, change, actor, &reason, Some(current.revision)).await?;
        tx.commit().await?;
        Ok((memory, true))
    }

    /// Removes one memory and everything that carries its text: evidence,
    /// revisions, the suggestions that propose changing or deleting it (they
    /// copied its title and body) with their own revisions, and the reasons
    /// on its injection rows (the id-only audit stays).
    pub(crate) async fn delete_rows(
        tx: &mut WriteTx<'_>,
        memory: &Memory,
        hash: &str,
        actor: &Actor,
        tombstone: bool,
    ) -> Result<(), MemoryError> {
        // Its anchors and trigram row go by trigger; its counts go here.
        tx.note_changed(Some(memory), None);
        let dependents: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM memories WHERE status = 'suggested' AND proposal_json IS NOT NULL \
             AND json_extract(proposal_json, '$.target') = ? AND id <> ?",
        )
        .bind(memory.id.as_str())
        .bind(memory.id.as_str())
        .fetch_all(&mut ***tx)
        .await
        .map_err(store_error)?;
        for id in dependents
            .iter()
            .map(String::as_str)
            .chain([memory.id.as_str()])
        {
            for statement in [
                "DELETE FROM memory_evidence WHERE memory_id = ?",
                "DELETE FROM memory_revisions WHERE memory_id = ?",
                "UPDATE memory_injections SET reason_json = '[]' WHERE memory_id = ?",
                // The other side of its conflict pair is no longer in one.
                "UPDATE memories SET conflicts_with = NULL WHERE conflicts_with = ?",
                "DELETE FROM memories WHERE id = ?",
            ] {
                sqlx::query(statement)
                    .bind(id)
                    .execute(&mut ***tx)
                    .await
                    .map_err(store_error)?;
            }
        }
        if tombstone {
            sqlx::query(
                "INSERT INTO memory_tombstones (id, content_hash, scope_kind, scope_id, \
                 deleted_at, actor) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(memory.id.as_str())
            .bind(hash)
            .bind(memory.scope.kind.as_str())
            .bind(&memory.scope.id)
            .bind(ts(Utc::now()))
            .bind(actor.label())
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        }
        Ok(())
    }

    /// Deletes every memory a bulk scope names, with tombstones.
    pub async fn delete_where(
        &self,
        scope: &DeleteScope,
        actor: &Actor,
    ) -> Result<Vec<MemoryId>, MemoryError> {
        let mut tx = self.begin_write().await?;
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new(format!("SELECT {COLUMNS} FROM memories m WHERE 1"));
        match scope {
            DeleteScope::All => {}
            DeleteScope::Global => {
                builder.push(" AND m.scope_kind = 'global'");
            }
            DeleteScope::Scope(kind, id) => {
                builder.push(" AND m.scope_kind = ");
                builder.push_bind(kind.as_str());
                builder.push(" AND m.scope_id = ");
                builder.push_bind(id.clone());
            }
        }
        let rows = builder
            .build()
            .fetch_all(&mut **tx)
            .await
            .map_err(store_error)?;
        let mut ids = Vec::with_capacity(rows.len());
        for row in &rows {
            let (memory, hash) = row_to_memory(row)?;
            Self::delete_rows(&mut tx, &memory, &hash, actor, true).await?;
            ids.push(memory.id);
        }
        tx.commit().await?;
        Ok(ids)
    }

    /// Whether a memory with this content was deleted from this scope.
    pub async fn is_tombstoned(
        &self,
        hash: &str,
        kind: MemoryScopeKind,
        scope_id: &str,
    ) -> Result<bool, MemoryError> {
        let mut conn = self.pool.acquire().await.map_err(store_error)?;
        tombstoned(&mut conn, hash, kind, scope_id).await
    }

    /// Stored versions, newest first.
    pub async fn revisions(&self, id: &MemoryId) -> Result<Vec<MemoryRevision>, MemoryError> {
        let rows = sqlx::query(
            "SELECT revision, snapshot_json, actor, actor_thread_id, reason, at \
             FROM memory_revisions WHERE memory_id = ? ORDER BY revision DESC",
        )
        .bind(id.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        let mut revisions = Vec::with_capacity(rows.len());
        for row in rows {
            let snapshot: String = row.get("snapshot_json");
            let Ok(snapshot) = serde_json::from_str::<Memory>(&snapshot) else {
                continue;
            };
            revisions.push(MemoryRevision {
                revision: u32::try_from(row.get::<i64, _>("revision")).unwrap_or(0),
                snapshot,
                actor: row.get("actor"),
                actor_thread_id: row
                    .get::<Option<String>, _>("actor_thread_id")
                    .map(ThreadId::new),
                reason: row.get("reason"),
                at: parse_ts(&row.get::<String, _>("at")),
            });
        }
        Ok(revisions)
    }

    /// One page, pinned first then newest change first.
    pub async fn list(
        &self,
        access: &Access,
        filter: &MemoryFilter,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<Memory>, Option<String>), MemoryError> {
        let limit = limit.clamp(1, rein_protocol::memory::MEMORY_PAGE_MAX);
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new(format!("SELECT {COLUMNS} FROM memories m WHERE 1"));
        push_access(&mut builder, access);
        push_filter(&mut builder, filter);
        if let Some(cursor) = cursor {
            let (pinned, updated, id) = decode_cursor(cursor)?;
            builder.push(" AND (m.pinned < ");
            builder.push_bind(pinned);
            builder.push(" OR (m.pinned = ");
            builder.push_bind(pinned);
            builder.push(" AND (m.updated_at < ");
            builder.push_bind(updated.clone());
            builder.push(" OR (m.updated_at = ");
            builder.push_bind(updated);
            builder.push(" AND m.id < ");
            builder.push_bind(id);
            builder.push("))))");
        }
        builder.push(" ORDER BY m.pinned DESC, m.updated_at DESC, m.id DESC LIMIT ");
        builder.push_bind(i64::from(limit) + 1);
        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(store_error)?;
        let mut memories = rows
            .iter()
            .map(|row| row_to_memory(row).map(|(memory, _)| memory))
            .collect::<Result<Vec<_>, _>>()?;
        let next = if memories.len() > limit as usize {
            memories.truncate(limit as usize);
            memories.last().map(encode_cursor)
        } else {
            None
        };
        Ok((memories, next))
    }

    /// The title index's notes (DL-24): active project notes inside
    /// `access` (its project and every project merged into it, ADR-247)
    /// that are not core (neither pinned nor the person's nor accepted), not
    /// superseded, not expired and not the older side of an open conflict
    /// pair, most recently used or changed first. Prompt-independent; the
    /// one selector production, Try a prompt and the eval share
    /// ([`crate::retrieve::title_index`]).
    pub async fn title_index_candidates(
        &self,
        access: &Access,
        limit: u32,
    ) -> Result<Vec<Memory>, MemoryError> {
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
            "SELECT {COLUMNS} FROM memories m WHERE m.status = 'active' \
             AND m.scope_kind = 'project'"
        ));
        builder.push(
            " AND m.pinned = 0 AND m.accepted = 0 \
             AND m.origin NOT IN ('user_authored', 'user_requested') \
             AND m.superseded_by IS NULL AND m.valid_to IS NULL",
        );
        builder.push(" AND (m.expires_at IS NULL OR m.expires_at > ");
        builder.push_bind(ts(Utc::now()));
        builder.push(") AND NOT ");
        builder.push(crate::retrieve::OLDER_SIDE_SQL);
        builder.push(" AND NOT ");
        builder.push(crate::retrieve::QUARANTINED_SQL);
        push_access(&mut builder, access);
        builder.push(
            " ORDER BY MAX(m.updated_at, COALESCE(m.last_used_at, '')) DESC, m.id DESC LIMIT ",
        );
        builder.push_bind(i64::from(limit.clamp(1, 200)));
        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| row_to_memory(row).map(|(memory, _)| memory))
            .collect()
    }

    /// Active memories for the core tier (ADR-240): pinned, or written or
    /// accepted by the person, in global or project scope (a pinned legacy
    /// note too). Pinned first, then project before global, then the newest
    /// change.
    ///
    /// Core never filters on `files_missing_at` (ADR-241): a note whose
    /// named file is gone stays, and its entry says it may be out of date.
    pub async fn core_candidates(
        &self,
        access: &Access,
        limit: u32,
    ) -> Result<Vec<Memory>, MemoryError> {
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
            "SELECT {COLUMNS} FROM memories m WHERE m.status = 'active'"
        ));
        builder.push(
            " AND (m.pinned = 1 OR ((m.origin IN ('user_authored', 'user_requested') \
             OR m.accepted = 1) AND m.scope_kind IN ('global', 'project')))",
        );
        builder.push(" AND m.valid_to IS NULL AND (m.expires_at IS NULL OR m.expires_at > ");
        builder.push_bind(ts(Utc::now()));
        builder.push(")");
        // Only the newer side of an open pair is ever injected: pinning or
        // editing the older side moves its `updated_at`, never its place.
        builder.push(" AND NOT ");
        builder.push(crate::retrieve::OLDER_SIDE_SQL);
        builder.push(" AND NOT ");
        builder.push(crate::retrieve::QUARANTINED_SQL);
        push_access(&mut builder, access);
        builder.push(
            " ORDER BY m.pinned DESC, (m.scope_kind = 'project') DESC, m.updated_at DESC, \
             m.id DESC LIMIT ",
        );
        builder.push_bind(i64::from(limit.clamp(1, 200)));
        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| row_to_memory(row).map(|(memory, _)| memory))
            .collect()
    }

    /// Suggestions and needs-review counts inside `access`.
    pub async fn review_counts(&self, access: &Access) -> Result<(u32, u32), MemoryError> {
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
            "SELECT COALESCE(SUM(m.status = 'suggested' AND NOT {NEEDS_REVIEW_SQL}), 0) AS suggested, \
             COALESCE(SUM({NEEDS_REVIEW_SQL}), 0) AS review FROM memories m WHERE 1"
        ));
        push_access(&mut builder, access);
        let row = builder
            .build()
            .fetch_one(&self.pool)
            .await
            .map_err(store_error)?;
        Ok((
            u32::try_from(row.get::<i64, _>("suggested")).unwrap_or(0),
            u32::try_from(row.get::<i64, _>("review")).unwrap_or(0),
        ))
    }

    /// Counts by status across the whole store.
    pub async fn status_counts(&self) -> Result<StatusCounts, MemoryError> {
        let rows = sqlx::query(&format!(
            "SELECT m.status AS status, COUNT(*) AS n, \
             COALESCE(SUM({NEEDS_REVIEW_SQL}), 0) AS review FROM memories m GROUP BY m.status"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        let mut counts = StatusCounts::default();
        for row in rows {
            let n = u32::try_from(row.get::<i64, _>("n")).unwrap_or(0);
            counts.needs_review += u32::try_from(row.get::<i64, _>("review")).unwrap_or(0);
            match MemoryStatus::parse(&row.get::<String, _>("status")) {
                Some(MemoryStatus::Active) => counts.active = n,
                Some(MemoryStatus::Suggested) => counts.suggested = n,
                Some(MemoryStatus::Archived) => counts.archived = n,
                Some(MemoryStatus::Superseded) => counts.superseded = n,
                None => {}
            }
        }
        Ok(counts)
    }

    /// Bytes on disk: the database plus its write-ahead log.
    pub async fn storage_bytes(&self) -> u64 {
        let Some(path) = &self.path else {
            let pages: i64 = sqlx::query_scalar("PRAGMA page_count")
                .fetch_one(&self.pool)
                .await
                .unwrap_or(0);
            let size: i64 = sqlx::query_scalar("PRAGMA page_size")
                .fetch_one(&self.pool)
                .await
                .unwrap_or(0);
            return u64::try_from(pages * size).unwrap_or(0);
        };
        let mut total = 0;
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if let Ok(meta) = std::fs::metadata(&file) {
                total += meta.len();
            }
        }
        total
    }

    /// Every memory and revision, for an export.
    pub async fn export(
        &self,
    ) -> Result<(Vec<Memory>, Vec<(MemoryId, MemoryRevision)>), MemoryError> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM memories m ORDER BY m.created_at ASC, m.id ASC"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        let memories = rows
            .iter()
            .map(|row| row_to_memory(row).map(|(memory, _)| memory))
            .collect::<Result<Vec<_>, _>>()?;
        let mut revisions = Vec::new();
        for memory in &memories {
            for revision in self.revisions(&memory.id).await? {
                revisions.push((memory.id.clone(), revision));
            }
        }
        Ok((memories, revisions))
    }

    /// Stores injection rows and counts them on their memories.
    ///
    /// Recording runs after the harness took the block, on its own task, so
    /// a delete can commit in between. Each row checks, inside this write
    /// transaction, that its memory still exists: a deleted memory keeps an
    /// id-only audit row (no reasons, which can quote its words) and is not
    /// counted.
    pub async fn record_injections(&self, records: &[InjectionRecord]) -> Result<(), MemoryError> {
        if records.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_write().await?;
        for record in records {
            let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM memories WHERE id = ?")
                .bind(record.memory_id.as_str())
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
            let reasons: Vec<&String> = if exists.is_some() {
                record
                    .reasons
                    .iter()
                    .filter(|reason| crate::secrets::detect(reason).is_none())
                    .collect()
            } else {
                Vec::new()
            };
            sqlx::query(
                "INSERT INTO memory_injections (thread_id, session_key, memory_id, revision, tier, \
                 delivery, tokens, reason_json, turn_id, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(record.thread_id.as_str())
            .bind(&record.session_key)
            .bind(record.memory_id.as_str())
            .bind(i64::from(record.revision))
            .bind(record.tier.as_str())
            .bind(record.delivery.as_str())
            .bind(i64::from(record.tokens))
            .bind(serde_json::to_string(&reasons).unwrap_or_else(|_| "[]".into()))
            .bind(record.turn_id.as_ref().map(|id| id.as_str().to_owned()))
            .bind(ts(record.at))
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
            if exists.is_some() {
                sqlx::query(
                    "UPDATE memories SET injected_count = injected_count + 1, \
                     last_accessed_at = ? WHERE id = ?",
                )
                .bind(ts(record.at))
                .bind(record.memory_id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
            }
        }
        // Counts and read times never change what a block holds or ranks.
        tx.commit_bookkeeping().await
    }

    /// A native fork continues its source's provider conversation, so it
    /// inherits what that conversation was shown (ADR-243): every injection
    /// row of `from` recorded since its conversation started (`since`,
    /// `None`: all) for a turn the fork copied (`turns`), copied to `to` in
    /// order with its own time. Withdrawals and Start them fresh then reach
    /// the fork; a fork that falls back to a fresh conversation counts from
    /// then and leaves the copies behind. Bookkeeping only.
    ///
    /// Membership is the row's own turn, never its time: a prompt's
    /// delivery is recorded after the harness took it, later than the
    /// prompt item the fork's last copied turn may end on (an interrupt
    /// right after acceptance), and a later turn's delivery is not the
    /// fork's however close in time (final council B7). A row with no turn
    /// (written before turns were recorded) falls back to its time: it
    /// counts when it is no later than `untagged_until`, the fork point.
    pub async fn inherit_injections(
        &self,
        from: &ThreadId,
        to: &ThreadId,
        since: Option<DateTime<Utc>>,
        turns: &[TurnId],
        untagged_until: DateTime<Utc>,
    ) -> Result<u64, MemoryError> {
        let turns = serde_json::to_string(&turns.iter().map(TurnId::as_str).collect::<Vec<&str>>())
            .map_err(|error| MemoryError::Invalid(error.to_string()))?;
        let mut tx = self.begin_write().await?;
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "INSERT INTO memory_injections (thread_id, session_key, memory_id, revision, tier, \
             delivery, tokens, reason_json, turn_id, at) SELECT ",
        );
        builder.push_bind(to.as_str().to_owned());
        builder.push(
            ", session_key, memory_id, revision, tier, delivery, tokens, reason_json, turn_id, at \
             FROM memory_injections s WHERE s.thread_id = ",
        );
        builder.push_bind(from.as_str().to_owned());
        builder.push(" AND (s.turn_id IN (SELECT value FROM json_each(");
        builder.push_bind(turns);
        builder.push(")) OR (s.turn_id IS NULL AND s.at <= ");
        builder.push_bind(ts(untagged_until));
        builder.push("))");
        if let Some(since) = since {
            builder.push(" AND s.at >= ");
            builder.push_bind(ts(since));
        }
        // Idempotent: a retry after an interrupted or incomplete copy
        // (council B7) adds only the rows the fork does not hold yet.
        builder.push(
            " AND NOT EXISTS (SELECT 1 FROM memory_injections c WHERE c.thread_id = ",
        );
        builder.push_bind(to.as_str().to_owned());
        builder.push(
            " AND c.session_key = s.session_key \
             AND c.memory_id = s.memory_id \
             AND c.revision = s.revision \
             AND c.tier = s.tier \
             AND c.turn_id IS s.turn_id \
             AND c.at = s.at)",
        );
        builder.push(" ORDER BY s.id");
        let copied = builder
            .build()
            .execute(&mut **tx)
            .await
            .map_err(store_error)?
            .rows_affected();
        tx.commit_bookkeeping().await?;
        Ok(copied)
    }

    /// Injection rows of one thread, newest first, with the memory's current
    /// title (`None` once it was deleted).
    pub async fn thread_injections(
        &self,
        thread_id: &ThreadId,
        limit: u32,
    ) -> Result<Vec<(InjectionRecord, Option<String>)>, MemoryError> {
        let rows = sqlx::query(
            "SELECT i.thread_id, i.session_key, i.memory_id, i.revision, i.tier, i.delivery, \
             i.tokens, i.reason_json, i.turn_id, i.at, m.title AS title \
             FROM memory_injections i LEFT JOIN memories m ON m.id = i.memory_id \
             WHERE i.thread_id = ? ORDER BY i.id DESC LIMIT ?",
        )
        .bind(thread_id.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let reasons: String = row.get("reason_json");
            out.push((
                InjectionRecord {
                    thread_id: ThreadId::new(row.get::<String, _>("thread_id")),
                    session_key: row.get("session_key"),
                    memory_id: MemoryId::new(row.get::<String, _>("memory_id")),
                    revision: u32::try_from(row.get::<i64, _>("revision")).unwrap_or(0),
                    tier: MemoryTier::parse(&row.get::<String, _>("tier"))
                        .unwrap_or(MemoryTier::Relevant),
                    delivery: MemoryDelivery::parse(&row.get::<String, _>("delivery"))
                        .unwrap_or(MemoryDelivery::Prompt),
                    tokens: u32::try_from(row.get::<i64, _>("tokens")).unwrap_or(0),
                    reasons: serde_json::from_str(&reasons).unwrap_or_default(),
                    turn_id: row.get::<Option<String>, _>("turn_id").map(TurnId::new),
                    at: parse_ts(&row.get::<String, _>("at")),
                },
                row.get("title"),
            ));
        }
        Ok(out)
    }

    /// The (memory, revision) pairs already sent in one session.
    pub async fn session_injections(
        &self,
        session_key: &str,
    ) -> Result<Vec<(MemoryId, u32)>, MemoryError> {
        let rows =
            sqlx::query("SELECT memory_id, revision FROM memory_injections WHERE session_key = ?")
                .bind(session_key)
                .fetch_all(&self.pool)
                .await
                .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                (
                    MemoryId::new(row.get::<String, _>("memory_id")),
                    u32::try_from(row.get::<i64, _>("revision")).unwrap_or(0),
                )
            })
            .collect())
    }

    /// Memories one thread's agent changed after creating (revision > 1 by
    /// that thread), newest first.
    pub async fn updated_by_thread(
        &self,
        thread_id: &ThreadId,
        limit: u32,
    ) -> Result<Vec<Memory>, MemoryError> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM memories m WHERE m.id IN (SELECT memory_id FROM \
             memory_revisions WHERE actor_thread_id = ? AND revision > 1) \
             ORDER BY m.updated_at DESC LIMIT ?"
        ))
        .bind(thread_id.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| row_to_memory(row).map(|(memory, _)| memory))
            .collect()
    }

    /// Marks memories read now (never raises rank).
    pub async fn touch(&self, ids: &[MemoryId]) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        let now = ts(Utc::now());
        for id in ids {
            sqlx::query("UPDATE memories SET last_accessed_at = ? WHERE id = ?")
                .bind(&now)
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
        }
        // A read time never raises rank or changes a block.
        tx.commit_bookkeeping().await
    }

    /// Marks memories used today (ADR-240): a cited searched handle, a
    /// `memory_get`, or an agent saving the same text again. At most daily,
    /// and never the update time, so it neither re-syncs nor makes a note
    /// recent for the 7-day rule.
    pub async fn touch_used(&self, ids: &[MemoryId]) -> Result<(), MemoryError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_write().await?;
        for id in ids {
            touch_used_in(&mut tx, id).await?;
        }
        // The day a note was used does not change what a block holds.
        tx.commit_bookkeeping().await
    }

    /// Every id inside `access`, for handles over the caller's visible set.
    pub async fn visible_ids(&self, access: &Access) -> Result<Vec<MemoryId>, MemoryError> {
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new("SELECT m.id AS id FROM memories m WHERE 1");
        push_access(&mut builder, access);
        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| MemoryId::new(row.get::<String, _>("id")))
            .collect())
    }

    /// Which of `ids` are quarantined: their newer version from another
    /// computer was held for a secret, so the row holds a revision that is
    /// no longer current. No model reads one (final council B13); the
    /// person still sees it.
    pub async fn quarantined_among(
        &self,
        ids: &[MemoryId],
    ) -> Result<std::collections::HashSet<MemoryId>, MemoryError> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let ids = serde_json::to_string(&ids.iter().map(MemoryId::as_str).collect::<Vec<&str>>())
            .map_err(|error| MemoryError::Invalid(error.to_string()))?;
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "SELECT m.id AS id FROM memories m WHERE m.id IN (SELECT value FROM json_each(",
        );
        builder.push_bind(ids);
        builder.push(")) AND ");
        builder.push(crate::retrieve::QUARANTINED_SQL);
        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| MemoryId::new(row.get::<String, _>("id")))
            .collect())
    }

    /// Handles over the caller's visible set (ADR-240), lengthened where
    /// two ids collide.
    pub async fn handles(&self, access: &Access) -> Result<HashMap<MemoryId, String>, MemoryError> {
        let ids = self.visible_ids(access).await?;
        Ok(crate::handles::handles_for(&ids))
    }

    /// What a handle, full id or id prefix names inside `access`.
    pub async fn resolve_ref(
        &self,
        reference: &str,
        access: &Access,
    ) -> Result<crate::handles::Resolved, MemoryError> {
        let handles = self.handles(access).await?;
        Ok(crate::handles::resolve(reference, &handles))
    }

    /// The thread whose agent wrote a memory's latest revision: `Some(None)`
    /// when that revision has no thread (the person, rein, an outside agent
    /// or another computer), `None` when the memory has no revision.
    pub async fn latest_actor_thread(
        &self,
        id: &MemoryId,
    ) -> Result<Option<Option<String>>, MemoryError> {
        let mut conn = self.pool.acquire().await.map_err(store_error)?;
        latest_actor_thread(&mut conn, id).await
    }

    /// The person accepts an agent's active note (ADR-240): it becomes core
    /// memory, and agents propose changes to it instead of making them.
    pub async fn accept(&self, id: &MemoryId) -> Result<(Memory, bool), MemoryError> {
        self.update_checked(id, &Actor::User, |current| {
            if current.status != MemoryStatus::Active {
                return Err(MemoryError::Conflict(
                    "only a memory in use can be accepted; review a suggestion instead".into(),
                ));
            }
            Ok((!current.accepted).then(|| {
                (
                    Change {
                        accepted: Some(true),
                        ..Change::default()
                    },
                    "accepted".to_owned(),
                )
            }))
        })
        .await
    }

    /// "Keep this one" on an open conflict pair: `keep` stays, accepted, and
    /// the other side is superseded by it, in one transaction.
    pub async fn resolve_conflict(
        &self,
        keep: &MemoryId,
        actor: &Actor,
    ) -> Result<(Memory, MemoryId), MemoryError> {
        let mut tx = self.begin_write().await?;
        let kept = Self::read_in(&mut tx, keep)
            .await?
            .ok_or_else(|| MemoryError::NotFound(keep.clone()))?;
        let not_paired =
            || MemoryError::Conflict("that memory is not in a conflict pair any more".into());
        let other_id = kept.conflicts_with.clone().ok_or_else(not_paired)?;
        // Only an open pair: both in use, each naming the other, in one
        // scope (keeping one side never retires a note in another project).
        let other = Self::read_in(&mut tx, &other_id)
            .await?
            .filter(|other| {
                kept.status == MemoryStatus::Active
                    && other.status == MemoryStatus::Active
                    && other.conflicts_with.as_ref() == Some(keep)
                    && other.scope.kind == kept.scope.kind
                    && other.scope.id == kept.scope.id
            })
            .ok_or_else(not_paired)?;
        let now = Utc::now();
        let memory = Self::update_in(
            &mut tx,
            keep,
            Change {
                accepted: Some(true),
                conflicts_with: Some(None),
                status: Some(MemoryStatus::Active),
                ..Change::default()
            },
            actor,
            "kept in a conflict",
            Some(kept.revision),
        )
        .await?;
        Self::update_in(
            &mut tx,
            &other.id,
            Change {
                status: Some(MemoryStatus::Superseded),
                superseded_by: Some(Some(keep.clone())),
                conflicts_with: Some(None),
                valid_to: Some(Some(now)),
                ..Change::default()
            },
            actor,
            "the other side of a conflict was kept",
            Some(other.revision),
        )
        .await?;
        tx.commit().await?;
        Ok((memory, other_id))
    }

    /// Whether memory is turned off for a thread.
    pub async fn thread_disabled(&self, thread_id: &ThreadId) -> Result<bool, MemoryError> {
        let found: Option<i64> =
            sqlx::query_scalar("SELECT disabled FROM memory_thread_settings WHERE thread_id = ?")
                .bind(thread_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(store_error)?;
        Ok(found.is_some_and(|value| value != 0))
    }

    /// Turns memory off (or on) for a thread.
    pub async fn set_thread_disabled(
        &self,
        thread_id: &ThreadId,
        disabled: bool,
    ) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO memory_thread_settings (thread_id, disabled) VALUES (?, ?) \
             ON CONFLICT(thread_id) DO UPDATE SET disabled = excluded.disabled",
        )
        .bind(thread_id.as_str())
        .bind(i64::from(u8::from(disabled)))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        // Who receives memory changed.
        tx.commit().await
    }

    /// Records a resolved project, keeping its exclusion switch.
    pub async fn upsert_project(&self, row: &ProjectRow, host: &str) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO memory_projects (project_key, display_name, last_path, root_commit, \
             host, updated_at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT(project_key) DO UPDATE SET \
             display_name = excluded.display_name, last_path = excluded.last_path, \
             root_commit = excluded.root_commit, host = excluded.host, \
             updated_at = excluded.updated_at",
        )
        .bind(&row.key)
        .bind(&row.display_name)
        .bind(&row.last_path)
        .bind(row.root_commit.as_deref())
        .bind(host)
        .bind(ts(Utc::now()))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        // A project row names a project; it does not change what any
        // block holds (the exclusion switch is kept, not written).
        tx.commit_bookkeeping().await
    }

    fn project_row(row: &SqliteRow) -> ProjectRow {
        ProjectRow {
            key: row.get("project_key"),
            display_name: row.get("display_name"),
            last_path: row.get("last_path"),
            root_commit: row.get("root_commit"),
            excluded: row.get::<i64, _>("excluded") != 0,
        }
    }

    /// Every known project, by name.
    pub async fn projects(&self) -> Result<Vec<(ProjectRow, u32)>, MemoryError> {
        let rows = sqlx::query(
            "SELECT p.project_key, p.display_name, p.last_path, p.root_commit, p.excluded, \
             (SELECT COUNT(*) FROM memories m WHERE m.scope_kind = 'project' \
              AND m.scope_id = p.project_key) AS n \
             FROM memory_projects p ORDER BY p.display_name COLLATE NOCASE, p.project_key",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                (
                    Self::project_row(row),
                    u32::try_from(row.get::<i64, _>("n")).unwrap_or(0),
                )
            })
            .collect())
    }

    /// One project row.
    pub async fn project(&self, key: &str) -> Result<Option<ProjectRow>, MemoryError> {
        let row = sqlx::query(
            "SELECT project_key, display_name, last_path, root_commit, excluded \
             FROM memory_projects WHERE project_key = ?",
        )
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(store_error)?;
        Ok(row.as_ref().map(Self::project_row))
    }

    /// Turns memory off (or on) for a project. Returns whether it exists.
    pub async fn set_project_excluded(
        &self,
        key: &str,
        excluded: bool,
    ) -> Result<bool, MemoryError> {
        let mut tx = self.begin_write().await?;
        let result = sqlx::query("UPDATE memory_projects SET excluded = ? WHERE project_key = ?")
            .bind(i64::from(u8::from(excluded)))
            .bind(key)
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        // Who receives memory changed.
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    /// Thread-scope memories whose thread id is one of `threads` and that
    /// last changed before `before`.
    pub async fn working_memories_before(
        &self,
        before: DateTime<Utc>,
    ) -> Result<Vec<(MemoryId, String)>, MemoryError> {
        let rows = sqlx::query(
            "SELECT id, scope_id FROM memories WHERE scope_kind = 'thread' AND updated_at < ?",
        )
        .bind(ts(before))
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                (
                    MemoryId::new(row.get::<String, _>("id")),
                    row.get("scope_id"),
                )
            })
            .collect())
    }

    /// Active agent-written memories nobody pinned or accepted, neither
    /// changed nor used since `before` (the synced `last_used_at`, ADR-240).
    pub async fn unused_agent_memories(
        &self,
        before: DateTime<Utc>,
    ) -> Result<Vec<MemoryId>, MemoryError> {
        let rows = sqlx::query(
            "SELECT id FROM memories WHERE status = 'active' AND pinned = 0 AND accepted = 0 \
             AND origin IN ('agent_proposed', 'inferred', 'consolidated') \
             AND MAX(updated_at, COALESCE(last_used_at, '')) < ?",
        )
        .bind(ts(before))
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| MemoryId::new(row.get::<String, _>("id")))
            .collect())
    }

    /// Memories past their `expires_at`.
    pub async fn expired(&self, now: DateTime<Utc>) -> Result<Vec<MemoryId>, MemoryError> {
        let rows =
            sqlx::query("SELECT id FROM memories WHERE expires_at IS NOT NULL AND expires_at <= ?")
                .bind(ts(now))
                .fetch_all(&self.pool)
                .await
                .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| MemoryId::new(row.get::<String, _>("id")))
            .collect())
    }
}

pub(crate) fn store_error(error: sqlx::Error) -> MemoryError {
    MemoryError::Store(error.to_string())
}

/// Refuses credential-shaped text in anything about to be stored.
///
/// Every persisted free-text field passes here at the write point, so no
/// caller can store one by skipping a check upstream. The error names the
/// kind of secret only, never the value.
pub(crate) fn guard_texts<'a>(texts: impl IntoIterator<Item = &'a str>) -> Result<(), MemoryError> {
    for text in texts {
        if let Some(kind) = crate::secrets::detect(text) {
            return Err(MemoryError::Secret(kind));
        }
    }
    Ok(())
}

/// [`guard_texts`] plus the live secret values rein holds (ADR-240). Refused,
/// never redacted and stored.
pub(crate) fn guard_live<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    live: &dyn LiveSecrets,
) -> Result<(), MemoryError> {
    for text in texts {
        if let Some(kind) = rein_core::secrets::check(text, live) {
            return Err(MemoryError::Secret(kind));
        }
    }
    Ok(())
}

fn proposal_texts(proposal: &MemoryProposal) -> Vec<&str> {
    match proposal {
        MemoryProposal::Create => Vec::new(),
        MemoryProposal::Update {
            reason,
            title,
            body,
            tags,
            ..
        } => [Some(reason.as_str()), title.as_deref(), body.as_deref()]
            .into_iter()
            .flatten()
            .chain(tags.iter().flatten().map(String::as_str))
            .collect(),
        MemoryProposal::Forget { reason, .. } => vec![reason.as_str()],
    }
}

pub(crate) fn guard_new(new: &NewMemory, live: &dyn LiveSecrets) -> Result<(), MemoryError> {
    let details = new.details.as_ref().map(serde_json::Value::to_string);
    guard_live(
        [new.title.as_str(), new.body.as_str()]
            .into_iter()
            .chain(new.tags.iter().map(String::as_str))
            .chain(details.as_deref())
            .chain(new.proposal.iter().flat_map(proposal_texts)),
        live,
    )
}

fn guard_change(change: &Change, live: &dyn LiveSecrets) -> Result<(), MemoryError> {
    guard_live(
        change
            .title
            .as_deref()
            .into_iter()
            .chain(change.body.as_deref())
            .chain(change.tags.iter().flatten().map(String::as_str))
            .chain(change.proposal.iter().flatten().flat_map(proposal_texts)),
        live,
    )
}

/// Sets `last_used_at` to today unless it already is.
pub(crate) async fn touch_used_in(
    conn: &mut sqlx::SqliteConnection,
    id: &MemoryId,
) -> Result<(), MemoryError> {
    let day = ts(today());
    sqlx::query(
        "UPDATE memories SET last_used_at = ? WHERE id = ? \
         AND (last_used_at IS NULL OR last_used_at < ?)",
    )
    .bind(&day)
    .bind(id.as_str())
    .bind(&day)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// See [`MemoryStore::latest_actor_thread`].
pub(crate) async fn latest_actor_thread(
    conn: &mut sqlx::SqliteConnection,
    id: &MemoryId,
) -> Result<Option<Option<String>>, MemoryError> {
    let row: Option<Option<String>> = sqlx::query_scalar(
        "SELECT actor_thread_id FROM memory_revisions WHERE memory_id = ? \
         ORDER BY revision DESC LIMIT 1",
    )
    .bind(id.as_str())
    .fetch_optional(conn)
    .await
    .map_err(store_error)?;
    Ok(row)
}

/// Whether a memory with this content was deleted from this scope.
pub(crate) async fn tombstoned(
    conn: &mut sqlx::SqliteConnection,
    hash: &str,
    kind: MemoryScopeKind,
    scope_id: &str,
) -> Result<bool, MemoryError> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM memory_tombstones WHERE content_hash = ? AND scope_kind = ? \
         AND scope_id = ? LIMIT 1",
    )
    .bind(hash)
    .bind(kind.as_str())
    .bind(scope_id)
    .fetch_optional(conn)
    .await
    .map_err(store_error)?;
    Ok(found.is_some())
}

/// A live (active or suggested) memory with this content in this scope,
/// other than `except`.
pub(crate) async fn live_duplicate(
    conn: &mut sqlx::SqliteConnection,
    hash: &str,
    kind: MemoryScopeKind,
    scope_id: &str,
    except: Option<&MemoryId>,
) -> Result<Option<Memory>, MemoryError> {
    let row = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM memories m WHERE m.content_hash = ? AND m.scope_kind = ? \
         AND m.scope_id = ? AND m.status IN ('active', 'suggested') AND m.id <> ? \
         ORDER BY m.created_at ASC LIMIT 1"
    ))
    .bind(hash)
    .bind(kind.as_str())
    .bind(scope_id)
    .bind(except.map_or("", MemoryId::as_str))
    .fetch_optional(conn)
    .await
    .map_err(store_error)?;
    row.as_ref()
        .map(row_to_memory)
        .transpose()
        .map(|found| found.map(|(memory, _)| memory))
}

#[cfg(test)]
mod settings_tests {
    use super::MemoryStore;

    #[tokio::test]
    async fn the_file_store_bounds_its_log_and_syncs_checkpoints_fully() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("memory.db"))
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
}
