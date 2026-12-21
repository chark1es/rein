//! The vault: end-to-end-encrypted records synced between the account's
//! daemons through rein-connect (ADR-248).
//!
//! Memory notes, project records and instruction layers travel as
//! [`VaultRecord`]s sealed under the account vault key (AVK), which only the
//! account's daemons hold. rein-connect orders writes per record by
//! compare-and-swap on opaque metadata (kind, an HMAC record id, revisions,
//! the edit id, the epoch, the author device and the `deleted` flag) and
//! never sees content, scopes, project ids or roots.
//!
//! A delete is the same record (same `rid`) with `deleted: true`, so a
//! delete and an edit of one note compete for one CAS slot (there is no
//! tombstone kind). rein-connect keeps deleted records: they are the synced
//! tombstones.
//!
//! The types here are between a daemon and rein-connect; no app sees them.
//! Phones and browsers never hold the AVK and read through daemons.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The header a vault push carries: the vault switch revision the daemon
/// read as on right before sending. rein-connect refuses the push unless the
/// switch is on at exactly that revision (the ADR-135 rule, for the vault's
/// own switch).
pub const VAULT_SYNC_REVISION_HEADER: &str = "x-rein-vault-sync-revision";

/// The error code rein-connect answers every vault call with while the
/// account's vault switch is off, or moved since the daemon read it.
pub const VAULT_SYNC_OFF: &str = "vault_sync_off";

/// Most records in one push.
pub const VAULT_MAX_PUSH_RECORDS: usize = 256;
/// Most ciphertext bytes (decoded) in one push.
pub const VAULT_MAX_PUSH_BYTES: usize = 4 * 1024 * 1024;
/// Records are padded to a multiple of this many bytes before sealing, so
/// rein-connect learns a size class, never an exact length.
pub const VAULT_PAD: usize = 256;
/// The largest padded plaintext of one record: 16 KiB. rein-connect checks
/// it on the ciphertext (padded plaintext plus the tag).
pub const VAULT_MAX_PADDED: usize = 16 * 1024;
/// The XChaCha20-Poly1305 tag length.
pub const VAULT_TAG_LEN: usize = 16;
/// The XChaCha20-Poly1305 nonce length.
pub const VAULT_NONCE_LEN: usize = 24;
/// Length of a record id: 22 base64url characters of an HMAC.
pub const VAULT_RID_LEN: usize = 22;
/// Length of an epoch's random key id, in bytes.
pub const VAULT_KEY_ID_LEN: usize = 16;
/// Most live (not deleted) records per account.
pub const VAULT_MAX_LIVE_RECORDS: u64 = 50_000;
/// Most deleted records (synced tombstones) per account, counted apart from
/// the live limit.
pub const VAULT_MAX_DELETED_RECORDS: u64 = 250_000;
/// The largest padded payload of a delete: a tombstone carries a content
/// hash, a scope, a project id and who deleted it, never the note.
pub const VAULT_MAX_TOMBSTONE_PADDED: usize = 1024;
/// Most accepted edits rein-connect remembers per account (30 days).
pub const VAULT_MAX_EDIT_DECISIONS: u64 = 500_000;
/// The word `POST /v1/vault/reset` must carry.
pub const VAULT_RESET_CONFIRM: &str = "RESET";
/// Most records in one pull answer.
pub const VAULT_MAX_PULL: u32 = 500;
/// Pushes one daemon may make per minute.
pub const VAULT_PUSHES_PER_MINUTE: u32 = 120;
/// Most key wraps in one `PUT /v1/vault/wraps`.
pub const VAULT_MAX_WRAPS: usize = 256;
/// The longest sealed key wrap rein-connect stores.
pub const VAULT_MAX_WRAP: usize = 512;

/// What a record holds. Exactly these three; a delete is a record of its
/// own kind with `deleted: true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultKind {
    /// A memory note.
    Memory,
    /// A project identity record.
    Project,
    /// An instruction layer.
    Prompt,
}

impl VaultKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::Memory, Self::Project, Self::Prompt];

    /// The kind's wire and database name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Project => "project",
            Self::Prompt => "prompt",
        }
    }

    /// Parses [`Self::as_str`].
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// One record as a daemon pushes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRecord {
    /// What it holds.
    pub kind: VaultKind,
    /// The record id: base64url of `HMAC(K_idx, kind ‖ 0 ‖ logical id)`,
    /// first 22 characters.
    pub rid: String,
    /// The revision this edit is based on; 0 creates the record. Accepted,
    /// the record becomes revision `base_rev + 1`.
    pub base_rev: u64,
    /// The edit's id (a UUID): a push sent again gets the same answer.
    pub edit_id: String,
    /// The AVK epoch the record is sealed under.
    pub epoch: u32,
    /// The pushing daemon's connect device id; rein-connect refuses any
    /// other.
    pub author_device: String,
    /// The record is a delete (the synced tombstone of its rid).
    pub deleted: bool,
    /// The 24-byte nonce, base64url.
    pub nonce: String,
    /// The sealed, padded payload, base64url.
    pub ciphertext: String,
}

