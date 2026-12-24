//! What the apps see of vault sync (ADR-249): Settings → Sync, the
//! computers to trust with end-to-end data, and an instruction layer's
//! conflicted draft. The vault records themselves ([`crate::vault_sync`])
//! never reach an app: phones and browsers never hold the vault key.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::instructions::{InstructionLayerRef, InstructionSecretKind};

/// One vault operation on a computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VaultRequest {
    /// Where sync stands on this computer.
    Status,
    /// Sync now rather than on the next timer.
    SyncNow,
    /// "Copy my memory into this account": notes, layers and projects that
    /// synced with another account start syncing with this one.
    CopyIntoAccount,
    /// A layer's conflicted draft, if one is kept.
    Draft {
        /// The layer.
        layer: InstructionLayerRef,
    },
    /// "Use mine": saves the draft as the layer, which then syncs.
    UseDraft {
        /// The layer.
        layer: InstructionLayerRef,
        /// The revision in use the person compared the draft with: a layer
        /// that moved on since answers stale and nothing is saved. Required:
        /// a request without it answers stale.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        base_revision: Option<u64>,
        /// The draft shown ([`VaultDraft::draft_rev`]): a draft that a later
        /// pull replaced, or that was discarded, answers stale and nothing
        /// is saved. Required: a request without it answers stale.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        draft_rev: Option<u64>,
    },
    /// "Keep theirs": forgets the draft shown.
    DiscardDraft {
        /// The layer.
        layer: InstructionLayerRef,
        /// The revision in use the person compared the draft with: a layer
        /// that moved on since forgets nothing (the dialog compares again).
        /// Required, like `draft_rev`: without both nothing is forgotten.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        base_revision: Option<u64>,
        /// The draft shown: only that one is forgotten; one a later pull
        /// kept stays and comes back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        draft_rev: Option<u64>,
    },
    /// Clears the notices up to `through`.
    DismissNotices {
        /// The last notice read.
        #[ts(type = "number")]
        through: i64,
    },
}

impl VaultRequest {
    /// The pairing scope this request needs (like a setting).
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, View};
        match self {
            Self::Status | Self::Draft { .. } => View,
            _ => Admin,
        }
    }
}

/// Where vault sync stands on a computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum VaultSyncState {
    /// The account's switch is off.
    Off,
    /// This computer is not signed in to rein-connect.
    SignedOut,
    /// The rein-connect it uses has no vault yet.
    NeedsUpdate,
    /// No trusted computer has shared the vault key with this one yet.
    /// Everything works here; changes wait.
    WaitingForKey,
    /// Syncing now.
    Syncing,
    /// Up to date.
    Synced,
    /// rein-connect could not be reached; retrying.
    Offline,
    /// Something on this computer failed; retrying.
    Failed,
    /// rein-connect refused some changes for an account limit (records,
    /// deletes or edits this month); they wait here and go out once the
    /// limit allows. Never shown as "Up to date" (final council C P1-16).
    Limited,
}

/// Which kind of record an item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum VaultItemKind {
    /// A memory note.
    Memory,
    /// A project record.
    Project,
    /// An instruction layer.
    Prompt,
}

/// Why an item does not sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum VaultHoldReason {
    /// It holds something that looks like a credential (named by kind,
    /// never by value).
    Secret {
        /// What it looked like.
        secret: InstructionSecretKind,
    },
    /// It is larger than a synced record may be.
    TooLarge,
}

/// A note, project or layer held back from sync, or quarantined on pull.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VaultItem {
    /// Its kind.
    pub kind: VaultItemKind,
    /// Its local id (a memory id, a project id, a layer id).
    pub id: String,
    /// Its title, name or layer; empty when the title is what was held.
    pub title: String,
    /// Why.
    pub reason: VaultHoldReason,
    /// When.
    pub at: DateTime<Utc>,
}

