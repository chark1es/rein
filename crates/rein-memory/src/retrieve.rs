//! Retrieval v2 (ADR-241, DESIGN §3.5): three candidate lists, a fused and
//! multiplicatively weighted rank, and an injection gate that can return
//! nothing.
//!
//! One function, two modes. **Tool** mode answers `memory_search` and the
//! Memory page: everything the filter allows, best first. **Inject** mode
//! picks the relevant tier for a prompt: only live notes, only with
//! evidence (an anchor, two uncommon words, or one rare title word), only
//! within half the best score, at most five, and nothing at all when
//! nothing qualifies. A note naming repository files that are all gone is
//! held back from the relevant tier (DL-06) and flagged for the Memory page.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use rein_protocol::{Memory, MemoryFilter, MemoryId, MemoryScopeKind, MemoryTier};
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::MemoryError;
use crate::anchors::{self, Anchor, AnchorKind};
use crate::budget::{RELEVANT_MAX_ITEMS, estimate_tokens, pack, pack_core};
use crate::rank::{self, Signals, W_ANCHORS, W_TRIGRAMS, W_WORDS};
use crate::render;
use crate::search;
use crate::store::{
    Access, COLUMNS, MemoryStore, push_access, push_filter, row_to_memory, store_error, ts,
};
use crate::tokens::{self, Term};

/// Whether each plain prompt gets a gated relevant tier (DL-23). The eval
/// (`tests/eval.rs`) requires injection precision ≥ 0.80 and off-topic false
/// injection ≤ 10 %; if a ranking change ever fails that, set this to
/// `false` and the relevant tier is sent at session start only.
pub const RELEVANT_TIER_DEFAULT_ON: bool = true;

/// Whether the bundle carries the title index (DL-24). The eval turns it off
/// if mean injected tokens per prompt, with the index counted on every
/// prompt, exceed 400 (`tests/eval.rs`).
pub const TITLE_INDEX_DEFAULT_ON: bool = true;

/// A note qualifies with two matched terms whose IDF sums to this.
pub const EVIDENCE_TERMS_IDF: f64 = 4.0;
/// …or one matched title term with at least this IDF.
pub const EVIDENCE_TITLE_IDF: f64 = 2.5;
/// Term evidence must also cover this share of the query's IDF mass (its
/// [`COVERAGE_TERMS`] rarest terms). Measured by the eval: without it, any
/// title word in under a tenth of a hundred notes qualified, and injection
/// precision was 0.45 with 44 % of off-topic prompts injecting.
pub const EVIDENCE_COVERAGE: f64 = 0.5;
/// How many of the query's rarest terms the coverage is measured against,
/// so a long prompt is not held to every word in it.
pub const COVERAGE_TERMS: usize = 5;
/// A qualified note must score at least this share of the best one.
pub const RELATIVE_CUTOFF: f64 = 0.5;
/// A term in more than this share of the accessible notes is dropped…
pub const HIGH_DF_SHARE: f64 = 0.25;
/// …but only when there are at least this many notes.
pub const HIGH_DF_MIN_NOTES: u32 = 8;
/// At most this many relevant items share one anchor set.
pub const SAME_ANCHORS_MAX: usize = 2;

/// SQL (over `m.`) for the older side of an open conflict pair: only the
/// newer side is ever injected.
pub const OLDER_SIDE_SQL: &str = "(m.conflicts_with IS NOT NULL AND EXISTS (SELECT 1 FROM \
    memories o WHERE o.id = m.conflicts_with AND o.status = 'active' AND (o.created_at > \
    m.created_at OR (o.created_at = m.created_at AND o.id > m.id))))";

/// SQL (over `m.`) for a note whose newer version from another computer
/// was quarantined: the local row keeps an old revision that is no longer
/// current, so no injection tier sends it and earlier deliveries are
/// withdrawn (B13). A model's tools do not find it either
/// ([`Mode::Agent`]); the person's Memory page does.
pub const QUARANTINED_SQL: &str = "(m.sync_state = 'quarantined')";

/// Which question retrieval answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The relevant tier of a prompt: gated, live notes only.
    Inject,
    /// A search: everything the filter allows, ranked.
    Tool,
    /// A model's search (`memory_search`, an outside client): as
    /// [`Mode::Tool`], without notes whose newer version was quarantined.
    /// Their row holds a revision that is no longer current, so no model
    /// reads it, the same rule as every injection tier (final council B13).
    Agent,
}

/// What a retrieval is about.
#[derive(Clone, Copy, Debug)]
pub struct QueryContext<'a> {
    /// The prompt or the search text.
    pub text: &'a str,
    /// The thread's directory relative to the repository root, if known:
    /// a relative path in the text is also tried under it.
    pub cwd_rel: Option<&'a str>,
    /// The repository root, for the missing-file guard (Inject mode). No
    /// root, no guard.
    pub workspace_root: Option<&'a Path>,
    /// Inject or Tool.
    pub mode: Mode,
    /// (memory, revision) pairs this session key already received (Inject
    /// mode): they are skipped, but still set the bar for the others.
    pub already: Option<&'a HashSet<(MemoryId, u32)>>,
}

impl<'a> QueryContext<'a> {
    /// A Tool-mode search for `text`.
    pub fn tool(text: &'a str) -> Self {
        Self {
            text,
            cwd_rel: None,
            workspace_root: None,
            mode: Mode::Tool,
            already: None,
        }
    }

    /// A model's search for `text` ([`Mode::Agent`]).
    pub fn agent(text: &'a str) -> Self {
        Self {
            mode: Mode::Agent,
            ..Self::tool(text)
        }
    }

    /// The relevant tier for a prompt.
    pub fn inject(text: &'a str) -> Self {
        Self {
            mode: Mode::Inject,
            ..Self::tool(text)
        }
    }
}

