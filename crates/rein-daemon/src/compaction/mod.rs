//! Compaction records, the deterministic checkpoint and its re-insertion
//! (ADR-245, DESIGN §5).
//!
//! Every compaction of a thread's conversation leaves a journaled
//! [`CompactionRecord`]: one the harness did in place (Claude Code's
//! `compact_boundary`, Codex's `contextCompaction` item, OpenCode's
//! `session.compaction.*`) and one rein did by starting a fresh session
//! (ADR-177 overflow, a switch, a fork or rewind without a native copy, a
//! move, an import, or Compact now on an agent with no compaction of its
//! own). The record carries a [`rein_protocol::Checkpoint`] built from the
//! journal and git alone ([`checkpoint`]), and the harness's own summary when
//! it showed one.
//!
//! With Settings → Labs → **Compaction checkpoints** on, the next plain
//! message after a compaction carries the checkpoint ([`render`]): a delta
//! of what the native summary left out, or the full checkpoint when no
//! summary was visible; and a rein fresh session gets the full checkpoint
//! ahead of its verbatim history. Records, the timeline row and Compact now
//! do not depend on the switch.

pub mod checkpoint;
pub mod mask;
pub mod render;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rein_protocol::{
    CheckpointPr, CheckpointWorkflow, CompactionRecord, CompactionSettings, CompactionTrigger,
    ForgePrState, ThreadPullRequestBrief,
};

/// How long git may take for the checkpoint's view of the checkout. A slow
/// git leaves the workflow empty; it never holds a compaction.
const GIT_WAIT: Duration = Duration::from_secs(2);

/// How long a harness's own `/compact` may take after a context refusal
/// before the turn falls back to a fresh session (DESIGN §5.1, ADR-245).
pub const OVERFLOW_COMPACT_DEADLINE: Duration = Duration::from_secs(120);

/// A new record id: `cp_<uuid7>`.
pub fn new_id() -> String {
    format!("cp_{}", uuid::Uuid::now_v7().simple())
}

/// What one thread knows about its compactions while it is loaded.
///
/// Records themselves are journal events; this only holds what the next
/// message needs. A checkpoint still owed after a native compaction is also
/// named on the thread row (`InstructionDelivery::checkpoint_owed`), so a
/// daemon restart reads it back from the journal; a rein fresh session
/// rebuilds its checkpoint from the journal whenever it is owed.
#[derive(Clone, Debug, Default)]
pub struct ThreadCompaction {
    /// The harness compaction running now.
    pub running: Option<CompactionRecord>,
    /// The latest finished harness compaction whose checkpoint the next plain
    /// message still owes (Labs on).
    pub owed: Option<CompactionRecord>,
    /// The latest record id this thread wrote since it was loaded, for the
    /// next one's `supersedes`.
    pub last_id: Option<String>,
    /// The running compaction's own context report already marked the
    /// conversation compacted (Claude reports both), so its end does not
    /// do it twice.
    pub cut: bool,
    /// What started the fresh session about to begin, when its own state
    /// does not say: Compact now on a harness without a compaction of its
    /// own, or a conversation the harness lost (ADR-245).
    pub pending_trigger: Option<CompactionTrigger>,
    /// The rein compaction prepared for the fresh session about to start,
    /// with its rendered checkpoint when it goes in the message. Kept until
    /// the message that carries it is accepted, so a retried delivery does
    /// not record it twice.
    pub fresh: Option<FreshCompaction>,
    /// The harness's own `/compact`, asked for after the provider refused a
    /// turn's prompt as too long (Claude Code), still running.
    pub overflow: Option<OverflowCompact>,
    /// The latest record that cut the conversation (a completed harness
    /// compaction, or a rein fresh session): what the memory nudge's epoch
    /// moves with. A failed or stopped attempt cuts nothing.
    pub last_cut: Option<String>,
    /// The checkpoint being built in the background for a completed harness
    /// compaction: its record id, and a gate the builder holds until it is
    /// done, so the next plain message can wait for it.
    pub building: Option<(String, Arc<tokio::sync::Mutex<()>>)>,
    /// The record whose checkpoint was last journaled, so a build the next
    /// message did itself and the background one record it once.
    pub published: Option<String>,
    /// Bumped by every rewind: a checkpoint built before one describes a
    /// conversation that is gone, and is not published.
    pub rewinds: u64,
    /// The turn the live session last reported a compaction in: an
    /// advertised `/compact` turn on an ACP agent that reported none is
    /// recorded by rein when it ends.
    pub reported_turn: Option<rein_protocol::TurnId>,
}

