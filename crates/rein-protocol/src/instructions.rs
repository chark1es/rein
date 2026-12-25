//! The person's own instructions for every harness (ADR-242).
//!
//! Two layers the person writes: one for all projects and one per project,
//! which can also turn the all-projects layer off for that project. The
//! daemon composes them with rein's own locked rules ("rein core") into one
//! block every harness session receives, fingerprints it, and sends a
//! changed block to running conversations with their next message. Layers
//! are stored per computer, whether or not memory is on.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::HarnessKind;
use crate::ids::ThreadId;

/// Longest one layer may be, in bytes of UTF-8. A longer save is refused,
/// never cut.
pub const INSTRUCTION_LAYER_MAX_BYTES: usize = 8 * 1024;
/// Longest the layers that apply together may be, in bytes.
pub const INSTRUCTION_LAYERS_TOTAL_MAX_BYTES: usize = 16 * 1024;

/// Which layer a request names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstructionLayerRef {
    /// The instructions for every project.
    Global,
    /// One project's, by its project id (`git:…` or `path:…`).
    Project {
        /// The project id.
        project_id: String,
    },
    /// The project a folder belongs to; the daemon resolves it the way it
    /// resolves a thread's project.
    Workspace {
        /// An absolute folder on the computer.
        workspace_path: String,
    },
}

/// A project as the instructions name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InstructionProject {
    /// `git:<root commit>` or `path:<hash>`: the same id memory uses.
    pub project_id: String,
    /// The repository or folder name.
    pub name: String,
}

/// One layer as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InstructionLayer {
    /// The project, for a project layer.
    #[ts(optional = nullable)]
    pub project: Option<InstructionProject>,
    /// The text; empty means the layer is not used.
    pub body: String,
    /// Project layers: `false` means the all-projects layer does not apply
    /// to this project. Always `true` for the all-projects layer.
    pub inherit_global: bool,
    /// The stored revision; 0 for a layer never saved. A save names the
    /// revision it started from.
    #[ts(type = "number")]
    pub revision: u64,
    /// When it was last saved.
    #[ts(optional = nullable)]
    pub updated_at: Option<DateTime<Utc>>,
    /// Project layers, on the head of a merged project only: the non-empty
    /// layers of the projects merged into it, newest first (ADR-247). The
    /// head's own layer wins when it has one, else the first of these. Older
    /// daemons did not send it.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<InstructionMergedLayer>>")]
    pub merged_layers: Vec<InstructionMergedLayer>,
    /// Project layers: the project this one is merged into, whose
    /// instructions apply instead (ADR-247). Older daemons did not send it.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub merged_into: Option<InstructionProject>,
}

/// A layer of a project merged into another (ADR-247).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InstructionMergedLayer {
    /// The merged project.
    pub project: InstructionProject,
    /// Its text.
    pub body: String,
    /// Its stored revision, for clearing it after a merge.
    #[ts(type = "number")]
    pub revision: u64,
}

/// One saved version of a layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InstructionRevision {
    /// Its revision number.
    #[ts(type = "number")]
    pub revision: u64,
    /// The text of that version.
    pub body: String,
    /// The inherit switch of that version.
    pub inherit_global: bool,
    /// When it was saved.
    pub at: DateTime<Utc>,
}

/// The kind of credential a refused layer looked like. The value itself is
/// never echoed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InstructionSecretKind {
    /// A key or token with a known vendor prefix.
    ApiKey,
    /// An `Authorization:`/`Bearer` header value.
    AuthorizationHeader,
    /// A PEM private key block.
    PrivateKey,
    /// A JSON Web Token.
    Jwt,
    /// `PASSWORD=…` and similar assignments.
    SecretAssignment,
    /// A URL with a password in it.
    UrlCredentials,
    /// A long random-looking string.
    RandomToken,
    /// A value rein holds right now (a secret-card value, one of its tokens).
    LiveValue,
}

/// Why a save was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum InstructionRefusal {
    /// The layer is longer than [`INSTRUCTION_LAYER_MAX_BYTES`].
    LayerTooLarge {
        /// Its size after cleaning.
        bytes: u32,
        /// The limit.
        limit: u32,
    },
    /// This layer and the one that applies with it are longer than
    /// [`INSTRUCTION_LAYERS_TOTAL_MAX_BYTES`].
    TotalTooLarge {
        /// Their size together.
        bytes: u32,
        /// The limit.
        limit: u32,
    },
    /// The text looked like a credential.
    Secret {
        /// What it looked like.
        kind: InstructionSecretKind,
    },
    /// The folder's project could not be told (git did not answer).
    ProjectUnresolved,
}

/// What a save did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum InstructionPutOutcome {
    /// Stored.
    Saved {
        /// The layer as stored now.
        layer: InstructionLayer,
    },
    /// The layer changed since the editor read it (another device or
    /// window saved first); nothing was written.
    Stale {
        /// The layer as stored now.
        current: InstructionLayer,
    },
    /// Not stored.
    Refused {
        /// Why.
        refusal: InstructionRefusal,
    },
}

/// Where a block of the effective prompt comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InstructionSource {
    /// The person's all-projects layer.
    Global,
    /// The person's project layer.
    Project,
    /// rein's own locked rules.
    Core,
}

/// Whether a block is part of what the harness receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InstructionBlockState {
    /// Sent.
    Included,
    /// Nothing written.
    Empty,
    /// The project layer turns the all-projects layer off here.
    NotInherited,
    /// Left out whole because the layers together would take more than 5%
    /// of the model's context window.
    DroppedForBudget,
    /// Left out because it now looks like it holds a credential.
    DroppedSecret,
    /// Left out whole because the stored text breaks a layer's rules (longer
    /// than a layer may be, or holding hidden control characters): one that
    /// reached the store some other way than a save, such as a sync.
    DroppedInvalid,
    /// rein core, not sent to a harness without an instruction channel while
    /// the block has nothing to add; rein's display guidance reaches it
    /// through rein's MCP tools.
    NotSent,
}

