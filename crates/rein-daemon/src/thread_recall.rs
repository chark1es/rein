//! In-thread recall (ADR-246, DESIGN §5.4): a full-text index of each
//! thread's own history, so an agent can get back what a compaction took
//! out of its context (an exact error line, a command's output, a file it
//! touched) with `rein__thread_search`, and read it whole with
//! `rein__thread_read {entries}`.
//!
//! - **What is indexed**: the person's and the agent's messages, and every
//!   finished tool call as its name, summary, file path and the last 4 KB of
//!   its output. Each is masked whole before it is cut and indexed (the
//!   daemon's [`Redactor`], `detect` and the live-secret check,
//!   [`crate::compaction::mask`]), so a credential is never a searchable term
//!   and never in a snippet or an entry read back. Each row is one
//!   history entry, named by its turn and item id (a message's item id, a
//!   tool call's id) and the journal sequence that last changed it, with its
//!   role and kind (`message`, `tool`, `error` for a failed or denied call,
//!   `file` for an edit).
//! - **How**: a contentless FTS5 table in the journal database
//!   (`contentless_delete = 1`, so a re-indexed tool call or a forgotten
//!   thread removes its rows), tokenized like memory notes: words through
//!   `porter unicode61`, plus a second column with the identifier forms the
//!   tokenizer misses ([`rein_memory::tokens::search_text`]), so "memory
//!   store" finds `MemoryStore`. The text itself is not stored twice: a
//!   search reads the hit's journal row back for its snippet.
//! - **Per thread**: every thread gets a slot, and its rows' ids are
//!   `slot << 32 | n`, so a search of one thread is a rowid range FTS5 seeks
//!   inside instead of a filter over every thread's matches. The slot row
//!   holds how far the thread is indexed (`indexed_seq`).
//! - **When**: after each turn completes (the manager queues the thread), and
//!   before a search of a thread that is behind. A backfill indexes every
//!   thread once when the Labs switch is turned on; it resumes from its
//!   cursor and from each thread's `indexed_seq`. An error is logged and
//!   skipped: the journal never waits on the index. A batch's entries are
//!   read and masked before its transaction opens, so the journal's one
//!   writer waits only for the index rows themselves.
//! - **Off**: Settings → Labs → Compaction checkpoints off stops indexing at
//!   once, and the next daemon start drops the tables. Turning it on again
//!   rebuilds them.
//!
//! The index never decides what an agent may read: the manager maps every
//! hit onto the calling thread's readable history (`thread_read`'s
//! numbering) and drops what is not there, such as entries a rewind cut away
//! or a message no provider accepted yet.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rein_memory::tokens::{self, Term};
use rein_protocol::{
    Event, Item, MessageRole, ThreadId, ToolCall, ToolCallStatus, ToolStats, TurnId,
};
use serde_json::Value;
use sqlx::{Row, SqliteConnection, SqlitePool};
use tokio::sync::Notify;

use crate::compaction::mask::{mask_head, mask_tail};
use crate::mcp_server::Redactor;

/// The longest message text indexed, in bytes.
pub const MESSAGE_BYTES: usize = 16 * 1024;
/// The tail of a tool's output that is indexed, in bytes.
pub const OUTPUT_TAIL_BYTES: usize = 4 * 1024;
/// The longest tool summary indexed, in bytes.
pub const SUMMARY_BYTES: usize = 1024;
/// A hit's snippet, in characters.
pub const SNIPPET_CHARS: usize = 240;
/// How far before the first matched term a snippet starts, in characters.
const SNIPPET_LEAD: usize = 60;
/// Hits one search returns when the agent names no limit.
pub const DEFAULT_LIMIT: usize = 10;
/// The most hits one search returns.
pub const MAX_LIMIT: usize = 20;
/// The longest query, in characters.
pub const MAX_QUERY_CHARS: usize = 500;
/// The most entries one `thread_read {entries}` call names.
pub const MAX_ENTRIES: usize = 20;
/// Journal rows read per indexing transaction. The journal has one writer
/// connection, so a batch is kept small: an append waits at most one batch.
const BATCH: i64 = 200;
/// Batches a search spends catching up a thread that is behind; the rest is
/// left to the background.
pub const SEARCH_CATCH_UP_BATCHES: usize = 20;
/// How often the backfill looks again for the daemon's redactor.
const REDACTOR_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

/// Where the index reads the daemon's redactor, which is installed after
/// the index opens.
pub type RedactorSource = Arc<dyn Fn() -> Option<Arc<Redactor>> + Send + Sync>;
/// Threads the backfill reads per page.
const BACKFILL_PAGE: i64 = 50;
/// Bumped when the tables change shape or what is indexed changes: a
/// mismatch rebuilds them. 2: every entry masked with `detect` and the live
/// check too, so terms indexed by 1 are dropped.
const SCHEMA_VERSION: &str = "2";
/// The highest slot whose row ids still fit a signed 64-bit rowid.
const MAX_SLOT: i64 = i32::MAX as i64;
/// The most rows one thread can have.
const MAX_ROWS_PER_THREAD: i64 = u32::MAX as i64;

const TABLES: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS daemon_recall_threads (
        slot        INTEGER PRIMARY KEY,
        thread_id   TEXT NOT NULL UNIQUE,
        indexed_seq INTEGER NOT NULL DEFAULT 0,
        next_n      INTEGER NOT NULL DEFAULT 0
    )",
    "CREATE TABLE IF NOT EXISTS daemon_recall_rows (
        id      INTEGER PRIMARY KEY,
        slot    INTEGER NOT NULL,
        turn_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        seq     INTEGER NOT NULL,
        role    TEXT NOT NULL,
        kind    TEXT NOT NULL,
        UNIQUE (slot, turn_id, item_id)
    )",
    "CREATE VIRTUAL TABLE IF NOT EXISTS daemon_recall_fts USING fts5 (
        body,
        idents,
        content = '',
        contentless_delete = 1,
        tokenize = 'porter unicode61 remove_diacritics 2'
    )",
    "CREATE TABLE IF NOT EXISTS daemon_recall_meta (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    )",
];

const DROPS: &[&str] = &[
    "DROP TABLE IF EXISTS daemon_recall_fts",
    "DROP TABLE IF EXISTS daemon_recall_rows",
    "DROP TABLE IF EXISTS daemon_recall_threads",
    "DROP TABLE IF EXISTS daemon_recall_meta",
];

/// What an entry is, as `thread_search`'s `kind` filter names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecallKind {
    /// A message of the person's or the agent's.
    Message,
    /// A finished tool call.
    Tool,
    /// A tool call that failed or was denied.
    Error,
    /// A tool call that changed a file.
    File,
}

impl RecallKind {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Tool => "tool",
            Self::Error => "error",
            Self::File => "file",
        }
    }

    /// The kind `value` names, if any.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "message" => Some(Self::Message),
            "tool" => Some(Self::Tool),
            "error" => Some(Self::Error),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// Who an entry is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallRole {
    /// The person.
    User,
    /// The agent.
    Assistant,
    /// A tool call.
    Tool,
}

impl RecallRole {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            _ => Self::Tool,
        }
    }
}

/// One history entry as the index holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// The turn it belongs to.
    pub turn_id: TurnId,
    /// The message's item id, or the tool call's id.
    pub item_id: String,
    /// Who it is from.
    pub role: RecallRole,
    /// What it is.
    pub kind: RecallKind,
    /// The masked, bounded text that is indexed.
    pub text: String,
}

/// What a finished tool call is: an error when it failed or was denied, a
/// file change when it edited one, else a tool.
pub fn tool_kind(call: &ToolCall) -> RecallKind {
    if matches!(call.status, ToolCallStatus::Failed | ToolCallStatus::Denied) {
        return RecallKind::Error;
    }
    let name = call.name.to_ascii_lowercase();
    if matches!(call.stats, Some(ToolStats::Diff { .. }))
        || matches!(
            name.as_str(),
            "edit" | "write" | "multiedit" | "apply_patch" | "str_replace_based_edit_tool"
        )
    {
        RecallKind::File
    } else {
        RecallKind::Tool
    }
}

