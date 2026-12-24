//! Compaction records and checkpoints (ADR-245, DESIGN §5.2).
//!
//! Every compaction of a thread's conversation, whether the harness did it
//! in place (Claude Code `/compact` or its automatic compaction, Codex
//! `contextCompaction`, OpenCode's summary) or rein started a fresh session
//! (ADR-177 overflow, a switch, Compact now on an agent without `/compact`),
//! leaves one [`CompactionRecord`] in the thread's journal. The record carries
//! a deterministic [`Checkpoint`] of what compaction tends to lose, built from
//! the journal and git with no model, and the harness's own summary when the
//! harness shows one. Records are local to the computer that ran the thread
//! and never synced.
//!
//! Two journal events carry them: [`crate::Event::CompactionRecorded`] when a
//! compaction starts (or, for one rein observed only once it was over, when
//! it is first seen) and [`crate::Event::CompactionUpdated`] for every later
//! change. Each carries the whole record, which replaces the one with the
//! same id.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{ThreadId, TurnId};

/// The checkpoint schema this build writes.
pub const CHECKPOINT_SCHEMA: u32 = 1;

/// The longest native summary a record keeps, in UTF-8 bytes.
pub const NATIVE_SUMMARY_MAX_BYTES: usize = 32 * 1024;

/// Who compacted the conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CompactionOwner {
    /// The harness replaced its history in place.
    #[default]
    Harness,
    /// rein started a fresh session with the checkpoint and recent history
    /// (ADR-177).
    Rein,
}

/// What started a compaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// The harness compacted by itself, near its context limit.
    #[default]
    Auto,
    /// The person asked for it (Compact now, or a typed `/compact`).
    Manual,
    /// The context was full and the turn was retried (ADR-177).
    Overflow,
    /// The thread moved to another harness.
    Switch,
    /// A fork started without a native copy.
    Fork,
    /// An earlier message was edited.
    Rewind,
    /// The thread moved to another computer.
    Move,
    /// An imported transcript continued in rein.
    Import,
    /// The harness could no longer resume the conversation, so rein
    /// continued it from its own journal (ADR-200).
    Lost,
}

/// Where a compaction is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStatus {
    /// The harness is compacting.
    #[default]
    Running,
    /// The conversation was compacted.
    Completed,
    /// The compaction failed; the conversation is as it was.
    Failed,
    /// The compaction was stopped before it finished.
    Stopped,
}

impl CompactionStatus {
    /// Whether the compaction is over.
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Which harness output a native summary came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NativeSummarySource {
    /// Claude Code's synthetic "This session is being continued…" message.
    ClaudeSynthetic,
    /// OpenCode's `session.compaction.ended` text (or its deltas).
    OpencodeDelta,
}

/// The harness's own summary of what it compacted, when it shows one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct NativeSummary {
    /// Where it came from.
    pub source: NativeSummarySource,
    /// The summary, redacted, at most [`NATIVE_SUMMARY_MAX_BYTES`].
    pub text: String,
}

/// The part of the thread a compaction covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CompactionCovers {
    /// The first history entry covered (one-based, as `rein__thread_read`
    /// numbers them).
    pub from_entry: u32,
    /// The last history entry covered.
    pub to_entry: u32,
    /// The journal sequence the checkpoint was built through. A rewind to
    /// before it hides the record.
    #[ts(type = "number")]
    pub to_seq: u64,
}

/// One quoted piece of text and the history entry it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointText {
    /// The text, verbatim (cut whole at a character boundary when long).
    pub text: String,
    /// The history entry it came from.
    pub src: u32,
}

/// One step of the agent's latest plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointStep {
    /// The step, as the agent wrote it.
    pub text: String,
    /// `pending`, `in_progress` or `completed`; other values pass through.
    pub status: String,
}

/// The agent's latest plan (TodoWrite, `update_plan`, an ACP plan).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointPlan {
    /// Its steps, in the agent's order.
    pub steps: Vec<CheckpointStep>,
    /// The history entry nearest to where it was published.
    pub src: u32,
}

