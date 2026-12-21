//! The person's instructions for every harness (ADR-242).
//!
//! Two layers the person writes (all projects, and one per project that can
//! turn the first off) and rein core, composed into one block
//! ([`compose`]) and fingerprinted. Claude Code gets the block appended to
//! its system prompt; a session whose harness has no such channel gets it
//! with its first plain message. Whenever the block a conversation holds
//! differs from the current one, the next plain message carries a full
//! replacement (`<rein_instructions_update>`). [`decide`] is that rule;
//! [`InstructionDelivery`] is what each conversation was given.
//!
//! The layers live in `memory.db` and are read whether or not memory is on.
//! Projects are resolved through the same registry memory uses (ADR-247),
//! with a resolver of their own, so they do not need the memory service
//! either: a layer keyed before the registry keeps its key, and a project
//! merged into another keeps applying its layer when the head has none.

pub mod compose;
pub mod core_text;
pub mod validate;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use rein_memory::layers::{LayerId, LayerRow, LayerStore, PutOutcome};
use rein_memory::project::ProjectIdentity;
use rein_protocol::{
    EffectiveInstructions, HarnessKind, InstructionChannel, InstructionLayer, InstructionLayerRef,
    InstructionMergedLayer, InstructionProject, InstructionPutOutcome, InstructionRefusal,
    InstructionRevision, ProtoError, ProtoErrorCode, ThreadInstructionStatus, ThreadInstructions,
};
use serde::{Deserialize, Serialize};

pub use compose::{ComposeInput, Composed, Dropped, ProjectLayer, compose};

/// How long a workspace's project stays cached before git is asked again.
const PROJECT_TTL: Duration = Duration::from_secs(60);
/// How long one project lookup may take before it gives no project (never a
/// cached one it could not check). A slow git never holds a turn.
const PROJECT_WAIT: Duration = Duration::from_secs(2);
/// What `fallback_sent_fp` holds once the conversation may have lost the
/// block it was given in a user message (a native rewind, later a
/// compaction, DL-61). It never equals a fingerprint, so the next plain
/// message re-sends the full block.
pub const STALE_FP: &str = "stale";
/// Unused instruction snapshots are kept this long.
const SNAPSHOT_KEEP_DAYS: i64 = 30;

/// What one provider conversation was given (DL-55, DL-62), kept on the
/// thread row. Everything here is cleared when the conversation is replaced
/// (a fresh session, a provider switch, Start them fresh, a handoff).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionDelivery {
    /// What the running process was launched with through its channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_fp: Option<String>,
    /// What the conversation's own record holds (Claude's snapshot). `None`
    /// is unknown: a thread from before ADR-242, or a conversation whose
    /// first request carried no block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_fp: Option<String>,
    /// The update already sent in this session, so it goes once per
    /// (session key, fp).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_sent: Option<UpdateSent>,
    /// The last block delivered through the harness's own channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_sent_fp: Option<String>,
    /// The last block delivered in a user message to a session without a
    /// channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_sent_fp: Option<String>,
    /// The last block delivered by any route, for "View instructions sent".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_fp: Option<String>,
    /// Claude Code: the fingerprint of the prompt the conversation's own
    /// record holds (DESIGN DL-62): set at its first request, replaced by the
    /// launch block at each compaction. A spawn without
    /// `--system-prompt-snapshot off` runs on it (ADR-243).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_fp: Option<String>,
    /// Claude Code: a spawn of this conversation used
    /// `--system-prompt-snapshot off`, so every later spawn must too, or the
    /// CLI goes back to the first request's prompt (VT-1, ADR-243).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snapshot_off: bool,
    /// When this provider conversation started, so memory withdrawals cover
    /// only what it was shown (ADR-243). `None` for one from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_since: Option<chrono::DateTime<Utc>>,
    /// The harness compaction whose checkpoint the next plain message still
    /// owes this conversation (ADR-245), by record id. Kept on the row so a
    /// daemon restart reads the record back from the journal instead of
    /// forgetting it; cleared with the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_owed: Option<String>,
    /// The memory nudge this conversation is owed (ADR-246): the context's
    /// percentage when it crossed the soft threshold. Kept on the row so a
    /// restart before the next plain message still sends it; a compaction
    /// or a replaced conversation drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_owed: Option<u8>,
    /// A changed block the live channel holds but has not sent yet
    /// ([`rein_harness::InstructionRefresh::Staged`], council A5): Codex
    /// sends it with the next turn that carries a set. Kept apart from what
    /// the conversation was given, which changes only when the adapter
    /// reports the delivery; a `/compact`, a turn that failed to start, a
    /// cancelled write or a restart leave the earlier delivery standing.
    /// Bound to the running process, so never stored.
    #[serde(skip)]
    pub staged_fp: Option<String>,
    /// The running process has not delivered its first set yet
    /// ([`Self::launched_staged`], council A5 round 3): Codex carries the
    /// launch block with the first turn that takes a set, so the launch is
    /// staged like a refresh, and lands as a launch (`Some(fresh)`) when the
    /// adapter reports that turn accepted. `None` once it landed, or for a
    /// channel that delivers at launch. Bound to the process, never stored.
    #[serde(skip)]
    pub staged_launch: Option<bool>,
    /// A native fork's copy of what its source's conversation was shown
    /// that has not completed yet (council B7). Written with the fork's own
    /// row, so a restart, a stalled recording or a failed copy leaves it
    /// here; the copy is retried at startup and before every prompt that
    /// reads memory, and the marker clears only when a copy succeeded.
    /// Cleared with the conversation: a fresh one owes nothing inherited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_inherit: Option<MemoryInheritance>,
}

/// What a native fork inherits of its source's memory deliveries (ADR-243,
/// council B7): the rows of the source's conversation (since `since`) that
/// belong to the copied turns, the withdrawal lines among them, and an
/// untagged row only when it is no later than `untagged_until`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryInheritance {
    /// The thread forked from.
    pub source: rein_protocol::ThreadId,
    /// When the source's provider conversation started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<chrono::DateTime<Utc>>,
    /// The source's turns through the fork point.
    pub turns: Vec<rein_protocol::TurnId>,
    /// The last copied record's time.
    pub untagged_until: chrono::DateTime<Utc>,
}

/// An update sent within one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSent {
    /// The session key it went out under.
    pub session_key: String,
    /// The block's fingerprint.
    pub fp: String,
}

/// What a plain message carries in front of the person's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefix {
    /// `<rein_instructions_update>`: the full block replaces the earlier one.
    Update,
    /// `<rein_instructions>`: the first block a channel-less session gets.
    Initial,
}

/// How a harness reported a delivery
/// ([`rein_harness::InstructionsVia`]).
pub use rein_harness::InstructionsVia;

impl InstructionDelivery {
    /// Whether nothing is recorded.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The provider conversation was replaced: nothing it held carries over,
    /// and what it is shown from now on is counted from now.
    pub fn conversation_replaced(&mut self) {
        *self = Self {
            conversation_since: Some(Utc::now()),
            ..Self::default()
        };
    }

    /// A session started. `applied` is the live session's own answer;
    /// `fresh` says the conversation's record is made from this launch: a
    /// new provider conversation, or a channel that replaces what the
    /// conversation held (ADR-244).
    pub fn launched(&mut self, fp: Option<&str>, applied: bool, fresh: bool) {
        // What an earlier process held unsent went with it.
        self.staged_fp = None;
        self.staged_launch = None;
        match fp.filter(|_| applied) {
            Some(fp) => self.land_launch(fp, fresh),
            None => self.launch_fp = None,
        }
    }

    /// A session started whose channel carries the launch block only with
    /// its first turn that takes a set (Codex's `additionalContext`,
    /// [`rein_harness::HarnessSession::instruction_channel_staged`]). Until
    /// the adapter reports that turn accepted, the conversation holds what
    /// it held before: a `/compact` first, a turn that failed to start, a
    /// cancelled write or a restart leave the earlier delivery standing, so
    /// a block it was given is still withdrawn later (council A5 round 3).
    /// The running process carries nothing yet either, so a compaction
    /// reported meanwhile records no launch block.
    pub fn launched_staged(&mut self, fp: Option<&str>, applied: bool, fresh: bool) {
        self.staged_fp = None;
        self.staged_launch = None;
        self.launch_fp = None;
        if let Some(fp) = fp.filter(|_| applied) {
            self.staged_fp = Some(fp.to_owned());
            self.staged_launch = Some(fresh);
        }
    }

    /// The launch block reached the conversation through the channel: at
    /// the launch itself, or with the first turn that carried a staged one.
    fn land_launch(&mut self, fp: &str, fresh: bool) {
        self.staged_launch = None;
        self.launch_fp = Some(fp.to_owned());
        self.channel_sent_fp = Some(fp.to_owned());
        self.last_sent_fp = Some(fp.to_owned());
        if fresh {
            self.effective_fp = Some(fp.to_owned());
            // A block an earlier session put in a message stays in the
            // conversation's history after the channel replaced the launch
            // block: a resumed channel leaves no marker later than it
            // (Antigravity's resume value, Codex's deduplicated identical
            // set, OpenCode's unchanged entry). Only a record of this very
            // block is settled; one of another block keeps rule (a) firing,
            // so the next plain message says which block is current.
            if self.update_sent.as_ref().is_some_and(|sent| sent.fp == fp) {
                self.update_sent = None;
            }
            if self.fallback_sent_fp.as_deref() == Some(fp) {
                self.fallback_sent_fp = None;
            }
        }
    }