/// One hit.
#[derive(Clone, Debug)]
pub struct Ranked {
    /// The memory.
    pub memory: Memory,
    /// Its final score (fused relevance × prior).
    pub score: f64,
    /// The query terms it matched.
    pub matched: Vec<String>,
    /// The query anchors it matched, as `kind value`.
    pub anchors: Vec<String>,
}

impl Ranked {
    /// Why it matched, for an entry's `matched:` line: anchors, then terms.
    pub fn why(&self) -> String {
        let anchors = self
            .anchors
            .iter()
            .filter_map(|anchor| anchor.split_once(' ').map(|(_, value)| value));
        anchors
            .chain(self.matched.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ----- document frequencies ---------------------------------------------------

/// Which notes one set of counts covers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ScopeKey {
    /// Every active note (the person's own searches).
    All,
    /// One scope.
    Scope(MemoryScopeKind, String),
}

#[derive(Clone, Debug, Default)]
struct ScopeStats {
    notes: i64,
    df: HashMap<String, i64>,
}

/// One note entering (+1) or leaving (−1) the active set of its scope.
#[derive(Clone, Debug)]
pub(crate) struct Delta {
    scope: (MemoryScopeKind, String),
    sign: i64,
    terms: HashSet<String>,
}

impl Delta {
    pub(crate) fn of(memory: &Memory, sign: i64) -> Self {
        // Every global note is one scope, whatever id an old row carries.
        let id = match memory.scope.kind {
            MemoryScopeKind::Global => "global".to_owned(),
            _ => memory.scope.id.clone(),
        };
        Self {
            scope: (memory.scope.kind, id),
            sign,
            terms: note_terms(&memory.title, &memory.body, &memory.tags.join(" ")),
        }
    }
}

/// What the document-frequency cache counts for one note: its stemmed
/// terms (tokens.rs) and its anchors as [`anchor_key`]s, plus a bare file
/// name key for every path, so a prompt naming `Cargo.toml` knows how many
/// notes name one.
fn note_terms(title: &str, body: &str, tags: &str) -> HashSet<String> {
    let mut terms = tokens::term_set([title, body, tags]);
    for anchor in anchors::extract(&format!("{title}\n{body}\n{tags}")) {
        let value = anchor.value_lc();
        if anchor.kind == AnchorKind::Path
            && let Some((_, name)) = value.rsplit_once('/')
        {
            terms.insert(anchor_key(AnchorKind::Path, name));
        }
        terms.insert(anchor_key(anchor.kind, &value));
    }
    terms
}

/// An anchor's key in the document-frequency cache. The leading control
/// character keeps it apart from every word.
fn anchor_key(kind: AnchorKind, value_lc: &str) -> String {
    format!("\u{1}{}:{value_lc}", kind.as_str())
}

/// Per-scope document frequencies over **active** notes (DESIGN §3.5).
/// `memory_fts_vocab` counts every row of every scope and status, so IDF
/// comes from here. A scope is counted once and then kept current by every
/// commit's deltas; a commit that changed notes some other way clears
/// everything.
///
/// Counting reads the rows without the writer lock (a large store takes a
/// while, and memory writes must not wait for it) and is kept only if no
/// commit touching that scope began or finished meanwhile: every commit
/// marks its scopes in flight before it commits and bumps their version
/// when its deltas land.
#[derive(Debug, Default)]
pub(crate) struct TermStats {
    state: Mutex<StatsState>,
}

#[derive(Debug, Default)]
struct StatsState {
    scopes: HashMap<ScopeKey, ScopeStats>,
    versions: HashMap<ScopeKey, u64>,
    in_flight: HashMap<ScopeKey, u32>,
    /// Commits in flight whose effect on the counts is unknown.
    unknown_in_flight: u32,
    /// Moves on with every clear.
    cleared: u64,
}

/// What a count saw before reading: it is kept only if nothing moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    version: u64,
    cleared: u64,
}

fn delta_keys(delta: &Delta) -> [ScopeKey; 2] {
    [
        ScopeKey::Scope(delta.scope.0, delta.scope.1.clone()),
        ScopeKey::All,
    ]
}

impl TermStats {
    fn lock(&self) -> std::sync::MutexGuard<'_, StatsState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Marks a commit's scopes in flight, just before it commits.
    pub(crate) fn begin(&self, deltas: &[Delta], known: bool) {
        let mut state = self.lock();
        if !known {
            state.unknown_in_flight += 1;
            return;
        }
        for delta in deltas {
            for key in delta_keys(delta) {
                *state.in_flight.entry(key).or_default() += 1;
            }
        }
    }

    /// Ends a commit begun with [`Self::begin`]: applies its deltas to the
    /// scopes already counted when it committed, forgets every count when
    /// its effect is unknown, and changes nothing when it failed.
    pub(crate) fn finish(&self, deltas: &[Delta], known: bool, committed: bool) {
        let mut state = self.lock();
        if !known {
            state.unknown_in_flight = state.unknown_in_flight.saturating_sub(1);
            if committed {
                state.scopes.clear();
                state.cleared += 1;
            }
            return;
        }
        for delta in deltas {
            for key in delta_keys(delta) {
                if let Some(count) = state.in_flight.get_mut(&key) {
                    *count = count.saturating_sub(1);
                }
                *state.versions.entry(key.clone()).or_default() += 1;
                if !committed {
                    continue;
                }
                let Some(stats) = state.scopes.get_mut(&key) else {
                    continue;
                };
                stats.notes += delta.sign;
                for term in &delta.terms {
                    let count = stats.df.entry(term.clone()).or_default();
                    *count += delta.sign;
                    if *count <= 0 {
                        stats.df.remove(term);
                    }
                }
            }
        }
    }

    /// Forgets every count.
    pub(crate) fn clear(&self) {
        let mut state = self.lock();
        state.scopes.clear();
        state.cleared += 1;
    }

