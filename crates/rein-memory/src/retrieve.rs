//! Ranked keyword retrieval and context assembly.

use std::collections::HashSet;

use chrono::Utc;
use rein_protocol::{Memory, MemoryFilter, MemoryId, MemoryScopeKind, MemoryTier};

use crate::MemoryError;
use crate::budget::{estimate_tokens, pack};
use crate::rank::{Signals, score};
use crate::render;
use crate::search::{FtsQuery, build_query, matched_terms};
use crate::store::{Access, MemoryStore};

/// One search hit.
#[derive(Clone, Debug)]
pub struct Ranked {
    /// The memory.
    pub memory: Memory,
    /// Its final score.
    pub score: f64,
    /// The query words it matched.
    pub matched: Vec<String>,
}

fn signals(memory: &Memory) -> Signals {
    Signals {
        pinned: memory.pinned,
        importance: memory.importance,
        priority: memory.priority,
        verification: memory.verification,
        scope: memory.scope.kind,
        updated_at: memory.updated_at,
        useful: memory.useful_count,
        not_useful: memory.not_useful_count,
        injected: memory.injected_count,
    }
}

/// Searches `text` inside `access`, ranked by [`crate::rank::score`],
/// deduplicated by content.
pub async fn search(
    store: &MemoryStore,
    access: &Access,
    text: &str,
    filter: &MemoryFilter,
    limit: u32,
) -> Result<Vec<Ranked>, MemoryError> {
    let Some(query) = build_query(text) else {
        return Ok(Vec::new());
    };
    search_query(store, access, &query, filter, limit).await
}

/// [`search`] with an already-built query.
pub async fn search_query(
    store: &MemoryStore,
    access: &Access,
    query: &FtsQuery,
    filter: &MemoryFilter,
    limit: u32,
) -> Result<Vec<Ranked>, MemoryError> {
    let candidates = store
        .keyword_candidates(access, query, filter, limit.saturating_mul(4).max(20))
        .await?;
    let now = Utc::now();
    let mut seen: HashSet<String> = HashSet::new();
    let mut ranked: Vec<Ranked> = Vec::with_capacity(candidates.len());
    for (position, (memory, hash)) in candidates.into_iter().enumerate() {
        if !seen.insert(hash) {
            continue;
        }
        let matched = matched_terms(
            query,
            &format!("{} {} {}", memory.title, memory.body, memory.tags.join(" ")),
        );
        ranked.push(Ranked {
            score: score(position, &signals(&memory), now),
            memory,
            matched,
        });
    }
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    ranked.truncate(limit as usize);
    Ok(ranked)
}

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

/// Picks and renders the memories for one delivery.
///
/// `already` holds the (memory, revision) pairs the session has received; a
/// memory there at the same revision is not sent again, and a memory that
/// changed since is. Each tier is packed into its own budget without cutting
/// a note in half, and a memory is never in both tiers.
pub fn assemble(
    core: Vec<Memory>,
    relevant: Vec<Ranked>,
    already: &HashSet<(MemoryId, u32)>,
    core_budget: u32,
    relevant_budget: u32,
) -> Assembly {
    let fresh = |memory: &Memory| !already.contains(&(memory.id.clone(), memory.revision));
    let mut picked: HashSet<MemoryId> = HashSet::new();
    let core_items: Vec<Chosen> = core
        .into_iter()
        .filter(|memory| fresh(memory))
        .map(|memory| {
            let entry = render::entry(&memory, MemoryTier::Core);
            Chosen {
                tokens: estimate_tokens(&entry),
                reasons: core_reasons(&memory),
                tier: MemoryTier::Core,
                entry,
                memory,
            }
        })
        .collect();
    let core_items = pack(core_items, core_budget, |item| item.tokens);
    for item in &core_items {
        picked.insert(item.memory.id.clone());
    }
    let relevant_items: Vec<Chosen> = relevant
        .into_iter()
        .filter(|hit| !picked.contains(&hit.memory.id) && fresh(&hit.memory))
        // A relevant memory must have matched something, or it is noise.
        .filter(|hit| !hit.matched.is_empty())
        .map(|hit| {
            let entry = render::entry(&hit.memory, MemoryTier::Relevant);
            let mut reasons = vec![format!("keyword: {}", hit.matched.join(", "))];
            reasons.push(scope_reason(hit.memory.scope.kind));
            Chosen {
                tokens: estimate_tokens(&entry),
                reasons,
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