    /// The block the conversation follows now, as far as rein knows: the
    /// newest of what a message gave it, an update sent within a session,
    /// and its own record (a channel's launch block, Claude's snapshot).
    /// `None` when nothing is known to have reached it.
    fn held(&self) -> Option<&str> {
        self.fallback_sent_fp
            .as_deref()
            .or(self.update_sent.as_ref().map(|sent| sent.fp.as_str()))
            .or(self.effective_fp.as_deref())
            .or(self.channel_sent_fp.as_deref())
    }

    /// The harness compacted the conversation: Claude re-records its prompt
    /// from the running process's launch text (VT-12).
    pub fn compacted(&mut self) {
        if let Some(launch) = &self.launch_fp {
            self.effective_fp = Some(launch.clone());
        }
    }

    /// The conversation's history was cut, so a block it was given in a user
    /// message may be gone: a native rewind removed the message that carried
    /// it, or (DL-61, ADR-243/ADR-245) a compaction summarised it away. The
    /// in-band record is marked stale and the next plain message re-sends the
    /// full block, empty layers explicit. What the harness's own channel or
    /// its snapshot holds is untouched.
    pub fn history_cut(&mut self) {
        if self.fallback_sent_fp.is_some() {
            self.fallback_sent_fp = Some(STALE_FP.to_owned());
        }
        self.update_sent = None;
    }

    /// A message carrying `prefix` for `fp` reached the harness.
    pub fn delivered(&mut self, fp: &str, session_key: &str, applied: bool) {
        if applied {
            self.update_sent = Some(UpdateSent {
                session_key: session_key.to_owned(),
                fp: fp.to_owned(),
            });
            // A block delivered in a user message before (a session whose
            // channel failed) is replaced by this one too.
            if self.fallback_sent_fp.is_some() {
                self.fallback_sent_fp = Some(fp.to_owned());
            }
        } else {
            self.fallback_sent_fp = Some(fp.to_owned());
            // This message is now the newest block in the conversation: an
            // update an earlier session sent is behind it.
            self.update_sent = None;
        }
        self.last_sent_fp = Some(fp.to_owned());
    }

    /// An adapter reported a delivery of its own. A channel delivery of the
    /// staged block is the refresh landing (council A5): the conversation
    /// holds it now, as [`Self::refreshed`] records. A staged launch block
    /// ([`Self::launched_staged`]) lands as the launch would have.
    pub fn reported(&mut self, fp: &str, via: InstructionsVia) {
        if self.staged_fp.as_deref() == Some(fp) {
            self.staged_fp = None;
            let launch = self.staged_launch.take();
            if via == InstructionsVia::Channel {
                match launch {
                    Some(fresh) => self.land_launch(fp, fresh),
                    None => self.refreshed(fp),
                }
                return;
            }
        }
        match via {
            InstructionsVia::Channel => self.channel_sent_fp = Some(fp.to_owned()),
            InstructionsVia::Inband => {
                self.fallback_sent_fp = Some(fp.to_owned());
                self.update_sent = None;
            }
        }
        self.last_sent_fp = Some(fp.to_owned());
    }

    /// The live session's channel took a changed block mid-session
    /// ([`rein_harness::HarnessSession::refresh_instructions`], ADR-244):
    /// Codex records a new set and OpenCode a changed entry, each later in
    /// the conversation than anything rein sent before, and each saying it
    /// supersedes the earlier block. The conversation now holds `fp`, and
    /// the running process carries it from here on (a compaction keeps it).
    pub fn refreshed(&mut self, fp: &str) {
        self.staged_fp = None;
        self.staged_launch = None;
        self.launch_fp = Some(fp.to_owned());
        self.channel_sent_fp = Some(fp.to_owned());
        self.effective_fp = Some(fp.to_owned());
        self.last_sent_fp = Some(fp.to_owned());
        self.update_sent = None;
        self.fallback_sent_fp = None;
    }

    /// The live session's channel took a changed block it sends only with a
    /// later turn ([`rein_harness::InstructionRefresh::Staged`], council
    /// A5). Nothing the conversation holds changes until the adapter reports
    /// it delivered ([`Self::reported`]). A refresh staged over a staged
    /// launch block replaces it: the set that carries it supersedes what
    /// the conversation held, as any refresh does.
    pub fn staged(&mut self, fp: &str) {
        self.staged_fp = Some(fp.to_owned());
        self.staged_launch = None;
    }

    /// Whether a non-Claude session should be handed the block for its
    /// native channel (DL-56): only when it carries content, or the
    /// conversation already holds a block that may need replacing.
    pub fn wants_channel(&self, composed: &Composed) -> bool {
        composed.meaningful || self.channel_sent_fp.is_some()
    }
}

/// The instruction slot of the next plain message (DESIGN §6.4 rules a–c).
///
/// `applied` is the live session's own `instruction_channel_applied()`.
pub fn decide(
    state: &InstructionDelivery,
    applied: bool,
    current: &Composed,
    session_key: &str,
) -> Option<Prefix> {
    decide_for(state, applied, current, session_key, false)
}

/// [`decide`], where `core_has_no_other_route` says rein core reaches the
/// session no other way when its channel failed: Claude Code gets its
/// display guidance only from its append (its MCP hub sends the intro alone),
/// so a Claude session whose instructions file could not be written gets the
/// block in its first message even when it carries rein core alone.
pub fn decide_for(
    state: &InstructionDelivery,
    applied: bool,
    current: &Composed,
    session_key: &str,
    core_has_no_other_route: bool,
) -> Option<Prefix> {
    if applied {
        // The live channel carries this very block with the turn that is
        // due it (a staged refresh): no message repeats it.
        if state.staged_fp.as_deref() == Some(current.fp.as_str()) {
            return None;
        }
        // (a) The conversation's record holds another block (unknown counts
        // only when there is something to say), or a block it was given in a
        // message since is another one (a revert, or a layer deleted after an
        // update), once per session key.
        let differs = match &state.effective_fp {
            Some(effective) => *effective != current.fp,
            None => current.meaningful,
        } || state
            .update_sent
            .as_ref()
            .is_some_and(|sent| sent.fp != current.fp)
            || state
                .fallback_sent_fp
                .as_ref()
                .is_some_and(|sent| *sent != current.fp);
        let sent = state
            .update_sent
            .as_ref()
            .is_some_and(|sent| sent.session_key == session_key && sent.fp == current.fp);
        return (differs && !sent).then_some(Prefix::Update);
    }
    // (b) A changed block replaces the one the conversation follows, even
    // when it is empty now: that is how a deleted layer is withdrawn. What it
    // follows is the last block any route gave it: a message, an update, or
    // a channel this session no longer has (an entry whose replacement
    // failed, a Codex that lost its channel, a Claude append that failed on
    // a resumed conversation replaying its snapshot).
    match state.held() {
        Some(held) if held != current.fp => Some(Prefix::Update),
        Some(_) => None,
        // (c) Nothing delivered yet: only a block with content is sent.
        None => (current.meaningful || core_has_no_other_route).then_some(Prefix::Initial),
    }
}

/// The text of a prefix.
pub fn prefix_text(prefix: Prefix, composed: &Composed) -> String {
    match prefix {
        Prefix::Update => composed.update(),
        Prefix::Initial => composed.fallback(),
    }
}

/// Whether composed text may be kept on disk: it holds no value rein holds
/// now (a secret card, a 1Password value an agent was started with). The
/// credential patterns already ran on every layer at composition and do not
/// change; live values do, so they are checked again at the write. rein
/// core is rein's own text and is not pattern-checked.
fn storable(text: &str, live: &dyn rein_core::secrets::LiveSecrets) -> bool {
    !live.contains_live_secret(text)
}

/// A thread notice for layers left out of a composition.
pub fn dropped_notice(dropped: &[Dropped]) -> Option<String> {
    let mut parts = Vec::new();
    for item in dropped {
        parts.push(match item {
            Dropped::GlobalForBudget => {
                "your all-projects instructions were left out: with your project instructions they take more than 5% of this model's context"
            }
            Dropped::ProjectForBudget => {
                "your project instructions were left out: they take more than 5% of this model's context"
            }
            Dropped::GlobalSecret => {
                "your all-projects instructions were left out: they look like they contain a credential"
            }
            Dropped::ProjectSecret => {
                "your project instructions were left out: they look like they contain a credential"
            }
            Dropped::GlobalInvalid => {
                "your all-projects instructions were left out: they are longer than a layer may be or hold hidden characters"
            }
            Dropped::ProjectInvalid => {
                "your project instructions were left out: they are longer than a layer may be or hold hidden characters"
            }
        });
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "Instructions: {}. Edit them in Settings → Instructions.",
        parts.join("; ")
    ))
}

/// The block for one session, with the project it was composed for.
#[derive(Clone, Debug)]
pub struct SessionInstructions {
    /// The composed block.
    pub composed: Composed,
    /// The project, when one was resolved.
    pub project: Option<InstructionProject>,
}

/// What a thread's delivery looks like to the effective-prompt view.
#[derive(Clone, Debug)]
pub struct ThreadInstructionFacts {
    /// The thread's harness.
    pub harness: HarnessKind,
    /// Its folder.
    pub workspace_path: String,
    /// Its model's context window, when known.
    pub context_window: Option<u64>,
    /// What its conversation was given.
    pub delivery: InstructionDelivery,
    /// The live session's answer, when one is live.
    pub channel_applied: Option<bool>,
    /// The live session's key, when one is live.
    pub session_key: Option<String>,
    /// Whether the next start resumes a provider conversation (a stored
    /// resume id); without one it opens a fresh one.
    pub resumes: bool,
}