/// What the conversation did with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointFileRole {
    /// Changed by a tool call or a turn.
    Edited,
    /// Created by the conversation.
    Created,
    /// Read.
    Read,
}

/// One file the conversation touched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointFile {
    /// Workspace-relative path, as the tool or the turn named it.
    pub path: String,
    /// What was done with it.
    pub roles: Vec<CheckpointFileRole>,
    /// Lines added, from the turns' change lists.
    pub adds: u32,
    /// Lines removed.
    pub dels: u32,
    /// The latest history entry that touched it.
    pub last_src: u32,
}

/// A command whose last run failed with no later success of the same
/// command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointError {
    /// The command as it ran.
    pub command: String,
    /// The error line, exactly as the output had it.
    pub line: String,
    /// The end of the output, at most 400 bytes.
    pub tail: String,
    /// Always `unresolved` in schema 1.
    pub status: String,
    /// The first failing run of this command head.
    pub first_src: u32,
    /// The last one.
    pub last_src: u32,
}

/// A linked pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointPr {
    /// Its number.
    pub number: u32,
    /// `open`, `draft`, `merged` or `closed`, when known.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub state: Option<String>,
}

/// The checkout's state when the checkpoint was built.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointWorkflow {
    /// The branch, when on one.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub branch: Option<String>,
    /// The short commit id of `HEAD`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub head: Option<String>,
    /// Whether the checkout has uncommitted changes.
    #[serde(default)]
    pub dirty: bool,
    /// The thread's linked pull request.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub pr: Option<CheckpointPr>,
}

/// What still waits on the person.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CheckpointPending {
    /// Approvals not answered yet, as "Tool: what".
    #[serde(default)]
    pub approvals: Vec<String>,
    /// Questions the agent asked that were not answered.
    #[serde(default)]
    pub questions: Vec<CheckpointText>,
}

/// The deterministic checkpoint (DESIGN §5.2): built from the journal and
/// git only, never by a model. Every item cites the history entry it came
/// from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Checkpoint {
    /// [`CHECKPOINT_SCHEMA`].
    pub schema: u32,
    /// The person's last five messages.
    #[serde(default)]
    pub requests: Vec<CheckpointText>,
    /// Sentences of the person's that state a rule (never, always, don't,
    /// must, only, make sure), verbatim, at most ten.
    #[serde(default)]
    pub constraints: Vec<CheckpointText>,
    /// The agent's latest plan.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub plan: Option<CheckpointPlan>,
    /// Files touched, newest first, at most thirty.
    #[serde(default)]
    pub files: Vec<CheckpointFile>,
    /// Commands still failing.
    #[serde(default)]
    pub errors: Vec<CheckpointError>,
    /// The checkout.
    #[serde(default)]
    pub workflow: CheckpointWorkflow,
    /// What waits on the person.
    #[serde(default)]
    pub pending: CheckpointPending,
    /// Reserved for model-written fields (objective, decisions, next), which
    /// this program does not write: always `null`.
    #[serde(default)]
    #[ts(type = "null")]
    pub model_fields: Option<serde_json::Value>,
}

impl Default for Checkpoint {
    fn default() -> Self {
        Self {
            schema: CHECKPOINT_SCHEMA,
            requests: Vec::new(),
            constraints: Vec::new(),
            plan: None,
            files: Vec::new(),
            errors: Vec::new(),
            workflow: CheckpointWorkflow::default(),
            pending: CheckpointPending::default(),
            model_fields: None,
        }
    }
}

impl Checkpoint {
    /// Whether it holds nothing worth sending.
    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
            && self.constraints.is_empty()
            && self.plan.is_none()
            && self.files.is_empty()
            && self.errors.is_empty()
            && self.pending.approvals.is_empty()
            && self.pending.questions.is_empty()
    }
}