    fn snapshot(&self, key: &ScopeKey) -> Snapshot {
        let state = self.lock();
        Snapshot {
            version: state.versions.get(key).copied().unwrap_or(0),
            cleared: state.cleared,
        }
    }

    /// Keeps a finished count if no commit touching its scope began or
    /// finished since `seen`.
    fn keep(&self, key: &ScopeKey, seen: Snapshot, stats: ScopeStats) -> bool {
        let mut state = self.lock();
        let still = Snapshot {
            version: state.versions.get(key).copied().unwrap_or(0),
            cleared: state.cleared,
        };
        let quiet =
            state.unknown_in_flight == 0 && state.in_flight.get(key).copied().unwrap_or(0) == 0;
        if still == seen && quiet {
            state.scopes.insert(key.clone(), stats);
            true
        } else {
            false
        }
    }

    fn counted(&self, key: &ScopeKey) -> bool {
        self.lock().scopes.contains_key(key)
    }

    /// N and each term's df over `keys`, or `None` while a key is uncounted.
    fn lookup(&self, keys: &[ScopeKey], terms: &[String]) -> Option<(u32, Vec<u32>)> {
        let state = self.lock();
        let mut notes = 0i64;
        let mut df = vec![0i64; terms.len()];
        for key in keys {
            let stats = state.scopes.get(key)?;
            notes += stats.notes;
            for (slot, term) in df.iter_mut().zip(terms) {
                *slot += stats.df.get(term).copied().unwrap_or(0);
            }
        }
        let clamp = |value: i64| u32::try_from(value.max(0)).unwrap_or(u32::MAX);
        Some((clamp(notes), df.into_iter().map(clamp).collect()))
    }
}

fn scope_keys(access: &Access) -> Vec<ScopeKey> {
    match access {
        Access::Everything => vec![ScopeKey::All],
        Access::Scoped(set) => {
            let mut keys = Vec::new();
            if set.global {
                keys.push(ScopeKey::Scope(MemoryScopeKind::Global, "global".into()));
            }
            if let Some(project) = &set.project {
                keys.push(ScopeKey::Scope(MemoryScopeKind::Project, project.clone()));
            }
            // Projects merged into it are read as it (ADR-247).
            for alias in &set.aliases {
                keys.push(ScopeKey::Scope(MemoryScopeKind::Project, alias.clone()));
            }
            for thread in &set.threads {
                keys.push(ScopeKey::Scope(MemoryScopeKind::Thread, thread.clone()));
            }
            keys
        }
    }
}

/// Counts one scope's active notes: the rows are read without the writer
/// lock and tokenised off the runtime; the count is dropped if a commit
/// touched the scope meanwhile (the next query counts again).
async fn count_scope(store: &MemoryStore, key: &ScopeKey) -> Result<(), MemoryError> {
    if store.stats.counted(key) {
        return Ok(());
    }
    let seen = store.stats.snapshot(key);
    let mut builder: QueryBuilder<'_, Sqlite> =
        QueryBuilder::new("SELECT title, body, tags_text FROM memories WHERE status = 'active'");
    if let ScopeKey::Scope(kind, id) = key {
        builder.push(" AND scope_kind = ");
        builder.push_bind(kind.as_str());
        if *kind != MemoryScopeKind::Global {
            builder.push(" AND scope_id = ");
            builder.push_bind(id.clone());
        }
    }
    let rows: Vec<(String, String, String)> = builder
        .build()
        .fetch_all(store.pool())
        .await
        .map_err(store_error)?
        .iter()
        .map(|row| (row.get("title"), row.get("body"), row.get("tags_text")))
        .collect();
    let stats = tokio::task::spawn_blocking(move || {
        let mut stats = ScopeStats::default();
        for (title, body, tags) in &rows {
            stats.notes += 1;
            for term in note_terms(title, body, tags) {
                *stats.df.entry(term).or_default() += 1;
            }
        }
        stats
    })
    .await
    .map_err(|error| MemoryError::Store(format!("counting terms: {error}")))?;
    store.stats.keep(key, seen, stats);
    Ok(())
}

/// N and per-term df over the accessible scope set, counting any scope
/// not yet counted.
async fn term_stats(
    store: &MemoryStore,
    access: &Access,
    terms: &[String],
) -> Result<(u32, Vec<u32>), MemoryError> {
    let keys = scope_keys(access);
    for _ in 0..3 {
        if let Some(found) = store.stats.lookup(&keys, terms) {
            return Ok(found);
        }
        // Every scope is counted on its own task, all started before any
        // is awaited: a turn that gives up at its deadline must not throw
        // the counts away, or a large store would start them again on
        // every turn and never finish.
        let counts: Vec<_> = keys
            .iter()
            .map(|key| {
                let store = store.clone();
                let key = key.clone();
                tokio::spawn(async move { count_scope(&store, &key).await })
            })
            .collect();
        for count in counts {
            count
                .await
                .map_err(|error| MemoryError::Store(format!("counting terms: {error}")))??;
        }
    }
    // Writes moved the counts three times over: no IDF this once.
    Ok((0, vec![0; terms.len()]))
}

// ----- the query plan ---------------------------------------------------------

/// One query term with what the gate needs to know about it.
#[derive(Clone, Debug)]
struct PlanTerm {
    term: Term,
    /// Stemmed joined form (what df is counted on).
    key: String,
    /// Stemmed parts, for an identifier.
    part_keys: Vec<String>,
    idf: f64,
    part_idf: f64,
}

struct Plan {
    terms: Vec<PlanTerm>,
    anchors: Vec<Anchor>,
    /// The anchors rare enough to be evidence on their own: an anchor in
    /// more than a quarter of the notes (`cargo test`, `Cargo.toml`) still
    /// ranks, like a common word, but does not open the gate.
    rare_anchors: Vec<Anchor>,
    trigrams: Vec<String>,
}

fn usable_terms(text: &str) -> Vec<Term> {
    let mut out = Vec::new();
    for mut term in tokens::split(text) {
        if term.joined.chars().count() > 64 {
            continue;
        }
        if term.is_identifier() {
            term.parts
                .retain(|part| part.chars().count() >= 2 && !tokens::is_stop_word(part));
            if term.parts.len() < 2 {
                term.parts = vec![term.joined.clone()];
            }
        } else if term.joined.chars().count() < 2 || tokens::is_stop_word(&term.joined) {
            continue;
        }
        out.push(term);
        if out.len() == search::MAX_TERMS {
            break;
        }
    }
    out
}

async fn plan(
    store: &MemoryStore,
    access: &Access,
    text: &str,
    mode: Mode,
) -> Result<Plan, MemoryError> {
    let terms = usable_terms(text);
    let query_anchors = anchors::extract(text);
    let mut keys: Vec<String> = query_anchors
        .iter()
        .map(|anchor| anchor_key(anchor.kind, &anchor.value_lc()))
        .collect();
    for term in &terms {
        keys.push(tokens::stem(&term.joined));
        if term.is_identifier() {
            keys.extend(term.parts.iter().map(|part| tokens::stem(part)));
        }
    }
    let (notes, df) = term_stats(store, access, &keys).await?;
    let df_of: HashMap<&str, u32> = keys.iter().map(String::as_str).zip(df).collect();
    let idf = |key: &str| rank::idf(notes, df_of.get(key).copied().unwrap_or(0));
    let high = |key: &str| {
        notes >= HIGH_DF_MIN_NOTES
            && f64::from(df_of.get(key).copied().unwrap_or(0)) > HIGH_DF_SHARE * f64::from(notes)
    };
    let all: Vec<PlanTerm> = terms
        .into_iter()
        .map(|term| {
            let key = tokens::stem(&term.joined);
            let part_keys: Vec<String> = if term.is_identifier() {
                term.parts.iter().map(|part| tokens::stem(part)).collect()
            } else {
                Vec::new()
            };
            PlanTerm {
                idf: idf(&key),
                part_idf: part_keys.iter().map(|key| idf(key)).fold(0.0, f64::max),
                term,
                key,
                part_keys,
            }
        })
        .collect();
    // A prompt drops words in more than a quarter of the notes: they would
    // let any note through the gate. A search keeps them; BM25 already
    // ranks them low, and a search for a common word should still answer.
    let terms: Vec<PlanTerm> = match mode {
        Mode::Inject => all.into_iter().filter(|term| !high(&term.key)).collect(),
        Mode::Tool | Mode::Agent => all,
    };
    let rare_anchors = query_anchors
        .iter()
        .filter(|anchor| !high(&anchor_key(anchor.kind, &anchor.value_lc())))
        .cloned()
        .collect();
    Ok(Plan {
        terms,
        anchors: query_anchors,
        rare_anchors,
        // A pasted log can hold thousands; the first ones are enough.
        trigrams: tokens::identifier_terms(text)
            .into_iter()
            .take(search::MAX_TERMS)
            .collect(),
    })
}

// ----- the three lists ----------------------------------------------------------

/// What every list query shares.
struct Lists<'a> {
    store: &'a MemoryStore,
    access: &'a Access,
    filter: &'a MemoryFilter,
    mode: Mode,
    /// Rows each list returns at most.
    cap: i64,
    now: DateTime<Utc>,
}