/// `POST /v1/vault/push`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPush {
    /// At most [`VAULT_MAX_PUSH_RECORDS`], at most [`VAULT_MAX_PUSH_BYTES`]
    /// of ciphertext together.
    pub records: Vec<VaultRecord>,
}

/// Why rein-connect did not take a record that was not stale. None is
/// recorded as the edit's decision: the same edit may be pushed again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultRefusal {
    /// The account holds [`VAULT_MAX_LIVE_RECORDS`] live records.
    LiveLimit,
    /// The account holds [`VAULT_MAX_DELETED_RECORDS`] deleted records.
    DeletedLimit,
    /// The record is sealed under an epoch older than the account's current
    /// one: new writes use the newest key (ADR-248). Seal it again.
    OldEpoch,
    /// The account made [`VAULT_MAX_EDIT_DECISIONS`] accepted edits in the
    /// last 30 days.
    EditLimit,
}

/// What became of one pushed record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VaultPushOutcome {
    /// Stored as revision `rev` at sequence `seq`.
    Accepted {
        /// The record's revision now (`base_rev + 1`).
        rev: u64,
        /// Its place in the account's order.
        seq: u64,
    },
    /// Another edit got there first: the record is at `stored_rev` (0: it
    /// does not exist). Pull, merge and push again on that base. Not
    /// recorded: revisions only grow, so the same edit stays stale, and the
    /// merged record may reuse the edit id on its new base.
    Stale {
        /// The revision rein-connect holds.
        stored_rev: u64,
    },
    /// Not taken, and not decided: see [`VaultRefusal`].
    Refused {
        /// Why.
        reason: VaultRefusal,
        /// The account's current epoch, for [`VaultRefusal::OldEpoch`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u32>,
    },
}

/// The answer for one pushed record, in push order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAck {
    /// The record's kind.
    pub kind: VaultKind,
    /// The record id.
    pub rid: String,
    /// The edit.
    pub edit_id: String,
    /// What became of it.
    #[serde(flatten)]
    pub outcome: VaultPushOutcome,
}

/// The answer to [`VaultPush`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPushResponse {
    /// One per pushed record, in order.
    pub acks: Vec<VaultAck>,
    /// The account's sequence after the push.
    pub last_seq: u64,
}

/// `POST /v1/vault/pull`: records after a sequence, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPull {
    /// Records with a sequence above this one (0: from the start).
    #[serde(default)]
    pub after_seq: u64,
    /// At most this many records (default and maximum
    /// [`VAULT_MAX_PULL`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// One record as rein-connect serves it: the latest revision of its rid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStoredRecord {
    /// What it holds.
    pub kind: VaultKind,
    /// The record id.
    pub rid: String,
    /// The revision.
    pub rev: u64,
    /// Its place in the account's order.
    pub seq: u64,
    /// The epoch it is sealed under.
    pub epoch: u32,
    /// The edit that made this revision.
    pub edit_id: String,
    /// The daemon that pushed it.
    pub author_device: String,
    /// The record is a delete.
    pub deleted: bool,
    /// The nonce, base64url.
    pub nonce: String,
    /// The sealed payload, base64url.
    pub ciphertext: String,
    /// When rein-connect stored it (its clock, not the author's).
    pub updated_at: DateTime<Utc>,
}

impl VaultStoredRecord {
    /// The revision this one was based on: the AAD binds both.
    pub fn base_rev(&self) -> u64 {
        self.rev.saturating_sub(1)
    }
}

/// The answer to [`VaultPull`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPullResponse {
    /// Records in sequence order.
    pub records: Vec<VaultStoredRecord>,
    /// The next pull's `after_seq`.
    pub next_seq: u64,
    /// More records wait after `next_seq`.
    pub has_more: bool,
    /// The vault switch revision the answer was served under.
    pub switch_revision: i64,
    /// The account's current epoch, if a key exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
}

/// `POST /v1/vault/genesis`: claim epoch 1 with this key id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultGenesis {
    /// The new key's id, base64url of [`VAULT_KEY_ID_LEN`] random bytes.
    pub key_id: String,
}

/// `POST /v1/vault/epoch`: move the account from epoch `from` to `to`
/// (`from + 1`) with a new key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultEpochChange {
    /// The epoch the daemon holds as current.
    pub from: u32,
    /// The new epoch.
    pub to: u32,
    /// The new key's id, base64url.
    pub key_id: String,
}

/// The answer to a genesis or epoch claim: who holds the epoch now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultKeyClaim {
    /// The claimed epoch holds this claim's key id (a retry of a winning
    /// claim wins again, however many epochs came since). A loser discards
    /// its key before sealing anything with it.
    pub won: bool,
    /// The claimed epoch when won; else the account's current epoch.
    pub epoch: u32,
    /// That epoch's key id, base64url.
    pub key_id: String,
    /// The account's current epoch (newer than `epoch` once another daemon
    /// rotated after this claim won).
    #[serde(default)]
    pub current_epoch: u32,
    /// The daemon that created it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