/// A native compaction rein asked for because a prompt did not fit: the
/// refused turn waits for it, then goes again on the same session; a failure,
/// a Stop or [`OVERFLOW_COMPACT_DEADLINE`] ends it in the ADR-177 fresh
/// session instead.
#[derive(Clone, Debug)]
pub struct OverflowCompact {
    /// The refused turn.
    pub turn_id: rein_protocol::TurnId,
    /// The session generation the `/compact` went to.
    pub generation: u64,
    /// The provider's refusal, for the failure a fallback cannot recover.
    pub message: String,
    /// The harness reported the compaction completed.
    pub compacted: bool,
}

/// A rein compaction waiting for its fresh session's first message.
#[derive(Clone, Debug)]
pub struct FreshCompaction {
    /// The record, completed, with its checkpoint.
    pub record: CompactionRecord,
    /// The full checkpoint block, when the switch is on and there is
    /// something to say.
    pub block: Option<String>,
    /// Already in the journal (Compact now records it at once); otherwise it
    /// is recorded when its message is accepted.
    pub announced: bool,
}

impl ThreadCompaction {
    /// The bytes a handoff leaves for the checkpoint that goes ahead of it.
    pub fn handoff_reserve(&self) -> usize {
        self.fresh
            .as_ref()
            .and_then(|fresh| fresh.block.as_ref())
            .map_or(0, String::len)
    }

    /// The conversation was replaced: a checkpoint owed to the old one is
    /// moot (the fresh session gets its own).
    pub fn conversation_replaced(&mut self) {
        self.owed = None;
        self.building = None;
        self.running = None;
        self.overflow = None;
        self.cut = false;
    }

    /// The conversation was rewound: a checkpoint owed or being built
    /// describes turns that are gone.
    pub fn rewound(&mut self) {
        self.owed = None;
        self.building = None;
        self.fresh = None;
        self.rewinds = self.rewinds.wrapping_add(1);
    }
}

/// The trigger a harness compaction gets: the harness's own word, or
/// `manual` when the turn it runs in is a `/compact` of the person's.
pub fn harness_trigger(reported: CompactionTrigger, turn_text: Option<&str>) -> CompactionTrigger {
    if reported == CompactionTrigger::Auto
        && turn_text.is_some_and(|text| rein_harness::compact_command(text).is_some())
    {
        CompactionTrigger::Manual
    } else {
        reported
    }
}

/// The linked pull request as the checkpoint names it.
pub fn checkpoint_pr(brief: Option<&ThreadPullRequestBrief>) -> Option<CheckpointPr> {
    brief.map(|brief| CheckpointPr {
        number: brief.number,
        state: brief.state.map(|state| {
            match state {
                ForgePrState::Open => "open",
                ForgePrState::Draft => "draft",
                ForgePrState::Merged => "merged",
                ForgePrState::Closed => "closed",
            }
            .to_owned()
        }),
    })
}

/// The checkout as git sees it: branch, short head and whether anything is
/// uncommitted. The three questions run at once under one [`GIT_WAIT`]
/// deadline; whatever git has not answered by then stays empty.
pub async fn workflow(workspace: &str, pr: Option<CheckpointPr>) -> CheckpointWorkflow {
    let dir = Path::new(workspace);
    let deadline = tokio::time::Instant::now() + GIT_WAIT;
    let (branch, head, status) = tokio::join!(
        git(dir, &["symbolic-ref", "--quiet", "HEAD"], deadline),
        git(dir, &["rev-parse", "--short", "HEAD"], deadline),
        git(
            dir,
            &["status", "--porcelain", "--untracked-files=no"],
            deadline
        ),
    );
    CheckpointWorkflow {
        branch: branch.and_then(|head| crate::worktrees::git::branch_of_ref(&head)),
        head,
        dirty: status.is_some_and(|status| !status.is_empty()),
        pr,
    }
}