impl Lists<'_> {
    /// The SQL conditions every list shares: the caller's access, then the
    /// mode's filter.
    fn conditions(&self, builder: &mut QueryBuilder<'_, Sqlite>) {
        push_access(builder, self.access);
        match self.mode {
            Mode::Tool => push_filter(builder, self.filter),
            Mode::Agent => {
                push_filter(builder, self.filter);
                builder.push(" AND NOT ");
                builder.push(QUARANTINED_SQL);
            }
            Mode::Inject => {
                builder.push(
                    " AND m.status = 'active' AND m.valid_to IS NULL AND m.superseded_by IS NULL \
                     AND (m.expires_at IS NULL OR m.expires_at > ",
                );
                builder.push_bind(ts(self.now));
                builder.push(") AND NOT ");
                builder.push(OLDER_SIDE_SQL);
                builder.push(" AND NOT ");
                builder.push(QUARANTINED_SQL);
            }
        }
    }
}

struct Row0 {
    memory: Memory,
    hash: String,
}

async fn fetch(
    store: &MemoryStore,
    mut builder: QueryBuilder<'_, Sqlite>,
) -> Result<Vec<(Row0, sqlx::sqlite::SqliteRow)>, MemoryError> {
    let rows = builder
        .build()
        .fetch_all(store.pool())
        .await
        .map_err(store_error)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let (memory, hash) = row_to_memory(&row)?;
        out.push((Row0 { memory, hash }, row));
    }
    Ok(out)
}

/// A path anchor and the spellings it is matched under: as written, and
/// under the thread's directory when it is relative.
fn path_forms(value_lc: &str, cwd_rel: Option<&str>) -> Vec<String> {
    let value = value_lc.trim_start_matches("./").to_owned();
    let mut forms = vec![value.clone()];
    let relative = !value.starts_with(['/', '~', '\\']) && !value.split('/').any(|s| s == "..");
    if let Some(cwd) = cwd_rel
        .map(|cwd| cwd.trim_matches('/'))
        .filter(|cwd| !cwd.is_empty())
        && relative
    {
        forms.push(format!("{}/{value}", cwd.to_lowercase()));
    }
    forms
}