/// A resolved project and the projects merged into it (ADR-247).
#[derive(Clone, Debug)]
struct KnownProject {
    identity: Arc<ProjectIdentity>,
    aliases: Vec<String>,
}

/// The layer store and its cache.
pub struct InstructionService {
    layers: LayerStore,
    rows: RwLock<BTreeMap<LayerId, LayerRow>>,
    resolver: Arc<crate::memory::ProjectResolver>,
    projects: Mutex<HashMap<String, (Instant, KnownProject)>>,
    /// Whether memory is on, so rein core carries its memory section
    /// (ADR-243). Off until the daemon wires memory in.
    memory_on: RwLock<Option<MemorySwitch>>,
    /// Whether compaction checkpoints are on, so rein core carries its
    /// recall section (ADR-245). Off until the daemon wires it in.
    recall_on: RwLock<Option<MemorySwitch>>,
}

/// Answers whether memory is on now.
pub type MemorySwitch = Arc<dyn Fn() -> bool + Send + Sync>;

fn store_error(error: rein_memory::MemoryError) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::Internal, error.to_string())
}

fn view(row: Option<&LayerRow>, project: Option<InstructionProject>) -> InstructionLayer {
    InstructionLayer {
        project,
        body: row.map(|row| row.body.clone()).unwrap_or_default(),
        inherit_global: row.is_none_or(|row| row.inherit_global),
        revision: row.map_or(0, |row| row.revision),
        updated_at: row.map(|row| row.updated_at),
        merged_layers: Vec::new(),
        merged_into: None,
    }
}

/// The project layer that applies in an alias set (ADR-247): the head's,
/// else the newest alias layer. A layer counts when it has text or turns the
/// all-projects layer off: "Don't use my all-projects instructions here" on
/// a project with no text of its own is still the person's choice. A row
/// with neither is no layer.
fn alias_layer(
    rows: &BTreeMap<LayerId, LayerRow>,
    head: &str,
    aliases: &[String],
) -> Option<LayerRow> {
    let used = |id: &str| {
        rows.get(&LayerId::Project(id.to_owned()))
            .filter(|row| !row.body.is_empty() || !row.inherit_global)
    };
    used(head).cloned().or_else(|| {
        aliases
            .iter()
            .filter_map(|alias| used(alias))
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
            .cloned()
    })
}

impl InstructionService {
    /// The service over `layers`, for a computer whose host id is `host`
    /// (machine-local project keys are derived from it, as memory's are).
    pub async fn open(layers: LayerStore, host: String) -> Self {
        let resolver = Arc::new(crate::memory::ProjectResolver::quiet(
            host,
            layers.store().clone(),
        ));
        let service = Self {
            layers,
            rows: RwLock::new(BTreeMap::new()),
            resolver,
            projects: Mutex::new(HashMap::new()),
            memory_on: RwLock::new(None),
            recall_on: RwLock::new(None),
        };
        // An unreadable store composes with no layers: a layer never fails
        // a turn, and the store's own error reaches Settings on the next read.
        match service.layers.all().await {
            Ok(rows) => {
                let mut cache = service.rows.write().unwrap_or_else(|e| e.into_inner());
                for row in rows {
                    cache.insert(row.id.clone(), row);
                }
            }
            Err(error) => tracing::warn!(%error, "could not read the instruction layers"),
        }
        let before = Utc::now() - chrono::TimeDelta::days(SNAPSHOT_KEEP_DAYS);
        if let Err(error) = service.layers.prune_snapshots(before).await {
            tracing::debug!(%error, "could not prune instruction snapshots");
        }
        service
    }

    /// Reads every layer again: another computer's change arrived through
    /// vault sync (ADR-249).
    pub async fn reload_layers(&self) {
        match self.layers.all().await {
            Ok(rows) => {
                let mut cache = self.rows.write().unwrap_or_else(|e| e.into_inner());
                cache.clear();
                for row in rows {
                    cache.insert(row.id.clone(), row);
                }
            }
            Err(error) => tracing::warn!(%error, "could not read the instruction layers again"),
        }
    }

    /// Tells composition whether memory is on: while it is, rein core ends
    /// with the memory section (ADR-243), which changes the fingerprint, so
    /// turning memory on or off sends each conversation one update.
    pub fn set_memory_switch(&self, switch: MemorySwitch) {
        *self.memory_on.write().unwrap_or_else(|e| e.into_inner()) = Some(switch);
    }

    /// Tells composition whether compaction checkpoints are on: while they
    /// are, rein core ends with its recall section (ADR-245), which changes
    /// the fingerprint like the memory section does.
    pub fn set_recall_switch(&self, switch: MemorySwitch) {
        *self.recall_on.write().unwrap_or_else(|e| e.into_inner()) = Some(switch);
    }

