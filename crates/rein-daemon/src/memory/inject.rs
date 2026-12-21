//! The seam between turns and memory (ADR-087, ADR-243).
//!
//! The thread manager asks a [`MemoryContextSource`] for memory right before
//! a plain prompt is claimed for delivery. Memory never travels in a channel
//! that freezes (Claude's appended system prompt, Codex developer
//! instructions): every harness gets it in the turn itself, as the memory
//! slots of the bundle (`threads/bundle.rs`). The manager enforces the
//! deadline: a source that answers late or not at all leaves the turn exactly
//! as it was. Nothing on this path calls a model.
//!
//! One [`PreparedMemory`] holds every memory slot of one prompt: the
//! `<rein_memory_update>` withdrawals, the core tier, the title index and the
//! relevant tier. It is re-checked as one unit right before the write, and
//! recorded only once the harness took it: a check that fails sends none of
//! them (DESIGN DL-50).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rein_core::secrets::LiveSecrets;
use rein_memory::budget::{estimate_tokens, pack};
use rein_memory::project::ProjectIdentity;
use rein_memory::render;
use rein_memory::retrieve::Assembly;
use rein_memory::withdraw::{self, Change};
use rein_memory::{Access, MemoryError, MemoryStore};

use rein_protocol::{HarnessKind, MemoryDelivery, MemoryId, MemoryTier, ThreadId, TurnId};

/// How long a turn waits for memory before it goes without.
pub const MEMORY_DEADLINE: Duration = Duration::from_millis(150);

/// At most this many notes in the title index (DESIGN DL-24).
pub const TITLE_INDEX_MAX: u32 = 20;
/// The title index's token budget (DESIGN DL-24).
pub const TITLE_INDEX_TOKENS: u32 = 300;

/// What a turn about to be delivered looks like to memory.
#[derive(Clone, Debug)]
pub struct MemoryContextRequest {
    /// The thread.
    pub thread_id: ThreadId,
    /// Its parent, for a subagent.
    pub parent_thread_id: Option<ThreadId>,
    /// Its workspace.
    pub workspace_path: String,
    /// The harness that will receive the block.
    pub harness: HarnessKind,
    /// The session generation the block is for.
    pub generation: u64,
    /// Thread id, daemon boot, session generation and compaction epoch: a
    /// fresh session, a switch, a rewind, a restart or a compaction all make
    /// a new key, so the core tier and the title index are sent again.
    pub session_key: String,
    /// The person's prompt, for keyword retrieval.
    pub prompt: String,
    /// The model's context window, when the harness reported one.
    pub context_window: Option<u64>,
    /// When the thread's current provider conversation started, so
    /// withdrawals cover only what it was shown. `None` for a thread from
    /// before ADR-243: everything it was ever shown counts.
    pub since: Option<DateTime<Utc>>,
}

/// One memory in a prepared block.
#[derive(Clone, Debug)]
pub struct PreparedEntry {
    /// The memory.
    pub memory_id: MemoryId,
    /// The revision rendered (0 for a withdrawal line).
    pub revision: u32,
    /// Its tier.
    pub tier: MemoryTier,
    /// Its estimated tokens.
    pub tokens: u32,
    /// Why it was picked (for an update line: `withdrawn` or `replaced`).
    pub reasons: Vec<String>,
}

/// The rendered memory slots of one prompt, each with its framing sentence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemorySlots {
    /// `<rein_memory_update>`: notes withdrawn or replaced since the
    /// conversation was shown them.
    pub update: Option<String>,
    /// `<rein_memory tier="core">`.
    pub core: Option<String>,
    /// `<rein_memory tier="index">`: titles of other project notes.
    pub index: Option<String>,
    /// `<rein_memory tier="relevant">`: notes that match this prompt. It goes
    /// after the handoff, right before the person's text.
    pub relevant: Option<String>,
}