/// List A: notes sharing an anchor. Exact match on the lowercase value; a
/// path also matches when one is a `/`-suffix of the other.
async fn anchor_list(
    lists: &Lists<'_>,
    cwd_rel: Option<&str>,
    anchors: &[Anchor],
) -> Result<Vec<(Row0, Vec<String>)>, MemoryError> {
    if anchors.is_empty() {
        return Ok(Vec::new());
    }
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
        "SELECT {COLUMNS}, COUNT(DISTINCT a.kind || ' ' || a.value_lc) AS hits, \
         group_concat(a.kind || ' ' || a.value, char(31)) AS hit_values \
         FROM memory_anchors a JOIN memories m ON m.id = a.memory_id WHERE (0"
    ));
    for anchor in anchors {
        let value = anchor.value_lc();
        if anchor.kind == AnchorKind::Path {
            for form in path_forms(&value, cwd_rel) {
                builder.push(" OR (a.kind = 'path' AND (a.value_lc = ");
                builder.push_bind(form.clone());
                builder.push(" OR (length(a.value_lc) > length(");
                builder.push_bind(form.clone());
                builder.push(") AND substr(a.value_lc, length(a.value_lc) - length(");
                builder.push_bind(form.clone());
                builder.push(")) = '/' || ");
                builder.push_bind(form.clone());
                builder.push(") OR (length(");
                builder.push_bind(form.clone());
                builder.push(") > length(a.value_lc) AND substr(");
                builder.push_bind(form.clone());
                builder.push(", length(");
                builder.push_bind(form.clone());
                builder.push(") - length(a.value_lc)) = '/' || a.value_lc)))");
            }
        } else {
            builder.push(" OR (a.kind = ");
            builder.push_bind(anchor.kind.as_str());
            builder.push(" AND a.value_lc = ");
            builder.push_bind(value);
            builder.push(")");
        }
    }
    builder.push(")");
    lists.conditions(&mut builder);
    builder.push(" GROUP BY m.seq ORDER BY hits DESC, m.id ASC LIMIT ");
    builder.push_bind(lists.cap);
    let rows = fetch(lists.store, builder).await?;
    Ok(rows
        .into_iter()
        .map(|(found, row)| {
            let mut values: Vec<String> = row
                .get::<Option<String>, _>("hit_values")
                .unwrap_or_default()
                .split('\u{1f}')
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect();
            values.sort();
            values.dedup();
            (found, values)
        })
        .collect())
}

/// List W: BM25 over title 3, body 1, tags 0.5, search_text 1; every term
/// first, then any term for what that missed.
async fn word_list(
    lists: &Lists<'_>,
    terms: &[Term],
    limit: usize,
) -> Result<Vec<Row0>, MemoryError> {
    let mut out: Vec<Row0> = Vec::new();
    let mut seen: HashSet<MemoryId> = HashSet::new();
    let expressions = [
        search::and_expression(terms),
        (terms.len() > 1)
            .then(|| search::or_expression(terms))
            .flatten(),
    ];
    for expression in expressions.into_iter().flatten() {
        if out.len() >= limit {
            break;
        }
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
            "SELECT {COLUMNS}, bm25(memory_fts, 3.0, 1.0, 0.5, 1.0) AS score FROM memory_fts \
             JOIN memories m ON m.seq = memory_fts.rowid WHERE memory_fts MATCH "
        ));
        builder.push_bind(expression);
        lists.conditions(&mut builder);
        builder.push(" ORDER BY score ASC, m.id ASC LIMIT ");
        builder.push_bind(lists.cap);
        for (found, _) in fetch(lists.store, builder).await? {
            if seen.insert(found.memory.id.clone()) {
                out.push(found);
            }
        }
    }
    Ok(out)
}

/// List T: identifier-like terms as substrings of titles, identifier forms
/// and anchors.
async fn trigram_list(lists: &Lists<'_>, trigrams: &[String]) -> Result<Vec<Row0>, MemoryError> {
    let Some(expression) = search::trigram_expression(trigrams) else {
        return Ok(Vec::new());
    };
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM memory_fts_tri JOIN memories m ON m.seq = memory_fts_tri.rowid \
         WHERE memory_fts_tri MATCH "
    ));
    builder.push_bind(expression);
    lists.conditions(&mut builder);
    builder.push(" ORDER BY memory_fts_tri.rank, m.id ASC LIMIT ");
    builder.push_bind(lists.cap);
    Ok(fetch(lists.store, builder)
        .await?
        .into_iter()
        .map(|(found, _)| found)
        .collect())
}

// ----- fusion, the gate and the guard ---------------------------------------------

struct Candidate {
    memory: Memory,
    hash: String,
    base: f64,
    anchors: Vec<String>,
    score: f64,
}

fn signals(memory: &Memory) -> Signals {
    Signals {
        pinned: memory.pinned,
        by_person: memory.origin.is_from_person(),
        accepted: memory.accepted,
        scope: memory.scope.kind,
        updated_at: memory.updated_at,
        last_used_at: memory.last_used_at,
        external_ctx: memory.external_ctx,
        injected: memory.injected_count,
    }
}

/// What a note matched of the plan: the matched terms' display forms, the
/// summed IDF, and the best IDF among terms in its title.
struct Evidence {
    matched: Vec<String>,
    idf_sum: f64,
    title_idf: f64,
    /// The matched IDF over the query's mass.
    coverage: f64,
}

/// The IDF mass a note's matches are measured against: the sum of the
/// query's [`COVERAGE_TERMS`] highest IDFs.
fn query_mass(plan: &Plan) -> f64 {
    let mut idfs: Vec<f64> = plan.terms.iter().map(|term| term.idf).collect();
    idfs.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    idfs.iter().take(COVERAGE_TERMS).sum()
}

fn evidence(plan: &Plan, memory: &Memory) -> Evidence {
    let all = note_terms(&memory.title, &memory.body, &memory.tags.join(" "));
    let title = note_terms(&memory.title, "", "");
    let mut out = Evidence {
        matched: Vec::new(),
        idf_sum: 0.0,
        title_idf: 0.0,
        coverage: 0.0,
    };
    for term in &plan.terms {
        let hit = |set: &HashSet<String>| -> Option<f64> {
            if set.contains(&term.key) {
                Some(term.idf)
            } else if !term.part_keys.is_empty()
                && term.part_keys.iter().all(|part| set.contains(part))
            {
                Some(term.part_idf)
            } else {
                None
            }
        };
        if let Some(idf) = hit(&all) {
            out.matched.push(term.term.raw.clone());
            out.idf_sum += idf;
            if let Some(title_idf) = hit(&title) {
                out.title_idf = out.title_idf.max(title_idf);
            }
        }
    }
    let mass = query_mass(plan);
    out.coverage = if mass > 0.0 {
        (out.idf_sum / mass).min(1.0)
    } else {
        0.0
    };
    out
}