/// The path a file tool's arguments name, when they name one.
fn input_path(input: Option<&Value>) -> Option<&str> {
    let input = input?;
    ["file_path", "path", "filePath", "notebook_path"]
        .iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str))
}

/// A finished tool call as recall shows it: its name and status, summary,
/// the path it touched and the tail of its output, each masked whole before
/// it is cut. `None` while it runs.
pub fn tool_text(call: &ToolCall, redactor: Option<&Redactor>) -> Option<String> {
    let status = match call.status {
        ToolCallStatus::Running => return None,
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        ToolCallStatus::Denied => "denied",
    };
    let mut text = format!("{} {status}", mask_head(&call.name, redactor, 120));
    let summary = mask_head(call.summary.trim(), redactor, SUMMARY_BYTES);
    if !summary.is_empty() {
        text.push_str(": ");
        text.push_str(&summary);
    }
    if let Some(path) = input_path(call.input.as_ref())
        && !summary.contains(path)
    {
        text.push_str("\npath: ");
        text.push_str(&mask_head(path, redactor, 512));
    }
    if let Some(output) = call.output.as_deref() {
        // Masked whole (or a wide window of its end), then cut: a cut never
        // leaves half a credential.
        let output = mask_tail(output, redactor, OUTPUT_TAIL_BYTES);
        if !output.trim().is_empty() {
            text.push('\n');
            text.push_str(&output);
        }
    }
    Some(text)
}

/// The entry `event` finishes, if it finishes one recall indexes: a
/// completed message of the person's or the agent's, or a tool call that
/// stopped running. System messages (rein's own notes) are not history.
pub fn entry_of(event: &Event, redactor: Option<&Redactor>) -> Option<IndexEntry> {
    match event {
        Event::ItemCompleted {
            turn_id,
            item:
                Item::Message {
                    item_id,
                    role,
                    text,
                    ..
                },
            ..
        } => {
            let role = match role {
                MessageRole::User => RecallRole::User,
                MessageRole::Assistant => RecallRole::Assistant,
                MessageRole::System => return None,
            };
            let clean = mask_head(text.trim(), redactor, MESSAGE_BYTES);
            let clean = clean.trim();
            (!clean.is_empty()).then(|| IndexEntry {
                turn_id: turn_id.clone(),
                item_id: item_id.clone(),
                role,
                kind: RecallKind::Message,
                text: clean.to_owned(),
            })
        }
        Event::ToolCall {
            turn_id, tool_call, ..
        }
        | Event::ItemCompleted {
            turn_id,
            item: Item::ToolCall { tool_call, .. },
            ..
        } => tool_text(tool_call, redactor).map(|text| IndexEntry {
            turn_id: turn_id.clone(),
            item_id: tool_call.tool_call_id.clone(),
            role: RecallRole::Tool,
            kind: tool_kind(tool_call),
            text,
        }),
        _ => None,
    }
}

/// A search, ready for FTS5: every term first, then any term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Every term must match.
    pub all: String,
    /// Any term may match; `None` for a one-term query.
    pub any: Option<String>,
    /// The terms, for a hit's reason and snippet.
    pub terms: Vec<Term>,
}

impl Query {
    /// Builds a query from an agent's text. The text never reaches FTS5 as
    /// syntax ([`rein_memory::search`]). Stop words are dropped unless that
    /// would leave nothing. `None` when nothing searchable is left.
    pub fn parse(text: &str) -> Option<Self> {
        let text: String = text.chars().take(MAX_QUERY_CHARS).collect();
        let mut terms: Vec<Term> = tokens::split(&text)
            .into_iter()
            .filter(|term| term.joined.len() <= 64)
            .collect();
        let kept: Vec<Term> = terms
            .iter()
            .filter(|term| term.is_identifier() || !tokens::is_stop_word(&term.joined))
            .cloned()
            .collect();
        if !kept.is_empty() {
            terms = kept;
        }
        terms.truncate(rein_memory::search::MAX_TERMS);
        let all = rein_memory::search::and_expression(&terms)?;
        let any = if terms.len() > 1 {
            rein_memory::search::or_expression(&terms)
        } else {
            None
        };
        Some(Self { all, any, terms })
    }

    /// The terms `text` contains, as the agent wrote them: a word by its
    /// stem, an identifier by its joined form or all its parts.
    pub fn matched(&self, text: &str) -> Vec<String> {
        let present = tokens::term_set([text]);
        self.terms
            .iter()
            .filter(|term| {
                present.contains(&tokens::stem(&term.joined))
                    || (term.is_identifier()
                        && term
                            .parts
                            .iter()
                            .all(|part| present.contains(&tokens::stem(part))))
            })
            .map(|term| term.raw.clone())
            .collect()
    }
}

/// Why a hit matched, in a few words.
pub fn why(query: &Query, text: &str) -> String {
    let matched = query.matched(text);
    if matched.is_empty() {
        "matched the search".to_owned()
    } else {
        format!("terms: {}", matched.join(" "))
    }
}

/// Up to [`SNIPPET_CHARS`] characters of `text` around the first of
/// `needles` it contains (case is ignored), whitespace collapsed, with `…`
/// where it was cut.
pub fn snippet(text: &str, needles: &[String]) -> String {
    let flat: Vec<char> = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    // One lowercase character per character, so positions line up.
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let lower: Vec<char> = flat.iter().copied().map(fold).collect();
    let at = needles
        .iter()
        .filter(|needle| !needle.is_empty())
        .filter_map(|needle| {
            let needle: Vec<char> = needle.chars().map(fold).collect();
            lower
                .windows(needle.len())
                .position(|window| window == needle.as_slice())
        })
        .min()
        .unwrap_or(0);
    let start = if flat.len() <= SNIPPET_CHARS {
        0
    } else {
        at.saturating_sub(SNIPPET_LEAD)
            .min(flat.len() - SNIPPET_CHARS)
    };
    let end = (start + SNIPPET_CHARS).min(flat.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&flat[start..end]);
    if end < flat.len() {
        out.push('…');
    }
    out
}

/// The strings a snippet looks for: each term as written, else its parts.
pub fn needles(query: &Query, matched: &[String]) -> Vec<String> {
    let mut out: Vec<String> = matched.to_vec();
    for term in &query.terms {
        if matched.contains(&term.raw) {
            out.extend(term.parts.iter().cloned());
        }
    }
    out
}

/// One index hit, before the manager places it in the calling thread's
/// history.
#[derive(Clone, Debug, PartialEq)]
pub struct RawHit {
    /// The thread whose index it came from.
    pub thread_id: ThreadId,
    /// The entry's turn.
    pub turn_id: TurnId,
    /// The entry's item id.
    pub item_id: String,
    /// The journal row it was indexed from.
    pub seq: u64,
    /// Who it is from.
    pub role: RecallRole,
    /// What it is.
    pub kind: RecallKind,
    /// Every term matched (not only some).
    pub all_terms: bool,
    /// BM25; lower is better.
    pub score: f64,
}

/// One hit as `rein__thread_search` returns it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RecallHit {
    /// The entry, numbered as `rein__thread_read` numbers it.
    pub entry: u32,
    /// `user`, `assistant` or `tool`.
    pub role: &'static str,
    /// `message`, `tool`, `error` or `file`.
    pub kind: &'static str,
    /// Up to [`SNIPPET_CHARS`] characters around the match, redacted.
    pub snippet: String,
    /// Why it matched.
    pub why: String,
}

/// One entry as `rein__thread_read {entries}` returns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallEntry {
    /// The entry number.
    pub entry: u32,
    /// `user`, `assistant` or `activity`, as `thread_read` names them.
    pub role: &'static str,
    /// For activity: `tool`, `error` or `file`.
    pub kind: Option<&'static str>,
    /// The entry's text, masked (path 9).
    pub text: String,
}

/// What `rein__thread_read {entries}` found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecallEntries {
    /// The entries found, in order.
    pub entries: Vec<RecallEntry>,
    /// Entry numbers the readable history does not have.
    pub missing: Vec<u32>,
    /// How many entries the history has.
    pub total: usize,
}

