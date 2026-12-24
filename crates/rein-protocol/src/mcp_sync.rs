//! MCP servers synced between the account's machines (ADR-136).
//!
//! Two kinds of data travel, through rein-connect, between the daemons of
//! one account:
//!
//! - **Definitions** ([`McpSyncEntry`]): a server's name, transport
//!   (command, arguments, URL), the *names* of its environment variables and
//!   headers, tags and on/off matrix. rein-connect stores them sealed with
//!   its own key, as it does skill bundles, and reads them to decide.
//! - **Secret packets** ([`McpSealedPacket`]): every value of one server at
//!   one revision, sealed by the machine that holds them to one recipient
//!   machine's key. rein-connect stores and forwards the ciphertext and
//!   never holds a key that opens it. A machine runs a synced definition only
//!   once it holds the packet for exactly that revision, so a definition
//!   rein-connect changed on its own is never run.
//!
//! The wire types here are between a daemon and rein-connect; the UI sees
//! [`McpSyncStatus`], [`McpServerSync`] and the conflicts.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::mcp::{McpEnabledMatrix, McpTransportView};

/// One server's configuration as it syncs: no secret value, only names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncDefinition {
    /// Unique name; the tool namespace.
    pub name: String,
    /// Transport with the names of its secret-valued variables and headers.
    pub transport: McpTransportView,
    /// Free-form tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The on/off matrix: by harness, and by machine where the person set
    /// one.
    #[serde(default)]
    pub enabled: McpEnabledMatrix,
}

impl McpSyncDefinition {
    /// The version of a definition: BLAKE3 of its JSON, which serde writes
    /// in field order, so every machine and rein-connect compute the same
    /// one. A tombstone (`None`) has a version naming its server.
    pub fn version_of(server_id: &str, definition: Option<&Self>) -> String {
        match definition {
            Some(definition) => {
                let json = serde_json::to_vec(definition).unwrap_or_default();
                blake3::hash(&json).to_hex().to_string()
            }
            None => blake3::hash(format!("deleted\0{server_id}").as_bytes())
                .to_hex()
                .to_string(),
        }
    }
}

/// One server as a daemon pushes it, or rein-connect serves it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncEntry {
    /// Stable id (`srv_...`), the same on every machine.
    pub server_id: String,
    /// The server's name, for rein-connect's one-name-per-account rule.
    pub name: String,
    /// Grows by one with every change, whichever machine makes it.
    /// rein-connect stores a push only when it is newer than what it has.
    pub revision: i64,
    /// BLAKE3 of the canonical definition (or of the tombstone).
    pub version: String,
    /// The edit this revision is: an opaque id the writing machine makes for
    /// every change it pushes, definition or secret values alike. Two edits
    /// with the same definition (two machines rotating one token) are still
    /// two edits, so rein-connect stores one and refuses the other as stale,
    /// and packets and acks name the edit they belong to (ADR-136 rule 2).
    pub edit_id: String,
    /// The definition; `None` for a tombstone.
    #[serde(default)]
    pub definition: Option<McpSyncDefinition>,
    /// Removed everywhere.
    #[serde(default)]
    pub deleted: bool,
    /// When the writing machine made the change.
    pub updated_at: DateTime<Utc>,
    /// The connect device that wrote this revision (set by rein-connect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

/// Every secret value of one server at one revision, sealed by one machine
/// to one other machine (ADR-136).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSealedPacket {
    /// Server id.
    pub server_id: String,
    /// The definition revision the values belong to.
    pub revision: i64,
    /// The definition version the values belong to.
    pub version: String,
    /// The edit the values belong to.
    pub edit_id: String,
    /// Connect device id of the machine that can open it.
    pub recipient_device_id: String,
    /// The recipient's X25519 key it was sealed to, base64url: rein-connect
    /// keeps a packet only while that is the recipient's key, so a packet
    /// sealed to a key the machine no longer has never counts as delivered
    /// (review round 6). `None` from an older daemon (taken as the key
    /// listed when it is stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_key: Option<String>,
    /// Connect device id of the machine that sealed it. rein-connect sets it
    /// to the pushing device; the recipient checks it against the seal.
    #[serde(default)]
    pub sender_device_id: String,
    /// The sender's X25519 key it was sealed with, base64url, end to end
    /// (review round 7): rein-connect stores a packet only when this is the
    /// pushing machine's key now, serves and counts it only while it still
    /// is, and the recipient opens it only when it is the key it trusts for
    /// the sender. A packet sealed before its sender's key changed never
    /// stands in for one sealed with the new key. rein-connect drops a packet
    /// without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_key: Option<String>,
    /// The sealed bytes, base64url without padding.
    pub sealed: String,
}