/// Whether the gate's evidence rule passes (DESIGN §3.5 step 5): an anchor
/// hit, or terms that cover half the query and are either two uncommon ones
/// or one rare title word.
fn qualifies(anchored: bool, evidence: &Evidence) -> bool {
    anchored
        || (evidence.coverage >= EVIDENCE_COVERAGE
            && ((evidence.matched.len() >= 2 && evidence.idf_sum >= EVIDENCE_TERMS_IDF)
                || evidence.title_idf >= EVIDENCE_TITLE_IDF))
}

/// Whether one of a note's matched anchors (`kind value`, as list A
/// reports them) matches a query anchor rare enough to be evidence, by the
/// same rules list A matched it.
fn rare_anchor_hit(plan: &Plan, cwd_rel: Option<&str>, matched: &[String]) -> bool {
    let suffix = |long: &str, short: &str| {
        long.len() > short.len()
            && long.ends_with(short)
            && long[..long.len() - short.len()].ends_with('/')
    };
    matched.iter().any(|hit| {
        let Some((kind, value)) = hit.split_once(' ') else {
            return false;
        };
        let value = value.to_lowercase();
        plan.rare_anchors.iter().any(|anchor| {
            if anchor.kind.as_str() != kind {
                return false;
            }
            if anchor.kind != AnchorKind::Path {
                return anchor.value_lc() == value;
            }
            path_forms(&anchor.value_lc(), cwd_rel)
                .iter()
                .any(|form| *form == value || suffix(&value, form) || suffix(form, &value))
        })
    })
}

/// What the missing-file guard found for one note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Files {
    /// Not checked: global, pinned, no root, or no eligible path.
    Unchecked,
    /// At least one named file is there.
    Present,
    /// Every eligible named file is gone.
    Missing,
}

/// DL-06: only unpinned project notes, only their repository-relative path
/// anchors, and a note is missing only when **all** of them are.
async fn check_files(memory: &Memory, anchors: &[Anchor], root: Option<&Path>) -> Files {
    let Some(root) = root else {
        return Files::Unchecked;
    };
    if memory.scope.kind != MemoryScopeKind::Project || memory.pinned {
        return Files::Unchecked;
    }
    let paths: Vec<std::path::PathBuf> = anchors
        .iter()
        .filter(|anchor| {
            anchor.kind == AnchorKind::Path && anchors::is_repo_relative(&anchor.value)
        })
        .map(|anchor| root.join(anchor.value.trim_start_matches("./")))
        .collect();
    if paths.is_empty() {
        return Files::Unchecked;
    }
    let present = tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .any(|path| std::fs::symlink_metadata(path).is_ok())
    })
    .await
    .unwrap_or(true);
    if present {
        Files::Present
    } else {
        Files::Missing
    }
}

/// Records what the guard found where it changed `files_missing_at`. Local
/// bookkeeping: it never syncs and does not move the content generation.
async fn record_files(
    store: &MemoryStore,
    changes: &[(MemoryId, Option<DateTime<Utc>>)],
) -> Result<(), MemoryError> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut tx = store.begin_write().await?;
    for (id, at) in changes {
        sqlx::query("UPDATE memories SET files_missing_at = ? WHERE id = ?")
            .bind(at.map(ts))
            .bind(id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
    }
    tx.commit_bookkeeping().await
}