async fn git(dir: &Path, args: &[&str], deadline: tokio::time::Instant) -> Option<String> {
    let folder = dir.to_path_buf();
    let command = tokio::task::spawn_blocking(move || crate::worktrees::git::read_command(&folder));
    let command = tokio::time::timeout_at(deadline, command)
        .await
        .ok()?
        .ok()?;
    let mut command = tokio::process::Command::from(command);
    command
        .args(args)
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout_at(deadline, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty() || args.first() == Some(&"status")).then_some(text)
}

/// This machine's Labs switch for compaction checkpoints, kept in
/// `<data_dir>/compaction-settings.json`.
pub struct CompactionSettingsStore {
    path: PathBuf,
    value: Arc<RwLock<CompactionSettings>>,
}

impl CompactionSettingsStore {
    /// Opens the store. An unreadable file falls back to the defaults (off)
    /// with a warning: a bad preference never stops the daemon.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("compaction-settings.json");
        let value = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "ignoring unreadable compaction settings");
                CompactionSettings::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                CompactionSettings::default()
            }
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read compaction settings");
                CompactionSettings::default()
            }
        };
        Self {
            path,
            value: Arc::new(RwLock::new(value)),
        }
    }

    /// An in-memory store for tests and embedders.
    pub fn in_memory() -> Self {
        Self {
            path: PathBuf::new(),
            value: Arc::new(RwLock::new(CompactionSettings::default())),
        }
    }

    /// The current settings.
    pub fn get(&self) -> CompactionSettings {
        *self.value.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Saves the switch, returning what was saved.
    pub fn set_checkpoints(&self, enabled: bool) -> Result<CompactionSettings, String> {
        let settings = CompactionSettings {
            checkpoints: enabled,
        };
        if !self.path.as_os_str().is_empty() {
            let bytes = serde_json::to_vec_pretty(&settings)
                .map_err(|error| format!("could not encode compaction settings: {error}"))?;
            crate::rewind::write_atomic(&self.path, &bytes)?;
        }
        *self.value.write().unwrap_or_else(|e| e.into_inner()) = settings;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_prefixed_and_unique() {
        let a = new_id();
        assert!(a.starts_with("cp_") && a.len() > 10);
        assert_ne!(a, new_id());
    }

    #[test]
    fn a_compact_turn_makes_an_unnamed_trigger_manual() {
        assert_eq!(
            harness_trigger(CompactionTrigger::Auto, Some("/compact keep the plan")),
            CompactionTrigger::Manual
        );
        assert_eq!(
            harness_trigger(CompactionTrigger::Auto, Some("compact this")),
            CompactionTrigger::Auto
        );
        assert_eq!(
            harness_trigger(CompactionTrigger::Manual, None),
            CompactionTrigger::Manual
        );
    }

    #[test]
    fn the_switch_is_off_by_default_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = CompactionSettingsStore::open(dir.path());
        assert!(!store.get().checkpoints);
        store.set_checkpoints(true).unwrap();
        assert!(CompactionSettingsStore::open(dir.path()).get().checkpoints);
    }

    #[test]
    fn a_fresh_compaction_reserves_its_block_in_the_handoff() {
        let mut state = ThreadCompaction::default();
        assert_eq!(state.handoff_reserve(), 0);
        state.fresh = Some(FreshCompaction {
            record: CompactionRecord {
                id: new_id(),
                thread_id: rein_protocol::ThreadId::new("th"),
                supersedes: None,
                owner: rein_protocol::CompactionOwner::Rein,
                harness: rein_protocol::HarnessKind::Codex,
                trigger: CompactionTrigger::Overflow,
                status: rein_protocol::CompactionStatus::Completed,
                turn_id: None,
                pre_tokens: None,
                post_tokens: None,
                covers: None,
                native_summary: None,
                checkpoint: None,
                error: None,
                started_at: chrono::Utc::now(),
                ended_at: None,
            },
            block: Some("x".repeat(40)),
            announced: false,
        });
        assert_eq!(state.handoff_reserve(), 40);
    }
}