/// One compaction of a thread's conversation (DESIGN §5.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CompactionRecord {
    /// `cp_<uuid7>`.
    pub id: String,
    /// The thread.
    pub thread_id: ThreadId,
    /// The record this one replaces: the thread's previous record, or, for
    /// a fork's first one, the parent's latest.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub supersedes: Option<String>,
    /// Who compacted.
    pub owner: CompactionOwner,
    /// The harness the conversation ran on.
    pub harness: crate::HarnessKind,
    /// What started it.
    pub trigger: CompactionTrigger,
    /// Where it is.
    pub status: CompactionStatus,
    /// The turn it ran in, when it ran in one.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub turn_id: Option<TurnId>,
    /// Tokens before, when the harness said.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub pre_tokens: Option<u64>,
    /// Tokens after, when the harness said.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub post_tokens: Option<u64>,
    /// What it covers, once the checkpoint is built.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub covers: Option<CompactionCovers>,
    /// The harness's own summary (`null` for Codex, whose summary is
    /// opaque, and whenever the summary could not be read).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub native_summary: Option<NativeSummary>,
    /// rein's checkpoint, once built.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub checkpoint: Option<Checkpoint>,
    /// Why it failed, when it did.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub error: Option<String>,
    /// When it started (or was first seen).
    pub started_at: DateTime<Utc>,
    /// When it ended.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub ended_at: Option<DateTime<Utc>>,
}

/// This machine's Labs switch for compaction checkpoints (ADR-245).
///
/// Records, the timeline row and Compact now are always on. While the switch
/// is off the checkpoint is still built and shown, but it is not added to the
/// next message and agents get no `rein__checkpoint_get`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CompactionSettings {
    /// Whether Settings → Labs → **Compaction checkpoints** is on.
    #[serde(default)]
    pub checkpoints: bool,
}

/// Cuts `text` to at most `max` bytes at a character boundary.
pub fn cut_to_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> CompactionRecord {
        CompactionRecord {
            id: "cp_1".into(),
            thread_id: ThreadId::new("th_1"),
            supersedes: None,
            owner: CompactionOwner::Harness,
            harness: crate::HarnessKind::ClaudeCode,
            trigger: CompactionTrigger::Manual,
            status: CompactionStatus::Completed,
            turn_id: None,
            pre_tokens: Some(182_340),
            post_tokens: Some(41_210),
            covers: Some(CompactionCovers {
                from_entry: 1,
                to_entry: 412,
                to_seq: 9981,
            }),
            native_summary: None,
            checkpoint: Some(Checkpoint::default()),
            error: None,
            started_at: Utc::now(),
            ended_at: None,
        }
    }

    #[test]
    fn a_record_serialises_with_the_designed_names_and_model_fields_null() {
        let original = record();
        let value = serde_json::to_value(&original).unwrap();
        assert_eq!(value["owner"], "harness");
        assert_eq!(value["harness"], "claude_code");
        assert_eq!(value["trigger"], "manual");
        assert_eq!(value["status"], "completed");
        assert_eq!(value["covers"]["to_seq"], 9981);
        assert_eq!(value["checkpoint"]["schema"], 1);
        assert!(value["checkpoint"]["model_fields"].is_null());
        assert!(
            value["checkpoint"]
                .as_object()
                .unwrap()
                .contains_key("model_fields")
        );
        assert!(value["native_summary"].is_null());
        let back: CompactionRecord = serde_json::from_value(value).unwrap();
        assert_eq!(back, original);
    }

    #[test]
    fn a_minimal_record_from_an_older_daemon_reads_with_defaults() {
        let value = serde_json::json!({
            "id": "cp_2", "thread_id": "th_1", "owner": "rein", "harness": "codex",
            "trigger": "overflow", "status": "running", "started_at": "2026-12-20T00:00:00Z"
        });
        let record: CompactionRecord = serde_json::from_value(value).unwrap();
        assert_eq!(record.owner, CompactionOwner::Rein);
        assert!(record.checkpoint.is_none() && record.native_summary.is_none());
        let checkpoint: Checkpoint =
            serde_json::from_value(serde_json::json!({"schema": 1})).unwrap();
        assert!(checkpoint.is_empty());
    }

    #[test]
    fn cutting_keeps_characters_whole() {
        assert_eq!(cut_to_bytes("a界b", 3), "a");
        assert_eq!(cut_to_bytes("a界b", 4), "a界");
        assert_eq!(cut_to_bytes("ab", 9), "ab");
    }
}