/// One epoch of the account's vault key, as rein-connect lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultKeyInfo {
    /// The epoch.
    pub epoch: u32,
    /// Its key id, base64url.
    pub key_id: String,
    /// The daemon that created it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// When.
    pub created_at: DateTime<Utc>,
}

/// One epoch's key sealed by one daemon to another (`rein-mcp` seal under
/// the vault wrap labels).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultWrap {
    /// The epoch whose key it carries.
    pub epoch: u32,
    /// The daemon that can open it.
    pub recipient_device_id: String,
    /// The daemon that sealed it. Set by rein-connect (the pusher); ignored
    /// in a put.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_device_id: Option<String>,
    /// The recipient's X25519 key it was sealed to, base64url.
    pub recipient_key: String,
    /// The sender's X25519 key it was sealed with, base64url.
    pub sender_key: String,
    /// The sealed packet, base64url.
    pub packet: String,
}

/// `PUT /v1/vault/wraps`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultWrapsPut {
    /// At most [`VAULT_MAX_WRAPS`].
    pub wraps: Vec<VaultWrap>,
}

/// The answer to [`VaultWrapsPut`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultWrapsPutResponse {
    /// How many wraps were stored. A wrap for an epoch that does not exist,
    /// a recipient that is not an approved daemon of the account, or keys
    /// either machine no longer has is dropped.
    pub stored: u32,
}

/// A daemon of the account that lacks a wrap of some epochs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultWrapNeed {
    /// The daemon's connect device id. The daemon wraps for it only if its
    /// person confirmed that machine's key (ADR-136), with the key it
    /// confirmed, never one rein-connect lists.
    pub device_id: String,
    /// Epochs it has no wrap of.
    pub epochs: Vec<u32>,
}

/// `GET /v1/vault/wraps`: the account's epochs, the wraps addressed to the
/// caller, and the daemons that lack one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultWrapsResponse {
    /// Every epoch, oldest first.
    pub keys: Vec<VaultKeyInfo>,
    /// Wraps sealed to the caller's current key by a daemon with its
    /// current key.
    pub wraps: Vec<VaultWrap>,
    /// Daemons other than the caller that lack a wrap **from the caller**
    /// (final council C P1-10): a wrap another daemon made for them does not
    /// count, since they may not trust that sender.
    pub needs: Vec<VaultWrapNeed>,
    /// Set when a daemon was revoked while this epoch was current: every
    /// write sealed under an epoch up to it is refused (as an old epoch)
    /// until a daemon moves the account to a newer one. Cleared by that
    /// rotation (final council C P1-8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rekey_from: Option<u32>,
}

/// `POST /v1/vault/reset`: forget the account's vault on rein-connect: every
/// key epoch, wrap, record and edit decision. Only an app a person signed in
/// to may ask, with [`VAULT_RESET_CONFIRM`]. Every daemon keeps its own
/// replica; after a reset the daemons claim a new genesis and seed again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultResetRequest {
    /// Must be [`VAULT_RESET_CONFIRM`].
    pub confirm: String,
}

/// `PUT /v1/vault/switch`: the account's vault sync switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSwitchRequest {
    /// Sync memory, projects and instructions between the account's
    /// computers.
    pub vault_sync: bool,
}

/// The vault switch as rein-connect has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSwitchResponse {
    /// On or off (off by default).
    pub vault_sync: bool,
    /// Grows with every write of the switch; a push carries the revision it
    /// read ([`VAULT_SYNC_REVISION_HEADER`]).
    pub revision: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_are_tagged_flat_in_an_ack() {
        let ack = VaultAck {
            kind: VaultKind::Memory,
            rid: "r".repeat(VAULT_RID_LEN),
            edit_id: "e".into(),
            outcome: VaultPushOutcome::Stale { stored_rev: 4 },
        };
        let json = serde_json::to_value(&ack).unwrap();
        assert_eq!(json["outcome"], "stale");
        assert_eq!(json["stored_rev"], 4);
        assert_eq!(json["kind"], "memory");
        assert_eq!(serde_json::from_value::<VaultAck>(json).unwrap(), ack);
        let refused = VaultPushOutcome::Refused {
            reason: VaultRefusal::OldEpoch,
            epoch: Some(2),
        };
        let json = serde_json::to_value(refused).unwrap();
        assert_eq!(json["reason"], "old_epoch");
    }

    #[test]
    fn kinds_are_exactly_three() {
        for kind in VaultKind::ALL {
            assert_eq!(VaultKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(VaultKind::parse("tombstone"), None);
        assert!(serde_json::from_str::<VaultKind>("\"tombstone\"").is_err());
    }
}