    fn recall_on(&self) -> bool {
        self.recall_on
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|on| on())
    }

    /// Whether memory is on now (the memory nudge reads it too, ADR-246).
    pub(crate) fn memory_on(&self) -> bool {
        self.memory_on
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|on| on())
    }

    /// Runs `program` instead of `git` (tests).
    #[doc(hidden)]
    pub fn use_git_for_tests(&self, program: PathBuf) {
        self.resolver.use_git_for_tests(program);
    }

    fn row(&self, id: &LayerId) -> Option<LayerRow> {
        self.rows
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Forgets every cached project, after a link, merge or fork split
    /// changed which project a folder is (ADR-247).
    pub fn forget_projects(&self) {
        self.projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Resolves a folder's project by the same rule memory uses. A cached
    /// answer is used only while git still describes the same checkout (the
    /// check memory makes before every send): a folder replaced by another
    /// repository at the same path is resolved again. A git that does not
    /// answer in time gives no project, never a cached one, however recent
    /// (an unverified checkout may be another repository): an unknown
    /// project gets no project layer, and a workspace save is refused.
    pub async fn project_for(&self, workspace: &str) -> Option<Arc<ProjectIdentity>> {
        self.known_project(workspace)
            .await
            .map(|known| known.identity)
    }

    async fn known_project(&self, workspace: &str) -> Option<KnownProject> {
        let cached = self
            .projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(workspace)
            .cloned();
        let deadline = tokio::time::Instant::now() + PROJECT_WAIT;
        // The cached answer, when it may stand in for one git could not give.
        let mut fallback = None;
        if let Some((at, known)) = &cached {
            let recent = at.elapsed() < PROJECT_TTL;
            match self.resolver.still_current(&known.identity, deadline).await {
                Ok(true) if recent => return Some(known.clone()),
                // Still the same checkout, but the cached alias set may be
                // a minute old: read it again below.
                Ok(true) => fallback = Some(known.clone()),
                // Another checkout at this path: never its layer.
                Ok(false) => {
                    self.projects
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(workspace);
                }
                // Git did not answer: nothing says the folder is still that
                // checkout (another repository may sit at the path now), so
                // no cached answer stands in, however recent (council A10).
                // The lookup fails closed: no project layer, and a save
                // aimed at the folder is refused as unresolved. The entry
                // stays, so the next lookup whose check succeeds uses it.
                Err(why) => {
                    tracing::debug!(%why, "instructions could not recheck a workspace's project");
                    return None;
                }
            }
        }
        match self.resolver.resolve(workspace, deadline).await {
            Ok(identity) => {
                let aliases = self
                    .layers
                    .store()
                    .project_alias_set(&identity.key)
                    .await
                    .map(|(_, aliases)| aliases)
                    .unwrap_or_default();
                let known = KnownProject { identity, aliases };
                self.projects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(workspace.to_owned(), (Instant::now(), known.clone()));
                Some(known)
            }
            Err(why) => {
                tracing::debug!(%why, "instructions could not establish a workspace's project");
                fallback
            }
        }
    }

    /// Composes the block for a session in `workspace`.
    pub async fn for_workspace(
        &self,
        workspace: &str,
        context_window: Option<u64>,
    ) -> SessionInstructions {
        let known = self.known_project(workspace).await;
        let aliases = known
            .as_ref()
            .map(|known| known.aliases.clone())
            .unwrap_or_default();
        let project = known.map(|known| InstructionProject {
            project_id: known.identity.key.clone(),
            name: known.identity.display_name.clone(),
        });
        self.compose_for(project, &aliases, context_window)
    }

    fn compose_for(
        &self,
        project: Option<InstructionProject>,
        aliases: &[String],
        context_window: Option<u64>,
    ) -> SessionInstructions {
        let global = self.row(&LayerId::Global);
        let project_row = project.as_ref().and_then(|project| {
            let rows = self.rows.read().unwrap_or_else(|e| e.into_inner());
            alias_layer(&rows, &project.project_id, aliases)
        });
        let live = self.layers.live_secrets();
        let composed = compose(&ComposeInput {
            global: global.as_ref(),
            project: project.as_ref().map(|project| ProjectLayer {
                name: &project.name,
                layer: project_row.as_ref(),
            }),
            // The memory section of rein core while memory is on (ADR-243):
            // instructions only, never a note.
            memory_section: self
                .memory_on()
                .then_some(rein_memory::prompt::MEMORY_SECTION),
            // How to recover what a compaction dropped, while compaction
            // checkpoints are on (ADR-245).
            recall_section: self
                .recall_on()
                .then_some(crate::compaction::render::RECALL_SECTION),
            context_window,
            live: Some(live.as_ref()),
        });
        SessionInstructions { composed, project }
    }

    /// What the editor says about a merged project (ADR-247): on an alias,
    /// the head whose instructions apply instead; on the head, the non-empty
    /// layers of the projects merged into it, newest first (the order
    /// [`alias_layer`] picks from).
    async fn merged_layers(
        &self,
        project_id: &str,
    ) -> (Option<InstructionProject>, Vec<InstructionMergedLayer>) {
        let Ok((head, aliases)) = self.layers.store().project_alias_set(project_id).await else {
            return (None, Vec::new());
        };
        let names: HashMap<String, String> = self
            .layers
            .store()
            .registry_projects()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|project| (project.project_id, project.display_name))
            .collect();
        let project = |id: String| InstructionProject {
            name: names.get(&id).cloned().unwrap_or_else(|| id.clone()),
            project_id: id,
        };
        if head != project_id {
            return (Some(project(head)), Vec::new());
        }
        let rows = self.rows.read().unwrap_or_else(|e| e.into_inner());
        let mut layers: Vec<(chrono::DateTime<Utc>, InstructionMergedLayer)> = aliases
            .into_iter()
            .filter_map(|id| {
                let row = rows
                    .get(&LayerId::Project(id.clone()))
                    .filter(|row| !row.body.is_empty())?;
                Some((
                    row.updated_at,
                    InstructionMergedLayer {
                        project: project(id),
                        body: row.body.clone(),
                        revision: row.revision,
                    },
                ))
            })
            .collect();
        layers.sort_by_key(|(updated_at, _)| std::cmp::Reverse(*updated_at));
        (None, layers.into_iter().map(|(_, layer)| layer).collect())
    }

    /// Keeps the text sent under `fp` for "View instructions sent", in the
    /// background. Composition already left out a layer holding a
    /// credential; the text is checked once more against the values rein
    /// holds now (one registered since the composition, ADR-243), and is not
    /// kept when one matches.
    pub fn remember_sent(self: &Arc<Self>, composed: &Composed) {
        let this = Arc::clone(self);
        let fp = composed.fp.clone();
        let text = composed.block.clone();
        tokio::spawn(async move {
            if !storable(&text, this.layers.live_secrets().as_ref()) {
                tracing::debug!("the instructions sent hold a secret now; not kept");
                return;
            }
            if let Err(error) = this.layers.put_snapshot(&fp, &text, Utc::now()).await {
                tracing::debug!(%error, "could not keep the instructions sent");
            }
        });
    }

    /// Whether `text` holds a value rein holds now (council A2). A block is
    /// composed before the waits ahead of a write (a checkpoint, a file
    /// snapshot, a grant, a provider round trip); a value registered during
    /// them is caught by asking this at the write.
    pub fn holds_live_secret(&self, text: &str) -> bool {
        !storable(text, self.layers.live_secrets().as_ref())
    }

    /// The same check for an adapter that writes a block later by itself
    /// (Codex's set after a compaction, a refused set's re-send, a capacity
    /// retry): it asks the values held at that write, never a copy taken now.
    pub fn guard(self: &Arc<Self>) -> rein_harness::InstructionGuard {
        let this = Arc::clone(self);
        rein_harness::InstructionGuard::new(move |text| this.holds_live_secret(text))
    }

    async fn resolve_ref(
        &self,
        layer: &InstructionLayerRef,
    ) -> Result<(LayerId, Option<InstructionProject>), InstructionRefusal> {
        match layer {
            InstructionLayerRef::Global => Ok((LayerId::Global, None)),
            InstructionLayerRef::Project { project_id } => {
                let project_id = project_id.trim();
                if project_id.is_empty() {
                    return Err(InstructionRefusal::ProjectUnresolved);
                }
                let name = self
                    .projects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values()
                    .find(|(_, known)| known.identity.key == project_id)
                    .map(|(_, known)| known.identity.display_name.clone())
                    .unwrap_or_else(|| project_id.to_owned());
                Ok((
                    LayerId::Project(project_id.to_owned()),
                    Some(InstructionProject {
                        project_id: project_id.to_owned(),
                        name,
                    }),
                ))
            }
            InstructionLayerRef::Workspace { workspace_path } => {
                let identity = self
                    .project_for(workspace_path)
                    .await
                    .ok_or(InstructionRefusal::ProjectUnresolved)?;
                Ok((
                    LayerId::Project(identity.key.clone()),
                    Some(InstructionProject {
                        project_id: identity.key.clone(),
                        name: identity.display_name.clone(),
                    }),
                ))
            }
        }
    }

    fn unresolved() -> ProtoError {
        ProtoError::new(
            ProtoErrorCode::NotFound,
            "rein could not tell which project that folder belongs to",
            "Check that the folder exists and git can read it, then try again.",
        )
    }

    /// One layer (an unsaved one reads as empty, revision 0).
    pub async fn get(&self, layer: &InstructionLayerRef) -> Result<InstructionLayer, ProtoError> {
        let (id, project) = self
            .resolve_ref(layer)
            .await
            .map_err(|_| Self::unresolved())?;
        let mut layer = view(self.row(&id).as_ref(), project);
        if let LayerId::Project(project_id) = &id {
            (layer.merged_into, layer.merged_layers) = self.merged_layers(project_id).await;
        }
        Ok(layer)
    }

    /// Saves a layer, after cleaning and checking it.
    pub async fn put(
        &self,
        layer: &InstructionLayerRef,
        body: &str,
        inherit_global: Option<bool>,
        base_revision: u64,
        actor: &str,
    ) -> Result<InstructionPutOutcome, ProtoError> {
        self.put_guarded(layer, body, inherit_global, base_revision, actor, None)
            .await
    }

    /// "Use mine" on a layer's conflicted draft (ADR-249; final council
    /// round 2, A4): [`Self::put`] that saves only while the draft kept now
    /// is `draft_id`, forgetting it in the same write transaction. A draft
    /// replaced or discarded since answers stale.
    pub async fn put_draft(
        &self,
        layer: &InstructionLayerRef,
        body: &str,
        inherit_global: Option<bool>,
        base_revision: u64,
        draft_id: u64,
    ) -> Result<InstructionPutOutcome, ProtoError> {
        self.put_guarded(
            layer,
            body,
            inherit_global,
            base_revision,
            "person",
            Some(draft_id),
        )
        .await
    }

    async fn put_guarded(
        &self,
        layer: &InstructionLayerRef,
        body: &str,
        inherit_global: Option<bool>,
        base_revision: u64,
        actor: &str,
        draft: Option<u64>,
    ) -> Result<InstructionPutOutcome, ProtoError> {
        let (id, project) = match self.resolve_ref(layer).await {
            Ok(resolved) => resolved,
            Err(refusal) => return Ok(InstructionPutOutcome::Refused { refusal }),
        };
        let body = validate::clean(body);
        let current = self.row(&id);
        let inherit = match &id {
            LayerId::Global => true,
            LayerId::Project(_) => inherit_global
                .unwrap_or_else(|| current.as_ref().is_none_or(|row| row.inherit_global)),
        };
        // The layers composed together with this one.
        let companion = {
            let rows = self.rows.read().unwrap_or_else(|e| e.into_inner());
            match &id {
                LayerId::Global => rows
                    .values()
                    .filter(|row| matches!(row.id, LayerId::Project(_)) && row.inherit_global)
                    .map(|row| row.body.len())
                    .max()
                    .unwrap_or(0),
                LayerId::Project(_) if inherit => {
                    rows.get(&LayerId::Global).map_or(0, |row| row.body.len())
                }
                LayerId::Project(_) => 0,
            }
        };
        let live = self.layers.live_secrets();
        if let Err(refusal) = validate::check_live(&body, companion, live.as_ref()) {
            return Ok(InstructionPutOutcome::Refused { refusal });
        }
        let outcome = match draft {
            Some(draft) => {
                self.layers
                    .put_draft(&id, &body, inherit, base_revision, actor, Utc::now(), draft)
                    .await
            }
            None => {
                self.layers
                    .put(&id, &body, inherit, base_revision, actor, Utc::now())
                    .await
            }
        }
        .map_err(store_error)?;
        Ok(match outcome {
            PutOutcome::Saved(row) => {
                let layer = view(Some(&row), project);
                self.cache_newer(id, row);
                InstructionPutOutcome::Saved { layer }
            }
            PutOutcome::Stale(current) => {
                // Another writer's row is the truth now; keep the cache in
                // step with it.
                if let Some(row) = &current {
                    self.cache_newer(id, row.clone());
                }
                InstructionPutOutcome::Stale {
                    current: view(current.as_ref(), project),
                }
            }
            // "Use mine" on a draft whose stored text holds a value that is
            // secret now (final council round 3, N2): refused by kind, the
            // draft kept; the dialog shows the masked text and nothing saves.
            PutOutcome::Held(kind) => InstructionPutOutcome::Refused {
                refusal: InstructionRefusal::Secret {
                    kind: validate::secret_kind(kind),
                },
            },
        })
    }

    /// Caches `row` unless the cache already holds a newer revision: a
    /// concurrent save that committed after this one read must not be
    /// rolled back.
    fn cache_newer(&self, id: LayerId, row: LayerRow) {
        let mut rows = self.rows.write().unwrap_or_else(|e| e.into_inner());
        if rows
            .get(&id)
            .is_none_or(|cached| cached.revision <= row.revision)
        {
            rows.insert(id, row);
        }
    }

    /// A layer's saved versions, newest first.
    pub async fn history(
        &self,
        layer: &InstructionLayerRef,
    ) -> Result<Vec<InstructionRevision>, ProtoError> {
        let (id, _) = self
            .resolve_ref(layer)
            .await
            .map_err(|_| Self::unresolved())?;
        Ok(self
            .layers
            .history(&id)
            .await
            .map_err(store_error)?
            .into_iter()
            .map(|row| InstructionRevision {
                revision: row.revision,
                body: row.body,
                inherit_global: row.inherit_global,
                at: row.at,
            })
            .collect())
    }

    /// What `harness` receives in a project, and what a thread was sent.
    pub async fn effective(
        &self,
        harness: HarnessKind,
        workspace_path: Option<&str>,
        project_id: Option<&str>,
        context_window: Option<u64>,
        thread: Option<&ThreadInstructionFacts>,
    ) -> Result<EffectiveInstructions, ProtoError> {
        let project = match (workspace_path, project_id) {
            (Some(path), _) => self
                .project_for(path)
                .await
                .map(|identity| InstructionProject {
                    project_id: identity.key.clone(),
                    name: identity.display_name.clone(),
                }),
            (None, Some(project_id)) => self
                .resolve_ref(&InstructionLayerRef::Project {
                    project_id: project_id.to_owned(),
                })
                .await
                .ok()
                .and_then(|(_, project)| project),
            (None, None) => None,
        };
        // An alias id composes as its head does, which is what its
        // sessions receive (ADR-247).
        let (project, aliases) = match project {
            Some(project) => match self
                .layers
                .store()
                .project_alias_set(&project.project_id)
                .await
            {
                Ok((head, aliases)) if head != project.project_id => {
                    let name = self
                        .layers
                        .store()
                        .registry_projects()
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .find(|known| known.project_id == head)
                        .map_or_else(|| head.clone(), |known| known.display_name);
                    (
                        Some(InstructionProject {
                            project_id: head,
                            name,
                        }),
                        aliases,
                    )
                }
                Ok((_, aliases)) => (Some(project), aliases),
                Err(_) => (Some(project), Vec::new()),
            },
            None => (None, Vec::new()),
        };
        let session = self.compose_for(project, &aliases, context_window);
        let composed = &session.composed;
        let claude = harness == HarnessKind::ClaudeCode;
        let channel = view_channel(harness, thread.and_then(|facts| facts.channel_applied));
        let thread = match thread {
            Some(facts) => {
                let key = facts.session_key.as_deref().unwrap_or("");
                let pending = match facts.channel_applied {
                    Some(applied) => {
                        decide_for(&facts.delivery, applied, composed, key, claude && !applied)
                            .is_some()
                    }
                    // A Claude thread whose next start opens a fresh
                    // conversation gets the block in its append: nothing goes
                    // with a message.
                    None if claude && !facts.resumes => false,
                    None if claude => decide(&facts.delivery, true, composed, key).is_some(),
                    // No live session: the next start decides, the way
                    // `bundle::record_launch` will record it.
                    None => next_start_pending(harness, &facts.delivery, facts.resumes, composed),
                };
                let status = if pending {
                    ThreadInstructionStatus::UpdatePending
                } else {
                    ThreadInstructionStatus::Current
                };
                let sent_fp = facts.delivery.last_sent_fp.clone();
                let sent_text = match &sent_fp {
                    Some(fp) => self.layers.snapshot(fp).await.ok().flatten(),
                    None => None,
                };
                Some(ThreadInstructions {
                    status,
                    sent_fp,
                    sent_text,
                })
            }
            None => None,
        };
        let workspace = workspace_path.filter(|path| !path.is_empty());
        // A harness without a channel gets nothing in its messages while the
        // block has no content (DL-56): rein core is not sent to it then, and
        // its display guidance reaches it through rein's MCP tools.
        let silent = !claude && !composed.meaningful;
        let mut blocks = composed.blocks.clone();
        if silent {
            for block in &mut blocks {
                if block.source == rein_protocol::InstructionSource::Core {
                    block.state = rein_protocol::InstructionBlockState::NotSent;
                }
            }
        }
        Ok(EffectiveInstructions {
            harness,
            project: session.project.clone(),
            fp: composed.fp.clone(),
            blocks,
            text: if silent {
                String::new()
            } else if channel == InstructionChannel::FirstMessage {
                composed.fallback()
            } else {
                composed.block.clone()
            },
            channel,
            harness_files: workspace
                .map(|workspace| harness_files(harness, Path::new(workspace)))
                .unwrap_or_default(),
            thread,
        })
    }
}