/// "I confirmed your key": a statement one machine seals to another of the
/// account's machines that the person confirmed on it (ADR-136). The
/// recipient opens it with the sender's key, so rein-connect, which forwards
/// it, can neither read nor forge one. It is never passed on, and it grants
/// nothing (review round 7): it only makes its recipient ask the person
/// "Accept MCP secrets from <sender>?", so confirmation happens on both
/// sides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSealedConfirmation {
    /// The machine confirmed, and the only one that can open it.
    pub recipient_device_id: String,
    /// The machine that sealed it; rein-connect sets it to the pusher.
    #[serde(default)]
    pub sender_device_id: String,
    /// The sealed statement, base64url without padding.
    pub sealed: String,
}

/// A push: changed definitions, and packets for the account's machines.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncPush {
    /// Changed definitions and tombstones.
    #[serde(default)]
    pub entries: Vec<McpSyncEntry>,
    /// Packets for definitions in this push, or re-sealed for a machine
    /// that lacks the current one.
    #[serde(default)]
    pub packets: Vec<McpSealedPacket>,
    /// Confirmation statements for the account's other machines.
    #[serde(default)]
    pub confirmations: Vec<McpSealedConfirmation>,
}

/// Why rein-connect refused one pushed definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSyncRefusal {
    /// rein-connect already has this revision or a newer one from another
    /// edit: another machine changed the server first.
    Stale,
    /// Another synced server already has this name.
    NameTaken,
}

/// rein-connect's answer for one pushed definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncAck {
    /// Server id.
    pub server_id: String,
    /// The pushed revision.
    pub revision: i64,
    /// The pushed edit.
    pub edit_id: String,
    /// Stored.
    pub accepted: bool,
    /// Why not, when refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<McpSyncRefusal>,
    /// The revision rein-connect has for this server, when refused as stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_revision: Option<i64>,
    /// The synced server that has the name, when refused for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_server_id: Option<String>,
    /// The version that server has, when refused for its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_version: Option<String>,
}

/// The answer to a push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncPushResponse {
    /// One answer per pushed definition.
    pub acks: Vec<McpSyncAck>,
    /// How many packets were stored. A packet for a revision rein-connect
    /// does not have, or for a machine that is not the account's approved
    /// daemon, is dropped.
    pub packets_stored: u32,
    /// The account's MCP cursor after the push.
    pub etag: Option<String>,
    /// Server time.
    pub server_time: DateTime<Utc>,
}

/// A pull: everything after a cursor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncPull {
    /// Cursor from a previous answer; `None` asks for everything.
    pub since: Option<String>,
    /// Servers whose definition this machine holds but cannot run yet: their
    /// packets for this machine come back whatever the cursor.
    #[serde(default)]
    pub waiting: Vec<String>,
    /// Edits this machine pushed and never got an answer for, that it has
    /// not pushed again since (it changed or removed the server meanwhile):
    /// rein-connect answers what it decided for each ([`McpEditDecision`]),
    /// at most [`MAX_EDIT_QUERIES`] of them (the first in sorted order); a
    /// machine with more asks about the rest in its next pulls.
    #[serde(default)]
    pub edits: Vec<McpEditQuery>,
    /// The machines whose packets this one opens: the ones the person
    /// confirmed here, with the key confirmed. rein-connect stores a packet
    /// for this machine only from one of them, and counts this machine as
    /// lacking a server's values until one of them sealed them. Empty opens
    /// nobody's (a machine nobody confirmed yet); only `None` (an older
    /// daemon) takes packets from any machine of the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opens_from: Option<Vec<String>>,
}

/// How many machines [`McpSyncPull::opens_from`] may name.
pub const MAX_OPENS_FROM: usize = 1024;

/// How many confirmation statements one [`McpSyncPush`] may carry.
pub const MAX_CONFIRMATIONS: usize = 1024;

/// How many edits one pull may ask about ([`McpSyncPull::edits`]).
pub const MAX_EDIT_QUERIES: usize = 1024;

/// "What happened to my edit?" (ADR-136 rule 5).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct McpEditQuery {
    /// Server id.
    pub server_id: String,
    /// The edit pushed.
    pub edit_id: String,
}