/// The on bit of [`ThreadRecall::switch`].
const SWITCH_ON: u64 = 1;

/// The index over the journal database (see the module docs).
pub struct ThreadRecall {
    pool: SqlitePool,
    reader: SqlitePool,
    /// The switch as one value, so a check and a change of it are one atomic
    /// step: the low bit says indexing and searching are on (the Labs switch,
    /// with the tables made); the rest counts switch changes, bumped by every
    /// one at once. An enable turns recall on only while the count is still
    /// the one it was asked at ([`Self::turn_on_if`]), and a disable bumps the
    /// count and clears the bit together, so neither can land between the
    /// other's check and write.
    switch: AtomicU64,
    /// One indexing transaction at a time.
    write: tokio::sync::Mutex<()>,
    /// Threads whose turns completed and wait for the worker.
    pending: Mutex<HashSet<ThreadId>>,
    wake: Arc<Notify>,
    worker: AtomicBool,
    backfilling: AtomicBool,
    /// The daemon's redactor. While a source is installed and has none yet,
    /// nothing is indexed: an entry is only ever indexed redacted with it.
    redactor: OnceLock<RedactorSource>,
}

impl ThreadRecall {
    /// The index over `pool` (the journal's), off until [`Self::start`] or
    /// [`Self::enable`].
    pub fn new(pool: SqlitePool) -> Arc<Self> {
        Self::with_reader(pool.clone(), pool)
    }

    pub(crate) fn with_reader(pool: SqlitePool, reader: SqlitePool) -> Arc<Self> {
        Arc::new(Self {
            pool,
            reader,
            switch: AtomicU64::new(0),
            write: tokio::sync::Mutex::new(()),
            pending: Mutex::new(HashSet::new()),
            wake: Arc::new(Notify::new()),
            worker: AtomicBool::new(false),
            backfilling: AtomicBool::new(false),
            redactor: OnceLock::new(),
        })
    }

    /// Where the daemon's redactor is read. Until it has one, nothing is
    /// indexed. Without a source (unit tests) entries are redacted with the
    /// forge token rules alone.
    pub fn set_redactor_source(&self, source: RedactorSource) {
        let _ = self.redactor.set(source);
    }

    fn redactor(&self) -> Option<Arc<Redactor>> {
        self.redactor.get().and_then(|source| source())
    }

    /// Whether entries can be indexed redacted as the daemon redacts.
    fn ready(&self) -> bool {
        self.redactor.get().is_none_or(|source| source().is_some())
    }

    /// Whether indexing and searching are on.
    pub fn is_on(&self) -> bool {
        self.switch.load(Ordering::SeqCst) & SWITCH_ON != 0
    }