/// Whether the first plain message after the next start of a non-Claude
/// thread would carry an instruction update, predicted on a copy of its
/// record: a harness that offers a channel is handed the block when it
/// carries content or the conversation already holds one (DL-56), and its
/// channel replaces the launch block (ADR-244); an in-band record of another
/// block still makes the message carry one.
fn next_start_pending(
    harness: HarnessKind,
    delivery: &InstructionDelivery,
    resumes: bool,
    composed: &Composed,
) -> bool {
    let mut next = delivery.clone();
    if !resumes {
        next.conversation_replaced();
    }
    let channel =
        rein_harness::instruction_channel_kind(harness).is_some() && next.wants_channel(composed);
    if channel {
        next.launched(Some(&composed.fp), true, true);
    }
    decide(&next, channel, composed, "").is_some()
}

/// How a session of `harness` takes the block (ADR-244): a live session's
/// own answer when there is one, else the channel the harness offers when
/// its CLI supports it. A generic ACP agent has one only if it advertises it,
/// which only a live session knows.
fn view_channel(harness: HarnessKind, live: Option<bool>) -> InstructionChannel {
    use rein_harness::InstructionChannelKind as Kind;
    match (live, rein_harness::instruction_channel_kind(harness)) {
        (Some(false), _) | (None, None) => InstructionChannel::FirstMessage,
        (_, Some(Kind::SystemPrompt)) | (Some(true), None) => InstructionChannel::SystemPrompt,
        (_, Some(Kind::DeveloperContext)) => InstructionChannel::DeveloperContext,
        (_, Some(Kind::SessionEntry)) => InstructionChannel::SessionEntry,
    }
}