/// What rein-connect decided for one edit, kept for a bounded time
/// (ADR-136 rule 5). Every edit is decided once: accepted as a revision, or
/// refused. An edit rein-connect has no decision for when a pull asks about
/// it is refused there and then, under the lock pushes take, so a push of it
/// still on its way is refused too and the answer is final.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEditDecision {
    /// Server id.
    pub server_id: String,
    /// The edit.
    pub edit_id: String,
    /// Stored as `revision`.
    pub accepted: bool,
    /// The revision it was stored as, when accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    /// The version it was stored with, when accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// An approved machine of the account that has no packet for a server's
/// current revision yet: a machine holding the values seals one for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPacketNeed {
    /// Server id.
    pub server_id: String,
    /// The server's current revision.
    pub revision: i64,
    /// The server's current version.
    pub version: String,
    /// The edit of the server's current revision.
    pub edit_id: String,
    /// The machine (its daemon's connect device id) that lacks it.
    pub recipient_device_id: String,
    /// The recipient opens packets the pulling machine seals
    /// ([`McpSyncPull::opens_from`]): only then is this need one the pulling
    /// machine can meet. A machine it does not open from still asks the
    /// person about it.
    #[serde(default = "opens_by_default")]
    pub opens_yours: bool,
}

fn opens_by_default() -> bool {
    true
}

/// The answer to a pull.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSyncPullResponse {
    /// Definitions changed since the cursor, in commit order.
    pub entries: Vec<McpSyncEntry>,
    /// Packets for the pulling machine stored since the cursor.
    pub packets: Vec<McpSealedPacket>,
    /// Every current revision some approved machine has no packet for.
    pub needs: Vec<McpPacketNeed>,
    /// Confirmation statements for the pulling machine stored since the
    /// cursor (all of them without one).
    #[serde(default)]
    pub confirmations: Vec<McpSealedConfirmation>,
    /// The decision for every edit the pull asked about.
    #[serde(default)]
    pub edits: Vec<McpEditDecision>,
    /// Cursor for the next pull.
    pub etag: Option<String>,
    /// Server time.
    pub server_time: DateTime<Utc>,
    /// The account's sync switch this answer was served under, read in the
    /// same transaction as everything above (ADR-135).
    pub library_sync: Option<crate::connect::LibrarySyncResponse>,
}

/// Where MCP sync stands on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpSyncState {
    /// Not synced yet.
    Idle,
    /// A sync is running.
    Syncing,
    /// The last sync finished.
    Synced,
    /// rein-connect could not be reached; retried with backoff.
    Offline,
    /// The account's "Sync skills and MCP servers" switch is off.
    Off,
    /// This computer's daemon is not signed in to rein-connect.
    SignedOut,
    /// The rein-connect this computer uses does not sync MCP servers yet:
    /// it needs the update.
    NeedsUpdate,
}

/// Why the MCP page asks about another computer (ADR-136). Either way,
/// confirming it here means the same: this computer sends it the MCP secrets
/// it holds and takes secrets from it, for the key whose fingerprint was
/// shown. Secrets flow once each of the two computers confirmed the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpSyncAsk {
    /// It needs secrets this computer holds: "Send MCP secrets to <it>?".
    #[default]
    Send,
    /// It confirmed this computer: "Accept MCP secrets from <it>?".
    Accept,
}

/// One of the account's other computers as MCP sync's confirmation shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpSyncMachine {
    /// Its connect device id.
    pub device_id: String,
    /// Its name.
    pub name: String,
    /// Its key's fingerprint, the same on both screens
    /// ([`fingerprint`]).
    pub fingerprint: String,
    /// Which question it is.
    #[serde(default)]
    pub ask: McpSyncAsk,
    /// The person confirmed this computer here before, with another key: its
    /// key changed, so it is asked about again.
    #[serde(default)]
    pub key_changed: bool,
}

/// A machine key's fingerprint: the first 80 bits of SHA-256 over a label
/// and the X25519 key, as five groups of four hex digits. Short enough to
/// compare by eye on two screens; long enough that nobody can make a key
/// with the same one.
pub fn fingerprint(key: &[u8]) -> String {
    use sha2::Digest as _;
    let mut hash = sha2::Sha256::new();
    hash.update(b"rein machine key v1\0");
    hash.update(key);
    let digest = hash.finalize();
    digest[..10]
        .chunks(2)
        .map(|pair| format!("{:02X}{:02X}", pair[0], pair[1]))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What kind of conflict waits for the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpSyncConflictKind {
    /// This computer changed a server another computer changed first. The
    /// other computer's change is in use; this one's is kept here.
    ChangedElsewhere,
    /// This computer has a server with the name of a different synced one.
    /// Both are kept: this computer runs its own until the person decides.
    SameName,
}

/// One sync conflict, as the MCP page lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpSyncConflict {
    /// Id to resolve it with.
    pub id: String,
    /// The server's name.
    pub server: String,
    /// What happened.
    pub kind: McpSyncConflictKind,
    /// This computer's version of the transport.
    pub mine: McpTransportView,
    /// The synced version of the transport, when this computer has it.
    pub theirs: Option<McpTransportView>,
    /// When it was found.
    pub at: DateTime<Utc>,
}