    /// Turns recall on if the switch has not changed since `switch` (from
    /// [`Self::want_on`]): the comparison and the write are one
    /// compare-exchange, so a disable is either seen (and recall stays off)
    /// or comes after (and turns it off again).
    // `fetch_update` is named `try_update` from Rust 1.95; the MSRV is 1.85.
    #[allow(deprecated)]
    fn turn_on_if(&self, switch: u64) -> bool {
        self.switch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                (state >> 1 == switch).then_some(state | SWITCH_ON)
            })
            .is_ok()
    }

    /// At daemon start: with the switch on (`switch` from [`Self::want_on`],
    /// taken when the switch was read), make the tables and backfill; with it
    /// off, drop them, so a later switch-on rebuilds from scratch.
    pub async fn start(self: &Arc<Self>, switch: Option<u64>) {
        if let Some(switch) = switch {
            if let Err(error) = self.enable_for(switch).await {
                tracing::warn!(%error, "could not open the thread recall index; recall stays off");
            }
        } else if let Err(error) = self.drop_unless_on().await {
            tracing::warn!(%error, "could not drop the thread recall index");
        }
    }

    /// Turns indexing on: the tables are made if missing, then every thread
    /// is backfilled in the background.
    pub async fn enable(self: &Arc<Self>) -> Result<(), sqlx::Error> {
        let switch = self.want_on();
        self.enable_for(switch).await
    }

    /// Records, at once, that the switch is now on, and answers the switch
    /// change [`Self::enable_for`] finishes: a disable after this, even one
    /// that comes while the tables are still being made, wins.
    pub fn want_on(&self) -> u64 {
        // One change counted, the on bit untouched (the enable sets it).
        (self.switch.fetch_add(2, Ordering::SeqCst) >> 1) + 1
    }

    /// Finishes the switch change `switch` ([`Self::want_on`]): the tables are
    /// made, and recall turns on and starts indexing only if no later change
    /// came meanwhile.
    pub async fn enable_for(self: &Arc<Self>, switch: u64) -> Result<(), sqlx::Error> {
        self.ensure_schema(Some(switch)).await?;
        if !self.is_on() {
            return Ok(());
        }
        self.spawn_worker();
        self.spawn_backfill();
        Ok(())
    }

    /// Turns indexing off now. The tables stay until the next start. An
    /// enable still making the tables stays off.
    // `fetch_update` is named `try_update` from Rust 1.95; the MSRV is 1.85.
    #[allow(deprecated)]
    pub fn disable(&self) {
        // One step: the change is counted and the on bit cleared together.
        let _ = self
            .switch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                Some(((state >> 1).wrapping_add(1) << 1) & !SWITCH_ON)
            });
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// Makes the tables (rebuilding them when their shape changed) and,
    /// with `turn_on`, turns recall on under the same lock (so a drop at
    /// start cannot land between the two), if the switch has not changed
    /// since that enable was asked for.
    async fn ensure_schema(&self, turn_on: Option<u64>) -> Result<(), sqlx::Error> {
        let _write = self.write.lock().await;
        // An error means no table yet.
        let version: Option<String> =
            sqlx::query_scalar("SELECT value FROM daemon_recall_meta WHERE key = 'schema'")
                .fetch_optional(&self.pool)
                .await
                .unwrap_or_default();
        if version
            .as_deref()
            .is_some_and(|version| version != SCHEMA_VERSION)
        {
            for drop in DROPS {
                sqlx::query(drop).execute(&self.pool).await?;
            }
        }
        for table in TABLES {
            sqlx::query(table).execute(&self.pool).await?;
        }
        sqlx::query(
            "INSERT INTO daemon_recall_meta (key, value) VALUES ('schema', ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(SCHEMA_VERSION)
        .execute(&self.pool)
        .await?;
        if let Some(switch) = turn_on {
            self.turn_on_if(switch);
        }
        Ok(())
    }

    /// Turns recall off and drops every recall table.
    pub async fn drop_index(&self) -> Result<(), sqlx::Error> {
        self.disable();
        self.drop_unless_on().await
    }

    /// Drops every recall table, unless recall was turned on meanwhile (the
    /// switch flipped on while the daemon was starting).
    async fn drop_unless_on(&self) -> Result<(), sqlx::Error> {
        let _write = self.write.lock().await;
        if self.is_on() {
            return Ok(());
        }
        for drop in DROPS {
            sqlx::query(drop).execute(&self.pool).await?;
        }
        Ok(())
    }

    /// A turn of `thread_id` completed: its new entries are indexed in the
    /// background. Nothing happens while recall is off.
    pub fn queue(&self, thread_id: &ThreadId) {
        if !self.is_on() {
            return;
        }
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(thread_id.clone());
        self.wake.notify_one();
    }

    fn spawn_worker(self: &Arc<Self>) {
        if self.worker.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.worker.store(false, Ordering::SeqCst);
            return;
        };
        let recall = Arc::downgrade(self);
        let wake = Arc::clone(&self.wake);
        runtime.spawn(async move {
            loop {
                wake.notified().await;
                let Some(strong) = recall.upgrade() else {
                    break;
                };
                loop {
                    let next = {
                        let mut pending = strong
                            .pending
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let next = pending.iter().next().cloned();
                        if let Some(thread_id) = &next {
                            pending.remove(thread_id);
                        }
                        next
                    };
                    let Some(thread_id) = next else {
                        break;
                    };
                    if let Err(error) = strong.catch_up(&thread_id, usize::MAX).await {
                        tracing::warn!(%error, thread = %thread_id, "could not index a thread for recall; it is retried later");
                    }
                }
            }
        });
    }

    fn spawn_backfill(self: &Arc<Self>) {
        if self.backfilling.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.backfilling.store(false, Ordering::SeqCst);
            return;
        };
        let recall = Arc::clone(self);
        runtime.spawn(async move {
            if let Err(error) = recall.backfill().await {
                tracing::warn!(%error, "the thread recall backfill stopped; it resumes on the next start");
            }
            recall.backfilling.store(false, Ordering::SeqCst);
        });
    }

    async fn meta(&self, key: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT value FROM daemon_recall_meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
    }

    async fn set_meta(&self, key: &str, value: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO daemon_recall_meta (key, value) VALUES (?, ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Indexes every thread the journal holds, in thread id order, from
    /// where the last run stopped. A thread that fails is logged and left to
    /// its next turn or search. Stops as soon as recall is turned off.
    pub async fn backfill(&self) -> Result<(), sqlx::Error> {
        if self.meta("backfill").await?.as_deref() == Some("done") {
            return Ok(());
        }
        // The daemon installs its redactor just after the index opens.
        while !self.ready() {
            if !self.is_on() {
                return Ok(());
            }
            tokio::time::sleep(REDACTOR_WAIT).await;
        }
        let mut cursor = self.meta("backfill_cursor").await?.unwrap_or_default();
        loop {
            if !self.is_on() {
                return Ok(());
            }
            let threads: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT thread_id FROM daemon_wire_events
                 WHERE thread_id > ? ORDER BY thread_id LIMIT ?",
            )
            .bind(&cursor)
            .bind(BACKFILL_PAGE)
            .fetch_all(&self.reader)
            .await?;
            if threads.is_empty() {
                return self.set_meta("backfill", "done").await;
            }
            for thread in threads {
                if !self.is_on() {
                    return Ok(());
                }
                let thread_id = ThreadId::new(thread.clone());
                if let Err(error) = self.catch_up(&thread_id, usize::MAX).await {
                    tracing::warn!(%error, thread = %thread_id, "could not backfill a thread for recall");
                }
                self.set_meta("backfill_cursor", &thread).await?;
                cursor = thread;
                tokio::task::yield_now().await;
            }
        }
    }

    /// Indexes what `thread_id`'s journal gained since it was last indexed,
    /// at most `max_batches` transactions of [`BATCH`] rows. Answers whether
    /// the thread is now up to date; `false` also when recall is off or the
    /// daemon's redactor is not installed yet.
    pub async fn catch_up(
        &self,
        thread_id: &ThreadId,
        max_batches: usize,
    ) -> Result<bool, sqlx::Error> {
        let redactor = self.redactor();
        if !self.ready() {
            return Ok(false);
        }
        for _ in 0..max_batches {
            if !self.is_on() {
                return Ok(false);
            }
            // One indexing pass at a time (this lock is the index's own, not
            // the database's): the batch read below stays the batch written.
            let _write = self.write.lock().await;
            // Read and masked before the transaction: the journal's one
            // writer waits only for the index rows themselves.
            let batch = read_batch(&self.reader, thread_id, redactor.as_deref()).await?;
            if !self.is_on() {
                return Ok(false);
            }
            let mut conn = self.pool.acquire().await?;
            // The write lock up front: a deferred BEGIN that later writes can
            // fail with "database is locked" despite the busy timeout.
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
            match write_batch(&mut conn, thread_id, &batch).await {
                Ok(written) => {
                    sqlx::query("COMMIT").execute(&mut *conn).await?;
                    if !written || !batch.more {
                        return Ok(true);
                    }
                }
                Err(error) => {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                    return Err(error);
                }
            }
        }
        Ok(false)
    }

    /// Removes every row of `thread_id` (a thread that is gone).
    pub async fn forget_thread(&self, thread_id: &ThreadId) -> Result<(), sqlx::Error> {
        let _write = self.write.lock().await;
        let Some(slot) = slot_of(&self.pool, thread_id).await? else {
            return Ok(());
        };
        let (low, high) = slot_range(slot);
        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        let result = async {
            sqlx::query("DELETE FROM daemon_recall_fts WHERE rowid BETWEEN ? AND ?")
                .bind(low)
                .bind(high)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM daemon_recall_rows WHERE slot = ?")
                .bind(slot)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM daemon_recall_threads WHERE slot = ?")
                .bind(slot)
                .execute(&mut *conn)
                .await?;
            Ok::<(), sqlx::Error>(())
        }
        .await;
        match result {
            Ok(()) => {
                sqlx::query("COMMIT").execute(&mut *conn).await?;
                Ok(())
            }
            Err(error) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(error)
            }
        }
    }

    /// How many entries of `thread_id` are indexed.
    pub async fn indexed_entries(&self, thread_id: &ThreadId) -> Result<u64, sqlx::Error> {
        let Some(slot) = slot_of(&self.reader, thread_id).await? else {
            return Ok(0);
        };
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM daemon_recall_rows WHERE slot = ?")
                .bind(slot)
                .fetch_one(&self.reader)
                .await?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// The best matches for `query` in each of `threads`, at most
    /// `candidates` per thread: those matching every term first, then (when
    /// they are fewer than `candidates`) those matching any. Every match
    /// counts; a caller that keeps only some uses [`Self::search_visible`].
    pub async fn search(
        &self,
        threads: &[ThreadId],
        query: &Query,
        kind: Option<RecallKind>,
        candidates: usize,
    ) -> Result<Vec<RawHit>, sqlx::Error> {
        self.search_visible(threads, query, kind, candidates, |_, _| true)
            .await
    }

    /// [`Self::search`] over only the entries `visible` keeps (the calling
    /// thread's readable history): visibility is applied before the limit,
    /// so matches a rewind removed or that lie past a fork point never take
    /// a place. Each pass reads its matches in rank order (score, then row)
    /// until it has `want` visible entries of its thread or the matches end,
    /// however many hidden ones rank above them.
    pub async fn search_visible<F>(
        &self,
        threads: &[ThreadId],
        query: &Query,
        kind: Option<RecallKind>,
        want: usize,
        visible: F,
    ) -> Result<Vec<RawHit>, sqlx::Error>
    where
        F: Fn(&TurnId, &str) -> bool + Sync,
    {
        let want = want.max(1);
        let mut hits: Vec<RawHit> = Vec::new();
        for thread_id in threads {
            let Some(slot) = slot_of(&self.reader, thread_id).await? else {
                continue;
            };
            // This thread's entries already taken, by turn and item.
            let mut taken: HashSet<(TurnId, String)> = HashSet::new();
            let all = self
                .search_slot(
                    thread_id, slot, &query.all, kind, true, want, &visible, &mut taken,
                )
                .await?;
            let found = all.len();
            hits.extend(all);
            if let Some(any) = &query.any
                && found < want
            {
                let some = self
                    .search_slot(
                        thread_id,
                        slot,
                        any,
                        kind,
                        false,
                        want - found,
                        &visible,
                        &mut taken,
                    )
                    .await?;
                hits.extend(some);
            }
        }
        Ok(hits)
    }

    /// One pass over `thread_id`'s matches of `expression`, best first: up
    /// to `want` entries `visible` keeps and `taken` does not hold yet
    /// (each is added to it). The rows are read as a stream and the read
    /// stops as soon as `want` are found, so hidden matches cost a scan, not
    /// a place.
    #[allow(clippy::too_many_arguments)]
    async fn search_slot(
        &self,
        thread_id: &ThreadId,
        slot: i64,
        expression: &str,
        kind: Option<RecallKind>,
        all_terms: bool,
        want: usize,
        visible: &(dyn Fn(&TurnId, &str) -> bool + Sync),
        taken: &mut HashSet<(TurnId, String)>,
    ) -> Result<Vec<RawHit>, sqlx::Error> {
        use futures::TryStreamExt as _;

        let (low, high) = slot_range(slot);
        // A stable order (score, then row), so equal scores rank the same
        // way on every search.
        let sql = format!(
            "SELECT r.turn_id, r.item_id, r.seq, r.role, r.kind,
                    bm25(daemon_recall_fts, 1.0, 0.5) AS score
             FROM daemon_recall_fts
             JOIN daemon_recall_rows r ON r.id = daemon_recall_fts.rowid
             WHERE daemon_recall_fts MATCH ?
               AND daemon_recall_fts.rowid BETWEEN ? AND ?{}
             ORDER BY score, r.id",
            if kind.is_some() {
                " AND r.kind = ?"
            } else {
                ""
            }
        );
        let mut statement = sqlx::query(&sql).bind(expression).bind(low).bind(high);
        if let Some(kind) = kind {
            statement = statement.bind(kind.as_str());
        }
        let mut rows = statement.fetch(&self.reader);
        let mut hits = Vec::new();
        while hits.len() < want {
            let Some(row) = rows.try_next().await? else {
                break;
            };
            let turn_id = TurnId::new(row.try_get::<String, _>("turn_id")?);
            let item_id: String = row.try_get("item_id")?;
            if !visible(&turn_id, &item_id) {
                continue;
            }
            let kind: String = row.try_get("kind")?;
            let Some(kind) = RecallKind::parse(&kind) else {
                continue;
            };
            if !taken.insert((turn_id.clone(), item_id.clone())) {
                continue;
            }
            let role: String = row.try_get("role")?;
            let seq: i64 = row.try_get("seq")?;
            hits.push(RawHit {
                thread_id: thread_id.clone(),
                turn_id,
                item_id,
                seq: u64::try_from(seq).unwrap_or(0),
                role: RecallRole::parse(&role),
                kind,
                all_terms,
                score: row.try_get("score")?,
            });
        }
        Ok(hits)
    }

    /// The indexed entry journal row `seq` holds, read back and redacted
    /// with the redactor as it is now: a hit's snippet comes from here.
    pub async fn entry_at(&self, seq: u64) -> Result<Option<IndexEntry>, sqlx::Error> {
        self.entry_for(seq, None).await
    }

    /// A hit may predate a repair or have been indexed by an older daemon.
    /// Verify its source as well as the payload before returning the text.
    pub(crate) async fn entry_for(
        &self,
        seq: u64,
        expected: Option<&ThreadId>,
    ) -> Result<Option<IndexEntry>, sqlx::Error> {
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT thread_id, event_json FROM daemon_wire_events WHERE seq = ?")
                .bind(i64::try_from(seq).unwrap_or(i64::MAX))
                .fetch_optional(&self.reader)
                .await?;
        let Some((owner, json)) = row else {
            return Ok(None);
        };
        let owner = ThreadId::new(owner);
        if expected.is_some_and(|id| id != &owner) {
            return Ok(None);
        }
        Ok(crate::journal::owned_event(&json, &owner)
            .ok()
            .and_then(|event| entry_of(&event, self.redactor().as_deref())))
    }
}