impl MemorySlots {
    /// Whether no slot has anything.
    pub fn is_empty(&self) -> bool {
        self.update.is_none()
            && self.core.is_none()
            && self.index.is_none()
            && self.relevant.is_none()
    }
}

/// A rendered block ready to deliver.
#[derive(Clone, Debug)]
pub struct PreparedMemory {
    /// The thread.
    pub thread_id: ThreadId,
    /// The session key it was prepared for.
    pub session_key: String,
    /// The session generation it was prepared for.
    pub generation: u64,
    /// The memory settings epoch it was read under: a settings change
    /// (Labs off, retrieval off, budgets) moves it on.
    pub settings_epoch: u64,
    /// The store generation it was read under. Every committed write to
    /// `memory.db` that can change a block (a delete, an archive, an edit, a
    /// thread or project switch, retention, an agent's write) moves it on.
    /// A block read under an older epoch or generation is not sent.
    pub store_generation: u64,
    /// The project it was read for, with what git said about the workspace
    /// then: git answering differently at the pre-send check (the checkout
    /// replaced, a nearer repository, `HEAD` moved) means the block is not
    /// sent.
    pub project: Arc<ProjectIdentity>,
    /// The memory slots.
    pub slots: MemorySlots,
    /// How it will be delivered.
    pub delivery: MemoryDelivery,
    /// What went into it.
    pub entries: Vec<PreparedEntry>,
    /// It is the session key's initial bundle (core and the title index
    /// were packed for it): once delivered, later prompts of the key carry
    /// neither.
    pub bundle: bool,
}

/// Hands memory to turns.
#[async_trait::async_trait]
pub trait MemoryContextSource: Send + Sync {
    /// How long a turn waits for memory, and how long a pre-send check
    /// waits for git: [`MEMORY_DEADLINE`] in production.
    fn budget(&self) -> Duration {
        MEMORY_DEADLINE
    }

    /// Starts resolving a workspace's project identity off the turn path.
    fn warm(&self, workspace_path: &str);

    /// The memory slots of one plain prompt: withdrawals the conversation is
    /// owed, the core tier and title index on the session key's initial
    /// bundle only, then notes that match the prompt.
    async fn prompt_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory>;

    /// Whether a prepared block may still be sent, checked at the moment
    /// it is handed to the harness: memory is on, nothing that decides who
    /// gets memory changed since it was read, and git, asked again, still
    /// describes the checkout its project was resolved from. Bounded by its
    /// own [`MEMORY_DEADLINE`]; a check that cannot finish answers `false`.
    async fn still_valid(&self, prepared: &PreparedMemory) -> bool;

    /// The in-memory half of [`Self::still_valid`], with no await and no
    /// git: memory is on and the settings epoch and store generation are
    /// the ones the block was read under. Called immediately before a write,
    /// after every check that awaited.
    fn still_fresh(&self, prepared: &PreparedMemory) -> bool;

    /// Records a block the harness took. Called only after the write
    /// succeeded, so the audit and the session's dedupe set never claim a
    /// delivery that did not happen.
    fn delivered(&self, prepared: PreparedMemory, turn_id: Option<TurnId>);

    /// Counts a retrieval that missed [`MEMORY_DEADLINE`].
    fn note_timeout(&self);

    /// Whether memory reaches `thread_id`'s agent at all: memory on, the
    /// thread not turned off, its project known and neither it, a project
    /// merged into it nor the checkout's own folder key excluded (ADR-247).
    /// The same check the memory tools and retrieval make; the memory nudge
    /// asks it before it is sent (ADR-246). Fails closed.
    async fn reaches_thread(&self, thread_id: &ThreadId) -> bool {
        let _ = thread_id;
        false
    }

