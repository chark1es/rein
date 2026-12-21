//! The vault's side of `memory.db` (ADR-249): the transactional outbox,
//! seeding, the account binding, and applying pulled records.
//!
//! - **Outbox.** Triggers in `0007_vault.sql` enqueue every change of a note,
//!   a layer or a project record in the transaction that makes it, a hard
//!   delete and a conflict link included. A crash between a write and its
//!   push loses nothing: the row waits in `vault_outbox`.
//! - **Seeding** enqueues every row that syncs and is not synced yet for the
//!   account, when sync turns on, the account is attached, memory is turned
//!   on, or the person copies their memory into the account (DESIGN §4.4).
//! - **Account binding.** Rows belong to the `(relay, user)` they synced
//!   with. Signing in to another account detaches every row: none is pushed
//!   there until the person copies them in. A change waiting for an account
//!   that is not signed in is *parked* under it (`vault_parked`) and goes
//!   out when it is signed in again; nothing waiting is ever dropped, and a
//!   pulled record never overwrites another account's project row.
//! - **Apply.** A pulled page is applied in one transaction with the outbox
//!   triggers off (what a pull writes is already synced): replay guard
//!   (`rev <= sync_rev`), the secret check (a hit is quarantined), the merge
//!   with a pending local edit, the row and its base, a revision row naming
//!   no thread (another computer is another lineage, DL-58), and the cursor.
//!   A note's `updated_at` is stored as sent, never the apply time.

use chrono::Utc;
use rein_core::secrets::{LiveSecrets, SecretKind};
use rein_protocol::vault_sync::{VAULT_MAX_PADDED, VAULT_MAX_TOMBSTONE_PADDED, VaultKind};
use rein_protocol::{MemoryId, MemoryKind, MemoryProposal, MemoryScopeKind, MemoryStatus};
use sqlx::{Row, SqliteConnection};

use crate::MemoryError;
use crate::project::RegistryProject;
use crate::store::{
    Actor, Change, MemoryStore, NewMemory, WriteTx, live_duplicate, store_error, ts,
};
use crate::vault_codec::{
    self as codec, DeletedBy, LocalNote, MemoryDeleted, MemoryRecord, ProjectRecord, PromptDeleted,
    PromptRecord,
};
use crate::vault_merge::{self as merge, DeleteMerge};

/// `memory_meta` key: the account the vault is attached to.
pub const ACCOUNT_KEY: &str = "vault_account";
/// Most outbox rows one push carries (rein-connect's limit).
pub const PREPARE_LIMIT: i64 = 256;

const MEMORY_SYNCS: &str = "local_only = 0 AND proposal_json IS NULL AND kind IS NOT NULL \
    AND (scope_kind = 'global' OR (scope_kind = 'project' AND scope_id GLOB 'git:*'))";
const LAYER_SYNCS: &str = "local_only = 0 AND (scope = 'global' OR project_id GLOB 'git:*')";

fn sync_actor() -> Actor {
    Actor::System("another computer")
}

fn kind_name(kind: VaultKind) -> &'static str {
    kind.as_str()
}

/// What to seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seed {
    /// Notes (and their deletes), layers and project records.
    All,
    /// Layers and project records only: memory is off here.
    Layers,
}

/// What attaching to an account did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attach {
    /// Already attached to it.
    Same,
    /// The first account: every eligible row was seeded.
    First {
        /// Rows enqueued.
        seeded: u64,
    },
    /// Another account was attached before: its rows are detached and stay
    /// on this computer.
    Switched {
        /// The account before.
        from: String,
    },
}

/// One record ready to seal and push.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    /// Its kind.
    pub kind: VaultKind,
    /// The local key: a memory id, a project id or a layer id.
    pub logical_id: String,
    /// What the record id hashes ([`codec::prompt_logical_id`] for layers).
    pub rid_logical: String,
    /// The outbox generation it was read at.
    pub generation: i64,
    /// The revision it is based on (0 creates it).
    pub base_rev: u64,
    /// A delete.
    pub deleted: bool,
    /// The canonical JSON payload.
    pub plaintext: Vec<u8>,
}

/// Why a record is held back from the push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldReason {
    /// It holds something that looks like a credential.
    Secret(SecretKind),
    /// It is larger than a record may be.
    TooLarge,
}

impl HoldReason {
    /// The stored code: `secret:<kind>` or `too_large`.
    pub fn code(self) -> String {
        match self {
            Self::Secret(kind) => format!("secret:{}", kind.code()),
            Self::TooLarge => "too_large".into(),
        }
    }
}

/// A push answer to record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acked {
    /// The record as it went out.
    pub outgoing: Outgoing,
    /// Its record id.
    pub rid: String,
    /// The revision rein-connect stored it as.
    pub rev: u64,
}

/// A pulled record, opened (or why not).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    /// Its kind.
    pub kind: VaultKind,
    /// Its record id.
    pub rid: String,
    /// Its revision.
    pub rev: u64,
    /// A delete.
    pub deleted: bool,
    /// The daemon that pushed it.
    pub author_device: String,
    /// The plaintext, or why it did not open.
    pub opened: Result<Vec<u8>, String>,
}

/// What applying a page did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Records written.
    pub applied: u32,
    /// Records already held (a replay).
    pub skipped: u32,
    /// Records quarantined for a secret.
    pub quarantined: u32,
    /// Records that did not open or read.
    pub bad: u32,
    /// A note changed.
    pub memory: bool,
    /// A layer changed.
    pub prompts: bool,
    /// A project record changed.
    pub projects: bool,
}

/// A held or quarantined record, for Settings → Sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldItem {
    /// Its kind.
    pub kind: VaultKind,
    /// The local key.
    pub logical_id: String,
    /// What to call it (a note's title, a project's name, a layer id);
    /// empty when the title itself is what was held.
    pub title: String,
    /// [`HoldReason::code`].
    pub reason: String,
    /// When.
    pub at: String,
}

/// What Settings → Sync counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VaultCounts {
    /// Changes waiting to be pushed.
    pub waiting: u32,
    /// Held back from the push.
    pub held: Vec<HeldItem>,
    /// Pulled and quarantined.
    pub quarantined: Vec<HeldItem>,
    /// Pulled records that did not open.
    pub bad: u32,
    /// Rows that belong to another account.
    pub detached: u32,
}

/// A layer's conflicted draft: this computer's text, kept while another
/// computer's is in use. A draft never holds anything the secret check
/// flags: an edit held back for a secret is never copied into one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerDraft {
    /// Which kept draft this is: a local number never reused (not a relay
    /// revision, which a vault reset or another account repeats). "Use
    /// mine" and "Keep theirs" name it (final council round 2, A4).
    pub draft_id: u64,
    /// `global` or `project:<id>`.
    pub layer_id: String,
    /// The text kept.
    pub body: String,
    /// Its inherit flag.
    pub inherit_global: bool,
    /// The relay revision in use when it was kept (informational).
    pub peer_rev: u64,
    /// The computer whose text is in use (its device id).
    pub from_device: String,
    /// When.
    pub at: String,
}

/// A thing to tell the person once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultNotice {
    /// Its order.
    pub seq: i64,
    /// `restored`.
    pub kind: String,
    /// The note's title.
    pub title: String,
    /// The computer (device id) whose edit restored it.
    pub computer: String,
    /// When.
    pub at: String,
}

/// A note's sync columns.
#[derive(Clone, Debug, Default)]
struct SyncCols {
    rev: u64,
    base: Option<String>,
    account: Option<String>,
    /// `sync_state` (notes only; empty where it is not read).
    state: String,
}

/// A local tombstone's sync state (the newest for an id).
#[derive(Clone, Debug)]
struct Tomb {
    hash: String,
    scope_kind: String,
    scope_id: String,
    actor: String,
    rid: Option<String>,
    rev: u64,
    base: Option<String>,
    account: Option<String>,
    syncs: bool,
}