/// One block of the effective prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InstructionBlock {
    /// Where it comes from.
    pub source: InstructionSource,
    /// Whether it is sent.
    pub state: InstructionBlockState,
    /// Its text as the harness receives it (escaped and wrapped).
    pub text: String,
    /// Its size in bytes.
    pub bytes: u32,
    /// Estimated tokens (four bytes per token, rounded up).
    pub tokens: u32,
}

/// How a harness receives the stable block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InstructionChannel {
    /// Appended to the harness's own system prompt (Claude Code, and
    /// Antigravity or an ACP agent that advertises it).
    SystemPrompt,
    /// Sent with the first message of each session, and again with the
    /// next message whenever it changes.
    FirstMessage,
    /// Developer context the harness keeps in the conversation, sent with
    /// the first turn of each session (Codex, ADR-244).
    DeveloperContext,
    /// An instruction entry stored with the harness's session (OpenCode,
    /// ADR-244).
    SessionEntry,
}

/// Whether a thread's conversation holds the current instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThreadInstructionStatus {
    /// It holds the current block (or there is nothing to send).
    Current,
    /// The next message carries an update.
    UpdatePending,
}

/// What one thread received.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadInstructions {
    /// Current, or an update goes with the next message.
    pub status: ThreadInstructionStatus,
    /// The fingerprint last sent into its conversation, if any.
    #[ts(optional = nullable)]
    pub sent_fp: Option<String>,
    /// The text sent under `sent_fp`, while rein keeps it (30 days unused).
    #[ts(optional = nullable)]
    pub sent_text: Option<String>,
}

/// The instructions a harness receives in one project, block by block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EffectiveInstructions {
    /// The harness asked about.
    pub harness: HarnessKind,
    /// The project, when one was named or resolved.
    #[ts(optional = nullable)]
    pub project: Option<InstructionProject>,
    /// The fingerprint of the stable block.
    pub fp: String,
    /// The person's layers, then rein core, in the order sent.
    pub blocks: Vec<InstructionBlock>,
    /// The whole block as the harness's channel receives it.
    pub text: String,
    /// How this harness receives it.
    pub channel: InstructionChannel,
    /// Repository instruction files the harness loads itself
    /// (`CLAUDE.md`, `AGENTS.md`), as absolute paths that exist.
    pub harness_files: Vec<String>,
    /// Per thread, when one was named.
    #[ts(optional = nullable)]
    pub thread: Option<ThreadInstructions>,
}

/// One instructions operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InstructionsRequest {
    /// One layer (an unsaved one reads as empty, revision 0).
    Get {
        /// Which layer.
        layer: InstructionLayerRef,
    },
    /// Saves a layer. Answered with [`InstructionPutOutcome`].
    Put {
        /// Which layer.
        layer: InstructionLayerRef,
        /// The new text; empty turns the layer off.
        body: String,
        /// Project layers: whether the all-projects layer still applies.
        #[serde(default)]
        #[ts(optional = nullable)]
        inherit_global: Option<bool>,
        /// The revision the editor started from (0 for a new layer).
        #[ts(type = "number")]
        base_revision: u64,
    },
    /// A layer's saved versions, newest first.
    History {
        /// Which layer.
        layer: InstructionLayerRef,
    },
    /// What a harness receives in a project (and, with a thread, what that
    /// thread was sent).
    Effective {
        /// The harness.
        harness: HarnessKind,
        /// A folder whose project to use.
        #[serde(default)]
        #[ts(optional = nullable)]
        workspace_path: Option<String>,
        /// Or a project id.
        #[serde(default)]
        #[ts(optional = nullable)]
        project_id: Option<String>,
        /// A thread whose delivery to report; its harness and folder are
        /// used when the others are not given.
        #[serde(default)]
        #[ts(optional = nullable)]
        thread_id: Option<ThreadId>,
    },
}

impl InstructionsRequest {
    /// The pairing scope a request needs: reading is viewing, and saving
    /// changes what every agent on the computer is told, like a setting.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, View};
        match self {
            Self::Get { .. } | Self::History { .. } | Self::Effective { .. } => View,
            Self::Put { .. } => Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_in_the_wire_shape() {
        let put: InstructionsRequest = serde_json::from_value(serde_json::json!({
            "type": "put",
            "layer": { "kind": "project", "project_id": "git:abc" },
            "body": "Use pnpm.",
            "inherit_global": false,
            "base_revision": 3
        }))
        .unwrap();
        assert_eq!(
            put,
            InstructionsRequest::Put {
                layer: InstructionLayerRef::Project {
                    project_id: "git:abc".into()
                },
                body: "Use pnpm.".into(),
                inherit_global: Some(false),
                base_revision: 3,
            }
        );
        assert_eq!(put.required_scope(), crate::connect::PairScope::Admin);
        let effective: InstructionsRequest = serde_json::from_value(serde_json::json!({
            "type": "effective",
            "harness": "codex"
        }))
        .unwrap();
        assert_eq!(effective.required_scope(), crate::connect::PairScope::View);
        let refused = InstructionPutOutcome::Refused {
            refusal: InstructionRefusal::Secret {
                kind: InstructionSecretKind::ApiKey,
            },
        };
        assert_eq!(
            serde_json::to_value(&refused).unwrap(),
            serde_json::json!({ "outcome": "refused", "refusal": { "reason": "secret", "kind": "api_key" } })
        );
    }
}