    /// A native fork of `from` was made as `to`, continuing `from`'s
    /// provider conversation through `turns` (the source's turns up to and
    /// including the fork point): `to` inherits what that conversation was
    /// shown in those turns since `since`, so withdrawals and Start them
    /// fresh reach it (ADR-243). Membership is each delivery's own turn;
    /// a delivery recorded without one counts when it is no later than
    /// `untagged_until`. Deliveries of `from` still being recorded are
    /// waited for first (final council B7).
    ///
    /// Answers whether the copy is complete: `false` when a delivery of
    /// `from` was still being recorded at the deadline or the copy failed.
    /// The copy is idempotent, so the caller keeps its durable marker and
    /// runs it again (council B7 round 3).
    async fn inherit_deliveries(
        &self,
        from: &ThreadId,
        to: &ThreadId,
        since: Option<DateTime<Utc>>,
        turns: &[TurnId],
        untagged_until: DateTime<Utc>,
    ) -> bool {
        let _ = (from, to, since, turns, untagged_until);
        true
    }

    /// Whether Claude Code sessions rein starts run without Claude's own
    /// auto-memory, because the person chose rein memory instead
    /// (DESIGN DL-20): the spawn then sets
    /// [`rein_harness::ENV_DISABLE_AUTO_MEMORY`].
    fn replaces_claude_auto_memory(&self) -> bool {
        false
    }
}

/// One tier's block: `<rein_memory tier="…">`, P1's framing sentence, then
/// the already escaped entries.
pub fn tier_block(tier: MemoryTier, entries: &[String]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut out = format!(
        "<rein_memory tier=\"{}\">\n{}\n",
        tier.as_str(),
        render::PREAMBLE
    );
    for entry in entries {
        out.push_str(entry);
        out.push('\n');
    }
    out.push_str(render::CLOSE);
    Some(out)
}

/// What [`finish`] reads besides the store.
pub struct FinishInput<'a> {
    /// The turn's request.
    pub request: &'a MemoryContextRequest,
    /// What it may read.
    pub access: &'a Access,
    /// Core and relevant notes, picked and packed.
    pub assembly: Assembly,
    /// The (memory, revision) pairs this session key already received in
    /// full (revision 0: a withdrawal line); a title shown in the index is
    /// not one.
    pub already: &'a HashSet<(MemoryId, u32)>,
    /// This is the session key's initial bundle: the title index goes
    /// (core is already in `assembly` only then).
    pub bundle: bool,
    /// Live secret values: a note holding one is never repeated.
    pub live: &'a dyn LiveSecrets,
}

/// The rendered slots and what went into them.
pub type Finished = (MemorySlots, Vec<PreparedEntry>);