/// Repository instruction files the harness loads by itself.
fn harness_files(harness: HarnessKind, workspace: &Path) -> Vec<String> {
    let names: &[&str] = match harness {
        HarnessKind::ClaudeCode => &["CLAUDE.md", "CLAUDE.local.md"],
        HarnessKind::Codex | HarnessKind::Opencode => &["AGENTS.md"],
        HarnessKind::Acp | HarnessKind::Antigravity => &["AGENTS.md", "GEMINI.md"],
    };
    names
        .iter()
        .map(|name| workspace.join(name))
        .filter(|path| path.is_file())
        .map(|path| path.display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composed(global: Option<&str>) -> Composed {
        let row = global.map(|body| LayerRow {
            id: LayerId::Global,
            body: body.into(),
            inherit_global: true,
            local_only: false,
            revision: 1,
            content_hash: String::new(),
            updated_at: Utc::now(),
            updated_by: "p".into(),
        });
        compose(&ComposeInput {
            global: row.as_ref(),
            ..ComposeInput::default()
        })
    }

    #[test]
    fn a_claude_conversation_gets_one_update_per_session_key_when_its_record_differs() {
        let first = composed(Some("Use pnpm."));
        let mut state = InstructionDelivery::default();
        state.launched(Some(&first.fp), true, true);
        assert_eq!(decide(&state, true, &first, "k1"), None);
        let edited = composed(Some("Use npm."));
        assert_eq!(decide(&state, true, &edited, "k1"), Some(Prefix::Update));
        state.delivered(&edited.fp, "k1", true);
        assert_eq!(decide(&state, true, &edited, "k1"), None);
        // A new session (a restart, a compaction epoch) on the old record
        // gets it once more.
        assert_eq!(decide(&state, true, &edited, "k2"), Some(Prefix::Update));
        // After a compaction the record is the launch text.
        state.launched(Some(&edited.fp), true, false);
        state.compacted();
        assert_eq!(decide(&state, true, &edited, "k3"), None);
    }

    #[test]
    fn an_unknown_record_counts_only_for_a_meaningful_block() {
        let state = InstructionDelivery::default();
        assert_eq!(decide(&state, true, &composed(None), "k"), None);
        assert_eq!(
            decide(&state, true, &composed(Some("Use pnpm.")), "k"),
            Some(Prefix::Update)
        );
    }

    #[test]
    fn a_channel_less_session_gets_the_block_once_then_every_change_including_an_empty_one() {
        let mut state = InstructionDelivery::default();
        assert_eq!(decide(&state, false, &composed(None), "k"), None);
        let layer = composed(Some("Use pnpm."));
        assert_eq!(decide(&state, false, &layer, "k"), Some(Prefix::Initial));
        state.delivered(&layer.fp, "k", false);
        assert_eq!(decide(&state, false, &layer, "k"), None);
        let edited = composed(Some("Use npm."));
        assert_eq!(decide(&state, false, &edited, "k"), Some(Prefix::Update));
        state.delivered(&edited.fp, "k", false);
        let empty = composed(None);
        assert_eq!(decide(&state, false, &empty, "k"), Some(Prefix::Update));
        state.delivered(&empty.fp, "k", false);
        assert_eq!(decide(&state, false, &empty, "k2"), None);
        state.conversation_replaced();
        assert_eq!(state.fallback_sent_fp, None);
        assert!(state.conversation_since.is_some());
    }

    /// Council A A5: a changed block a Codex channel only staged is not
    /// delivered. After native X, the layer is cleared and `/compact` goes
    /// first (no set rides it); a restart then brings up a Codex without a
    /// channel, and the next plain message still withdraws X.
    #[test]
    fn a_staged_block_is_not_delivered_until_the_adapter_reports_it() {
        let x = composed(Some("Use pnpm."));
        let empty = composed(None);
        let mut state = InstructionDelivery::default();
        state.launched(Some(&x.fp), true, true);
        state.reported(&x.fp, InstructionsVia::Channel);
        // The daemon hands the live channel the emptied block before the
        // `/compact`: staged only.
        state.staged(&empty.fp);
        assert_eq!(state.effective_fp.as_deref(), Some(x.fp.as_str()));
        assert_eq!(state.channel_sent_fp.as_deref(), Some(x.fp.as_str()));
        assert_eq!(state.last_sent_fp.as_deref(), Some(x.fp.as_str()));
        // While it is staged, the live channel carries it with its next
        // set: no message repeats it.
        assert_eq!(decide(&state, true, &empty, "k1"), None);
        // Staged state is the process's: never stored.
        let stored = serde_json::to_value(&state).unwrap();
        assert!(stored.get("staged_fp").is_none(), "{stored}");
        let mut restarted: InstructionDelivery = serde_json::from_value(stored).unwrap();
        assert_eq!(restarted.staged_fp, None);
        // A restart before any plain turn, on a Codex without a channel.
        restarted.launched(None, false, false);
        assert_eq!(
            decide(&restarted, false, &empty, "k2"),
            Some(Prefix::Update),
            "X is withdrawn: the emptied block never arrived"
        );
        // A respawn in the same daemon drops what the old process staged.
        state.launched(None, false, false);
        assert_eq!(state.staged_fp, None);
        assert_eq!(decide(&state, false, &empty, "k2"), Some(Prefix::Update));
    }

    /// Council A A5: the turn that carries the staged block reports it, and
    /// only then does the conversation hold it, superseding what it was
    /// given before. A report of another block is an ordinary delivery.
    #[test]
    fn the_reported_staged_block_is_what_the_conversation_holds() {
        let x = composed(Some("Use pnpm."));
        let edited = composed(Some("Use npm."));
        let mut state = InstructionDelivery::default();
        state.launched(Some(&x.fp), true, true);
        // An earlier session's message gave it another block.
        state.fallback_sent_fp = Some("older".into());
        state.staged(&edited.fp);
        // The set due after a compaction re-sends the launch block first:
        // not the staged one, so nothing it replaced is settled.
        state.reported(&x.fp, InstructionsVia::Channel);
        assert_eq!(state.staged_fp.as_deref(), Some(edited.fp.as_str()));
        assert_eq!(state.fallback_sent_fp.as_deref(), Some("older"));
        // The staged block goes with a turn Codex accepted.
        state.reported(&edited.fp, InstructionsVia::Channel);
        assert_eq!(state.staged_fp, None);
        assert_eq!(state.effective_fp.as_deref(), Some(edited.fp.as_str()));
        assert_eq!(state.launch_fp.as_deref(), Some(edited.fp.as_str()));
        assert_eq!(state.fallback_sent_fp, None);
        assert_eq!(decide(&state, true, &edited, "k1"), None);
        // After a restart on a channel-less Codex the conversation is
        // current.
        state.launched(None, false, false);
        assert_eq!(decide(&state, false, &edited, "k2"), None);

        // A staged block whose refused turn went in the message instead.
        let mut refused = InstructionDelivery::default();
        refused.launched(Some(&x.fp), true, true);
        refused.staged(&edited.fp);
        refused.reported(&edited.fp, InstructionsVia::Inband);
        assert_eq!(refused.staged_fp, None);
        assert_eq!(
            refused.fallback_sent_fp.as_deref(),
            Some(edited.fp.as_str())
        );
        assert_eq!(decide(&refused, false, &edited, "k"), None);
    }

    /// Council A A2: the check an adapter is handed asks the values rein
    /// holds at each write, not those held when it was handed over.
    #[tokio::test]
    async fn the_guard_asks_the_values_held_at_each_write() {
        struct Card(String);
        impl rein_core::secrets::LiveSecrets for Card {
            fn contains_live_secret(&self, text: &str) -> bool {
                text.contains(&self.0)
            }
        }
        let (_dir, service) = service().await;
        let value = format!("{}-{}", "harbor", "lantern-42");
        let text = format!("The staging password is {value}.");
        let guard = service.guard();
        assert!(!guard.holds_secret(&text));
        assert!(!service.holds_live_secret(&text));
        service
            .layers
            .store()
            .set_live_secrets(Arc::new(Card(value.clone())));
        assert!(guard.holds_secret(&text), "registered after the hand-over");
        assert!(service.holds_live_secret(&text));
        assert!(!guard.holds_secret("Use pnpm."));
    }

    #[test]
    fn the_native_channel_is_used_only_for_content_or_a_conversation_that_has_one() {
        let mut state = InstructionDelivery::default();
        assert!(!state.wants_channel(&composed(None)));
        assert!(state.wants_channel(&composed(Some("x"))));
        state.reported("fp", InstructionsVia::Channel);
        assert!(state.wants_channel(&composed(None)));
    }

    #[test]
    fn the_delivery_record_round_trips_and_an_old_row_reads_as_unknown() {
        let mut state = InstructionDelivery::default();
        state.launched(Some("abc"), true, true);
        state.delivered("def", "k", false);
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(
            serde_json::from_str::<InstructionDelivery>(&json).unwrap(),
            state
        );
        let old: InstructionDelivery = serde_json::from_str("{}").unwrap();
        assert_eq!(old.effective_fp, None);
    }

    #[test]
    fn a_dropped_layer_is_named_in_one_notice() {
        assert_eq!(dropped_notice(&[]), None);
        let notice = dropped_notice(&[Dropped::GlobalForBudget]).unwrap();
        assert!(notice.contains("5%"), "{notice}");
    }

    async fn service() -> (tempfile::TempDir, Arc<InstructionService>) {
        let dir = tempfile::tempdir().unwrap();
        let store = rein_memory::MemoryStore::open(dir.path().join("memory.db"))
            .await
            .unwrap();
        let service = InstructionService::open(LayerStore::new(store), "host".into()).await;
        (dir, Arc::new(service))
    }

    #[tokio::test]
    async fn saves_are_refused_for_size_and_secrets_and_stale_revisions() {
        let (_dir, service) = service().await;
        let global = InstructionLayerRef::Global;
        let saved = service
            .put(&global, "  Use pnpm.\u{200B}  ", None, 0, "person")
            .await
            .unwrap();
        let InstructionPutOutcome::Saved { layer } = saved else {
            panic!("{saved:?}");
        };
        assert_eq!(layer.body, "Use pnpm.");
        assert_eq!(layer.revision, 1);
        let stale = service
            .put(&global, "Use npm.", None, 0, "person")
            .await
            .unwrap();
        assert!(
            matches!(&stale, InstructionPutOutcome::Stale { current } if current.body == "Use pnpm."),
            "{stale:?}"
        );
        let big = service
            .put(&global, &"a".repeat(9_000), None, 1, "person")
            .await
            .unwrap();
        assert!(matches!(
            big,
            InstructionPutOutcome::Refused {
                refusal: InstructionRefusal::LayerTooLarge { .. }
            }
        ));
        let token = format!("glpat-{}{}", "Zx8Cv7Bn6Mq5Wr4T", "y3Ui2Op1As9Df0Gh");
        let secret = service
            .put(&global, &format!("token {token}"), None, 1, "person")
            .await
            .unwrap();
        assert!(matches!(
            secret,
            InstructionPutOutcome::Refused {
                refusal: InstructionRefusal::Secret { .. }
            }
        ));
        assert!(!format!("{secret:?}").contains(&token));
        // A project layer that inherits counts the global one in its total.
        service
            .put(&global, &"g".repeat(8_000), None, 1, "person")
            .await
            .unwrap();
        let project = InstructionLayerRef::Project {
            project_id: "git:abc".into(),
        };
        let total = service
            .put(&project, &"p".repeat(8_500), Some(true), 0, "person")
            .await
            .unwrap();
        assert!(matches!(
            total,
            InstructionPutOutcome::Refused {
                refusal: InstructionRefusal::LayerTooLarge { .. }
            }
        ));
        assert_eq!(service.history(&global).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_project_layer_that_does_not_inherit_composes_without_the_global_one() {
        let (_dir, service) = service().await;
        service
            .put(
                &InstructionLayerRef::Global,
                "Answer briefly.",
                None,
                0,
                "p",
            )
            .await
            .unwrap();
        let project = InstructionLayerRef::Project {
            project_id: "git:abc".into(),
        };
        service
            .put(&project, "Rust only.", Some(false), 0, "p")
            .await
            .unwrap();
        let view = service
            .effective(HarnessKind::Codex, None, Some("git:abc"), None, None)
            .await
            .unwrap();
        assert!(!view.text.contains("Answer briefly."), "{}", view.text);
        assert!(view.text.contains("Rust only."));
        // Codex takes the block as developer context (ADR-244).
        assert_eq!(view.channel, InstructionChannel::DeveloperContext);
        // The service reopens with its rows.
        let reopened = InstructionService::open(service.layers.clone(), "host".into()).await;
        assert_eq!(reopened.get(&project).await.unwrap().body, "Rust only.");
    }

    #[test]
    fn the_view_names_each_harness_channel_and_a_live_sessions_own_answer_wins() {
        use InstructionChannel::*;
        assert_eq!(view_channel(HarnessKind::ClaudeCode, None), SystemPrompt);
        assert_eq!(view_channel(HarnessKind::Codex, None), DeveloperContext);
        assert_eq!(view_channel(HarnessKind::Opencode, None), SessionEntry);
        assert_eq!(view_channel(HarnessKind::Antigravity, None), SystemPrompt);
        // A generic agent has one only if a live session says so.
        assert_eq!(view_channel(HarnessKind::Acp, None), FirstMessage);
        assert_eq!(view_channel(HarnessKind::Acp, Some(true)), SystemPrompt);
        // An old Codex, a refusal or a failed file: the message.
        assert_eq!(view_channel(HarnessKind::Codex, Some(false)), FirstMessage);
        assert_eq!(
            view_channel(HarnessKind::ClaudeCode, Some(false)),
            FirstMessage
        );
    }

    fn git_repo(file: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_init(dir.path(), file);
        dir
    }

    /// A one-commit repository holding `file`, made in `dir`.
    fn git_init(dir: &Path, file: &str) {
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@rein.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@rein.invalid")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q"]);
        std::fs::write(dir.join(file), file).unwrap();
        run(&["add", file]);
        run(&["commit", "-q", "-m", file]);
    }

    /// ADR-247: a project merged into another keeps applying its layer
    /// while the head has none; when both have one the head's applies, and
    /// the head's editor lists the other layer for "Merge them here".
    #[tokio::test]
    async fn a_merged_projects_layers_apply_head_first_and_the_editor_sees_both() {
        let (_dir, service) = service().await;
        let (a, b) = (git_repo("a"), git_repo("b"));
        let path = |dir: &tempfile::TempDir| dir.path().display().to_string();
        let head = service.project_for(&path(&a)).await.unwrap().key.clone();
        let alias = service.project_for(&path(&b)).await.unwrap().key.clone();
        assert_ne!(head, alias);
        let layer = |id: &str| InstructionLayerRef::Project {
            project_id: id.to_owned(),
        };
        service
            .put(&layer(&alias), "Use bun.", None, 0, "p")
            .await
            .unwrap();
        service
            .layers
            .store()
            .merge_projects(&alias, &head)
            .await
            .unwrap();
        service.forget_projects();
        // The head has none: the alias layer applies in both checkouts.
        for dir in [&a, &b] {
            let session = service.for_workspace(&path(dir), None).await;
            assert!(
                session.composed.block.contains("Use bun."),
                "{}",
                session.composed.block
            );
            assert_eq!(
                session.project.unwrap().project_id,
                head,
                "the key is the head"
            );
        }
        service
            .put(&layer(&head), "Use pnpm.", None, 0, "p")
            .await
            .unwrap();
        let session = service.for_workspace(&path(&b), None).await;
        assert!(session.composed.block.contains("Use pnpm."));
        assert!(!session.composed.block.contains("Use bun."));
        let view = service.get(&layer(&head)).await.unwrap();
        assert_eq!(view.merged_layers.len(), 1);
        assert_eq!(view.merged_layers[0].project.project_id, alias);
        assert_eq!(view.merged_layers[0].body, "Use bun.");
        assert_eq!(view.merged_into, None);
        // The alias's editor says where its instructions come from.
        let aliased = service.get(&layer(&alias)).await.unwrap();
        assert!(aliased.merged_layers.is_empty());
        assert_eq!(aliased.merged_into.unwrap().project_id, head);
        // The effective view for the alias id is what its sessions get.
        let effective = service
            .effective(HarnessKind::Codex, None, Some(&alias), None, None)
            .await
            .unwrap();
        assert!(effective.text.contains("Use pnpm."), "{}", effective.text);
        assert!(!effective.text.contains("Use bun."));
        assert_eq!(effective.project.unwrap().project_id, head);
    }

    /// A layer saved under a phase-1 key keeps applying: the registry is
    /// backfilled from it and the same repository resolves to the same key.
    #[tokio::test]
    async fn a_layer_keyed_before_the_registry_still_applies() {
        let (_dir, service) = service().await;
        let repo = git_repo("a");
        let path = repo.path().display().to_string();
        let root = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo.path())
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let key = format!("git:{root}");
        service
            .put(
                &InstructionLayerRef::Project {
                    project_id: key.clone(),
                },
                "Keep it short.",
                None,
                0,
                "p",
            )
            .await
            .unwrap();
        let session = service.for_workspace(&path, None).await;
        assert_eq!(session.project.unwrap().project_id, key);
        assert!(session.composed.block.contains("Keep it short."));
    }

    /// Titles, commit messages and pull request text are rein's own jobs:
    /// the person's layers never reach them (DESIGN §6.3).
    #[cfg(unix)]
    #[tokio::test]
    async fn text_generation_never_receives_the_layers() {
        use crate::text_generation::{TextGeneration as _, TextGenerationService};
        let (dir, service) = service().await;
        service
            .put(
                &InstructionLayerRef::Global,
                "Always sign off as ZEBRA-INSTRUCTION-7.",
                None,
                0,
                "person",
            )
            .await
            .unwrap();
        let agent_dir = tempfile::tempdir().unwrap();
        let script = agent_dir.path().join("fake-title-agent.sh");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-title-agent.sh"),
            &script,
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let titles = TextGenerationService::open_without_agents(dir.path())
            .unwrap()
            .with_file_keys()
            .unwrap()
            .with_agent_install(HarnessKind::ClaudeCode, &script);
        titles
            .thread_title(
                "Fix the build",
                dir.path().to_str().unwrap(),
                HarnessKind::ClaudeCode,
            )
            .await
            .unwrap();
        let argv = std::fs::read_to_string(agent_dir.path().join("argv.txt")).unwrap();
        let stdin = std::fs::read_to_string(agent_dir.path().join("stdin.txt")).unwrap();
        for seen in [&argv, &stdin] {
            assert!(!seen.contains("ZEBRA-INSTRUCTION-7"), "{seen}");
            assert!(!seen.contains("<rein_core>"), "{seen}");
        }
    }

    #[test]
    fn a_claude_conversation_that_got_an_update_is_told_again_when_the_block_reverts() {
        let a = composed(Some("Use pnpm."));
        let b = composed(Some("Use npm."));
        let mut state = InstructionDelivery::default();
        state.launched(Some(&a.fp), true, true);
        state.delivered(&b.fp, "k1", true);
        // Back to A: the conversation follows B's update, so A goes again.
        assert_eq!(decide(&state, true, &a, "k1"), Some(Prefix::Update));
        state.delivered(&a.fp, "k1", true);
        assert_eq!(decide(&state, true, &a, "k1"), None);
        assert_eq!(decide(&state, true, &a, "k2"), None);
    }

    #[test]
    fn a_layer_deleted_after_an_update_to_an_unknown_record_is_withdrawn() {
        let x = composed(Some("Be brief."));
        let empty = composed(None);
        let mut state = InstructionDelivery::default();
        state.launched(Some(&empty.fp), true, false);
        assert_eq!(decide(&state, true, &x, "k1"), Some(Prefix::Update));
        state.delivered(&x.fp, "k1", true);
        assert_eq!(decide(&state, true, &empty, "k1"), Some(Prefix::Update));
        state.delivered(&empty.fp, "k1", true);
        assert_eq!(decide(&state, true, &empty, "k2"), None);
    }

    #[test]
    fn a_block_given_in_a_message_before_the_channel_worked_is_replaced_once() {
        let a = composed(Some("Use pnpm."));
        let empty = composed(None);
        let mut state = InstructionDelivery::default();
        state.delivered(&a.fp, "k1", false);
        // A later session's channel holds the empty block; the message copy
        // of A still has to be withdrawn, and only once.
        state.launched(Some(&empty.fp), true, false);
        assert_eq!(decide(&state, true, &empty, "k2"), Some(Prefix::Update));
        state.delivered(&empty.fp, "k2", true);
        assert_eq!(decide(&state, true, &empty, "k3"), None);
    }

    #[test]
    fn a_cut_history_re_sends_what_was_given_in_a_message() {
        let a = composed(Some("Use pnpm."));
        let mut state = InstructionDelivery::default();
        state.delivered(&a.fp, "k1", false);
        assert_eq!(decide(&state, false, &a, "k1"), None);
        state.history_cut();
        assert_eq!(state.fallback_sent_fp.as_deref(), Some(STALE_FP));
        assert_eq!(decide(&state, false, &a, "k1"), Some(Prefix::Update));
        // Nothing given in a message: nothing to re-send.
        let mut quiet = InstructionDelivery::default();
        quiet.history_cut();
        assert_eq!(quiet.fallback_sent_fp, None);
        assert_eq!(decide(&quiet, false, &composed(None), "k"), None);
    }

    #[test]
    fn the_update_carries_the_memory_section() {
        let with_memory = compose(&ComposeInput {
            memory_section: Some("## rein memory\nSearch before you ask."),
            ..ComposeInput::default()
        });
        let update = with_memory.update();
        assert!(
            update.contains("## rein memory\nSearch before you ask."),
            "{update}"
        );
        assert!(update.find("## rein memory").unwrap() > update.find("<rein_core>").unwrap());
    }

    #[tokio::test]
    async fn a_stale_answer_never_rolls_the_cache_back() {
        let (_dir, service) = service().await;
        let mut row = LayerRow {
            id: LayerId::Global,
            body: "Newer.".into(),
            inherit_global: true,
            local_only: false,
            revision: 5,
            content_hash: String::new(),
            updated_at: Utc::now(),
            updated_by: "p".into(),
        };
        service.cache_newer(LayerId::Global, row.clone());
        row.body = "Older.".into();
        row.revision = 4;
        service.cache_newer(LayerId::Global, row);
        assert_eq!(service.row(&LayerId::Global).unwrap().body, "Newer.");
    }

    #[tokio::test]
    async fn the_effective_view_says_core_is_not_sent_to_a_channel_less_harness_with_nothing_to_add()
     {
        let (_dir, service) = service().await;
        let codex = service
            .effective(HarnessKind::Codex, None, None, None, None)
            .await
            .unwrap();
        let core = codex.blocks.last().unwrap();
        assert_eq!(core.state, rein_protocol::InstructionBlockState::NotSent);
        assert!(codex.text.is_empty());
        let claude = service
            .effective(HarnessKind::ClaudeCode, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(
            claude.blocks.last().unwrap().state,
            rein_protocol::InstructionBlockState::Included
        );
        let facts = ThreadInstructionFacts {
            harness: HarnessKind::ClaudeCode,
            workspace_path: String::new(),
            context_window: None,
            delivery: InstructionDelivery::default(),
            channel_applied: None,
            session_key: None,
            resumes: false,
        };
        service
            .put(&InstructionLayerRef::Global, "Be brief.", None, 0, "p")
            .await
            .unwrap();
        // Start them fresh: the next launch's append carries the block.
        let fresh = service
            .effective(HarnessKind::ClaudeCode, None, None, None, Some(&facts))
            .await
            .unwrap();
        assert_eq!(
            fresh.thread.unwrap().status,
            ThreadInstructionStatus::Current
        );
        let resumed = service
            .effective(
                HarnessKind::ClaudeCode,
                None,
                None,
                None,
                Some(&ThreadInstructionFacts {
                    resumes: true,
                    ..facts
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            resumed.thread.unwrap().status,
            ThreadInstructionStatus::UpdatePending
        );
    }

    /// Council A A9: "Don't use my all-projects instructions here" on a
    /// project with no text of its own still turns the global layer off,
    /// in the effective view and in what a session is given.
    #[tokio::test]
    async fn a_blank_project_layer_that_turns_the_global_one_off_is_honoured() {
        let (_dir, service) = service().await;
        service
            .put(
                &InstructionLayerRef::Global,
                "Answer briefly.",
                None,
                0,
                "p",
            )
            .await
            .unwrap();
        let project = InstructionLayerRef::Project {
            project_id: "git:abc".into(),
        };
        let saved = service
            .put(&project, "", Some(false), 0, "p")
            .await
            .unwrap();
        assert!(
            matches!(&saved, InstructionPutOutcome::Saved { layer } if !layer.inherit_global),
            "{saved:?}"
        );
        let view = service
            .effective(HarnessKind::ClaudeCode, None, Some("git:abc"), None, None)
            .await
            .unwrap();
        assert!(!view.text.contains("Answer briefly."), "{}", view.text);
        assert_eq!(
            view.blocks[0].state,
            rein_protocol::InstructionBlockState::NotInherited
        );
        let session = service.compose_for(
            Some(InstructionProject {
                project_id: "git:abc".into(),
                name: "abc".into(),
            }),
            &[],
            None,
        );
        assert!(!session.composed.block.contains("Answer briefly."));
        assert!(!session.composed.meaningful);
    }

    /// Council A A10: another repository checked out at the same path within
    /// the cache's minute is resolved again, never given the old project's
    /// layer; and an answer older than a minute is not trusted when git does
    /// not answer.
    #[tokio::test]
    async fn a_checkout_replaced_at_the_same_path_is_resolved_again() {
        let (_dir, service) = service().await;
        let repo = git_repo("a");
        let path = repo.path().display().to_string();
        let first = service.project_for(&path).await.unwrap();
        std::fs::remove_dir_all(repo.path().join(".git")).unwrap();
        std::fs::remove_file(repo.path().join("a")).unwrap();
        git_init(repo.path(), "b");
        // Asked again at once: git is asked too, and sees another history.
        let second = service.project_for(&path).await.unwrap();
        assert_ne!(
            first.roots, second.roots,
            "the replaced checkout is resolved again, not served from the cache"
        );
        // A minute later git stops answering: no project, not the last one.
        if let Some((at, _)) = service
            .projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&path)
            && let Some(old) = Instant::now().checked_sub(PROJECT_TTL * 2)
        {
            *at = old;
        }
        service.use_git_for_tests(PathBuf::from("/nonexistent/rein-test-git"));
        assert!(service.project_for(&path).await.is_none());
    }

    /// Council A A10 (round 2): a failed probe inside the cache's minute
    /// never reuses the cached project. Project A is resolved and its layer
    /// applies; another repository replaces it at the same path and git
    /// stops answering at once. The lookup fails closed: no project, no
    /// layer of A's in the block, and a save aimed at the folder is refused.
    /// Once git answers again the folder is resolved as the new checkout.
    #[tokio::test]
    async fn a_failed_probe_inside_the_minute_never_reuses_the_cached_project() {
        let (_dir, service) = service().await;
        let repo = git_repo("a");
        let path = repo.path().display().to_string();
        let first = service.project_for(&path).await.unwrap();
        service
            .put(
                &InstructionLayerRef::Project {
                    project_id: first.key.clone(),
                },
                "Only for project A.",
                None,
                0,
                "p",
            )
            .await
            .unwrap();
        assert!(
            service
                .for_workspace(&path, None)
                .await
                .composed
                .block
                .contains("Only for project A.")
        );
        // Another repository at the same path, and a git that fails.
        std::fs::remove_dir_all(repo.path().join(".git")).unwrap();
        std::fs::remove_file(repo.path().join("a")).unwrap();
        git_init(repo.path(), "b");
        service.use_git_for_tests(PathBuf::from("/nonexistent/rein-test-git"));
        // The entry is fresh: well inside the cache's minute.
        assert!(
            service
                .projects
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&path)
                .is_some_and(|(at, _)| at.elapsed() < PROJECT_TTL)
        );
        assert!(service.project_for(&path).await.is_none());
        let session = service.for_workspace(&path, None).await;
        assert!(session.project.is_none());
        assert!(!session.composed.block.contains("Only for project A."));
        let refused = service
            .put(
                &InstructionLayerRef::Workspace {
                    workspace_path: path.clone(),
                },
                "Written for the folder.",
                None,
                0,
                "p",
            )
            .await;
        assert!(
            matches!(
                refused,
                Ok(InstructionPutOutcome::Refused {
                    refusal: InstructionRefusal::ProjectUnresolved
                })
            ),
            "a save aimed at an unverified folder is refused: {refused:?}"
        );
        // Git answers again: the new checkout, not A.
        service.use_git_for_tests(PathBuf::from("git"));
        let second = service.project_for(&path).await.unwrap();
        assert_ne!(first.roots, second.roots);
        assert!(
            !service
                .for_workspace(&path, None)
                .await
                .composed
                .block
                .contains("Only for project A.")
        );
    }

    /// Council A A1: a value rein holds only after the block was composed
    /// (an agent's 1Password value, a new secret card) never reaches the
    /// kept snapshot, and the next composition leaves the layer out.
    #[tokio::test]
    async fn a_value_held_after_composition_is_never_kept_or_sent_again() {
        struct Card(String);
        impl rein_core::secrets::LiveSecrets for Card {
            fn contains_live_secret(&self, text: &str) -> bool {
                text.contains(&self.0)
            }
        }
        let (_dir, service) = service().await;
        let value = format!("{}-{}", "harbor", "lantern-42");
        service
            .put(
                &InstructionLayerRef::Global,
                &format!("The staging password is {value}."),
                None,
                0,
                "p",
            )
            .await
            .unwrap();
        let before = service.compose_for(None, &[], None);
        assert!(before.composed.block.contains(&value));
        service
            .layers
            .store()
            .set_live_secrets(Arc::new(Card(value.clone())));
        service.remember_sent(&before.composed);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            service.layers.snapshot(&before.composed.fp).await.unwrap(),
            None
        );
        let after = service.compose_for(None, &[], None);
        assert!(!after.composed.block.contains(&value));
        assert_eq!(after.composed.dropped, [Dropped::GlobalSecret]);
        // A block without it is kept as before.
        service.remember_sent(&after.composed);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            service
                .layers
                .snapshot(&after.composed.fp)
                .await
                .unwrap()
                .is_some()
        );
    }

    /// Council A P2-2: an idle Codex thread whose next start's channel
    /// carries the current block says it is current; an in-band update of
    /// another block still owes a correction.
    #[tokio::test]
    async fn an_idle_channel_thread_is_current_when_its_next_start_carries_the_block() {
        let (_dir, service) = service().await;
        service
            .put(&InstructionLayerRef::Global, "Be brief.", None, 0, "p")
            .await
            .unwrap();
        let current = service.compose_for(None, &[], None).composed.fp;
        let mut delivery = InstructionDelivery::default();
        delivery.launched(Some(&current), true, true);
        let facts = ThreadInstructionFacts {
            harness: HarnessKind::Codex,
            workspace_path: String::new(),
            context_window: None,
            delivery: delivery.clone(),
            channel_applied: None,
            session_key: None,
            resumes: true,
        };
        let idle = service
            .effective(HarnessKind::Codex, None, None, None, Some(&facts))
            .await
            .unwrap();
        assert_eq!(
            idle.thread.unwrap().status,
            ThreadInstructionStatus::Current
        );
        delivery.delivered("another-block", "k1", true);
        let owed = service
            .effective(
                HarnessKind::Codex,
                None,
                None,
                None,
                Some(&ThreadInstructionFacts { delivery, ..facts }),
            )
            .await
            .unwrap();
        assert_eq!(
            owed.thread.unwrap().status,
            ThreadInstructionStatus::UpdatePending
        );
    }
}