/// The rowid range of `slot`'s rows.
fn slot_range(slot: i64) -> (i64, i64) {
    let low = slot << 32;
    (low, low | MAX_ROWS_PER_THREAD)
}

async fn slot_of(pool: &SqlitePool, thread_id: &ThreadId) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT slot FROM daemon_recall_threads WHERE thread_id = ?")
        .bind(thread_id.as_str())
        .fetch_optional(pool)
        .await
}

/// One batch of a thread's journal, read and masked, ready to index.
struct Batch {
    /// Where the thread was indexed to when the batch was read.
    from_seq: i64,
    /// The last journal row the batch read (indexed or not).
    to_seq: i64,
    /// The entries, with the row each came from.
    entries: Vec<(i64, IndexEntry)>,
    /// More rows may follow.
    more: bool,
}

/// Reads up to [`BATCH`] journal rows of `thread_id` past its `indexed_seq`
/// and builds their entries (masked), outside any transaction.
async fn read_batch(
    pool: &SqlitePool,
    thread_id: &ThreadId,
    redactor: Option<&Redactor>,
) -> Result<Batch, sqlx::Error> {
    let from_seq: i64 =
        sqlx::query_scalar("SELECT indexed_seq FROM daemon_recall_threads WHERE thread_id = ?")
            .bind(thread_id.as_str())
            .fetch_optional(pool)
            .await?
            .unwrap_or(0);
    let rows = sqlx::query(
        "SELECT seq, event_json FROM daemon_wire_events
         WHERE thread_id = ? AND seq > ?
           AND json_extract(event_json, '$.type') IN ('item_completed', 'tool_call')
         ORDER BY seq ASC LIMIT ?",
    )
    .bind(thread_id.as_str())
    .bind(from_seq)
    .bind(BATCH)
    .fetch_all(pool)
    .await?;
    let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) == BATCH;
    let mut to_seq = from_seq;
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let seq: i64 = row.try_get("seq")?;
        let json: String = row.try_get("event_json")?;
        to_seq = seq;
        let Ok(event) = crate::journal::owned_event(&json, thread_id) else {
            continue;
        };
        if let Some(entry) = entry_of(&event, redactor) {
            entries.push((seq, entry));
        }
    }
    Ok(Batch {
        from_seq,
        to_seq,
        entries,
        more,
    })
}