/// A computer of the account this one has not been told to trust with
/// end-to-end data. One decision covers MCP secrets, memory and
/// instructions (ADR-136's mutual confirmation).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VaultTrustAsk {
    /// Its connect device id.
    pub device_id: String,
    /// Its name.
    pub name: String,
    /// Its key's fingerprint, compared on both screens.
    pub fingerprint: String,
    /// The person confirmed it before, with another key.
    pub key_changed: bool,
}

/// Something to tell the person once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VaultNotice {
    /// Its order.
    #[ts(type = "number")]
    pub seq: i64,
    /// The note restored because it was edited on another computer.
    pub title: String,
    /// That computer's name.
    pub computer: String,
    /// When.
    pub at: DateTime<Utc>,
}

/// Vault sync on one computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VaultStatus {
    /// Where it stands.
    pub state: VaultSyncState,
    /// The account's switch as last read; `None` before it was read.
    pub account_on: Option<bool>,
    /// Memory is on here, so notes sync (layers and projects sync either way).
    pub memory_on: bool,
    /// Changes waiting to sync.
    pub waiting: u32,
    /// The last time a sync finished.
    pub last_synced_at: Option<DateTime<Utc>>,
    /// The last failure, in words.
    pub error: Option<String>,
    /// Held back from the push.
    pub held: Vec<VaultItem>,
    /// Pulled and quarantined: never used, listed for review.
    pub quarantined: Vec<VaultItem>,
    /// Pulled records that could not be opened (tried again once a key
    /// arrives).
    pub unreadable: u32,
    /// Notes and layers that belong to another account this computer was
    /// signed in to; they sync again only after "Copy my memory into this
    /// account".
    pub detached: u32,
    /// Computers to decide about.
    pub trust: Vec<VaultTrustAsk>,
    /// This computer's key fingerprint, to compare on the other screen.
    pub this_fingerprint: Option<String>,
    /// Notices.
    pub notices: Vec<VaultNotice>,
}

/// A layer's conflicted draft: this computer's text, kept while another
/// computer's is in use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VaultDraft {
    /// This computer's text.
    pub body: String,
    /// Its inherit flag.
    pub inherit_global: bool,
    /// The computer whose text is in use.
    pub from_computer: String,
    /// When it was kept.
    pub at: DateTime<Utc>,
    /// Which kept draft this is: a local id never reused (not a relay
    /// revision, which a vault reset or another account repeats), so a
    /// later pull that keeps another draft gives it another number. "Use
    /// mine" and "Keep theirs" name it. Older daemons did not send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub draft_rev: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_in_the_wire_shape() {
        let request: VaultRequest = serde_json::from_value(serde_json::json!({
            "type": "use_draft",
            "layer": { "kind": "global" },
        }))
        .unwrap();
        assert_eq!(
            request,
            VaultRequest::UseDraft {
                layer: InstructionLayerRef::Global,
                base_revision: None,
                draft_rev: None,
            }
        );
        // The dialog names the revision and the draft it showed.
        let named: VaultRequest = serde_json::from_value(serde_json::json!({
            "type": "discard_draft",
            "layer": { "kind": "global" },
            "base_revision": 3,
            "draft_rev": 7,
        }))
        .unwrap();
        assert_eq!(
            named,
            VaultRequest::DiscardDraft {
                layer: InstructionLayerRef::Global,
                base_revision: Some(3),
                draft_rev: Some(7),
            }
        );
        assert_eq!(
            VaultRequest::Status.required_scope(),
            crate::connect::PairScope::View
        );
        assert_eq!(
            VaultRequest::SyncNow.required_scope(),
            crate::connect::PairScope::Admin
        );
        let reason = serde_json::to_value(VaultHoldReason::Secret {
            secret: InstructionSecretKind::LiveValue,
        })
        .unwrap();
        assert_eq!(reason["reason"], "secret");
        assert_eq!(reason["secret"], "live_value");
    }
}