/// Turns the picked notes into the memory slots of one prompt: the
/// withdrawals the conversation is owed, the core tier and the title index
/// on the session key's initial bundle, and the relevant tier.
///
/// A note both owed a replacement and picked again goes as the replacement
/// line only; a note owed a withdrawal but picked again (it is relevant
/// now) goes as the note, and its line waits. `None` when nothing is left.
pub async fn finish(
    store: &MemoryStore,
    input: FinishInput<'_>,
) -> Result<Option<Finished>, MemoryError> {
    let FinishInput {
        request,
        access,
        assembly,
        already,
        bundle: first_of_session,
        live,
    } = input;
    let owed: Vec<withdraw::Withdrawal> = withdraw::pending(store, &request.thread_id, request.since, access, live)
            .await?
            .into_iter()
            // Already sent in this session key, before its row was written.
            .filter(|line| {
                !already.contains(&(line.memory_id.clone(), line.recorded_revision()))
            })
            .collect();
    let replaced: HashSet<MemoryId> = owed
        .iter()
        .filter(|line| matches!(line.change, Change::Replaced { .. }))
        .map(|line| line.memory_id.clone())
        .collect();
    let chosen: Vec<_> = assembly
        .chosen
        .into_iter()
        .filter(|item| !replaced.contains(&item.memory.id))
        .collect();
    let picked: HashSet<MemoryId> = chosen.iter().map(|item| item.memory.id.clone()).collect();
    let lines: Vec<withdraw::Withdrawal> = owed
        .into_iter()
        .filter(|line| replaced.contains(&line.memory_id) || !picked.contains(&line.memory_id))
        .collect();

    let mut entries = Vec::new();
    let mut slots = MemorySlots::default();
    // The update block shows at most `UPDATE_MAX_LINES`; only those are
    // recorded, so the rest are still owed on the next prompt.
    let texts: Vec<String> = lines.iter().map(withdraw::Withdrawal::line).collect();
    slots.update = render::update_block(&texts);
    for (line, text) in lines.iter().zip(&texts).take(render::UPDATE_MAX_LINES) {
        entries.push(PreparedEntry {
            memory_id: line.memory_id.clone(),
            revision: line.recorded_revision(),
            tier: MemoryTier::Update,
            tokens: estimate_tokens(text),
            reasons: vec![line.reason().to_owned()],
        });
    }

    let (core, relevant): (Vec<_>, Vec<_>) = chosen
        .into_iter()
        .partition(|item| item.tier == MemoryTier::Core);
    slots.core = tier_block(
        MemoryTier::Core,
        &core
            .iter()
            .map(|item| item.entry.clone())
            .collect::<Vec<_>>(),
    );
    for item in &core {
        entries.push(PreparedEntry {
            memory_id: item.memory.id.clone(),
            revision: item.memory.revision,
            tier: MemoryTier::Core,
            tokens: item.tokens,
            reasons: item.reasons.clone(),
        });
    }

    if first_of_session && rein_memory::retrieve::TITLE_INDEX_DEFAULT_ON {
        let mut exclude = picked.clone();
        exclude.extend(replaced.iter().cloned());
        // The one selector Try a prompt and the eval measure (DL-24).
        let titles: Vec<(MemoryId, u32, String)> = rein_memory::retrieve::title_index(store, access, &exclude)
                .await?
                .into_iter()
                .take(TITLE_INDEX_MAX as usize)
                // The whole note, not just the title: a handle and title
                // of a note whose body holds a live value are not sent
                // either (ADR-240).
                .filter(|memory| !rein_memory::secrets::memory_holds_secret(memory, live))
                .map(|memory| {
                    let line = rein_memory::retrieve::index_line(&memory);
                    (memory.id, memory.revision, line)
                })
                .collect();
        let titles = pack(titles, TITLE_INDEX_TOKENS, |(_, _, line)| {
            estimate_tokens(line)
        });
        slots.index = tier_block(
            MemoryTier::Index,
            &titles
                .iter()
                .map(|(_, _, line)| line.clone())
                .collect::<Vec<_>>(),
        );
        for (memory_id, revision, line) in titles {
            entries.push(PreparedEntry {
                memory_id,
                revision,
                tier: MemoryTier::Index,
                tokens: estimate_tokens(&line),
                reasons: vec!["title index".to_owned()],
            });
        }
    }

    slots.relevant = tier_block(
        MemoryTier::Relevant,
        &relevant
            .iter()
            .map(|item| item.entry.clone())
            .collect::<Vec<_>>(),
    );
    for item in &relevant {
        entries.push(PreparedEntry {
            memory_id: item.memory.id.clone(),
            revision: item.memory.revision,
            tier: MemoryTier::Relevant,
            tokens: item.tokens,
            reasons: item.reasons.clone(),
        });
    }
    Ok((!slots.is_empty()).then_some((slots, entries)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tier_block_opens_with_p1s_framing_sentence() {
        assert!(tier_block(MemoryTier::Core, &[]).is_none());
        for tier in [MemoryTier::Core, MemoryTier::Index, MemoryTier::Relevant] {
            let block = tier_block(tier, &["[core m1] x".to_owned()]).unwrap();
            assert!(
                block.starts_with(&format!(
                    "<rein_memory tier=\"{}\">\n{}\n",
                    tier.as_str(),
                    render::PREAMBLE
                )),
                "{block}"
            );
            assert!(block.ends_with("</rein_memory>"));
        }
    }
}