/// One indexing transaction's work: `batch`'s rows written and the thread's
/// `indexed_seq` moved past them. Answers whether they were (`false`: the
/// index has no room for the thread, or it moved meanwhile).
async fn write_batch(
    conn: &mut SqliteConnection,
    thread_id: &ThreadId,
    batch: &Batch,
) -> Result<bool, sqlx::Error> {
    sqlx::query("INSERT OR IGNORE INTO daemon_recall_threads (thread_id) VALUES (?)")
        .bind(thread_id.as_str())
        .execute(&mut *conn)
        .await?;
    let row = sqlx::query(
        "SELECT slot, indexed_seq, next_n FROM daemon_recall_threads WHERE thread_id = ?",
    )
    .bind(thread_id.as_str())
    .fetch_one(&mut *conn)
    .await?;
    let slot: i64 = row.try_get("slot")?;
    let indexed_seq: i64 = row.try_get("indexed_seq")?;
    let mut next_n: i64 = row.try_get("next_n")?;
    if slot > MAX_SLOT {
        tracing::warn!(thread = %thread_id, "the recall index has no room for another thread");
        return Ok(false);
    }
    if indexed_seq != batch.from_seq {
        // Indexed meanwhile (not expected under the index's own lock): the
        // next pass reads from where it is now.
        return Ok(false);
    }
    for (seq, entry) in &batch.entries {
        upsert(&mut *conn, slot, &mut next_n, *seq, entry).await?;
    }
    sqlx::query("UPDATE daemon_recall_threads SET indexed_seq = ?, next_n = ? WHERE slot = ?")
        .bind(batch.to_seq)
        .bind(next_n)
        .bind(slot)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

/// Writes one entry's row, replacing the one it had (a tool call indexed
/// again when it finishes, or as its completed item).
async fn upsert(
    conn: &mut SqliteConnection,
    slot: i64,
    next_n: &mut i64,
    seq: i64,
    entry: &IndexEntry,
) -> Result<(), sqlx::Error> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM daemon_recall_rows WHERE slot = ? AND turn_id = ? AND item_id = ?",
    )
    .bind(slot)
    .bind(entry.turn_id.as_str())
    .bind(&entry.item_id)
    .fetch_optional(&mut *conn)
    .await?;
    let id = match existing {
        Some(id) => {
            sqlx::query("DELETE FROM daemon_recall_fts WHERE rowid = ?")
                .bind(id)
                .execute(&mut *conn)
                .await?;
            sqlx::query("UPDATE daemon_recall_rows SET seq = ?, role = ?, kind = ? WHERE id = ?")
                .bind(seq)
                .bind(entry.role.as_str())
                .bind(entry.kind.as_str())
                .bind(id)
                .execute(&mut *conn)
                .await?;
            id
        }
        None => {
            if *next_n > MAX_ROWS_PER_THREAD {
                return Ok(());
            }
            let id = (slot << 32) | *next_n;
            *next_n += 1;
            sqlx::query(
                "INSERT INTO daemon_recall_rows (id, slot, turn_id, item_id, seq, role, kind)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(slot)
            .bind(entry.turn_id.as_str())
            .bind(&entry.item_id)
            .bind(seq)
            .bind(entry.role.as_str())
            .bind(entry.kind.as_str())
            .execute(&mut *conn)
            .await?;
            id
        }
    };
    sqlx::query("INSERT INTO daemon_recall_fts (rowid, body, idents) VALUES (?, ?, ?)")
        .bind(id)
        .bind(&entry.text)
        .bind(tokens::search_text([entry.text.as_str()]))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::journal::{Journal, SqliteJournal};

    fn message(thread: &str, turn: &str, item: &str, role: MessageRole, text: &str) -> Event {
        Event::ItemCompleted {
            thread_id: ThreadId::new(thread),
            turn_id: TurnId::new(turn),
            item: Item::Message {
                item_id: item.into(),
                role,
                text: text.into(),
                attachments: Vec::new(),
            },
            at: None,
        }
    }

    fn call(
        id: &str,
        name: &str,
        status: ToolCallStatus,
        summary: &str,
        output: Option<&str>,
    ) -> ToolCall {
        ToolCall {
            tool_call_id: id.into(),
            name: name.into(),
            status,
            summary: summary.into(),
            input: None,
            is_command: Some(name == "Bash"),
            output: output.map(str::to_owned),
            started_at: Utc::now(),
            completed_at: (status != ToolCallStatus::Running).then(Utc::now),
            stats: None,
            mcp_app: None,
        }
    }

    fn tool(thread: &str, turn: &str, call: ToolCall) -> Event {
        Event::ToolCall {
            thread_id: ThreadId::new(thread),
            turn_id: TurnId::new(turn),
            tool_call: call,
        }
    }

    /// A credential-shaped value, built at run time (never a literal).
    fn credential() -> String {
        format!("ghp_{}", "Q7vX2mK9pL4nR8sT1wY6zB3cD5fG0hJ".repeat(2))
    }

    async fn recall_over(journal: &SqliteJournal) -> Arc<ThreadRecall> {
        let recall = ThreadRecall::new(journal.sql_pool().expect("sql journal").clone());
        let switch = recall.want_on();
        recall.ensure_schema(Some(switch)).await.expect("schema");
        recall
    }

    async fn search(recall: &ThreadRecall, threads: &[&str], text: &str) -> Vec<RawHit> {
        let threads: Vec<ThreadId> = threads.iter().map(|id| ThreadId::new(*id)).collect();
        // A query with nothing searchable left finds nothing.
        let Some(query) = Query::parse(text) else {
            return Vec::new();
        };
        recall
            .search(&threads, &query, None, 20)
            .await
            .expect("search")
    }

    #[tokio::test]
    async fn a_foreign_message_cannot_be_indexed_or_read_back_from_an_old_hit() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let owner = ThreadId::new("owner");
        let other = ThreadId::new("other");
        let seqs = journal
            .append_wire(
                &owner,
                &[
                    message("other", "t1", "m1", MessageRole::User, "foreign text"),
                    message("owner", "t2", "m2", MessageRole::User, "ordinary text"),
                ],
            )
            .await
            .unwrap();
        let recall = recall_over(&journal).await;
        recall.catch_up(&owner, usize::MAX).await.unwrap();
        assert_eq!(recall.indexed_entries(&owner).await.unwrap(), 1);
        assert!(recall.entry_at(seqs[0]).await.unwrap().is_none());
        assert!(
            recall
                .entry_for(seqs[1], Some(&other))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            recall
                .entry_for(seqs[1], Some(&owner))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn entries_are_kinded_and_running_calls_and_system_notes_are_skipped() {
        let user = entry_of(
            &message("th", "t1", "m1", MessageRole::User, "Fix it"),
            None,
        )
        .unwrap();
        assert_eq!(
            (user.role, user.kind),
            (RecallRole::User, RecallKind::Message)
        );
        assert!(
            entry_of(
                &message("th", "t1", "m2", MessageRole::System, "note"),
                None
            )
            .is_none()
        );
        assert!(
            entry_of(
                &message("th", "t1", "m3", MessageRole::Assistant, "   "),
                None
            )
            .is_none()
        );
        let running = call("c1", "Bash", ToolCallStatus::Running, "cargo test", None);
        assert!(entry_of(&tool("th", "t1", running), None).is_none());
        let failed = call(
            "c1",
            "Bash",
            ToolCallStatus::Failed,
            "cargo test",
            Some("error: boom"),
        );
        let failed = entry_of(&tool("th", "t1", failed), None).unwrap();
        assert_eq!(
            (failed.role, failed.kind),
            (RecallRole::Tool, RecallKind::Error)
        );
        assert_eq!(failed.item_id, "c1");
        assert!(failed.text.contains("error: boom"), "{}", failed.text);
        let mut edit = call("c2", "Edit", ToolCallStatus::Completed, "src/lib.rs", None);
        edit.input = Some(serde_json::json!({"file_path": "crates/x/src/parse.rs"}));
        let edit = entry_of(&tool("th", "t1", edit), None).unwrap();
        assert_eq!(edit.kind, RecallKind::File);
        assert!(edit.text.contains("crates/x/src/parse.rs"), "{}", edit.text);
        let read = call(
            "c3",
            "Read",
            ToolCallStatus::Completed,
            "README.md",
            Some("hello"),
        );
        assert_eq!(
            entry_of(&tool("th", "t1", read), None).unwrap().kind,
            RecallKind::Tool
        );
    }

    #[test]
    fn only_the_tail_of_a_long_output_is_indexed() {
        let output = format!("FIRSTLINE {}\nlast: database is locked", "x".repeat(10_000));
        let done = call(
            "c1",
            "Bash",
            ToolCallStatus::Failed,
            "cargo test",
            Some(&output),
        );
        let entry = entry_of(&tool("th", "t1", done), None).unwrap();
        assert!(
            entry.text.ends_with("last: database is locked"),
            "{}",
            entry.text
        );
        assert!(!entry.text.contains("FIRSTLINE"));
        assert!(entry.text.len() <= OUTPUT_TAIL_BYTES + SUMMARY_BYTES + 200);
    }

    #[test]
    fn a_credential_in_output_is_redacted_before_it_is_indexed() {
        let token = credential();
        let output = format!("curl: 401 for token {token}");
        let done = call(
            "c1",
            "Bash",
            ToolCallStatus::Failed,
            &format!("curl -H {token}"),
            Some(&output),
        );
        let entry = entry_of(&tool("th", "t1", done), None).unwrap();
        assert!(!entry.text.contains(&token), "{}", entry.text);
        assert!(entry.text.contains("[redacted]"), "{}", entry.text);
    }

    #[test]
    fn queries_are_quoted_terms_with_stop_words_dropped() {
        let query = Query::parse("memory store").unwrap();
        assert_eq!(query.all, "\"memory\" AND \"store\"");
        assert_eq!(query.any.as_deref(), Some("\"memory\" OR \"store\""));
        let query = Query::parse("database is locked").unwrap();
        assert_eq!(query.all, "\"database\" AND \"locked\"");
        // Only stop words: they are what there is to search.
        assert_eq!(Query::parse("is it").unwrap().all, "\"is\" AND \"it\"");
        let query = Query::parse("MemoryStore").unwrap();
        assert_eq!(query.all, "(\"memorystore\" OR (\"memory\" AND \"store\"))");
        assert_eq!(query.any, None);
        assert_eq!(Query::parse("  !!! "), None);
        let hostile = Query::parse("body:x* NEAR(a b) OR ^c \"open").unwrap();
        for part in hostile.all.split(" AND ") {
            let bare = part.trim_matches(|c| c == '(' || c == ')');
            assert!(bare.starts_with('"') && bare.ends_with('"'), "{part}");
        }
    }

    #[test]
    fn a_reason_names_the_terms_and_a_snippet_centres_on_the_first() {
        let query = Query::parse("memory store locked").unwrap();
        let text = format!(
            "{} MemoryStore::open failed: database is locked {}",
            "lead ".repeat(80),
            "trail ".repeat(80)
        );
        let matched = query.matched(&text);
        assert_eq!(matched, vec!["memory", "store", "locked"]);
        assert_eq!(why(&query, &text), "terms: memory store locked");
        let snip = snippet(&text, &needles(&query, &matched));
        assert!(snip.starts_with('…') && snip.ends_with('…'), "{snip}");
        assert!(snip.contains("MemoryStore::open"), "{snip}");
        assert!(snip.chars().count() <= SNIPPET_CHARS + 2);
        assert_eq!(snippet("short text", &["text".into()]), "short text");
        assert_eq!(why(&query, "nothing here"), "matched the search");
    }

    #[tokio::test]
    async fn an_error_only_in_tool_output_is_found_and_an_identifier_by_its_words() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_a");
        let output = format!(
            "{}\nerror[E0502]: cannot borrow `parser` as mutable because it is also borrowed as immutable",
            "compiling... ".repeat(50)
        );
        journal
            .append_wire(
                &thread,
                &[
                    message(
                        "th_a",
                        "t1",
                        "m1",
                        MessageRole::User,
                        "Fix the MemoryStore build",
                    ),
                    tool(
                        "th_a",
                        "t1",
                        call("c1", "Bash", ToolCallStatus::Running, "cargo build", None),
                    ),
                    tool(
                        "th_a",
                        "t1",
                        call(
                            "c1",
                            "Bash",
                            ToolCallStatus::Failed,
                            "cargo build",
                            Some(&output),
                        ),
                    ),
                    message(
                        "th_a",
                        "t1",
                        "m2",
                        MessageRole::Assistant,
                        "Looking into it.",
                    ),
                ],
            )
            .await
            .unwrap();
        let other = ThreadId::new("th_b");
        journal
            .append_wire(
                &other,
                &[message(
                    "th_b",
                    "t9",
                    "m9",
                    MessageRole::User,
                    "cannot borrow parser here either",
                )],
            )
            .await
            .unwrap();
        let recall = recall_over(&journal).await;
        assert!(recall.catch_up(&thread, usize::MAX).await.unwrap());
        assert!(recall.catch_up(&other, usize::MAX).await.unwrap());
        // The running and the failed report are one entry.
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 3);

        let hits = search(&recall, &["th_a"], "cannot borrow `parser` as mutable").await;
        assert_eq!(hits[0].item_id, "c1", "{hits:?}");
        assert_eq!(hits[0].kind, RecallKind::Error);
        assert!(hits[0].all_terms);
        assert!(hits.iter().all(|hit| hit.thread_id == thread), "{hits:?}");

        let hits = search(&recall, &["th_a"], "memory store").await;
        assert_eq!(
            hits.first().map(|hit| hit.item_id.as_str()),
            Some("m1"),
            "{hits:?}"
        );

        // The kind filter.
        let threads = [thread.clone()];
        let query = Query::parse("cargo build").unwrap();
        let errors = recall
            .search(&threads, &query, Some(RecallKind::Error), 20)
            .await
            .unwrap();
        assert!(errors.iter().all(|hit| hit.kind == RecallKind::Error) && !errors.is_empty());
        let messages = recall
            .search(&threads, &query, Some(RecallKind::Message), 20)
            .await
            .unwrap();
        assert!(messages.iter().all(|hit| hit.kind == RecallKind::Message));

        // A snippet is read back from the journal row.
        let entry = recall.entry_at(hits[0].seq).await.unwrap().unwrap();
        assert_eq!(entry.text, "Fix the MemoryStore build");
    }

    #[tokio::test]
    async fn a_secret_in_tool_output_is_not_searchable() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_s");
        let token = credential();
        journal
            .append_wire(
                &thread,
                &[tool(
                    "th_s",
                    "t1",
                    call(
                        "c1",
                        "Bash",
                        ToolCallStatus::Failed,
                        "curl api",
                        Some(&format!("unauthorized: {token}")),
                    ),
                )],
            )
            .await
            .unwrap();
        let recall = recall_over(&journal).await;
        recall.catch_up(&thread, usize::MAX).await.unwrap();
        assert!(search(&recall, &["th_s"], &token).await.is_empty());
        let random = &token["ghp_".len()..];
        assert!(search(&recall, &["th_s"], random).await.is_empty());
        let hits = search(&recall, &["th_s"], "unauthorized").await;
        let entry = recall.entry_at(hits[0].seq).await.unwrap().unwrap();
        assert!(!entry.text.contains(&token), "{}", entry.text);
    }

    #[tokio::test]
    async fn a_forgotten_thread_has_no_rows_left() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_f");
        journal
            .append_wire(
                &thread,
                &[message(
                    "th_f",
                    "t1",
                    "m1",
                    MessageRole::User,
                    "zebra crossing",
                )],
            )
            .await
            .unwrap();
        let recall = recall_over(&journal).await;
        recall.catch_up(&thread, usize::MAX).await.unwrap();
        assert_eq!(search(&recall, &["th_f"], "zebra").await.len(), 1);
        recall.forget_thread(&thread).await.unwrap();
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 0);
        assert!(search(&recall, &["th_f"], "zebra").await.is_empty());
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM daemon_recall_fts WHERE daemon_recall_fts MATCH '\"zebra\"'",
        )
        .fetch_one(journal.sql_pool().unwrap())
        .await
        .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn indexing_resumes_where_it_stopped_and_off_stops_it() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_r");
        let events: Vec<Event> = (0..1_200)
            .map(|n| {
                message(
                    "th_r",
                    &format!("t{n}"),
                    &format!("m{n}"),
                    MessageRole::User,
                    &format!("entry number {n}"),
                )
            })
            .collect();
        journal.append_wire(&thread, &events).await.unwrap();
        let recall = recall_over(&journal).await;
        assert!(
            !recall.catch_up(&thread, 1).await.unwrap(),
            "one batch is not all"
        );
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 200);
        // A new index object over the same database resumes, as after a restart.
        let resumed = recall_over(&journal).await;
        assert!(resumed.catch_up(&thread, usize::MAX).await.unwrap());
        assert_eq!(resumed.indexed_entries(&thread).await.unwrap(), 1_200);

        resumed.disable();
        journal
            .append_wire(
                &thread,
                &[message(
                    "th_r",
                    "t_new",
                    "m_new",
                    MessageRole::User,
                    "after off",
                )],
            )
            .await
            .unwrap();
        resumed.queue(&thread);
        assert!(!resumed.catch_up(&thread, usize::MAX).await.unwrap());
        assert_eq!(resumed.indexed_entries(&thread).await.unwrap(), 1_200);
    }

    #[tokio::test]
    async fn dropping_the_index_and_turning_it_on_rebuilds_it_by_backfill() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        for thread in ["th_1", "th_2", "th_3"] {
            journal
                .append_wire(
                    &ThreadId::new(thread),
                    &[message(
                        thread,
                        "t1",
                        "m1",
                        MessageRole::User,
                        "quokka sighting",
                    )],
                )
                .await
                .unwrap();
        }
        let recall = recall_over(&journal).await;
        recall.backfill().await.unwrap();
        assert_eq!(
            search(&recall, &["th_1", "th_2", "th_3"], "quokka")
                .await
                .len(),
            3
        );
        recall.drop_index().await.unwrap();
        assert!(!recall.is_on());
        let gone: Option<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE name = 'daemon_recall_fts'")
                .fetch_optional(journal.sql_pool().unwrap())
                .await
                .unwrap();
        assert_eq!(gone, None);
        let rebuilt = recall_over(&journal).await;
        rebuilt.backfill().await.unwrap();
        assert_eq!(
            search(&rebuilt, &["th_1", "th_2", "th_3"], "quokka")
                .await
                .len(),
            3
        );
        assert_eq!(
            rebuilt.meta("backfill").await.unwrap().as_deref(),
            Some("done")
        );
    }

    /// The index write cost: one turn's catch-up on a thread that already
    /// holds 5,000 entries stays small. The bound is generous (a loaded CI
    /// box); it guards against a catch-up that re-reads the whole thread.
    #[tokio::test]
    async fn a_turn_on_a_long_thread_indexes_quickly() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_long");
        let events: Vec<Event> = (0..5_000)
            .map(|n| {
                message(
                    "th_long",
                    &format!("t{}", n / 2),
                    &format!("m{n}"),
                    if n % 2 == 0 {
                        MessageRole::User
                    } else {
                        MessageRole::Assistant
                    },
                    &format!("message {n} about the parser and MemoryStore"),
                )
            })
            .collect();
        for chunk in events.chunks(500) {
            journal.append_wire(&thread, chunk).await.unwrap();
        }
        let recall = recall_over(&journal).await;
        assert!(recall.catch_up(&thread, usize::MAX).await.unwrap());
        let turn: Vec<Event> = (0..20)
            .map(|n| {
                tool(
                    "th_long",
                    "t_last",
                    call(
                        &format!("c{n}"),
                        "Bash",
                        ToolCallStatus::Completed,
                        "cargo test",
                        Some(&"ok\n".repeat(2_000)),
                    ),
                )
            })
            .collect();
        journal.append_wire(&thread, &turn).await.unwrap();
        let started = std::time::Instant::now();
        assert!(recall.catch_up(&thread, usize::MAX).await.unwrap());
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 5_020);
    }

    /// Values only `detect` knows (a vendor key the forge rules miss, a
    /// password assignment) are never indexed and never in an entry read
    /// back for a snippet.
    #[tokio::test]
    async fn detect_only_secrets_are_neither_indexed_nor_read_back() {
        use crate::compaction::mask::tests::{fake_key, fake_password};
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_d");
        let key = fake_key("AKIA");
        let password = fake_password();
        journal
            .append_wire(
                &thread,
                &[
                    tool(
                        "th_d",
                        "t1",
                        call(
                            "c1",
                            "Bash",
                            ToolCallStatus::Failed,
                            "deploy",
                            Some(&format!(
                                "using {key}\npassword = \"{password}\"\nerror: unauthorized"
                            )),
                        ),
                    ),
                    message(
                        "th_d",
                        "t1",
                        "m1",
                        MessageRole::User,
                        &format!("my key is {key}, deploy fails unauthorized"),
                    ),
                ],
            )
            .await
            .unwrap();
        let recall = recall_over(&journal).await;
        recall.catch_up(&thread, usize::MAX).await.unwrap();
        assert!(search(&recall, &["th_d"], &key).await.is_empty());
        assert!(
            search(&recall, &["th_d"], &key["AKIA".len()..])
                .await
                .is_empty()
        );
        assert!(search(&recall, &["th_d"], &password).await.is_empty());
        let hits = search(&recall, &["th_d"], "unauthorized").await;
        assert_eq!(hits.len(), 2, "{hits:?}");
        for hit in hits {
            let entry = recall.entry_at(hit.seq).await.unwrap().unwrap();
            assert!(
                !entry.text.contains(&key) && !entry.text.contains(&password),
                "{}",
                entry.text
            );
        }
    }

    /// A switch-off while an earlier switch-on is still making the tables
    /// wins: recall stays off, no worker starts and nothing is indexed.
    #[tokio::test]
    async fn an_off_during_a_slow_enable_stays_off() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_race");
        journal
            .append_wire(
                &thread,
                &[message("th_race", "t1", "m1", MessageRole::User, "quokka")],
            )
            .await
            .unwrap();
        let recall = ThreadRecall::new(journal.sql_pool().unwrap().clone());
        // The table setup waits for the index lock, as for a slow database.
        let held = recall.write.lock().await;
        let switch = recall.want_on();
        let enabling = tokio::spawn({
            let recall = Arc::clone(&recall);
            async move { recall.enable_for(switch).await }
        });
        tokio::task::yield_now().await;
        recall.disable();
        drop(held);
        enabling.await.unwrap().unwrap();
        assert!(!recall.is_on());
        assert!(!recall.worker.load(Ordering::SeqCst), "no worker started");
        recall.queue(&thread);
        assert!(!recall.catch_up(&thread, usize::MAX).await.unwrap());
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 0);
        // A later switch-on works.
        recall.enable().await.unwrap();
        assert!(recall.is_on());
    }

    /// Hidden matches (past a rewind or a fork point) never take a place,
    /// however many rank above a visible one: more than any page size the
    /// search ever used (2,000), each a short, strong match, and the one
    /// weak visible match is still found; with every match hidden the search
    /// reads to the end and finds nothing.
    #[tokio::test]
    async fn visibility_is_applied_before_the_limit() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_hidden");
        let weak = format!(
            "{} the wombat importer {}",
            "alpha beta gamma ".repeat(40),
            "delta epsilon ".repeat(40)
        );
        let mut events = vec![message("th_hidden", "t0", "m0", MessageRole::User, &weak)];
        for n in 0..2_100 {
            events.push(message(
                "th_hidden",
                &format!("t{}", n + 1),
                &format!("m{}", n + 1),
                MessageRole::User,
                "wombat",
            ));
        }
        journal.append_wire(&thread, &events).await.unwrap();
        let recall = recall_over(&journal).await;
        assert!(recall.catch_up(&thread, usize::MAX).await.unwrap());
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 2_101);
        let query = Query::parse("wombat").unwrap();
        let threads = [thread.clone()];
        let hits = recall
            .search_visible(&threads, &query, None, 1, |turn, item| {
                turn.as_str() == "t0" && item == "m0"
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].item_id, "m0");
        assert!(
            recall
                .search_visible(&threads, &query, None, 5, |_, _| false)
                .await
                .unwrap()
                .is_empty()
        );
        // Unfiltered, the strong short matches rank first, in a stable order.
        let first = recall.search(&threads, &query, None, 3).await.unwrap();
        let again = recall.search(&threads, &query, None, 3).await.unwrap();
        assert_eq!(first.len(), 3);
        assert!(first.iter().all(|hit| hit.item_id != "m0"));
        let ids = |hits: &[RawHit]| {
            hits.iter()
                .map(|hit| hit.item_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&first), ids(&again));
    }

    /// An enable whose switch check passed and a disable on another runtime
    /// thread can never leave recall on: the check and the publication are
    /// one compare-exchange, so the disable either comes first (the enable
    /// sees the count moved) or after (it clears the bit). Raced many times
    /// on two OS threads released by one barrier; then a later append is
    /// not indexed.
    #[tokio::test]
    async fn a_delayed_enable_never_wins_over_a_disable() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let recall = ThreadRecall::new(journal.sql_pool().unwrap().clone());
        for _ in 0..2_000 {
            let switch = recall.want_on();
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let enabling = std::thread::spawn({
                let recall = Arc::clone(&recall);
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    recall.turn_on_if(switch)
                }
            });
            let disabling = std::thread::spawn({
                let recall = Arc::clone(&recall);
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    recall.disable();
                }
            });
            enabling.join().unwrap();
            disabling.join().unwrap();
            assert!(!recall.is_on(), "the disable came after the switch-on");
        }
        // An enable asked before a disable stays off however late it runs.
        let switch = recall.want_on();
        recall.disable();
        assert!(!recall.turn_on_if(switch));
        recall.ensure_schema(Some(switch)).await.unwrap();
        assert!(!recall.is_on());
        let thread = ThreadId::new("th_late");
        journal
            .append_wire(
                &thread,
                &[message("th_late", "t1", "m1", MessageRole::User, "quokka")],
            )
            .await
            .unwrap();
        recall.queue(&thread);
        assert!(!recall.catch_up(&thread, usize::MAX).await.unwrap());
        assert_eq!(recall.indexed_entries(&thread).await.unwrap(), 0);
        // The current switch still turns it on.
        let switch = recall.want_on();
        assert!(recall.turn_on_if(switch));
        assert!(recall.is_on());
    }
}