fn rev_of(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn rev_sql(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn mine(owner: &Option<String>, account: &str) -> bool {
    owner.as_deref().is_none_or(|owner| owner == account)
}

fn secret_in<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    live: &dyn LiveSecrets,
) -> Option<SecretKind> {
    texts
        .into_iter()
        .find_map(|text| rein_core::secrets::check(text, live))
}

/// What a pull copies into a new place (a layer draft, a proposed change of
/// a note): the text itself, or [`rein_core::secrets::mask_all`] of it when
/// the secret check flags anything (final council round 2, C15). A copy
/// never carries a secret, whatever it was copied from.
fn safe_copy(text: &str, live: &dyn LiveSecrets) -> String {
    if rein_core::secrets::check(text, live).is_some() {
        rein_core::secrets::mask_all(text, live).into_owned()
    } else {
        text.to_owned()
    }
}

fn shape(what: &str) -> MemoryError {
    MemoryError::Store(format!("memory.db holds an unreadable {what}"))
}

async fn local_note(
    conn: &mut SqliteConnection,
    id: &str,
) -> Result<Option<(LocalNote, SyncCols)>, MemoryError> {
    let row = sqlx::query(
        "SELECT id, kind, scope_kind, scope_id, title, body, tags_json, status, pinned, origin, \
         accepted, local_only, proposal_json IS NOT NULL AS proposal, superseded_by, \
         conflicts_with, valid_to, source_harness, source_thread_id IS NOT NULL AS has_thread, \
         origin_model, origin_device, created_at, updated_at, last_used_at, content_hash, \
         sync_rev, sync_json, vault_account, sync_state FROM memories WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let tags: String = row.get("tags_json");
    let note = LocalNote {
        id: row.get("id"),
        kind: row.get("kind"),
        scope_kind: row.get("scope_kind"),
        scope_id: row.get("scope_id"),
        title: row.get("title"),
        body: row.get("body"),
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        status: row.get("status"),
        pinned: row.get::<i64, _>("pinned") != 0,
        origin: row.get("origin"),
        accepted: row.get::<i64, _>("accepted") != 0,
        local_only: row.get::<i64, _>("local_only") != 0,
        proposal: row.get::<i64, _>("proposal") != 0,
        superseded_by: row.get("superseded_by"),
        conflicts_with: row.get("conflicts_with"),
        valid_to: row.get("valid_to"),
        source_harness: row.get("source_harness"),
        has_thread: row.get::<i64, _>("has_thread") != 0,
        origin_model: row.get("origin_model"),
        origin_device: row.get("origin_device"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        last_used_at: row.get("last_used_at"),
        content_hash: row.get("content_hash"),
    };
    let sync = SyncCols {
        rev: rev_of(row.get("sync_rev")),
        base: row.get("sync_json"),
        account: row.get("vault_account"),
        state: row.get("sync_state"),
    };
    Ok(Some((note, sync)))
}

async fn tombstone(conn: &mut SqliteConnection, id: &str) -> Result<Option<Tomb>, MemoryError> {
    let row = sqlx::query(
        "SELECT content_hash, scope_kind, scope_id, actor, rid, sync_rev, sync_base_json, \
         vault_account, syncs FROM memory_tombstones WHERE id = ? \
         ORDER BY sync_rev DESC, deleted_at DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(row.map(|row| Tomb {
        hash: row.get("content_hash"),
        scope_kind: row.get("scope_kind"),
        scope_id: row.get("scope_id"),
        actor: row.get("actor"),
        rid: row.get("rid"),
        rev: rev_of(row.get("sync_rev")),
        base: row.get("sync_base_json"),
        account: row.get("vault_account"),
        syncs: row.get::<i64, _>("syncs") != 0,
    }))
}

async fn quarantine_rev(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<u64, MemoryError> {
    let rev: Option<i64> =
        sqlx::query_scalar("SELECT rev FROM vault_quarantine WHERE kind = ? AND logical_id = ?")
            .bind(kind_name(kind))
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(store_error)?;
    Ok(rev.map_or(0, rev_of))
}

async fn outbox_has(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<bool, MemoryError> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM vault_outbox WHERE kind = ? AND logical_id = ?")
            .bind(kind_name(kind))
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(store_error)?;
    Ok(found.is_some())
}

/// Whether a local change of the record waits: in the outbox, or held back
/// for a secret (a held edit is still this computer's pending edit, so a
/// pull merges with it instead of overwriting it; final council C P1-15).
async fn pending_here(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<bool, MemoryError> {
    if outbox_has(conn, kind, id).await? {
        return Ok(true);
    }
    held_here(conn, kind, id).await
}

/// Whether this computer's change of the record is held back for a secret
/// (or its size). A held edit is never merged into anything a pull writes:
/// its row stays as the person left it, and only the clean peer revision is
/// kept beside it for review (final council round 2, C15).
async fn held_here(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<bool, MemoryError> {
    let held: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM vault_held WHERE kind = ? AND logical_id = ?")
            .bind(kind_name(kind))
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(store_error)?;
    Ok(held.is_some())
}

/// Whether this computer's pending change of a record is held back now:
/// exactly what the next push would answer for it (final council round 3,
/// N4). A hold recorded for a text the person has since replaced with a
/// clean one is obsolete: it is cleared here (the change stays in the
/// outbox), so a pull merges with the clean edit like any pending edit (a
/// conflicting layer keeps its draft, a note its proposed change) instead
/// of adopting the other computer's revision and sending the edit over it.
async fn held_now(
    conn: &mut SqliteConnection,
    account: &str,
    kind: VaultKind,
    id: &str,
    live: &dyn LiveSecrets,
) -> Result<bool, MemoryError> {
    let prepared = match kind {
        VaultKind::Memory => prepare_memory(conn, account, id, live).await?,
        VaultKind::Prompt => prepare_prompt(conn, account, id, live).await?,
        VaultKind::Project => prepare_project(conn, account, id, live).await?,
    };
    if matches!(prepared, Prepared::Held(_)) {
        return Ok(true);
    }
    if held_here(conn, kind, id).await? {
        sqlx::query("DELETE FROM vault_held WHERE kind = ? AND logical_id = ?")
            .bind(kind_name(kind))
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?;
        enqueue(conn, kind, id).await?;
    }
    Ok(false)
}

/// Keeps the base a held layer edit was made on, before its row learns the
/// other computer's revision (round 3, N4; `vault_unmerged`). The earliest
/// base wins: the edit was made on it, whatever arrived since.
async fn remember_unmerged(
    conn: &mut SqliteConnection,
    account: &str,
    layer_id: &str,
    base: Option<&str>,
    peer_device: &str,
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT INTO vault_unmerged (account, layer_id, base_json, peer_device) \
         VALUES (?, ?, ?, ?) ON CONFLICT (account, layer_id) \
         DO UPDATE SET peer_device = excluded.peer_device",
    )
    .bind(account)
    .bind(layer_id)
    .bind(base)
    .bind(peer_device)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// What a held layer edit was made on: its base (`None` inside when it was
/// never synced) and the computer whose edit arrived meanwhile.
struct Unmerged {
    base: Option<String>,
    peer_device: String,
}

/// Takes `account`'s kept base of a layer edit (round 3, N4), if one is
/// kept: the edit is merged now, so it is forgotten in the same write.
async fn take_unmerged(
    conn: &mut SqliteConnection,
    account: &str,
    layer_id: &str,
) -> Result<Option<Unmerged>, MemoryError> {
    let row = sqlx::query(
        "SELECT base_json, peer_device FROM vault_unmerged WHERE account = ? AND layer_id = ?",
    )
    .bind(account)
    .bind(layer_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    if row.is_some() {
        sqlx::query("DELETE FROM vault_unmerged WHERE account = ? AND layer_id = ?")
            .bind(account)
            .bind(layer_id)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?;
    }
    Ok(row.map(|row| Unmerged {
        base: row.get("base_json"),
        peer_device: row.get("peer_device"),
    }))
}

async fn has_unmerged(
    conn: &mut SqliteConnection,
    account: &str,
    layer_id: &str,
) -> Result<bool, MemoryError> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM vault_unmerged WHERE account = ? AND layer_id = ?")
            .bind(account)
            .bind(layer_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(store_error)?;
    Ok(found.is_some())
}

/// A layer edit held for a secret while another computer's edit arrived,
/// once it is clean (round 3, N4 / opus P2-3): merged with that edit on the
/// base it was made on ([`remember_unmerged`]), the same merge a pull runs
/// for a pending edit. A conflict keeps the other computer's text in use and
/// this one's as the draft, and nothing goes out; an edit only this computer
/// made goes out on the other computer's revision. Answers whether the
/// layer still has something to push.
async fn release_unmerged(
    tx: &mut WriteTx<'_>,
    account: &str,
    layer_id: &str,
    live: &dyn LiveSecrets,
) -> Result<bool, MemoryError> {
    if !has_unmerged(tx, account, layer_id).await? {
        return Ok(true);
    }
    let Some(row) = local_layer(tx, layer_id).await? else {
        take_unmerged(tx, account, layer_id).await?;
        return Ok(true);
    };
    if !mine(&row.sync.account, account) {
        // Parked for its own account by the push; merged when it is back.
        return Ok(true);
    }
    // Still held (the push below holds it again), or never sent. Read only:
    // the outbox row this round read keeps its generation.
    if row.local_only
        || matches!(
            prepare_prompt(tx, account, layer_id, live).await?,
            Prepared::Held(_)
        )
    {
        return Ok(true);
    }
    let Some(theirs) = row
        .sync
        .base
        .as_deref()
        .and_then(|json| codec::decode_prompt(json.as_bytes()).ok())
    else {
        take_unmerged(tx, account, layer_id).await?;
        return Ok(true);
    };
    let Some(unmerged) = take_unmerged(tx, account, layer_id).await? else {
        return Ok(true);
    };
    let base = unmerged
        .base
        .as_deref()
        .and_then(|json| codec::decode_prompt(json.as_bytes()).ok());
    let ours = PromptRecord {
        v: theirs.v,
        layer: layer_id.to_owned(),
        body: row.body.clone(),
        inherit_global: row.inherit_global,
        updated_at: row.updated_at.clone(),
    };
    let merged = merge::merge_prompt(base.as_ref(), &ours, &theirs);
    if let Some(draft) = &merged.draft {
        let from = Incoming {
            kind: VaultKind::Prompt,
            rid: codec::prompt_logical_id(layer_id),
            rev: row.sync.rev,
            deleted: false,
            author_device: unmerged.peer_device.clone(),
            opened: Ok(Vec::new()),
        };
        keep_draft(
            tx,
            account,
            layer_id,
            DraftText {
                body: &draft.body,
                inherit_global: draft.inherit_global,
            },
            &from,
        )
        .await?;
    }
    let head = merged.head;
    if row.body != head.body || row.inherit_global != head.inherit_global {
        // Written as a pull writes (the outbox row this round read keeps
        // its generation).
        sqlx::query("INSERT OR IGNORE INTO vault_applying (one) VALUES (1)")
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        write_layer_text(tx, layer_id, row.revision, &head).await?;
        sqlx::query("DELETE FROM vault_applying")
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
    }
    if head == theirs {
        set_state(tx, VaultKind::Prompt, layer_id, "synced").await?;
        dequeue(tx, VaultKind::Prompt, layer_id).await?;
        return Ok(false);
    }
    Ok(true)
}

/// The other account that owns the local row of a pulled record (for a
/// note, its row or else its newest tombstone), if one does.
///
/// **The one ownership rule of a pull** (final council round 2, C6, C12,
/// opus C P1-2): a pull for `account` never merges with, restamps or deletes
/// another account's row. A note or a project row of another account is left
/// as it is and the record waits until the person copies their memory into
/// this account (ids collide only for rows copied before). A layer id is
/// shared by every account (`global`), so another account's layer row is
/// replaced, but only after its pending text, base and state are parked
/// under that account ([`park_before_overwrite`]); signing in to it again
/// puts them back ([`restore_parked`]).
async fn foreign_owner(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
    account: &str,
) -> Result<Option<String>, MemoryError> {
    Ok(owner_of(conn, kind, id)
        .await?
        .filter(|owner| owner != account))
}

/// The account a row (or, for a deleted note, its tombstone) belongs to.
async fn owner_of(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<Option<String>, MemoryError> {
    let statement = match kind {
        VaultKind::Memory => "SELECT vault_account FROM memories WHERE id = ?",
        VaultKind::Prompt => "SELECT vault_account FROM prompt_layers WHERE layer_id = ?",
        VaultKind::Project => {
            "SELECT vault_account FROM memory_project_registry WHERE project_id = ?"
        }
    };
    let row: Option<Option<String>> = sqlx::query_scalar(statement)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(store_error)?;
    match row {
        Some(owner) => Ok(owner),
        None if kind == VaultKind::Memory => {
            Ok(tombstone(conn, id).await?.and_then(|tomb| tomb.account))
        }
        None => Ok(None),
    }
}

/// Parks a waiting change under `account` (it is not signed in) and takes
/// it out of this account's outbox. A layer is parked with its whole row
/// (text, flag, base revision, base, state), because another account's pull
/// may replace the row before `account` signs in again; a note's or a
/// project's row is never written by another account's pull, so its key is
/// enough (final council round 2, C12, opus C P1-2). A layer whose text the
/// secret check flags (an edit held back) is parked by key only: held text
/// is never copied (C15), and such a row is never replaced by another
/// account's pull ([`park_before_overwrite`] answers `false`).
async fn park(
    conn: &mut SqliteConnection,
    account: &str,
    kind: VaultKind,
    id: &str,
    live: &dyn LiveSecrets,
) -> Result<(), MemoryError> {
    sqlx::query("INSERT OR IGNORE INTO vault_parked (account, kind, logical_id) VALUES (?, ?, ?)")
        .bind(account)
        .bind(kind_name(kind))
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    let row = match kind {
        VaultKind::Prompt => local_layer(conn, id)
            .await?
            .filter(|row| mine(&row.sync.account, account)),
        _ => None,
    };
    if let Some(row) = row {
        let payload = secret_in([row.body.as_str()], live).is_none().then(|| {
            serde_json::json!({
                "body": row.body,
                "inherit_global": row.inherit_global,
                "updated_at": row.updated_at,
            })
            .to_string()
        });
        sqlx::query(
            "UPDATE vault_parked SET payload_json = ?, sync_rev = ?, sync_base_json = ?, \
             sync_state = ? WHERE account = ? AND kind = 'prompt' AND logical_id = ?",
        )
        .bind(payload)
        .bind(rev_sql(row.sync.rev))
        .bind(row.sync.base.as_deref())
        .bind(&row.sync.state)
        .bind(account)
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    }
    dequeue(conn, kind, id).await
}

/// Before a pull for another account replaces or removes `owner`'s layer
/// row: a change of it that has not reached `owner`'s vault (waiting, held,
/// or never synced) is parked under `owner` with the whole row, so nothing
/// of it is lost or sent to the wrong account. A row in step with `owner`'s
/// vault needs nothing: signing in again pulls it back.
///
/// Answers whether the row may be replaced: not while it holds text the
/// secret check flags and is not in step (held text is never copied, so the
/// row itself is the only copy; the pulled record waits instead).
async fn park_before_overwrite(
    conn: &mut SqliteConnection,
    owner: &str,
    id: &str,
    live: &dyn LiveSecrets,
) -> Result<bool, MemoryError> {
    let Some(row) = local_layer(conn, id).await? else {
        return Ok(true);
    };
    let parked: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM vault_parked WHERE account = ? AND kind = 'prompt' AND logical_id = ?",
    )
    .bind(owner)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    let unsynced = parked.is_some()
        || pending_here(conn, VaultKind::Prompt, id).await?
        || row.sync.state != "synced";
    if !unsynced {
        return Ok(true);
    }
    if secret_in([row.body.as_str()], live).is_some() {
        if parked.is_none() {
            park(conn, owner, VaultKind::Prompt, id, live).await?;
        }
        return Ok(false);
    }
    park(conn, owner, VaultKind::Prompt, id, live).await?;
    Ok(true)
}

/// Puts `account`'s parked layers back where another account's pull
/// replaced (or removed) them, with their base revision, base and state,
/// and sends their changes again (final council round 2, C12). A row still
/// `account`'s with the parked text holds the newest text already and is
/// left as it is. Whatever another account had waiting in that row is parked
/// first; a row it holds a secret in is never replaced, and the parked layer
/// keeps waiting.
///
/// A parked text the secret check flags now stays parked, untouched (round
/// 3, N3); once it is clean again (this runs every push round) and the row
/// is `account`'s again with another text meanwhile (its pull came back
/// first), the parked edit is merged with the row on the base it was made
/// on, as a pull merges a pending edit: a conflict keeps the row and offers
/// the parked text as the draft.
async fn restore_parked(
    tx: &mut WriteTx<'_>,
    account: &str,
    live: &dyn LiveSecrets,
) -> Result<(), MemoryError> {
    let rows = sqlx::query(
        "SELECT logical_id, payload_json, sync_rev, sync_base_json, sync_state \
         FROM vault_parked WHERE account = ? AND kind = 'prompt' AND payload_json IS NOT NULL",
    )
    .bind(account)
    .fetch_all(&mut ***tx)
    .await
    .map_err(store_error)?;
    for parked in rows {
        let id: String = parked.get("logical_id");
        let parked_base: Option<String> = parked.get("sync_base_json");
        let payload: Option<(String, bool, String)> =
            serde_json::from_str::<serde_json::Value>(&parked.get::<String, _>("payload_json"))
                .ok()
                .and_then(|payload| {
                    Some((
                        payload.get("body")?.as_str()?.to_owned(),
                        payload.get("inherit_global")?.as_bool()?,
                        payload.get("updated_at")?.as_str()?.to_owned(),
                    ))
                });
        // The parked text passes the secret check before anything is
        // written (final council round 3, N3): a value registered while it
        // was parked keeps it parked, the only copy, never written into the
        // layer, its history, a draft or anything else. Settings → Sync
        // lists it as held ([`MemoryStore::vault_counts`]), and every push
        // round tries again ([`MemoryStore::vault_prepare`]).
        if let Some((body, _, _)) = &payload
            && secret_in([body.as_str()], live).is_some()
        {
            continue;
        }
        let current = local_layer(tx, &id).await?;
        let restore = match (&payload, &current) {
            (None, _) => false,
            (Some((body, inherit_global, updated_at)), Some(row))
                if mine(&row.sync.account, account) =>
            {
                if row.body != *body || row.inherit_global != *inherit_global {
                    merge_parked(
                        tx,
                        account,
                        &id,
                        row,
                        parked_base.as_deref(),
                        (body.as_str(), *inherit_global, updated_at.as_str()),
                    )
                    .await?;
                }
                false
            }
            (Some(_), Some(row)) => match row.sync.account.clone() {
                Some(owner) => {
                    if !park_before_overwrite(tx, &owner, &id, live).await? {
                        // Kept parked, tried again the next time this
                        // account signs in; never copied over the other
                        // account's only copy.
                        continue;
                    }
                    true
                }
                None => true,
            },
            (Some(_), None) => true,
        };
        if let (true, Some((body, inherit_global, updated_at))) = (restore, &payload) {
            put_layer_back(
                tx,
                account,
                &id,
                current.as_ref(),
                body,
                *inherit_global,
                updated_at,
            )
            .await?;
            sqlx::query(
                "UPDATE prompt_layers SET sync_rev = ?, sync_base_json = ?, sync_state = ?, \
                 vault_account = ? WHERE layer_id = ?",
            )
            .bind(parked.get::<i64, _>("sync_rev"))
            .bind(parked_base.as_deref())
            .bind(parked.get::<String, _>("sync_state"))
            .bind(account)
            .bind(&id)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        }
        enqueue(tx, VaultKind::Prompt, &id).await?;
        sqlx::query(
            "DELETE FROM vault_parked WHERE account = ? AND kind = 'prompt' AND logical_id = ?",
        )
        .bind(account)
        .bind(&id)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
    }
    Ok(())
}

/// A parked edit that comes back after its account's pull wrote the row
/// (round 3, N3): merged with the row's text on the parked base, as a pull
/// merges a pending edit. A conflict keeps the row's text and offers the
/// parked one as the draft; a change only the parked edit made is written
/// as the row's next revision and goes out on the row's revision.
async fn merge_parked(
    tx: &mut WriteTx<'_>,
    account: &str,
    id: &str,
    row: &LayerRowSync,
    parked_base: Option<&str>,
    (body, inherit_global, updated_at): (&str, bool, &str),
) -> Result<(), MemoryError> {
    let (Ok(ours), Ok(theirs)) = (
        codec::prompt_record(id, body, inherit_global, false, updated_at),
        codec::prompt_record(id, &row.body, row.inherit_global, false, &row.updated_at),
    ) else {
        return Ok(());
    };
    let base = parked_base.and_then(|json| codec::decode_prompt(json.as_bytes()).ok());
    let merged = merge::merge_prompt(base.as_ref(), &ours, &theirs);
    if let Some(draft) = &merged.draft {
        let from = Incoming {
            kind: VaultKind::Prompt,
            rid: codec::prompt_logical_id(id),
            rev: row.sync.rev,
            deleted: false,
            author_device: String::new(),
            opened: Ok(Vec::new()),
        };
        keep_draft(
            tx,
            account,
            id,
            DraftText {
                body: &draft.body,
                inherit_global: draft.inherit_global,
            },
            &from,
        )
        .await?;
    }
    let head = merged.head;
    if head.body != row.body || head.inherit_global != row.inherit_global {
        put_layer_back(
            tx,
            account,
            id,
            Some(row),
            &head.body,
            head.inherit_global,
            &head.updated_at,
        )
        .await?;
    }
    Ok(())
}

/// Writes a parked layer's text back as the row's next revision.
async fn put_layer_back(
    conn: &mut SqliteConnection,
    account: &str,
    id: &str,
    current: Option<&LayerRowSync>,
    body: &str,
    inherit_global: bool,
    updated_at: &str,
) -> Result<(), MemoryError> {
    let hash = crate::layers::content_hash(body, inherit_global);
    let revision = current.map_or(1, |row| row.revision + 1);
    match current {
        Some(_) => {
            sqlx::query(
                "UPDATE prompt_layers SET body = ?, inherit_global = ?, revision = ?, \
                 content_hash = ?, updated_at = ?, updated_by = 'person', vault_account = ? \
                 WHERE layer_id = ?",
            )
            .bind(body)
            .bind(i64::from(inherit_global))
            .bind(revision)
            .bind(&hash)
            .bind(updated_at)
            .bind(account)
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?;
        }
        None => {
            let (scope, project) = match id.strip_prefix("project:") {
                Some(project) => ("project", Some(project)),
                None => ("global", None),
            };
            sqlx::query(
                "INSERT INTO prompt_layers (layer_id, scope, project_id, body, inherit_global, \
                 local_only, revision, content_hash, updated_at, updated_by, vault_account) \
                 VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?, 'person', ?)",
            )
            .bind(id)
            .bind(scope)
            .bind(project)
            .bind(body)
            .bind(i64::from(inherit_global))
            .bind(revision)
            .bind(&hash)
            .bind(updated_at)
            .bind(account)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?;
        }
    }
    sqlx::query(
        "INSERT OR REPLACE INTO prompt_layer_revisions \
         (layer_id, revision, body, inherit_global, actor, at) VALUES (?, ?, ?, ?, 'person', ?)",
    )
    .bind(id)
    .bind(revision)
    .bind(body)
    .bind(i64::from(inherit_global))
    .bind(updated_at)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    sqlx::query("DELETE FROM prompt_layer_revisions WHERE layer_id = ? AND revision <= ?")
        .bind(id)
        .bind(revision - crate::layers::LAYER_HISTORY_KEEP)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

/// Enqueues a record a pull changed locally (the triggers are off then).
async fn enqueue(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT INTO vault_outbox (kind, logical_id) VALUES (?, ?) \
         ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1",
    )
    .bind(kind_name(kind))
    .bind(id)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn dequeue(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<(), MemoryError> {
    for statement in [
        "DELETE FROM vault_outbox WHERE kind = ? AND logical_id = ?",
        "DELETE FROM vault_held WHERE kind = ? AND logical_id = ?",
    ] {
        sqlx::query(statement)
            .bind(kind_name(kind))
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?;
    }
    Ok(())
}

async fn seed_in(
    conn: &mut SqliteConnection,
    account: &str,
    seed: Seed,
) -> Result<u64, MemoryError> {
    const UPSERT: &str = " ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1";
    let mut statements: Vec<String> = Vec::new();
    if seed == Seed::All {
        statements.push(format!(
            "INSERT INTO vault_outbox (kind, logical_id) SELECT 'memory', id FROM memories \
             WHERE {MEMORY_SYNCS} AND (vault_account IS NULL OR vault_account = ?1) \
             AND sync_state NOT IN ('synced', 'quarantined'){UPSERT}"
        ));
        statements.push(format!(
            "INSERT INTO vault_outbox (kind, logical_id) SELECT DISTINCT 'memory', t.id \
             FROM memory_tombstones t WHERE t.syncs = 1 AND t.rid IS NULL \
             AND (t.vault_account IS NULL OR t.vault_account = ?1) \
             AND NOT EXISTS (SELECT 1 FROM memories m WHERE m.id = t.id){UPSERT}"
        ));
    }
    statements.push(format!(
        "INSERT INTO vault_outbox (kind, logical_id) SELECT 'prompt', layer_id FROM prompt_layers \
         WHERE {LAYER_SYNCS} AND (vault_account IS NULL OR vault_account = ?1) \
         AND sync_state NOT IN ('synced', 'quarantined'){UPSERT}"
    ));
    statements.push(format!(
        "INSERT INTO vault_outbox (kind, logical_id) SELECT 'project', project_id \
         FROM memory_project_registry WHERE project_id GLOB 'git:*' \
         AND (vault_account IS NULL OR vault_account = ?1) \
         AND sync_state NOT IN ('synced', 'quarantined'){UPSERT}"
    ));
    let mut seeded = 0;
    for statement in statements {
        seeded += sqlx::query(&statement)
            .bind(account)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?
            .rows_affected();
    }
    Ok(seeded)
}

/// What one outbox row comes to.
enum Prepared {
    Ready(Outgoing),
    Held(HoldReason),
    /// The row belongs to another account: its change waits for it.
    Park(String),
    Drop,
}

fn ready(kind: VaultKind, id: &str, base_rev: u64, deleted: bool, plaintext: Vec<u8>) -> Prepared {
    let limit = if deleted {
        VAULT_MAX_TOMBSTONE_PADDED
    } else {
        VAULT_MAX_PADDED
    };
    if plaintext.len() + 1 > limit {
        return Prepared::Held(HoldReason::TooLarge);
    }
    Prepared::Ready(Outgoing {
        kind,
        logical_id: id.to_owned(),
        rid_logical: match kind {
            VaultKind::Prompt => codec::prompt_logical_id(id),
            _ => id.to_owned(),
        },
        generation: 0,
        base_rev,
        deleted,
        plaintext,
    })
}

async fn prepare_memory(
    conn: &mut SqliteConnection,
    account: &str,
    id: &str,
    live: &dyn LiveSecrets,
) -> Result<Prepared, MemoryError> {
    let tomb = tombstone(conn, id).await?;
    if let Some((note, sync)) = local_note(conn, id).await? {
        if let Some(owner) = sync.account.as_ref().filter(|owner| *owner != account) {
            return Ok(Prepared::Park(owner.clone()));
        }
        let Ok(record) = codec::memory_record(&note) else {
            return Ok(unsynced_delete(&note, &sync, live));
        };
        if let Some(kind) = secret_in(codec::memory_texts(&record), live) {
            return Ok(Prepared::Held(HoldReason::Secret(kind)));
        }
        // An undelete is based on the delete's revision (DL-59); a record
        // quarantined here is superseded on its revision (final council C
        // P1-14).
        let tomb_rev = tomb
            .filter(|tomb| mine(&tomb.account, account))
            .map_or(0, |tomb| tomb.rev);
        let base = sync
            .rev
            .max(tomb_rev)
            .max(quarantine_rev(conn, VaultKind::Memory, id).await?);
        return Ok(ready(
            VaultKind::Memory,
            id,
            base,
            false,
            codec::canonical(&record),
        ));
    }
    let Some(tomb) = tomb else {
        return Ok(Prepared::Drop);
    };
    if let Some(owner) = tomb.account.as_ref().filter(|owner| *owner != account) {
        if tomb.syncs && tomb.rid.is_none() {
            return Ok(Prepared::Park(owner.clone()));
        }
    }
    if !tomb.syncs || tomb.rid.is_some() || !mine(&tomb.account, account) {
        return Ok(Prepared::Drop);
    }
    let Ok(deleted) = codec::memory_deleted(
        id,
        &tomb.hash,
        &tomb.scope_kind,
        &tomb.scope_id,
        codec::deleted_by_of(&tomb.actor),
    ) else {
        return Ok(Prepared::Drop);
    };
    if let Some(kind) = secret_in(codec::memory_deleted_texts(&deleted), live) {
        return Ok(Prepared::Held(HoldReason::Secret(kind)));
    }
    Ok(ready(
        VaultKind::Memory,
        id,
        tomb.rev,
        true,
        codec::canonical(&deleted),
    ))
}

/// A note that synced before and no longer does (made local only, moved
/// onto a path: project): the other computers drop it, by a delete on its
/// synced revision under the scope they know it by. This computer keeps the
/// row; once the delete is acked the row is `local` and sends nothing more.
fn unsynced_delete(note: &LocalNote, sync: &SyncCols, live: &dyn LiveSecrets) -> Prepared {
    if sync.rev == 0 || sync.state == "local" {
        return Prepared::Drop;
    }
    let known = sync
        .base
        .as_deref()
        .and_then(|json| codec::decode_memory(json.as_bytes()).ok());
    let (scope_kind, scope_id) = match &known {
        Some(record) => (
            record.scope.clone(),
            record
                .project_id
                .clone()
                .unwrap_or_else(|| "global".to_owned()),
        ),
        None => (note.scope_kind.clone(), note.scope_id.clone()),
    };
    match codec::memory_deleted(
        &note.id,
        &note.content_hash,
        &scope_kind,
        &scope_id,
        DeletedBy::Person,
    ) {
        Ok(deleted) => match secret_in(codec::memory_deleted_texts(&deleted), live) {
            Some(kind) => Prepared::Held(HoldReason::Secret(kind)),
            None => ready(
                VaultKind::Memory,
                &note.id,
                sync.rev,
                true,
                codec::canonical(&deleted),
            ),
        },
        Err(_) => Prepared::Drop,
    }
}

async fn prepare_prompt(
    conn: &mut SqliteConnection,
    account: &str,
    id: &str,
    live: &dyn LiveSecrets,
) -> Result<Prepared, MemoryError> {
    let row = sqlx::query(
        "SELECT body, inherit_global, local_only, updated_at, sync_rev, vault_account \
         FROM prompt_layers WHERE layer_id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    let Some(row) = row else {
        return Ok(Prepared::Drop);
    };
    let owner: Option<String> = row.get("vault_account");
    if let Some(owner) = owner.filter(|owner| owner != account) {
        return Ok(Prepared::Park(owner));
    }
    let Ok(record) = codec::prompt_record(
        id,
        &row.get::<String, _>("body"),
        row.get::<i64, _>("inherit_global") != 0,
        row.get::<i64, _>("local_only") != 0,
        &row.get::<String, _>("updated_at"),
    ) else {
        return Ok(Prepared::Drop);
    };
    // The live secret values too (DL-53): a low-entropy card value pasted
    // into a layer is never sealed.
    if let Some(kind) = secret_in(codec::prompt_texts(&record), live) {
        return Ok(Prepared::Held(HoldReason::Secret(kind)));
    }
    let base = rev_of(row.get("sync_rev")).max(quarantine_rev(conn, VaultKind::Prompt, id).await?);
    Ok(ready(
        VaultKind::Prompt,
        id,
        base,
        false,
        codec::canonical(&record),
    ))
}

async fn local_project(
    conn: &mut SqliteConnection,
    id: &str,
) -> Result<Option<(ProjectRecord, SyncCols, u32)>, MemoryError> {
    let row = sqlx::query(
        "SELECT display_name, remotes_json, merged_into, split_by_remote, created_at, updated_at, \
         revision, sync_rev, sync_base_json, vault_account \
         FROM memory_project_registry WHERE project_id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let roots: Vec<String> =
        sqlx::query_scalar("SELECT root FROM memory_project_roots WHERE project_id = ?")
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .map_err(store_error)?;
    let remotes: Vec<String> =
        serde_json::from_str(&row.get::<String, _>("remotes_json")).unwrap_or_default();
    let Ok(record) = codec::project_record(
        id,
        &row.get::<String, _>("display_name"),
        &remotes,
        &roots,
        row.get::<Option<String>, _>("merged_into").as_deref(),
        row.get::<i64, _>("split_by_remote") != 0,
        &row.get::<String, _>("created_at"),
        &row.get::<String, _>("updated_at"),
    ) else {
        return Ok(None);
    };
    let sync = SyncCols {
        rev: rev_of(row.get("sync_rev")),
        base: row.get("sync_base_json"),
        account: row.get("vault_account"),
        ..SyncCols::default()
    };
    let revision = u32::try_from(row.get::<i64, _>("revision")).unwrap_or(1);
    Ok(Some((record, sync, revision)))
}

async fn prepare_project(
    conn: &mut SqliteConnection,
    account: &str,
    id: &str,
    live: &dyn LiveSecrets,
) -> Result<Prepared, MemoryError> {
    let Some((record, sync, _)) = local_project(conn, id).await? else {
        return Ok(Prepared::Drop);
    };
    if let Some(owner) = sync.account.filter(|owner| owner != account) {
        return Ok(Prepared::Park(owner));
    }
    if let Some(kind) = secret_in(codec::project_texts(&record), live) {
        return Ok(Prepared::Held(HoldReason::Secret(kind)));
    }
    let base = sync
        .rev
        .max(quarantine_rev(conn, VaultKind::Project, id).await?);
    Ok(ready(
        VaultKind::Project,
        id,
        base,
        false,
        codec::canonical(&record),
    ))
}

async fn set_state(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
    state: &str,
) -> Result<(), MemoryError> {
    let statement = match kind {
        VaultKind::Memory => "UPDATE memories SET sync_state = ? WHERE id = ?",
        VaultKind::Prompt => "UPDATE prompt_layers SET sync_state = ? WHERE layer_id = ?",
        VaultKind::Project => {
            "UPDATE memory_project_registry SET sync_state = ? WHERE project_id = ?"
        }
    };
    sqlx::query(statement)
        .bind(state)
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

impl MemoryStore {
    /// The account the vault is attached to.
    pub async fn vault_account(&self) -> Result<Option<String>, MemoryError> {
        sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
            .bind(ACCOUNT_KEY)
            .fetch_optional(self.pool())
            .await
            .map_err(store_error)
    }

    /// Attaches the vault to `account` (the `(relay, user)` label): the first
    /// account seeds every eligible row; another account detaches every row
    /// so nothing of the previous account is pushed to it (DESIGN F7), parks
    /// what waits for the previous one, and takes back what was parked for
    /// this one.
    pub async fn vault_attach(&self, account: &str, seed: Seed) -> Result<Attach, MemoryError> {
        let mut tx = self.begin_write().await?;
        let live = tx.live.clone();
        let current: Option<String> =
            sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
                .bind(ACCOUNT_KEY)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
        let outcome = match current {
            Some(current) if current == account => {
                tx.commit_bookkeeping().await?;
                return Ok(Attach::Same);
            }
            Some(previous) => {
                for statement in [
                    "UPDATE memories SET vault_account = ? WHERE vault_account IS NULL",
                    "UPDATE prompt_layers SET vault_account = ? WHERE vault_account IS NULL",
                    "UPDATE memory_project_registry SET vault_account = ? \
                     WHERE vault_account IS NULL",
                    "UPDATE memory_tombstones SET vault_account = ? WHERE vault_account IS NULL",
                ] {
                    sqlx::query(statement)
                        .bind(&previous)
                        .execute(&mut **tx)
                        .await
                        .map_err(store_error)?;
                }
                // Nothing waiting is dropped (final council C P1-12, opus
                // P1-2): each change is parked under the account that owns
                // its row, and comes back when that account signs in again.
                let waiting = sqlx::query(
                    "SELECT kind, logical_id FROM vault_outbox \
                     UNION SELECT kind, logical_id FROM vault_held",
                )
                .fetch_all(&mut **tx)
                .await
                .map_err(store_error)?;
                for row in waiting {
                    let Some(kind) = VaultKind::parse(&row.get::<String, _>("kind")) else {
                        continue;
                    };
                    let id: String = row.get("logical_id");
                    let owner = owner_of(&mut tx, kind, &id)
                        .await?
                        .unwrap_or_else(|| previous.clone());
                    park(&mut tx, &owner, kind, &id, live.as_ref()).await?;
                }
                for statement in [
                    "DELETE FROM vault_outbox",
                    "DELETE FROM vault_held",
                    "DELETE FROM vault_quarantine",
                    "DELETE FROM vault_bad",
                ] {
                    sqlx::query(statement)
                        .execute(&mut **tx)
                        .await
                        .map_err(store_error)?;
                }
                // This account's parked layers are put back where another
                // account's pull replaced them, its parked changes go out
                // again, its rows not synced yet are seeded, and its records
                // are pulled again from the start (replays are skipped by
                // revision; what was quarantined or unreadable is listed
                // again).
                restore_parked(&mut tx, account, live.as_ref()).await?;
                const KEYED: &str = "account = ? AND (kind <> 'prompt' OR payload_json IS NULL)";
                sqlx::query(&format!(
                    "INSERT OR IGNORE INTO vault_outbox (kind, logical_id) \
                     SELECT kind, logical_id FROM vault_parked WHERE {KEYED}"
                ))
                .bind(account)
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
                sqlx::query(&format!("DELETE FROM vault_parked WHERE {KEYED}"))
                    .bind(account)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                seed_in(&mut tx, account, seed).await?;
                sqlx::query("UPDATE vault_cursor SET last_seq = 0 WHERE account = ?")
                    .bind(account)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                Attach::Switched { from: previous }
            }
            None => Attach::First {
                seeded: seed_in(&mut tx, account, seed).await?,
            },
        };
        sqlx::query(
            "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(ACCOUNT_KEY)
        .bind(account)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        tx.commit_bookkeeping().await?;
        Ok(outcome)
    }

    /// Enqueues every row that syncs and is not synced for `account` yet,
    /// in one transaction (DESIGN DL-52). Idempotent: a row already waiting
    /// is not added twice. Returns how many rows it touched.
    pub async fn vault_seed(&self, account: &str, seed: Seed) -> Result<u64, MemoryError> {
        let mut tx = self.begin_write().await?;
        let seeded = seed_in(&mut tx, account, seed).await?;
        tx.commit_bookkeeping().await?;
        Ok(seeded)
    }

    /// "Copy my memory into this account": rows of another account become
    /// this one's, as never synced, and are seeded.
    pub async fn vault_copy_into(&self, account: &str, seed: Seed) -> Result<u64, MemoryError> {
        let mut tx = self.begin_write().await?;
        // Every row is this account's from here on and is seeded below, so
        // what was parked for the others goes with it; a layer parked with
        // text that no row holds any more (another account's pull replaced
        // it) keeps waiting for its own account instead of being dropped.
        sqlx::query(
            "DELETE FROM vault_parked WHERE account <> ?1 AND NOT (kind = 'prompt' \
             AND payload_json IS NOT NULL AND NOT EXISTS (SELECT 1 FROM prompt_layers l \
             WHERE l.layer_id = vault_parked.logical_id \
             AND l.vault_account = vault_parked.account))",
        )
        .bind(account)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        for statement in [
            "UPDATE memories SET vault_account = NULL, sync_rev = 0, sync_json = NULL, \
             sync_state = 'local' WHERE vault_account IS NOT NULL AND vault_account <> ?",
            "UPDATE prompt_layers SET vault_account = NULL, sync_rev = 0, sync_base_json = NULL, \
             sync_state = 'local' WHERE vault_account IS NOT NULL AND vault_account <> ?",
            "UPDATE memory_project_registry SET vault_account = NULL, sync_rev = 0, \
             sync_base_json = NULL, sync_state = 'local' \
             WHERE vault_account IS NOT NULL AND vault_account <> ?",
            "UPDATE memory_tombstones SET vault_account = NULL, sync_rev = 0, rid = NULL, \
             sync_base_json = NULL WHERE vault_account IS NOT NULL AND vault_account <> ?",
            // Those rows are never synced now: no base of theirs is kept
            // (round 3, N4).
            "DELETE FROM vault_unmerged WHERE account <> ?",
        ] {
            sqlx::query(statement)
                .bind(account)
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
        }
        let seeded = seed_in(&mut tx, account, seed).await?;
        // Records deferred while another account's rows held their ids or
        // roots are applied (merged with the copies) now (final council
        // round 2, C6).
        replay_from_start(&mut tx, account).await?;
        tx.commit_bookkeeping().await?;
        Ok(seeded)
    }

    /// Records the vault's epoch-1 key id for `account`. When it differs
    /// from the one recorded, the vault was reset on rein-connect (ADR-248):
    /// every row of the account becomes never-synced again, the cursor starts
    /// over, and everything is seeded. Returns whether it was reset.
    pub async fn vault_key_seen(
        &self,
        account: &str,
        key_id: &str,
        seed: Seed,
    ) -> Result<bool, MemoryError> {
        let key = format!("vault_key {account}");
        let mut tx = self.begin_write().await?;
        let known: Option<String> =
            sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
                .bind(&key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
        let reset = known.as_deref().is_some_and(|known| known != key_id);
        if reset {
            for statement in [
                "UPDATE memories SET sync_rev = 0, sync_json = NULL, sync_state = 'local' \
                 WHERE vault_account = ?1",
                "UPDATE prompt_layers SET sync_rev = 0, sync_base_json = NULL, \
                 sync_state = 'local' WHERE vault_account = ?1",
                "UPDATE memory_project_registry SET sync_rev = 0, sync_base_json = NULL, \
                 sync_state = 'local' WHERE vault_account = ?1",
                "UPDATE memory_tombstones SET sync_rev = 0, rid = NULL, sync_base_json = NULL \
                 WHERE vault_account = ?1",
                "UPDATE vault_cursor SET last_seq = 0, max_seen_seq = 0 WHERE account = ?1",
                // Every base is gone with the vault (round 3, N4).
                "DELETE FROM vault_unmerged WHERE account = ?1",
            ] {
                sqlx::query(statement)
                    .bind(account)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
            }
            for statement in ["DELETE FROM vault_quarantine", "DELETE FROM vault_bad"] {
                sqlx::query(statement)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
            }
            seed_in(&mut tx, account, seed).await?;
        }
        if known.as_deref() != Some(key_id) {
            sqlx::query(
                "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )
            .bind(&key)
            .bind(key_id)
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        }
        tx.commit_bookkeeping().await?;
        Ok(reset)
    }

    /// The next records to push for `account`, sealed by the caller. Rows
    /// that no longer sync leave the outbox; a change of a row another
    /// account owns is parked for that account (never dropped);
    /// rows holding a secret (detect and the live values, every kind) or too
    /// large are held, never sealed (DESIGN §4.6 path 6). Held rows are
    /// checked again every round, so fixing one lets it go.
    pub async fn vault_prepare(
        &self,
        account: &str,
        include_memory: bool,
    ) -> Result<Vec<Outgoing>, MemoryError> {
        let mut tx = self.begin_write().await?;
        let live = tx.live.clone();
        sqlx::query("DELETE FROM vault_applying")
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        // A layer of this account still parked (its text held a value that
        // became secret, or another account's held edit occupied the row
        // when it signed in) is tried again every round (round 3, N3).
        restore_parked(&mut tx, account, live.as_ref()).await?;
        sqlx::query(
            "INSERT OR IGNORE INTO vault_outbox (kind, logical_id) \
             SELECT kind, logical_id FROM vault_held WHERE (?1 OR kind <> 'memory')",
        )
        .bind(include_memory)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        let rows = sqlx::query(
            "SELECT kind, logical_id, gen FROM vault_outbox WHERE (?1 OR kind <> 'memory') \
             ORDER BY rowid LIMIT ?2",
        )
        .bind(include_memory)
        .bind(PREPARE_LIMIT)
        .fetch_all(&mut **tx)
        .await
        .map_err(store_error)?;
        let mut out = Vec::new();
        for row in rows {
            let Some(kind) = VaultKind::parse(&row.get::<String, _>("kind")) else {
                continue;
            };
            let id: String = row.get("logical_id");
            if kind == VaultKind::Prompt
                && !release_unmerged(&mut tx, account, &id, live.as_ref()).await?
            {
                continue;
            }
            let prepared = match kind {
                VaultKind::Memory => prepare_memory(&mut tx, account, &id, live.as_ref()).await?,
                VaultKind::Prompt => prepare_prompt(&mut tx, account, &id, live.as_ref()).await?,
                VaultKind::Project => prepare_project(&mut tx, account, &id, live.as_ref()).await?,
            };
            match prepared {
                Prepared::Ready(mut outgoing) => {
                    outgoing.generation = row.get("gen");
                    out.push(outgoing);
                }
                Prepared::Held(reason) => {
                    sqlx::query(
                        "INSERT INTO vault_held (kind, logical_id, reason, at) VALUES (?, ?, ?, ?) \
                         ON CONFLICT (kind, logical_id) DO UPDATE SET reason = excluded.reason",
                    )
                    .bind(kind_name(kind))
                    .bind(&id)
                    .bind(reason.code())
                    .bind(ts(Utc::now()))
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                    set_state(&mut tx, kind, &id, "held_secret").await?;
                    sqlx::query("DELETE FROM vault_outbox WHERE kind = ? AND logical_id = ?")
                        .bind(kind_name(kind))
                        .bind(&id)
                        .execute(&mut **tx)
                        .await
                        .map_err(store_error)?;
                }
                Prepared::Park(owner) => park(&mut tx, &owner, kind, &id, live.as_ref()).await?,
                Prepared::Drop => dequeue(&mut tx, kind, &id).await?,
            }
        }
        tx.commit_bookkeeping().await?;
        Ok(out)
    }

    /// Records what rein-connect accepted: the row is synced at `rev` with
    /// the pushed payload as its base, and leaves the outbox unless it
    /// changed again since it was read.
    pub async fn vault_acked(&self, account: &str, acked: &[Acked]) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        let mut again: Vec<String> = Vec::new();
        for ack in acked {
            let out = &ack.outgoing;
            let rev = rev_sql(ack.rev);
            let payload = String::from_utf8_lossy(&out.plaintext).into_owned();
            match (out.kind, out.deleted) {
                (VaultKind::Memory, false) => {
                    let updated = sqlx::query(
                        "UPDATE memories SET sync_rev = ?, sync_state = 'synced', sync_json = ?, \
                         vault_account = ? WHERE id = ?",
                    )
                    .bind(rev)
                    .bind(&payload)
                    .bind(account)
                    .bind(&out.logical_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?
                    .rows_affected();
                    if updated > 0 {
                        // A note live again on every computer: its delete is
                        // over.
                        sqlx::query("DELETE FROM memory_tombstones WHERE id = ?")
                            .bind(&out.logical_id)
                            .execute(&mut **tx)
                            .await
                            .map_err(store_error)?;
                        // Made local only or moved onto a path: project while
                        // the push was out (no trigger fires for a note never
                        // synced): its delete goes out next (final council C
                        // P0-3).
                        let syncs: Option<i64> = sqlx::query_scalar(&format!(
                            "SELECT 1 FROM memories WHERE id = ? AND {MEMORY_SYNCS}"
                        ))
                        .bind(&out.logical_id)
                        .fetch_optional(&mut **tx)
                        .await
                        .map_err(store_error)?;
                        if syncs.is_none() {
                            again.push(out.logical_id.clone());
                        }
                    } else {
                        // Deleted here while the push was out: the delete's
                        // tombstone (and the re-remember guard) stays, and the
                        // delete goes out on the revision just accepted
                        // (final council C P0-3, opus P1-3).
                        sqlx::query(
                            "UPDATE memory_tombstones SET sync_rev = ?, sync_base_json = ?, \
                             vault_account = ? WHERE id = ? AND syncs = 1 AND rid IS NULL",
                        )
                        .bind(rev)
                        .bind(&payload)
                        .bind(account)
                        .bind(&out.logical_id)
                        .execute(&mut **tx)
                        .await
                        .map_err(store_error)?;
                    }
                }
                (VaultKind::Memory, true) => {
                    sqlx::query(
                        "UPDATE memory_tombstones SET rid = ?, sync_rev = ?, vault_account = ? \
                         WHERE id = ?",
                    )
                    .bind(&ack.rid)
                    .bind(rev)
                    .bind(account)
                    .bind(&out.logical_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                    // A note kept here that stopped syncing: deleted on the
                    // other computers now, this computer's own from here on.
                    // A later undelete (syncing again) goes on this revision.
                    sqlx::query(
                        "UPDATE memories SET sync_rev = ?, sync_state = 'local', sync_json = NULL, \
                         vault_account = ? WHERE id = ?",
                    )
                    .bind(rev)
                    .bind(account)
                    .bind(&out.logical_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                }
                (VaultKind::Prompt, _) => {
                    sqlx::query(
                        "UPDATE prompt_layers SET sync_rev = ?, sync_state = 'synced', \
                         sync_base_json = ?, vault_account = ? WHERE layer_id = ?",
                    )
                    .bind(rev)
                    .bind(&payload)
                    .bind(account)
                    .bind(&out.logical_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                }
                (VaultKind::Project, _) => {
                    sqlx::query(
                        "UPDATE memory_project_registry SET sync_rev = ?, sync_state = 'synced', \
                         sync_base_json = ?, vault_account = ? WHERE project_id = ?",
                    )
                    .bind(rev)
                    .bind(&payload)
                    .bind(account)
                    .bind(&out.logical_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
                }
            }
            sqlx::query("DELETE FROM vault_outbox WHERE kind = ? AND logical_id = ? AND gen = ?")
                .bind(kind_name(out.kind))
                .bind(&out.logical_id)
                .bind(out.generation)
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
            sqlx::query("DELETE FROM vault_held WHERE kind = ? AND logical_id = ?")
                .bind(kind_name(out.kind))
                .bind(&out.logical_id)
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
            // A quarantined revision this record superseded is over (final
            // council C P1-14).
            sqlx::query(
                "DELETE FROM vault_quarantine WHERE kind = ? AND logical_id = ? AND rev < ?",
            )
            .bind(kind_name(out.kind))
            .bind(&out.logical_id)
            .bind(rev)
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        }
        for id in again {
            enqueue(&mut tx, VaultKind::Memory, &id).await?;
        }
        tx.commit_bookkeeping().await
    }

    /// Records whether memory is on here for `account`'s rounds, durably.
    /// Returns `true` when it is on now and a round ran with it off since it
    /// was last on (or since the account was attached with it off): its
    /// notes are seeded and every record is pulled again, so nothing skipped
    /// while it was off stays skipped, across restarts too (final council C
    /// P1-11, opus P2-7).
    ///
    /// The off marker is consumed in the transaction that seeds the notes and
    /// moves the cursor back (final council round 2, C11): a crash or an
    /// error can never consume the request without the replay it asks for.
    pub async fn vault_memory_seen(
        &self,
        account: &str,
        memory_on: bool,
    ) -> Result<bool, MemoryError> {
        let key = format!("vault_memory_off {account}");
        let mut tx = self.begin_write().await?;
        let was_off: Option<String> =
            sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
                .bind(&key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
        let turned_on = memory_on && was_off.is_some();
        if memory_on {
            if was_off.is_some() {
                seed_in(&mut tx, account, Seed::All).await?;
                replay_from_start(&mut tx, account).await?;
                sqlx::query("DELETE FROM memory_meta WHERE key = ?")
                    .bind(&key)
                    .execute(&mut **tx)
                    .await
                    .map_err(store_error)?;
            }
        } else if was_off.is_none() {
            sqlx::query("INSERT INTO memory_meta (key, value) VALUES (?, '1')")
                .bind(&key)
                .execute(&mut **tx)
                .await
                .map_err(store_error)?;
        }
        tx.commit_bookkeeping().await?;
        Ok(turned_on)
    }

    /// A cheap fingerprint of the outbox (rows, generations): the sync task
    /// compares it every few seconds to see a local change.
    pub async fn vault_outbox_signature(&self) -> Result<(i64, i64), MemoryError> {
        sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(gen), 0) FROM vault_outbox")
            .fetch_one(self.pool())
            .await
            .map_err(store_error)
    }

    /// How far this computer has pulled for `account`.
    pub async fn vault_cursor(&self, account: &str) -> Result<u64, MemoryError> {
        let seq: Option<i64> =
            sqlx::query_scalar("SELECT last_seq FROM vault_cursor WHERE account = ?")
                .bind(account)
                .fetch_optional(self.pool())
                .await
                .map_err(store_error)?;
        Ok(seq.map_or(0, rev_of))
    }

    /// Pulls everything again from the start (a key arrived, memory was
    /// turned on): applying is idempotent by `(rid, rev)`.
    pub async fn vault_reset_cursor(&self, account: &str) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        replay_from_start(&mut tx, account).await?;
        tx.commit_bookkeeping().await
    }

    /// Records the vault keys `account`'s pulls have been replayed with
    /// (their key ids) and answers whether a key in `key_ids` is new since:
    /// then every record is pulled again, in the same transaction that
    /// records the keys (final council round 2, C11). A key opened and kept
    /// just before a crash is therefore still new on the next round, so the
    /// records it opens are never skipped for good.
    pub async fn vault_keys_seen(
        &self,
        account: &str,
        key_ids: &[String],
    ) -> Result<bool, MemoryError> {
        let key = format!("vault_replayed_keys {account}");
        let mut tx = self.begin_write().await?;
        let known: Option<String> =
            sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
                .bind(&key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
        let known: Vec<String> = known
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let gained = key_ids.iter().any(|id| !known.contains(id));
        let mut current: Vec<String> = key_ids.to_vec();
        current.sort();
        current.dedup();
        let mut before = known;
        before.sort();
        before.dedup();
        if gained {
            replay_from_start(&mut tx, account).await?;
        }
        if current != before {
            sqlx::query(
                "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )
            .bind(&key)
            .bind(serde_json::to_string(&current).unwrap_or_else(|_| "[]".into()))
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        }
        tx.commit_bookkeeping().await?;
        Ok(gained)
    }

    /// Applies one pulled page for `account` in one transaction and moves
    /// the cursor to `next_seq` (DESIGN §4.4). Notes are applied only while
    /// `include_memory` (memory is on here); the caller pulls again from the
    /// start when memory is turned on.
    pub async fn vault_apply(
        &self,
        account: &str,
        records: &[Incoming],
        next_seq: u64,
        include_memory: bool,
    ) -> Result<Applied, MemoryError> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM vault_applying")
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        sqlx::query("INSERT INTO vault_applying (one) VALUES (1)")
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        let mut report = Applied::default();
        for record in records {
            if record.kind == VaultKind::Memory && !include_memory {
                report.skipped += 1;
                continue;
            }
            let plaintext = match &record.opened {
                Ok(plaintext) => plaintext,
                Err(reason) => {
                    mark_bad(&mut tx, record, reason).await?;
                    report.bad += 1;
                    continue;
                }
            };
            // Each record on its own (final council round 2, C15): one that
            // cannot be written here is undone alone and set aside like one
            // that did not open, and the rest of the page and its cursor
            // still commit, so one record never stalls every later round.
            let before = report.clone();
            let savepoint = tx.savepoint().await?;
            let outcome = apply_one(&mut tx, account, record, plaintext, &mut report).await;
            let outcome = match outcome {
                Ok(outcome) => {
                    tx.release(savepoint).await?;
                    outcome
                }
                Err(error) => {
                    tx.rollback_to(savepoint).await?;
                    report = before;
                    tracing::warn!(
                        %error,
                        kind = kind_name(record.kind),
                        "a pulled record could not be applied here"
                    );
                    Err(format!("could not be applied here: {error}"))
                }
            };
            if let Err(reason) = outcome {
                mark_bad(&mut tx, record, &reason).await?;
                report.bad += 1;
            }
        }
        sqlx::query(
            "INSERT INTO vault_cursor (account, last_seq, max_seen_seq) VALUES (?1, ?2, ?2) \
             ON CONFLICT (account) DO UPDATE SET last_seq = excluded.last_seq, \
             max_seen_seq = MAX(max_seen_seq, excluded.max_seen_seq)",
        )
        .bind(account)
        .bind(rev_sql(next_seq))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        sqlx::query("DELETE FROM vault_applying")
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        if report.memory || report.prompts || report.projects {
            tx.commit().await?;
        } else {
            tx.commit_bookkeeping().await?;
        }
        Ok(report)
    }

    /// Outbox, held, quarantined and detached counts for Settings → Sync.
    pub async fn vault_counts(
        &self,
        account: Option<&str>,
        include_memory: bool,
    ) -> Result<VaultCounts, MemoryError> {
        let pool = self.pool();
        let waiting: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM vault_outbox WHERE (?1 OR kind <> 'memory')")
                .bind(include_memory)
                .fetch_one(pool)
                .await
                .map_err(store_error)?;
        let held_rows = sqlx::query(
            "SELECT h.kind, h.logical_id, h.reason, h.at, \
             COALESCE(m.title, r.display_name, h.logical_id) AS title FROM vault_held h \
             LEFT JOIN memories m ON h.kind = 'memory' AND m.id = h.logical_id \
             LEFT JOIN memory_project_registry r ON h.kind = 'project' \
               AND r.project_id = h.logical_id \
             ORDER BY h.at DESC LIMIT 200",
        )
        .fetch_all(pool)
        .await
        .map_err(store_error)?;
        let live = self.live_secrets();
        // An id can carry a secret too (a fork's project id names its
        // remote): such an id is never shown (final council C P0-5).
        let shown_id = |id: String| {
            if secret_in([id.as_str()], live.as_ref()).is_some() {
                format!("hidden-{}", &crate::model::content_hash(&id, "")[..12])
            } else {
                id
            }
        };
        // The redactor, `detect` and the live values (ADR-240), so a
        // credential in a title is masked and the rest still names the note.
        let shown_title =
            |title: &str| rein_core::secrets::mask_all(title, live.as_ref()).into_owned();
        let mut held: Vec<HeldItem> = held_rows
            .iter()
            .filter_map(|row| {
                let kind = VaultKind::parse(&row.get::<String, _>("kind"))?;
                let title: String = row.get("title");
                Some(HeldItem {
                    kind,
                    logical_id: shown_id(row.get("logical_id")),
                    // Status leaves the machine (other devices, the
                    // phone): the title goes through the one mask.
                    title: shown_title(&title),
                    reason: row.get("reason"),
                    at: row.get("at"),
                })
            })
            .collect();
        // This account's layers still parked because their text holds a
        // value that is secret now (round 3, N3): held, by layer id only.
        if let Some(account) = account {
            let parked = sqlx::query(
                "SELECT logical_id, payload_json FROM vault_parked \
                 WHERE account = ? AND kind = 'prompt' AND payload_json IS NOT NULL",
            )
            .bind(account)
            .fetch_all(pool)
            .await
            .map_err(store_error)?;
            for row in parked {
                let payload: serde_json::Value =
                    serde_json::from_str(&row.get::<String, _>("payload_json")).unwrap_or_default();
                let Some(body) = payload.get("body").and_then(|body| body.as_str()) else {
                    continue;
                };
                let Some(kind) = secret_in([body], live.as_ref()) else {
                    continue;
                };
                let id: String = row.get("logical_id");
                held.push(HeldItem {
                    kind: VaultKind::Prompt,
                    title: shown_title(&id),
                    logical_id: shown_id(id),
                    reason: HoldReason::Secret(kind).code(),
                    at: payload
                        .get("updated_at")
                        .and_then(|at| at.as_str())
                        .map_or_else(|| ts(Utc::now()), str::to_owned),
                });
            }
        }
        let quarantine_rows = sqlx::query(
            "SELECT kind, logical_id, reason, at, payload_json FROM vault_quarantine \
             ORDER BY at DESC LIMIT 200",
        )
        .fetch_all(pool)
        .await
        .map_err(store_error)?;
        let quarantined = quarantine_rows
            .iter()
            .filter_map(|row| {
                let kind = VaultKind::parse(&row.get::<String, _>("kind"))?;
                let payload: String = row.get("payload_json");
                let title = match kind {
                    VaultKind::Memory => codec::decode_memory(payload.as_bytes())
                        .map(|note| note.title)
                        .unwrap_or_default(),
                    VaultKind::Project => codec::decode_project(payload.as_bytes())
                        .map(|project| project.display_name)
                        .unwrap_or_default(),
                    VaultKind::Prompt => row.get("logical_id"),
                };
                Some(HeldItem {
                    kind,
                    logical_id: shown_id(row.get("logical_id")),
                    title: shown_title(&title),
                    reason: row.get("reason"),
                    at: row.get("at"),
                })
            })
            .collect();
        let bad: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vault_bad")
            .fetch_one(pool)
            .await
            .map_err(store_error)?;
        let detached: i64 = match account {
            Some(account) => sqlx::query_scalar(&format!(
                "SELECT (SELECT COUNT(*) FROM memories WHERE {MEMORY_SYNCS} \
                   AND vault_account IS NOT NULL AND vault_account <> ?1) \
                 + (SELECT COUNT(*) FROM prompt_layers WHERE {LAYER_SYNCS} \
                   AND vault_account IS NOT NULL AND vault_account <> ?1)"
            ))
            .bind(account)
            .fetch_one(pool)
            .await
            .map_err(store_error)?,
            None => 0,
        };
        Ok(VaultCounts {
            waiting: u32::try_from(waiting).unwrap_or(u32::MAX),
            held,
            quarantined,
            bad: u32::try_from(bad).unwrap_or(u32::MAX),
            detached: u32::try_from(detached).unwrap_or(u32::MAX),
        })
    }

    /// The signed-in account's conflicted draft of a layer, if one is kept
    /// and the layer it competes with is that account's too
    /// ([`attached_draft`]). Another account's draft is never shown, and no
    /// draft is compared with another account's layer. The text passes the
    /// secret check again on the way out (a value registered since it was
    /// kept is masked; final council round 2, C15); "Use mine" never saves
    /// this display text, it checks the stored draft again (round 3, N2).
    pub async fn vault_draft(&self, layer_id: &str) -> Result<Option<LayerDraft>, MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        let draft = attached_draft(&mut conn, layer_id, None).await?;
        let live = self.live_secrets();
        Ok(draft.map(|draft| LayerDraft {
            body: safe_copy(&draft.body, live.as_ref()),
            ..draft
        }))
    }

    /// "Keep theirs": forgets the signed-in account's draft `draft_id` of a
    /// layer only while it is the draft kept now and the layer is still at
    /// `head_revision`, the revision the person compared it with, checked
    /// and removed in one write transaction (final council round 2, A4). A
    /// draft a later pull kept instead, or a layer that moved on since,
    /// leaves everything as it is. Answers whether it was forgotten.
    pub async fn vault_discard_draft(
        &self,
        layer_id: &str,
        draft_id: u64,
        head_revision: u64,
    ) -> Result<bool, MemoryError> {
        let mut tx = self.begin_write().await?;
        let revision: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM prompt_layers WHERE layer_id = ?")
                .bind(layer_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
        if revision.map_or(0, rev_of) != head_revision {
            tx.commit_bookkeeping().await?;
            return Ok(false);
        }
        let done = drop_draft_in(&mut tx, layer_id, draft_id).await?;
        tx.commit_bookkeeping().await?;
        Ok(done)
    }

    /// Notices waiting for the person, oldest first.
    pub async fn vault_notices(&self) -> Result<Vec<VaultNotice>, MemoryError> {
        let rows = sqlx::query(
            "SELECT seq, kind, title, computer, at FROM vault_notices ORDER BY seq LIMIT 50",
        )
        .fetch_all(self.pool())
        .await
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| VaultNotice {
                seq: row.get("seq"),
                kind: row.get("kind"),
                title: row.get("title"),
                computer: row.get("computer"),
                at: row.get("at"),
            })
            .collect())
    }

    /// Clears the notices up to `seq`.
    pub async fn vault_clear_notices(&self, seq: i64) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM vault_notices WHERE seq <= ?")
            .bind(seq)
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        tx.commit_bookkeeping().await
    }
}

/// Applies one opened record inside the page's transaction: `Ok(Err(..))`
/// names why it is set aside (it does not read, or a delete names a secret);
/// `Err` is a failed write, which the caller undoes alone.
async fn apply_one(
    tx: &mut WriteTx<'_>,
    account: &str,
    record: &Incoming,
    plaintext: &[u8],
    report: &mut Applied,
) -> Result<Result<(), String>, MemoryError> {
    Ok(match (record.kind, record.deleted) {
        (VaultKind::Memory, false) => match codec::decode_memory(plaintext) {
            Ok(note) => apply_memory(tx, account, note, plaintext, record, report).await?,
            Err(error) => Err(error.to_string()),
        },
        (VaultKind::Memory, true) => match codec::decode_memory_deleted(plaintext) {
            Ok(deleted) => apply_memory_deleted(tx, account, deleted, record, report).await?,
            Err(error) => Err(error.to_string()),
        },
        (VaultKind::Prompt, false) => match codec::decode_prompt(plaintext) {
            Ok(layer) => apply_prompt(tx, account, layer, plaintext, record, report).await?,
            Err(error) => Err(error.to_string()),
        },
        (VaultKind::Prompt, true) => match codec::decode_prompt_deleted(plaintext) {
            Ok(deleted) => apply_prompt_deleted(tx, account, deleted, record, report).await?,
            Err(error) => Err(error.to_string()),
        },
        (VaultKind::Project, false) => match codec::decode_project(plaintext) {
            Ok(project) => apply_project(tx, account, project, plaintext, record, report).await?,
            Err(error) => Err(error.to_string()),
        },
        // Project records are never deleted.
        (VaultKind::Project, true) => Err("a project record is never deleted".to_owned()),
    })
}

/// A kept draft, as stored, under the one ownership rule of drafts (final
/// council round 3, N1): the signed-in account's draft of a layer (`draft_id`
/// when named), and only while the layer's row is that account's too (or
/// never synced with any account). While another account's row occupies the
/// slot (that account's pull replaced it and this account's first pull has
/// not come back yet), the draft is neither shown nor applied nor forgotten:
/// "Use mine" over that row would hand this account's text to the other
/// account's vault, and "Keep theirs" would keep a text that is not theirs.
pub(crate) async fn attached_draft(
    conn: &mut SqliteConnection,
    layer_id: &str,
    draft_id: Option<u64>,
) -> Result<Option<LayerDraft>, MemoryError> {
    let row = sqlx::query(
        "SELECT d.draft_id, d.layer_id, d.body, d.inherit_global, d.peer_rev, d.from_device, \
         d.at FROM prompt_layer_drafts d WHERE d.layer_id = ?1 \
         AND (?2 IS NULL OR d.draft_id = ?2) \
         AND d.account = COALESCE((SELECT value FROM memory_meta WHERE key = ?3), '') \
         AND NOT EXISTS (SELECT 1 FROM prompt_layers l WHERE l.layer_id = d.layer_id \
           AND l.vault_account IS NOT NULL AND l.vault_account <> d.account)",
    )
    .bind(layer_id)
    .bind(draft_id.map(rev_sql))
    .bind(ACCOUNT_KEY)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(row.map(|row| LayerDraft {
        draft_id: rev_of(row.get("draft_id")),
        layer_id: row.get("layer_id"),
        body: row.get("body"),
        inherit_global: row.get::<i64, _>("inherit_global") != 0,
        peer_rev: rev_of(row.get("peer_rev")),
        from_device: row.get("from_device"),
        at: row.get("at"),
    }))
}

/// Removes the signed-in account's draft `draft_id` of a layer, if it is
/// the one kept now and may be decided on ([`attached_draft`]). Answers
/// whether it did.
pub(crate) async fn drop_draft_in(
    conn: &mut SqliteConnection,
    layer_id: &str,
    draft_id: u64,
) -> Result<bool, MemoryError> {
    if !draft_is(conn, layer_id, draft_id).await? {
        return Ok(false);
    }
    let done = sqlx::query("DELETE FROM prompt_layer_drafts WHERE layer_id = ? AND draft_id = ?")
        .bind(layer_id)
        .bind(rev_sql(draft_id))
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(done.rows_affected() > 0)
}

/// Whether the draft kept now for a layer, that the signed-in account may
/// decide on ([`attached_draft`]), is `draft_id`.
pub(crate) async fn draft_is(
    conn: &mut SqliteConnection,
    layer_id: &str,
    draft_id: u64,
) -> Result<bool, MemoryError> {
    Ok(attached_draft(conn, layer_id, Some(draft_id))
        .await?
        .is_some())
}

/// Pulls everything again from the start for `account`: the cursor goes back
/// and the records that did not open are tried again. Runs inside the
/// caller's transaction, so whatever asked for the replay is consumed with
/// it.
async fn replay_from_start(conn: &mut SqliteConnection, account: &str) -> Result<(), MemoryError> {
    sqlx::query("UPDATE vault_cursor SET last_seq = 0 WHERE account = ?")
        .bind(account)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    sqlx::query("DELETE FROM vault_bad")
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

async fn mark_bad(
    conn: &mut SqliteConnection,
    record: &Incoming,
    reason: &str,
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT OR REPLACE INTO vault_bad (rid, rev, kind, reason, at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&record.rid)
    .bind(rev_sql(record.rev))
    .bind(kind_name(record.kind))
    .bind(reason)
    .bind(ts(Utc::now()))
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn quarantine(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
    record: &Incoming,
    secret: SecretKind,
    payload: &[u8],
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT OR REPLACE INTO vault_quarantine (kind, logical_id, rid, rev, reason, payload_json, \
         at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(kind_name(kind))
    .bind(id)
    .bind(&record.rid)
    .bind(rev_sql(record.rev))
    .bind(HoldReason::Secret(secret).code())
    .bind(String::from_utf8_lossy(payload).into_owned())
    .bind(ts(Utc::now()))
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn unquarantine(
    conn: &mut SqliteConnection,
    kind: VaultKind,
    id: &str,
) -> Result<(), MemoryError> {
    sqlx::query("DELETE FROM vault_quarantine WHERE kind = ? AND logical_id = ?")
        .bind(kind_name(kind))
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

async fn notice(
    conn: &mut SqliteConnection,
    title: &str,
    computer: &str,
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT INTO vault_notices (kind, title, computer, at) VALUES ('restored', ?, ?, ?)",
    )
    .bind(title)
    .bind(computer)
    .bind(ts(Utc::now()))
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "DELETE FROM vault_notices WHERE seq NOT IN \
         (SELECT seq FROM vault_notices ORDER BY seq DESC LIMIT 50)",
    )
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// Writes a synced note as `record` says, at `rev` with `payload` as its
/// base: content, the derived retrieval data, a revision row naming no
/// thread, and the term counts.
async fn write_note(
    tx: &mut WriteTx<'_>,
    existing: Option<&LocalNote>,
    record: &MemoryRecord,
    rev: u64,
    payload: &[u8],
    account: &str,
) -> Result<(), MemoryError> {
    // Only bookkeeping moved (another computer read the note, or our own
    // record came back): the sync columns and `last_used_at` follow, with
    // no revision row. A revision naming no thread would make the note's
    // own author look like another lineage for 7 days (opus P1-4).
    if let Some(local) = existing.and_then(|note| codec::memory_record(note).ok()) {
        if merge::same_but_usage(&local, record) {
            sqlx::query(
                "UPDATE memories SET last_used_at = ?, sync_rev = ?, sync_json = ?, \
                 sync_state = 'synced', vault_account = ? WHERE id = ?",
            )
            .bind(
                record
                    .last_used_at
                    .as_deref()
                    .or(local.last_used_at.as_deref()),
            )
            .bind(rev_sql(rev))
            .bind(String::from_utf8_lossy(payload).into_owned())
            .bind(account)
            .bind(&record.id)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
            return Ok(());
        }
    }
    let kind = MemoryKind::parse(&record.kind).ok_or_else(|| shape("kind"))?;
    let id = MemoryId::new(record.id.clone());
    let before = MemoryStore::read_in(tx, &id).await?;
    let derived = crate::backfill::derive(&record.title, &record.body, &record.tags);
    // Anchors first: the trigram trigger reads them (ADR-241).
    crate::backfill::write_anchors(tx, &id, &derived.anchors).await?;
    let origin = match existing {
        Some(note)
            if codec::record_origin(
                &note.origin,
                note.source_harness.as_deref(),
                note.has_thread,
            ) == record.origin =>
        {
            note.origin.clone()
        }
        _ => codec::local_origin(record.origin).to_owned(),
    };
    let scope_id = record
        .project_id
        .clone()
        .unwrap_or_else(|| "global".to_owned());
    let tags_json = serde_json::to_string(&record.tags).unwrap_or_else(|_| "[]".into());
    let payload = String::from_utf8_lossy(payload).into_owned();
    if existing.is_some() {
        sqlx::query(
            "UPDATE memories SET kind = ?, category = ?, scope_kind = ?, scope_id = ?, title = ?, \
             body = ?, tags_json = ?, tags_text = ?, status = ?, pinned = ?, origin = ?, \
             accepted = ?, superseded_by = ?, conflicts_with = ?, valid_to = ?, last_used_at = ?, \
             source_harness = ?, origin_model = ?, origin_device = ?, created_at = ?, \
             updated_at = ?, content_hash = ?, search_text = ?, revision = revision + 1, \
             sync_rev = ?, sync_json = ?, sync_state = 'synced', vault_account = ? WHERE id = ?",
        )
        .bind(kind.as_str())
        .bind(kind.category().as_str())
        .bind(&record.scope)
        .bind(&scope_id)
        .bind(&record.title)
        .bind(&record.body)
        .bind(&tags_json)
        .bind(record.tags.join(" "))
        .bind(&record.status)
        .bind(i64::from(record.pinned))
        .bind(&origin)
        .bind(i64::from(record.accepted))
        .bind(record.superseded_by.as_deref())
        .bind(record.conflicts_with.as_deref())
        .bind(record.valid_to.as_deref())
        .bind(record.last_used_at.as_deref())
        .bind(record.source.harness.as_deref())
        .bind(record.source.model.as_deref())
        .bind(record.source.device.as_deref())
        .bind(&record.created_at)
        .bind(&record.updated_at)
        .bind(&record.content_hash)
        .bind(&derived.search_text)
        .bind(rev_sql(rev))
        .bind(&payload)
        .bind(account)
        .bind(&record.id)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
    } else {
        let verification = if record.origin == codec::RecordOrigin::Person {
            "user_stated"
        } else {
            "unverified"
        };
        sqlx::query(
            "INSERT INTO memories (id, category, kind, scope_kind, scope_id, title, body, \
             tags_json, tags_text, origin, status, verification, importance, priority, pinned, \
             accepted, local_only, external_ctx, superseded_by, conflicts_with, valid_to, \
             last_used_at, source_harness, origin_model, origin_device, created_at, updated_at, \
             revision, content_hash, search_text, sync_rev, sync_json, sync_state, \
             vault_account) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 3, 0, ?, ?, 0, 0, ?, ?, \
             ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, 'synced', ?)",
        )
        .bind(&record.id)
        .bind(kind.category().as_str())
        .bind(kind.as_str())
        .bind(&record.scope)
        .bind(&scope_id)
        .bind(&record.title)
        .bind(&record.body)
        .bind(&tags_json)
        .bind(record.tags.join(" "))
        .bind(&origin)
        .bind(&record.status)
        .bind(verification)
        .bind(i64::from(record.pinned))
        .bind(i64::from(record.accepted))
        .bind(record.superseded_by.as_deref())
        .bind(record.conflicts_with.as_deref())
        .bind(record.valid_to.as_deref())
        .bind(record.last_used_at.as_deref())
        .bind(record.source.harness.as_deref())
        .bind(record.source.model.as_deref())
        .bind(record.source.device.as_deref())
        .bind(&record.created_at)
        .bind(&record.updated_at)
        .bind(&record.content_hash)
        .bind(&derived.search_text)
        .bind(rev_sql(rev))
        .bind(&payload)
        .bind(account)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
    }
    let after = MemoryStore::read_in(tx, &id)
        .await?
        .ok_or_else(|| MemoryError::Store("a synced note vanished inside its own write".into()))?;
    MemoryStore::write_revision(
        tx,
        &after,
        &sync_actor(),
        "synced from another computer",
        Utc::now(),
    )
    .await?;
    tx.note_changed(before.as_ref(), Some(&after));
    Ok(())
}

/// Records only the revision and base of a note this computer keeps to
/// itself (local only since), or of a quarantined record. A note entering
/// quarantine leaves every tier and is withdrawn, so the write invalidates
/// prepared blocks whichever commit ends it (final council B13).
async fn note_learns(
    tx: &mut WriteTx<'_>,
    id: &str,
    rev: u64,
    payload: &[u8],
    account: &str,
    state: &str,
) -> Result<(), MemoryError> {
    if state == "quarantined" {
        tx.eligibility_changed();
    }
    sqlx::query(
        "UPDATE memories SET sync_rev = ?, sync_json = ?, sync_state = ?, vault_account = ? \
         WHERE id = ?",
    )
    .bind(rev_sql(rev))
    .bind(String::from_utf8_lossy(payload).into_owned())
    .bind(state)
    .bind(account)
    .bind(id)
    .execute(&mut ***tx)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// The losing prose of a merge, as a proposed change of the head that the
/// person reviews under Needs review. A proposal is this computer's review
/// item and never syncs; accepting it is an edit that does.
async fn keep_sibling(
    tx: &mut WriteTx<'_>,
    sibling: &MemoryRecord,
    head_id: &str,
) -> Result<(), MemoryError> {
    let head = MemoryId::new(head_id.to_owned());
    let target_revision = MemoryStore::read_in(tx, &head)
        .await?
        .map_or(0, |memory| memory.revision);
    let live = tx.live.clone();
    let title = safe_copy(&sibling.title, live.as_ref());
    let body = safe_copy(&sibling.body, live.as_ref());
    let tags: Vec<String> = sibling
        .tags
        .iter()
        .map(|tag| safe_copy(tag, live.as_ref()))
        .collect();
    let kind = MemoryKind::parse(&sibling.kind);
    let scope_kind = MemoryScopeKind::parse(&sibling.scope).unwrap_or(MemoryScopeKind::Global);
    let origin = rein_protocol::MemoryOrigin::parse(codec::local_origin(sibling.origin))
        .unwrap_or(rein_protocol::MemoryOrigin::AgentProposed);
    let new = NewMemory {
        kind,
        scope_kind,
        scope_id: sibling
            .project_id
            .clone()
            .unwrap_or_else(|| "global".to_owned()),
        title: title.clone(),
        body: body.clone(),
        details: None,
        tags: tags.clone(),
        origin,
        status: MemoryStatus::Suggested,
        pinned: false,
        accepted: false,
        local_only: false,
        external_ctx: false,
        origin_model: sibling.source.model.clone(),
        proposal: Some(MemoryProposal::Update {
            target: head,
            reason: "edited on another computer at the same time".into(),
            target_revision,
            title: Some(title),
            body: Some(body),
            new_kind: kind,
            tags: Some(tags),
        }),
        source_harness: None,
        source_thread_id: None,
        source_turn_id: None,
        expires_at: None,
    };
    MemoryStore::insert_in(tx, new, &sync_actor(), "kept from a sync conflict").await?;
    Ok(())
}

/// Two notes created apart with one text in one scope (E5): the lower id
/// survives and the other is superseded by it, on every computer.
async fn settle_identical(tx: &mut WriteTx<'_>, id: &str) -> Result<(), MemoryError> {
    let id = MemoryId::new(id.to_owned());
    let Some(note) = MemoryStore::read_in(tx, &id).await? else {
        return Ok(());
    };
    if !matches!(note.status, MemoryStatus::Active | MemoryStatus::Suggested)
        || note.local_only
        || note.proposal.is_some()
    {
        return Ok(());
    }
    let hash = crate::model::content_hash(&note.title, &note.body);
    let Some(other) = live_duplicate(tx, &hash, note.scope.kind, &note.scope.id, Some(&id))
        .await?
        .filter(|other| !other.local_only && other.proposal.is_none())
    else {
        return Ok(());
    };
    let survivor = merge::identical_create_survivor(id.as_str(), other.id.as_str()).to_owned();
    let loser = if survivor == id.as_str() {
        other.id.clone()
    } else {
        id.clone()
    };
    MemoryStore::update_in(
        tx,
        &loser,
        Change {
            status: Some(MemoryStatus::Superseded),
            superseded_by: Some(Some(MemoryId::new(survivor))),
            valid_to: Some(Some(Utc::now())),
            ..Change::default()
        },
        &sync_actor(),
        "the same note was created on another computer",
        None,
    )
    .await?;
    enqueue(tx, VaultKind::Memory, loser.as_str()).await
}

async fn apply_memory(
    tx: &mut WriteTx<'_>,
    account: &str,
    record: MemoryRecord,
    payload: &[u8],
    incoming: &Incoming,
    report: &mut Applied,
) -> Result<Result<(), String>, MemoryError> {
    let id = record.id.clone();
    // Another account's note (or delete) stays as it is, the quarantine
    // bookkeeping included, until it is copied into this account.
    if foreign_owner(tx, VaultKind::Memory, &id, account)
        .await?
        .is_some()
    {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let row = local_note(tx, &id).await?;
    let tomb = tombstone(tx, &id).await?;
    let held = row
        .as_ref()
        .filter(|(_, sync)| mine(&sync.account, account))
        .map_or(0, |(_, sync)| sync.rev)
        .max(
            tomb.as_ref()
                .filter(|tomb| mine(&tomb.account, account))
                .map_or(0, |tomb| tomb.rev),
        )
        .max(quarantine_rev(tx, VaultKind::Memory, &id).await?);
    // Never apply a revision already held (a replay, a rolled-back relay).
    if incoming.rev <= held {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let live = tx.live.clone();
    if let Some(secret) = secret_in(codec::memory_texts(&record), live.as_ref()) {
        quarantine(tx, VaultKind::Memory, &id, incoming, secret, payload).await?;
        if row.is_some() {
            note_learns(tx, &id, incoming.rev, payload, account, "quarantined").await?;
        }
        report.quarantined += 1;
        return Ok(Ok(()));
    }
    unquarantine(tx, VaultKind::Memory, &id).await?;
    let pending = pending_here(tx, VaultKind::Memory, &id).await?;
    report.applied += 1;
    report.memory = true;
    match (row, tomb) {
        (Some((note, sync)), _) => {
            let ours_pending = pending && mine(&sync.account, account);
            if codec::note_syncs(&note).is_err() {
                // Kept on this computer only (local only, or moved onto a
                // path: project, the same rule the push uses; final council
                // C P0-7): it learns the revision, never the text, so a
                // pending withdrawal goes out on it; a finished one stays
                // finished.
                let state = if sync.state == "local" {
                    "local"
                } else {
                    "synced"
                };
                note_learns(tx, &id, incoming.rev, payload, account, state).await?;
                return Ok(Ok(()));
            }
            let base = sync
                .base
                .as_deref()
                .filter(|_| mine(&sync.account, account))
                .and_then(|json| codec::decode_memory(json.as_bytes()).ok());
            let ours = ours_pending
                .then(|| codec::memory_record(&note).ok())
                .flatten();
            // Held, or would be held by the next push (the secret check
            // runs on every pending edit here, not only on ones a push saw).
            // What the next push would answer, so an obsolete hold (the
            // person removed the secret since) merges like any pending edit
            // (round 3, N4).
            let ours_held = match &ours {
                Some(_) => held_now(tx, account, VaultKind::Memory, &id, live.as_ref()).await?,
                None => false,
            };
            if let Some(ours) = ours.as_ref().filter(|_| ours_held) {
                // Our edit is held for a secret (final council round 2,
                // C15): it is never merged, copied or rewritten. The row
                // stays as the person left it and learns the clean peer
                // revision as its base, so the edit goes out on it once the
                // secret is gone; the peer's text waits in Needs review as a
                // proposed change of this note (it passed the check above).
                note_learns(tx, &id, incoming.rev, payload, account, "held_secret").await?;
                let theirs_changed = base
                    .as_ref()
                    .is_none_or(|base| !merge::same_but_usage(base, &record));
                if theirs_changed && !merge::same_but_usage(ours, &record) {
                    keep_sibling(tx, &record, &id).await?;
                }
                return Ok(Ok(()));
            }
            let (head, sibling) = match &ours {
                Some(ours) => {
                    let merged = merge::merge_memory(base.as_ref(), ours, &record);
                    (merged.head, merged.sibling)
                }
                None => (record.clone(), None),
            };
            write_note(tx, Some(&note), &head, incoming.rev, payload, account).await?;
            if head == record {
                dequeue(tx, VaultKind::Memory, &id).await?;
            }
            if let Some(sibling) = sibling {
                keep_sibling(tx, &sibling, &head.id).await?;
            }
        }
        (None, Some(tomb)) => {
            let our_delete_pending = pending && tomb.rid.is_none() && mine(&tomb.account, account);
            let deleted_by = codec::deleted_by_of(&tomb.actor);
            if our_delete_pending {
                let base = tomb
                    .base
                    .as_deref()
                    .and_then(|json| codec::decode_memory(json.as_bytes()).ok());
                if merge::delete_vs_edit(base.as_ref(), &record, deleted_by) == DeleteMerge::Deleted
                {
                    // Our delete goes out on their revision.
                    sqlx::query(
                        "UPDATE memory_tombstones SET sync_rev = ?, sync_base_json = ?, \
                         vault_account = ? WHERE id = ?",
                    )
                    .bind(rev_sql(incoming.rev))
                    .bind(String::from_utf8_lossy(payload).into_owned())
                    .bind(account)
                    .bind(&id)
                    .execute(&mut ***tx)
                    .await
                    .map_err(store_error)?;
                    return Ok(Ok(()));
                }
            }
            // Edited elsewhere after it was deleted here: live again.
            if deleted_by == DeletedBy::Person {
                notice(tx, &record.title, &incoming.author_device).await?;
            }
            sqlx::query("DELETE FROM memory_tombstones WHERE id = ?")
                .bind(&id)
                .execute(&mut ***tx)
                .await
                .map_err(store_error)?;
            write_note(tx, None, &record, incoming.rev, payload, account).await?;
            dequeue(tx, VaultKind::Memory, &id).await?;
        }
        (None, None) => {
            write_note(tx, None, &record, incoming.rev, payload, account).await?;
            dequeue(tx, VaultKind::Memory, &id).await?;
        }
    }
    settle_identical(tx, &id).await?;
    Ok(Ok(()))
}

async fn apply_memory_deleted(
    tx: &mut WriteTx<'_>,
    account: &str,
    deleted: MemoryDeleted,
    incoming: &Incoming,
    report: &mut Applied,
) -> Result<Result<(), String>, MemoryError> {
    let id = deleted.id.clone();
    // Never deletes or restamps another account's note or delete.
    if foreign_owner(tx, VaultKind::Memory, &id, account)
        .await?
        .is_some()
    {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let row = local_note(tx, &id).await?;
    let tomb = tombstone(tx, &id).await?;
    let held = row
        .as_ref()
        .filter(|(_, sync)| mine(&sync.account, account))
        .map_or(0, |(_, sync)| sync.rev)
        .max(
            tomb.as_ref()
                .filter(|tomb| mine(&tomb.account, account))
                .map_or(0, |tomb| tomb.rev),
        );
    if incoming.rev <= held {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let live = tx.live.clone();
    if secret_in(codec::memory_deleted_texts(&deleted), live.as_ref()).is_some() {
        return Ok(Err(
            "a delete naming something that looks like a secret".to_owned()
        ));
    }
    unquarantine(tx, VaultKind::Memory, &id).await?;
    let pending = pending_here(tx, VaultKind::Memory, &id).await?;
    report.applied += 1;
    report.memory = true;
    let actor = match deleted.deleted_by {
        DeletedBy::Person => Actor::User,
        DeletedBy::Retention => Actor::System("retention"),
    };
    if let Some((note, sync)) = row {
        let ours = (pending && mine(&sync.account, account))
            .then(|| codec::memory_record(&note).ok())
            .flatten();
        let base = sync
            .base
            .as_deref()
            .and_then(|json| codec::decode_memory(json.as_bytes()).ok());
        let restored = ours.as_ref().is_some_and(|ours| {
            matches!(
                merge::delete_vs_edit(base.as_ref(), ours, deleted.deleted_by),
                DeleteMerge::Restored { .. }
            )
        });
        if restored {
            // Our edit wins: it goes out on the delete's revision.
            sqlx::query("UPDATE memories SET sync_rev = ?, vault_account = ? WHERE id = ?")
                .bind(rev_sql(incoming.rev))
                .bind(account)
                .bind(&id)
                .execute(&mut ***tx)
                .await
                .map_err(store_error)?;
            return Ok(Ok(()));
        }
        if codec::note_syncs(&note).is_err() {
            // This computer's own now (local only, or moved onto a path:
            // project; final council C P0-7): the row stays, and the other
            // computers already dropped it, so its withdrawal is done.
            sqlx::query(
                "UPDATE memories SET sync_rev = ?, sync_state = 'local', sync_json = NULL, \
                 vault_account = ? WHERE id = ?",
            )
            .bind(rev_sql(incoming.rev))
            .bind(account)
            .bind(&id)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
            dequeue(tx, VaultKind::Memory, &id).await?;
            return Ok(Ok(()));
        }
        let memory = MemoryStore::read_in(tx, &MemoryId::new(id.clone()))
            .await?
            .ok_or_else(|| shape("note"))?;
        MemoryStore::delete_rows(tx, &memory, &note.content_hash, &actor, true).await?;
        remember_delete(
            tx,
            &deleted,
            incoming,
            account,
            &actor,
            sync.base.as_deref(),
        )
        .await?;
    } else {
        // A delete already made here, or never seen here: the tombstone, so
        // the note is refused if an agent remembers it again (E3).
        remember_delete(tx, &deleted, incoming, account, &actor, None).await?;
    }
    dequeue(tx, VaultKind::Memory, &id).await?;
    Ok(Ok(()))
}

/// Records a pulled delete in the tombstones: every tombstone of the note
/// takes its record id and revision, and the content the delete names is
/// among them, so the deleted text is refused here as on every other
/// computer. A local tombstone of other content (this computer's losing
/// edit) stays beside it as extra suppression (final council C P1-13).
async fn remember_delete(
    conn: &mut SqliteConnection,
    deleted: &MemoryDeleted,
    incoming: &Incoming,
    account: &str,
    actor: &Actor,
    base: Option<&str>,
) -> Result<(), MemoryError> {
    let scope_id = deleted
        .project_id
        .clone()
        .unwrap_or_else(|| "global".to_owned());
    sqlx::query(
        "INSERT INTO memory_tombstones (id, content_hash, scope_kind, scope_id, deleted_at, \
         actor, rid, sync_rev, vault_account, syncs) \
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1 WHERE NOT EXISTS \
         (SELECT 1 FROM memory_tombstones WHERE id = ?1 AND content_hash = ?2 \
          AND scope_kind = ?3 AND scope_id = ?4)",
    )
    .bind(&deleted.id)
    .bind(&deleted.content_hash)
    .bind(&deleted.scope)
    .bind(&scope_id)
    .bind(ts(Utc::now()))
    .bind(actor.label())
    .bind(&incoming.rid)
    .bind(rev_sql(incoming.rev))
    .bind(account)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "UPDATE memory_tombstones SET rid = ?, sync_rev = ?, vault_account = ?, syncs = 1, \
         sync_base_json = COALESCE(?, sync_base_json) WHERE id = ?",
    )
    .bind(&incoming.rid)
    .bind(rev_sql(incoming.rev))
    .bind(account)
    .bind(base)
    .bind(&deleted.id)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

struct LayerRowSync {
    body: String,
    inherit_global: bool,
    local_only: bool,
    updated_at: String,
    revision: i64,
    sync: SyncCols,
}

async fn local_layer(
    conn: &mut SqliteConnection,
    layer_id: &str,
) -> Result<Option<LayerRowSync>, MemoryError> {
    let row = sqlx::query(
        "SELECT body, inherit_global, local_only, updated_at, revision, sync_rev, \
         sync_base_json, vault_account, sync_state FROM prompt_layers WHERE layer_id = ?",
    )
    .bind(layer_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(row.map(|row| LayerRowSync {
        body: row.get("body"),
        inherit_global: row.get::<i64, _>("inherit_global") != 0,
        local_only: row.get::<i64, _>("local_only") != 0,
        updated_at: row.get("updated_at"),
        revision: row.get("revision"),
        sync: SyncCols {
            rev: rev_of(row.get("sync_rev")),
            base: row.get("sync_base_json"),
            account: row.get("vault_account"),
            state: row.get("sync_state"),
        },
    }))
}

/// What a kept draft says.
struct DraftText<'a> {
    body: &'a str,
    inherit_global: bool,
}

/// Keeps a layer's draft for `account`, under a new draft id: another
/// account's draft is never replaced, and a draft the person was shown is
/// never mistaken for the one kept now (final council round 2, A4, C12).
/// What the secret check flags is masked first: a draft never carries a
/// secret (C15).
async fn keep_draft(
    tx: &mut WriteTx<'_>,
    account: &str,
    layer_id: &str,
    text: DraftText<'_>,
    incoming: &Incoming,
) -> Result<(), MemoryError> {
    let live = tx.live.clone();
    let body = safe_copy(text.body, live.as_ref());
    // `INSERT OR REPLACE` deletes the row it replaces and the new one takes
    // a fresh AUTOINCREMENT id, so a draft id is never reused.
    sqlx::query(
        "INSERT OR REPLACE INTO prompt_layer_drafts (layer_id, account, body, inherit_global, \
         peer_rev, from_device, at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(layer_id)
    .bind(account)
    .bind(&body)
    .bind(i64::from(text.inherit_global))
    .bind(rev_sql(incoming.rev))
    .bind(&incoming.author_device)
    .bind(ts(Utc::now()))
    .execute(&mut ***tx)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn apply_prompt(
    tx: &mut WriteTx<'_>,
    account: &str,
    record: PromptRecord,
    payload: &[u8],
    incoming: &Incoming,
    report: &mut Applied,
) -> Result<Result<(), String>, MemoryError> {
    let layer_id = record.layer.clone();
    let mut row = local_layer(tx, &layer_id).await?;
    let held = row
        .as_ref()
        .filter(|row| mine(&row.sync.account, account))
        .map_or(0, |row| row.sync.rev)
        .max(quarantine_rev(tx, VaultKind::Prompt, &layer_id).await?);
    if incoming.rev <= held {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let payload_text = String::from_utf8_lossy(payload).into_owned();
    let live = tx.live.clone();
    let foreign = row
        .as_ref()
        .and_then(|row| row.sync.account.clone())
        .filter(|owner| owner != account);
    if let Some(secret) = secret_in(codec::prompt_texts(&record), live.as_ref()) {
        quarantine(tx, VaultKind::Prompt, &layer_id, incoming, secret, payload).await?;
        // Another account's row is never restamped as this account's
        // (final council round 2, C12): the quarantine row alone carries
        // the revision.
        if row.is_some() && foreign.is_none() {
            sqlx::query(
                "UPDATE prompt_layers SET sync_rev = ?, sync_base_json = ?, \
                 sync_state = 'quarantined', vault_account = ? WHERE layer_id = ?",
            )
            .bind(rev_sql(incoming.rev))
            .bind(&payload_text)
            .bind(account)
            .bind(&layer_id)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
        }
        report.quarantined += 1;
        return Ok(Ok(()));
    }
    unquarantine(tx, VaultKind::Prompt, &layer_id).await?;
    if row.as_ref().is_some_and(|row| row.local_only) {
        sqlx::query(
            "UPDATE prompt_layers SET sync_rev = ?, sync_base_json = ?, vault_account = ? \
             WHERE layer_id = ?",
        )
        .bind(rev_sql(incoming.rev))
        .bind(&payload_text)
        .bind(account)
        .bind(&layer_id)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
        report.applied += 1;
        report.prompts = true;
        return Ok(Ok(()));
    }
    // Another account's layer (every account has a `global` one): what it
    // has not synced yet is parked under that account with the whole row,
    // then this account's record replaces it as if the row were new here.
    // Its text is never kept as this account's draft (final council round
    // 2, C12, opus C P1-2).
    if let Some(owner) = &foreign {
        if !park_before_overwrite(tx, owner, &layer_id, live.as_ref()).await? {
            // That account's unsent edit holds a secret and is the only copy:
            // this record waits (it is pulled again on the next sign-in).
            report.skipped += 1;
            return Ok(Ok(()));
        }
        row = local_layer(tx, &layer_id).await?;
    }
    let pending = pending_here(tx, VaultKind::Prompt, &layer_id).await?;
    report.applied += 1;
    report.prompts = true;
    let ours_pending = row.is_some() && pending && foreign.is_none();
    // Held, or would be held by the next push (an obsolete hold is cleared
    // and merges below; round 3, N4).
    if ours_pending && held_now(tx, account, VaultKind::Prompt, &layer_id, live.as_ref()).await? {
        // Our edit is held for a secret (final council round 2, C15): it
        // stays in place, never merged or copied into a draft. The row
        // learns the clean peer revision as its base (kept here, and in that
        // computer's history), and the base the edit was made on is kept
        // (round 3, N4), so once the secret is gone the edit is merged with
        // the peer's on it instead of going out over it.
        let base = row.as_ref().and_then(|row| row.sync.base.clone());
        remember_unmerged(
            tx,
            account,
            &layer_id,
            base.as_deref(),
            &incoming.author_device,
        )
        .await?;
        sqlx::query(
            "UPDATE prompt_layers SET sync_rev = ?, sync_base_json = ?, \
             vault_account = ? WHERE layer_id = ?",
        )
        .bind(rev_sql(incoming.rev))
        .bind(&payload_text)
        .bind(account)
        .bind(&layer_id)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
        return Ok(Ok(()));
    }
    // The base a held edit was made on, when one was kept: the merge runs
    // on it, not on a peer revision the row learned while it was held.
    let unmerged = take_unmerged(tx, account, &layer_id).await?;
    let head = match &row {
        Some(row) if ours_pending => {
            let ours = PromptRecord {
                v: record.v,
                layer: layer_id.clone(),
                body: row.body.clone(),
                inherit_global: row.inherit_global,
                updated_at: row.updated_at.clone(),
            };
            let base_json = match &unmerged {
                Some(unmerged) => unmerged.base.as_deref(),
                None => row.sync.base.as_deref(),
            };
            let base = base_json.and_then(|json| codec::decode_prompt(json.as_bytes()).ok());
            let merged = merge::merge_prompt(base.as_ref(), &ours, &record);
            if let Some(draft) = &merged.draft {
                keep_draft(
                    tx,
                    account,
                    &layer_id,
                    DraftText {
                        body: &draft.body,
                        inherit_global: draft.inherit_global,
                    },
                    incoming,
                )
                .await?;
            }
            merged.head
        }
        _ => record.clone(),
    };
    let hash = crate::layers::content_hash(&head.body, head.inherit_global);
    let at = head.updated_at.clone();
    match &row {
        Some(row) if row.body == head.body && row.inherit_global == head.inherit_global => {}
        Some(row) => write_layer_text(tx, &layer_id, row.revision, &head).await?,
        None => {
            let (scope, project) = match layer_id.strip_prefix("project:") {
                Some(project) => ("project", Some(project)),
                None => ("global", None),
            };
            sqlx::query(
                "INSERT INTO prompt_layers (layer_id, scope, project_id, body, inherit_global, \
                 local_only, revision, content_hash, updated_at, updated_by) \
                 VALUES (?, ?, ?, ?, ?, 0, 1, ?, ?, 'another computer')",
            )
            .bind(&layer_id)
            .bind(scope)
            .bind(project)
            .bind(&head.body)
            .bind(i64::from(head.inherit_global))
            .bind(&hash)
            .bind(&at)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
            layer_revision(tx, &layer_id, 1, &head).await?;
        }
    }
    sqlx::query(
        "UPDATE prompt_layers SET sync_rev = ?, sync_base_json = ?, sync_state = 'synced', \
         vault_account = ? WHERE layer_id = ?",
    )
    .bind(rev_sql(incoming.rev))
    .bind(&payload_text)
    .bind(account)
    .bind(&layer_id)
    .execute(&mut ***tx)
    .await
    .map_err(store_error)?;
    if head == record {
        dequeue(tx, VaultKind::Prompt, &layer_id).await?;
    }
    Ok(Ok(()))
}

/// Writes a merged or pulled layer text as the row's next revision.
async fn write_layer_text(
    conn: &mut SqliteConnection,
    layer_id: &str,
    current_revision: i64,
    head: &PromptRecord,
) -> Result<(), MemoryError> {
    let revision = current_revision + 1;
    sqlx::query(
        "UPDATE prompt_layers SET body = ?, inherit_global = ?, revision = ?, \
         content_hash = ?, updated_at = ?, updated_by = 'another computer' \
         WHERE layer_id = ?",
    )
    .bind(&head.body)
    .bind(i64::from(head.inherit_global))
    .bind(revision)
    .bind(crate::layers::content_hash(&head.body, head.inherit_global))
    .bind(&head.updated_at)
    .bind(layer_id)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    layer_revision(conn, layer_id, revision, head).await
}

async fn layer_revision(
    conn: &mut SqliteConnection,
    layer_id: &str,
    revision: i64,
    head: &PromptRecord,
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT OR REPLACE INTO prompt_layer_revisions \
         (layer_id, revision, body, inherit_global, actor, at) \
         VALUES (?, ?, ?, ?, 'another computer', ?)",
    )
    .bind(layer_id)
    .bind(revision)
    .bind(&head.body)
    .bind(i64::from(head.inherit_global))
    .bind(&head.updated_at)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    sqlx::query("DELETE FROM prompt_layer_revisions WHERE layer_id = ? AND revision <= ?")
        .bind(layer_id)
        .bind(revision - crate::layers::LAYER_HISTORY_KEEP)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

async fn apply_prompt_deleted(
    tx: &mut WriteTx<'_>,
    account: &str,
    deleted: PromptDeleted,
    incoming: &Incoming,
    report: &mut Applied,
) -> Result<Result<(), String>, MemoryError> {
    let layer_id = deleted.layer.clone();
    let Some(row) = local_layer(tx, &layer_id).await? else {
        report.skipped += 1;
        return Ok(Ok(()));
    };
    if mine(&row.sync.account, account) && incoming.rev <= row.sync.rev {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let live = tx.live.clone();
    if secret_in(codec::prompt_deleted_texts(&deleted), live.as_ref()).is_some() {
        return Ok(Err(
            "a delete naming something that looks like a secret".to_owned()
        ));
    }
    let foreign = row.sync.account.clone().filter(|owner| owner != account);
    if let Some(owner) = &foreign {
        // Another account's layer: what it has not synced yet is parked
        // under that account with the whole row (it comes back when that
        // account signs in again); its text is never this account's draft
        // (final council round 2, C12). A held edit is the only copy: the
        // delete waits.
        if !park_before_overwrite(tx, owner, &layer_id, live.as_ref()).await? {
            report.skipped += 1;
            return Ok(Ok(()));
        }
    }
    report.applied += 1;
    report.prompts = true;
    if foreign.is_none() {
        // The peer edit a held edit was to be merged with is deleted: our
        // edit goes out on the delete (or the row goes), so the kept base
        // is done with (round 3, N4).
        take_unmerged(tx, account, &layer_id).await?;
        if pending_here(tx, VaultKind::Prompt, &layer_id).await? || row.local_only {
            // Our edit (held for a secret too, which is never copied), or
            // this computer's own layer, stays; it goes out on the delete's
            // revision.
            sqlx::query(
                "UPDATE prompt_layers SET sync_rev = ?, vault_account = ? WHERE layer_id = ?",
            )
            .bind(rev_sql(incoming.rev))
            .bind(account)
            .bind(&layer_id)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
            return Ok(Ok(()));
        }
        // Prose is never lost: the text becomes the draft.
        if !row.body.is_empty() {
            keep_draft(
                tx,
                account,
                &layer_id,
                DraftText {
                    body: &row.body,
                    inherit_global: row.inherit_global,
                },
                incoming,
            )
            .await?;
        }
    }
    sqlx::query("DELETE FROM prompt_layers WHERE layer_id = ?")
        .bind(&layer_id)
        .execute(&mut ***tx)
        .await
        .map_err(store_error)?;
    Ok(Ok(()))
}

async fn apply_project(
    tx: &mut WriteTx<'_>,
    account: &str,
    record: ProjectRecord,
    payload: &[u8],
    incoming: &Incoming,
    report: &mut Applied,
) -> Result<Result<(), String>, MemoryError> {
    let project_id = record.project_id.clone();
    let local = local_project(tx, &project_id).await?;
    // Another account's project row (signed in elsewhere before), or one
    // that owns a root of this record (`memory_project_roots.root` is one
    // row, so both cannot be kept): its remotes, roots, creation time and
    // alias head are that account's and never mix with this one's, or the
    // next local change would send them here (final council C P0-6, round
    // 2 C6). The record is deferred: "Copy my memory into this account"
    // makes those rows this account's and pulls everything again; until
    // then this account's record is not applied. The winner and alias
    // heads below are decided among this account's projects only.
    let foreign_roots = crate::project::roots_owned_elsewhere(tx, &record.roots, account).await?;
    if foreign_owner(tx, VaultKind::Project, &project_id, account)
        .await?
        .is_some()
        || !foreign_roots.is_empty()
    {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let held = local
        .as_ref()
        .filter(|(_, sync, _)| mine(&sync.account, account))
        .map_or(0, |(_, sync, _)| sync.rev)
        .max(quarantine_rev(tx, VaultKind::Project, &project_id).await?);
    if incoming.rev <= held {
        report.skipped += 1;
        return Ok(Ok(()));
    }
    let live = tx.live.clone();
    if let Some(secret) = secret_in(codec::project_texts(&record), live.as_ref()) {
        quarantine(
            tx,
            VaultKind::Project,
            &project_id,
            incoming,
            secret,
            payload,
        )
        .await?;
        report.quarantined += 1;
        return Ok(Ok(()));
    }
    unquarantine(tx, VaultKind::Project, &project_id).await?;
    let pending = pending_here(tx, VaultKind::Project, &project_id).await?;
    report.applied += 1;
    report.projects = true;
    let (head, revision) = match &local {
        Some((ours, sync, revision)) if pending && mine(&sync.account, account) => {
            let base = sync
                .base
                .as_deref()
                .and_then(|json| codec::decode_project(json.as_bytes()).ok());
            (
                merge::merge_project(base.as_ref(), ours, &record),
                *revision,
            )
        }
        Some((_, _, revision)) => (record.clone(), *revision),
        None => (record.clone(), 1),
    };
    // WP08's winner function runs before any root is inserted.
    let losers = crate::project::apply_project_record_in(
        tx,
        &RegistryProject {
            project_id: head.project_id.clone(),
            display_name: head.display_name.clone(),
            remotes: head.remotes.clone(),
            merged_into: head.merged_into.clone(),
            split_by_remote: head.split_by_remote,
            created_at: head.created_at.clone(),
            updated_at: head.updated_at.clone(),
            revision,
            roots: head.roots.clone(),
        },
        Some(account),
    )
    .await?;
    sqlx::query(
        "UPDATE memory_project_registry SET sync_rev = ?, sync_base_json = ?, \
         sync_state = 'synced', vault_account = ? WHERE project_id = ?",
    )
    .bind(rev_sql(incoming.rev))
    .bind(String::from_utf8_lossy(payload).into_owned())
    .bind(account)
    .bind(&project_id)
    .execute(&mut ***tx)
    .await
    .map_err(store_error)?;
    if head == record {
        dequeue(tx, VaultKind::Project, &project_id).await?;
    }
    // A project that became another's alias goes out as one CAS edit.
    for loser in losers {
        enqueue(tx, VaultKind::Project, &loser).await?;
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests;