/// How the person settles a conflict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum McpSyncResolution {
    /// Use this computer's version everywhere.
    KeepMine,
    /// Use the synced version here and drop this computer's.
    UseSynced,
    /// Keep both: this computer's goes out under another name.
    KeepBoth {
        /// The new name for this computer's server.
        name: String,
    },
}

/// MCP sync as the MCP page shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpSyncStatus {
    /// Where it stands.
    pub state: McpSyncState,
    /// When the last sync finished.
    pub last_sync: Option<DateTime<Utc>>,
    /// What went wrong, redacted.
    pub message: Option<String>,
    /// Servers waiting for their secrets from another machine.
    pub waiting: u32,
    /// Conflicts waiting for the person.
    pub conflicts: Vec<McpSyncConflict>,
    /// This computer's key fingerprint, to compare with the one another
    /// computer shows when it asks to send secrets here.
    pub fingerprint: Option<String>,
    /// Servers here wait for secrets and no other computer has confirmed
    /// this one yet: the person confirms it on one of them (on
    /// [`Self::confirm_on`] when this one confirmed some).
    pub awaiting_confirmation: bool,
    /// Servers here wait for secrets, and these computers (by name)
    /// confirmed this one and are confirmed here: the secrets arrive once one
    /// of them is online.
    #[serde(default)]
    pub waiting_on: Vec<String>,
    /// Servers here wait for secrets, and these computers (by name)
    /// confirmed this one but are not confirmed here yet: accepting one of
    /// them here is what brings the secrets.
    #[serde(default)]
    pub accept_here: Vec<String>,
    /// Servers here wait for secrets, and these computers (by name) are
    /// confirmed here but have not confirmed this one yet: the person
    /// accepts this computer on one of them.
    #[serde(default)]
    pub confirm_on: Vec<String>,
    /// Computers the person has not decided about here (for the key they
    /// show) that need secrets this one holds, or that confirmed this one:
    /// each is a question ([`McpSyncAsk`]).
    pub confirm: Vec<McpSyncMachine>,
}

impl McpSyncStatus {
    /// Nothing synced yet.
    pub fn idle() -> Self {
        Self {
            state: McpSyncState::Idle,
            last_sync: None,
            message: None,
            waiting: 0,
            conflicts: Vec::new(),
            fingerprint: None,
            awaiting_confirmation: false,
            waiting_on: Vec::new(),
            accept_here: Vec::new(),
            confirm_on: Vec::new(),
            confirm: Vec::new(),
        }
    }
}

/// How one server on the MCP page relates to sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpServerSync {
    /// The machine that made the change in use, when it was another one.
    pub from_machine: Option<String>,
    /// The synced definition is here, but its secrets have not arrived from
    /// another machine yet: it does not run.
    pub waiting: bool,
    /// The server does not go out to the other computers
    /// ([`Self::held_reason`] says why, when known).
    #[serde(default)]
    pub held_back: bool,
    /// Why it is held back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub held_reason: Option<McpSyncHold>,
    /// What this waiting server's revision waits on (review round 8): the
    /// account's computers that hold that revision, by what is missing for
    /// each. `None` when no computer is known to hold it, or the server
    /// does not wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub wait: Option<McpServerWait>,
}

/// The account's computers that hold the revision a server waits for, by
/// what is missing before one of them sends it here (names as rein-connect
/// lists them). A computer declined here is in none of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpServerWait {
    /// It confirmed this computer; the person has not accepted it here.
    pub accept_here: Vec<String>,
    /// This computer is not confirmed on it yet (it may not be accepted
    /// here either).
    pub confirm_on: Vec<String>,
    /// Both computers confirmed each other: it sends once it is online.
    pub waiting_on: Vec<String>,
}

/// Why a server of this computer's does not sync (ADR-136 rule 8). Only that
/// server is held back; the rest of the sync goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpSyncHold {
    /// One of its secret values is missing here: set it again.
    MissingValue,
    /// Its secret values are too large to seal (48 KiB a server).
    ValuesTooLarge,
    /// Its definition (command, arguments, URL, variable names) is too large
    /// for one request to rein-connect.
    DefinitionTooLarge,
}