/// Ranked retrieval (DESIGN §3.5). Inject mode returns the gated relevant
/// tier, at most [`RELEVANT_MAX_ITEMS`] and possibly none; Tool mode returns
/// up to `limit` hits the filter allows (Inject mode ignores the filter).
pub async fn retrieve(
    store: &MemoryStore,
    access: &Access,
    query: &QueryContext<'_>,
    filter: &MemoryFilter,
    limit: u32,
) -> Result<Vec<Ranked>, MemoryError> {
    if query.mode == Mode::Inject && query.text.trim_start().starts_with('/') {
        return Ok(Vec::new());
    }
    let plan = plan(store, access, query.text, query.mode).await?;
    if plan.terms.is_empty() && plan.anchors.is_empty() && plan.trigrams.is_empty() {
        return Ok(Vec::new());
    }
    let now = Utc::now();
    let limit = limit.max(1) as usize;
    let cap = i64::try_from((limit * 4).max(40)).unwrap_or(40);
    let terms: Vec<Term> = plan.terms.iter().map(|term| term.term.clone()).collect();
    let lists = Lists {
        store,
        access,
        filter,
        mode: query.mode,
        cap,
        now,
    };
    let anchor_rows = anchor_list(&lists, query.cwd_rel, &plan.anchors).await?;
    let word_rows = word_list(&lists, &terms, limit).await?;
    let trigram_rows = trigram_list(&lists, &plan.trigrams).await?;

    let mut candidates: HashMap<MemoryId, Candidate> = HashMap::new();
    let mut add = |row: Row0, weight: f64, rank: usize, anchors: Vec<String>| {
        let entry = candidates
            .entry(row.memory.id.clone())
            .or_insert_with(|| Candidate {
                memory: row.memory,
                hash: row.hash,
                base: 0.0,
                anchors: Vec::new(),
                score: 0.0,
            });
        entry.base += rank::rrf(weight, rank);
        entry.anchors.extend(anchors);
    };
    for (index, (row, hits)) in anchor_rows.into_iter().enumerate() {
        add(row, W_ANCHORS, index + 1, hits);
    }
    for (index, row) in word_rows.into_iter().enumerate() {
        add(row, W_WORDS, index + 1, Vec::new());
    }
    for (index, row) in trigram_rows.into_iter().enumerate() {
        add(row, W_TRIGRAMS, index + 1, Vec::new());
    }
    let mut ranked: Vec<Candidate> = candidates
        .into_values()
        .map(|mut candidate| {
            candidate.score = candidate.base * rank::prior(&signals(&candidate.memory), now);
            candidate
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    // Collapse: one note per content, and a superseded note gives way to
    // its replacement when both are here.
    let present: HashSet<MemoryId> = ranked.iter().map(|c| c.memory.id.clone()).collect();
    let mut hashes: HashSet<String> = HashSet::new();
    ranked.retain(|candidate| {
        let replaced = candidate
            .memory
            .superseded_by
            .as_ref()
            .is_some_and(|head| present.contains(head));
        !replaced && hashes.insert(candidate.hash.clone())
    });
    match query.mode {
        Mode::Tool | Mode::Agent => Ok(ranked
            .into_iter()
            .take(limit)
            .map(|candidate| {
                let found = evidence(&plan, &candidate.memory);
                Ranked {
                    memory: candidate.memory,
                    score: candidate.score,
                    matched: found.matched,
                    anchors: candidate.anchors,
                }
            })
            .collect()),
        Mode::Inject => gate(store, &plan, query, ranked).await,
    }
}

/// The injection gate (DESIGN §3.5 steps 4–6).
async fn gate(
    store: &MemoryStore,
    plan: &Plan,
    query: &QueryContext<'_>,
    ranked: Vec<Candidate>,
) -> Result<Vec<Ranked>, MemoryError> {
    let qualified: Vec<(Candidate, Evidence)> = ranked
        .into_iter()
        .filter_map(|candidate| {
            let found = evidence(plan, &candidate.memory);
            let anchored = rare_anchor_hit(plan, query.cwd_rel, &candidate.anchors);
            qualifies(anchored, &found).then_some((candidate, found))
        })
        .take(RELEVANT_MAX_ITEMS * 4)
        .collect();
    if qualified.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<MemoryId> = qualified.iter().map(|(c, _)| c.memory.id.clone()).collect();
    let stored = {
        let mut conn = store.pool().acquire().await.map_err(store_error)?;
        crate::backfill::anchors_of(&mut conn, &ids).await?
    };
    let empty = HashSet::new();
    let already = query.already.unwrap_or(&empty);
    let now = Utc::now();
    let mut changes: Vec<(MemoryId, Option<DateTime<Utc>>)> = Vec::new();
    let mut top: Option<f64> = None;
    let mut per_anchor_set: HashMap<Vec<(AnchorKind, String)>, usize> = HashMap::new();
    let mut out: Vec<Ranked> = Vec::new();
    for (candidate, found) in qualified {
        if out.len() >= RELEVANT_MAX_ITEMS {
            break;
        }
        let own = stored
            .get(&candidate.memory.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        match check_files(&candidate.memory, own, query.workspace_root).await {
            Files::Missing => {
                if candidate.memory.files_missing_at.is_none() {
                    changes.push((candidate.memory.id.clone(), Some(now)));
                }
                continue;
            }
            Files::Present if candidate.memory.files_missing_at.is_some() => {
                changes.push((candidate.memory.id.clone(), None));
            }
            _ => {}
        }
        let best = *top.get_or_insert(candidate.score);
        if candidate.score < RELATIVE_CUTOFF * best {
            break;
        }
        if already.contains(&(candidate.memory.id.clone(), candidate.memory.revision)) {
            continue;
        }
        let mut set: Vec<(AnchorKind, String)> = own
            .iter()
            .map(|anchor| (anchor.kind, anchor.value_lc()))
            .collect();
        set.sort();
        set.dedup();
        if !set.is_empty() {
            let count = per_anchor_set.entry(set).or_default();
            if *count >= SAME_ANCHORS_MAX {
                continue;
            }
            *count += 1;
        }
        out.push(Ranked {
            memory: candidate.memory,
            score: candidate.score,
            matched: found.matched,
            anchors: candidate.anchors,
        });
    }
    record_files(store, &changes).await?;
    Ok(out)
}

/// A Tool-mode search for `text` inside `access`.
pub async fn search(
    store: &MemoryStore,
    access: &Access,
    text: &str,
    filter: &MemoryFilter,
    limit: u32,
) -> Result<Vec<Ranked>, MemoryError> {
    retrieve(store, access, &QueryContext::tool(text), filter, limit).await
}

/// A model's search for `text` inside `access` ([`Mode::Agent`]): no
/// quarantined note is a hit.
pub async fn agent_search(
    store: &MemoryStore,
    access: &Access,
    text: &str,
    filter: &MemoryFilter,
    limit: u32,
) -> Result<Vec<Ranked>, MemoryError> {
    retrieve(store, access, &QueryContext::agent(text), filter, limit).await
}

// ----- the title index ---------------------------------------------------------

/// The title index (DL-24): up to 20 project notes of the access set's
/// project (and the projects merged into it) that are not core and not in
/// `exclude` (the notes the same block sends in full), most recently used
/// or changed first, cut to [`crate::budget::INDEX_MAX_TOKENS`] by their
/// delivered line. Prompt-independent. The one selector the bundle, Try a
/// prompt and the eval use; the bundle honours [`TITLE_INDEX_DEFAULT_ON`].
pub async fn title_index(
    store: &MemoryStore,
    access: &Access,
    exclude: &HashSet<MemoryId>,
) -> Result<Vec<Memory>, MemoryError> {
    // Only a checkout's own project has an index.
    let Access::Scoped(set) = access else {
        return Ok(Vec::new());
    };
    if set.project.is_none() {
        return Ok(Vec::new());
    }
    let max = crate::budget::INDEX_MAX_ITEMS;
    let wanted = u32::try_from(max.saturating_add(exclude.len())).unwrap_or(u32::MAX);
    let notes: Vec<Memory> = store
        .title_index_candidates(access, wanted)
        .await?
        .into_iter()
        .filter(|memory| !exclude.contains(&memory.id))
        .take(max)
        .collect();
    Ok(pack(notes, crate::budget::INDEX_MAX_TOKENS, |memory| {
        index_line_tokens(memory)
    }))
}

/// One title-index line as the bundle renders it.
pub fn index_line(memory: &Memory) -> String {
    format!(
        "[index {}] {}",
        render::escape(&memory.handle),
        render::escape(memory.title.trim())
    )
}

/// What one title-index line costs.
pub fn index_line_tokens(memory: &Memory) -> u32 {
    estimate_tokens(&format!("{}\n", index_line(memory)))
}

// ----- assembly ---------------------------------------------------------------

/// One memory chosen for a block.
#[derive(Clone, Debug)]
pub struct Chosen {
    /// The memory.
    pub memory: Memory,
    /// Its tier.
    pub tier: MemoryTier,
    /// What its entry costs.
    pub tokens: u32,
    /// Why it was picked.
    pub reasons: Vec<String>,
    /// Its rendered entry.
    pub entry: String,
}

/// A block and what went into it.
#[derive(Clone, Debug, Default)]
pub struct Assembly {
    /// The memories, core first.
    pub chosen: Vec<Chosen>,
    /// The rendered block, when anything was chosen.
    pub block: Option<String>,
}

/// Why a memory is in the core tier.
fn core_reasons(memory: &Memory) -> Vec<String> {
    let mut reasons = Vec::new();
    if memory.pinned {
        reasons.push("pinned".to_owned());
    }
    if memory.origin.is_from_person() {
        reasons.push("written by you".to_owned());
    } else if memory.accepted {
        reasons.push("accepted by you".to_owned());
    }
    reasons.push(scope_reason(memory.scope.kind));
    reasons
}

fn scope_reason(scope: MemoryScopeKind) -> String {
    format!(
        "scope: {}",
        match scope {
            MemoryScopeKind::Global => "personal",
            MemoryScopeKind::Project => "project",
            MemoryScopeKind::Thread => "thread",
            MemoryScopeKind::Machine => "machine",
        }
    )
}

/// Why a relevant note was picked.
fn relevant_reasons(hit: &Ranked) -> Vec<String> {
    let mut reasons: Vec<String> = hit
        .anchors
        .iter()
        .map(|anchor| format!("anchor: {anchor}"))
        .collect();
    if !hit.matched.is_empty() {
        reasons.push(format!("keyword: {}", hit.matched.join(", ")));
    }
    reasons.push(scope_reason(hit.memory.scope.kind));
    reasons
}

/// Picks and renders the memories for one delivery.
///
/// `already` holds the (memory, revision) pairs the session has received; a
/// memory there at the same revision is not sent again, and a memory that
/// changed since is. Core is packed project 55 % / global 45 % with spill
/// (ADR-241), relevant into its own budget, neither cutting a note in half,
/// and a memory is never in both tiers. A core note whose named files are
/// gone says it may be out of date; the newer side of an open conflict pair
/// names the other.
pub fn assemble(
    core: Vec<Memory>,
    relevant: Vec<Ranked>,
    already: &HashSet<(MemoryId, u32)>,
    core_budget: u32,
    relevant_budget: u32,
) -> Assembly {
    let fresh = |memory: &Memory| !already.contains(&(memory.id.clone(), memory.revision));
    let other_handle = |memory: &Memory| memory.conflicts_with.as_ref().map(crate::handles::handle);
    let core_items: Vec<Chosen> = core
        .into_iter()
        .filter(|memory| fresh(memory))
        .map(|memory| {
            let other = other_handle(&memory);
            let entry = render::entry_with(
                &memory,
                MemoryTier::Core,
                &render::EntryOptions {
                    may_be_out_of_date: memory.files_missing_at.is_some(),
                    conflicts_with: other.as_deref(),
                    ..render::EntryOptions::default()
                },
            );
            Chosen {
                tokens: estimate_tokens(&entry),
                reasons: core_reasons(&memory),
                tier: MemoryTier::Core,
                entry,
                memory,
            }
        })
        .collect();
    let core_items = pack_core(
        core_items,
        core_budget,
        |item| item.tokens,
        |item| item.memory.scope.kind == MemoryScopeKind::Project,
    );
    let picked: HashSet<MemoryId> = core_items
        .iter()
        .map(|item| item.memory.id.clone())
        .collect();
    let relevant_items: Vec<Chosen> = relevant
        .into_iter()
        .filter(|hit| !picked.contains(&hit.memory.id) && fresh(&hit.memory))
        // A relevant memory must have matched something, or it is noise.
        .filter(|hit| !hit.matched.is_empty() || !hit.anchors.is_empty())
        .map(|hit| {
            let why = hit.why();
            let other = other_handle(&hit.memory);
            let entry = render::entry_with(
                &hit.memory,
                MemoryTier::Relevant,
                &render::EntryOptions {
                    matched: Some(&why),
                    conflicts_with: other.as_deref(),
                    ..render::EntryOptions::default()
                },
            );
            Chosen {
                tokens: estimate_tokens(&entry),
                reasons: relevant_reasons(&hit),
                tier: MemoryTier::Relevant,
                entry,
                memory: hit.memory,
            }
        })
        .collect();
    let relevant_items = pack(relevant_items, relevant_budget, |item| item.tokens);
    let mut chosen = core_items;
    chosen.extend(relevant_items);
    let entries: Vec<String> = chosen.iter().map(|item| item.entry.clone()).collect();
    Assembly {
        block: render::block(&entries),
        chosen,
    }
}

#[cfg(test)]
mod tests;
