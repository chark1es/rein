//! The vault relay (ADR-248): end-to-end-encrypted records synced between
//! the account's daemons.
//!
//! Routes, for daemons only except the switch:
//!
//! - `POST /v1/vault/genesis` and `POST /v1/vault/epoch` claim the account
//!   vault key's first epoch and each later one by compare-and-swap;
//! - `GET`/`PUT /v1/vault/wraps` store and serve each epoch's key sealed by
//!   one daemon to another (connect has no key that opens them);
//! - `POST /v1/vault/push` orders writes per record by compare-and-swap on
//!   `(kind, rid)`, idempotent by edit id;
//! - `POST /v1/vault/pull` serves records after a sequence, ≤500 a page;
//! - `GET`/`PUT /v1/vault/switch` is the account's vault switch, off by
//!   default. Push and pull run only while it is on; key management does
//!   not need it, so a rotation after a revoke is never held back.
//!
//! Every write takes one advisory lock per account first (the 0018 pattern):
//! two first pushes of one record can never both read "no row".

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rein_protocol::LibrarySyncKind;
use rein_protocol::vault_sync::{
    VAULT_KEY_ID_LEN, VAULT_MAX_DELETED_RECORDS, VAULT_MAX_EDIT_DECISIONS, VAULT_MAX_LIVE_RECORDS,
    VAULT_MAX_PADDED, VAULT_MAX_PULL, VAULT_MAX_PUSH_BYTES, VAULT_MAX_PUSH_RECORDS,
    VAULT_MAX_TOMBSTONE_PADDED, VAULT_MAX_WRAP, VAULT_MAX_WRAPS, VAULT_NONCE_LEN, VAULT_PAD,
    VAULT_PUSHES_PER_MINUTE, VAULT_RESET_CONFIRM, VAULT_RID_LEN, VAULT_SYNC_OFF,
    VAULT_SYNC_REVISION_HEADER, VAULT_TAG_LEN, VaultAck, VaultEpochChange, VaultGenesis,
    VaultKeyClaim, VaultKeyInfo, VaultKind, VaultPull, VaultPullResponse, VaultPush,
    VaultPushOutcome, VaultPushResponse, VaultRecord, VaultRefusal, VaultResetRequest,
    VaultStoredRecord, VaultSwitchRequest, VaultSwitchResponse, VaultWrap, VaultWrapNeed,
    VaultWrapsPut, VaultWrapsPutResponse, VaultWrapsResponse,
};
use sqlx::{FromRow, Postgres, Transaction};
use uuid::Uuid;

use crate::api::{AppState, Authed, announce_library_change, require_enabled_daemon};
use crate::error::{AppError, Result};
use crate::store::Store;

/// How long connect keeps what it decided for an edit.
pub const EDIT_DECISIONS_KEPT: chrono::Duration = chrono::Duration::days(30);

/// The vault refusal while the switch is off or moved.
pub fn vault_sync_refused() -> AppError {
    AppError::forbidden_hint(
        VAULT_SYNC_OFF,
        "vault sync is off for this account, or was switched since this machine read it",
        "Turn on memory sync in Settings → Account",
    )
}

/// Vault data is for an account's computers: phones and browsers never hold
/// the vault key (DESIGN F28) and read through daemons.
fn require_daemon(authed: &Authed) -> Result<()> {
    if authed.device.kind == "daemon" {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "vault_daemon_only",
            "only a computer's daemon syncs the vault",
        ))
    }
}

async fn lock_account(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("rein-connect vault {user_id}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Inside a vault transaction: refuses unless the switch is on, at
/// `revision` when given. `FOR SHARE` holds the user row, so a switch write
/// waits for the transaction and no push commits after an off is stored.
async fn vault_gate_in(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    revision: Option<i64>,
) -> Result<i64> {
    let (on, stored) = sqlx::query_as::<_, (bool, i64)>(
        "SELECT vault_sync, vault_sync_revision FROM users WHERE id = $1 FOR SHARE",
    )
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?;
    if on && revision.is_none_or(|revision| revision == stored) {
        Ok(stored)
    } else {
        Err(vault_sync_refused())
    }
}

/// The pusher's own row, held against a revocation for the transaction: a
/// revoked machine stores nothing, and revoking one waits for its writes.
/// Returns its current X25519 key.
async fn live_device(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device_id: Uuid,
) -> Result<Option<Vec<u8>>> {
    let row = sqlx::query_as::<_, (bool, Option<Vec<u8>>)>(
        "SELECT revoked_at IS NULL, noise_static_public_key FROM devices
          WHERE id = $1 AND user_id = $2 FOR SHARE",
    )
    .bind(device_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some((true, key)) => Ok(key),
        _ => Err(AppError::forbidden(
            "device_revoked",
            "this machine was removed from the account",
        )),
    }
}

/// The key of `device` when it is an approved, unrevoked daemon of the
/// account, held against a revocation or key change for the transaction.
async fn approved_daemon(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device: Uuid,
) -> Result<Option<Vec<u8>>> {
    Ok(sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT d.noise_static_public_key FROM devices d
          WHERE d.id = $1 AND d.user_id = $2 AND d.kind = 'daemon'
            AND d.revoked_at IS NULL AND d.noise_static_public_key IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
          FOR SHARE OF d",
    )
    .bind(device)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?)
}

fn decode_b64(value: &str, code: &'static str, what: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(value.trim())
        .map_err(|_| AppError::bad_request(code, format!("{what} is not base64url")))
}

fn decode_key_id(value: &str) -> Result<Vec<u8>> {
    let key_id = decode_b64(value, "vault_key_id_invalid", "a key id")?;
    if key_id.len() == VAULT_KEY_ID_LEN {
        Ok(key_id)
    } else {
        Err(AppError::bad_request(
            "vault_key_id_invalid",
            "a key id is 16 bytes",
        ))
    }
}

fn valid_rid(rid: &str) -> bool {
    rid.len() == VAULT_RID_LEN
        && rid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Whether a ciphertext has the size of a padded record: a whole number of
/// [`VAULT_PAD`] blocks, at least one and at most [`VAULT_MAX_PADDED`], plus
/// the tag. That bounds a record's plaintext at 16 KiB without seeing it.
pub fn padded_size_ok(len: usize) -> bool {
    len > VAULT_TAG_LEN && {
        let padded = len - VAULT_TAG_LEN;
        padded % VAULT_PAD == 0 && padded <= VAULT_MAX_PADDED
    }
}

/// One record checked and decoded.
struct Decoded {
    edit_id: Uuid,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

/// `value` as a UUID only when it is spelled exactly as [`Uuid`]'s
/// `Display` (and so a pull) spells it.
pub fn canonical_uuid(value: &str) -> Option<Uuid> {
    Uuid::parse_str(value)
        .ok()
        .filter(|uuid| uuid.hyphenated().to_string() == value)
}

fn decode_record(record: &VaultRecord, device_id: Uuid) -> Result<Decoded> {
    if !valid_rid(&record.rid) {
        return Err(AppError::bad_request(
            "vault_rid_invalid",
            "a record id is 22 base64url characters",
        ));
    }
    // Both ids are bound into the record's associated data and served back
    // in the canonical spelling Postgres stores (lowercase, hyphenated), so
    // only that spelling is accepted: any other would be stored fine and
    // never open on another computer (final council C P0-1).
    let edit_id = canonical_uuid(&record.edit_id).ok_or_else(|| {
        AppError::bad_request(
            "vault_edit_invalid",
            "an edit id is a UUID in its lowercase hyphenated form",
        )
    })?;
    if canonical_uuid(&record.author_device) != Some(device_id) {
        return Err(AppError::bad_request(
            "vault_author_invalid",
            "a record names the machine that pushes it as its author, \
             in its lowercase hyphenated form",
        ));
    }
    if record.epoch < 1 || record.base_rev > i64::MAX as u64 - 1 {
        return Err(AppError::bad_request(
            "vault_record_invalid",
            "a record's epoch starts at 1",
        ));
    }
    let nonce = decode_b64(&record.nonce, "vault_record_invalid", "a nonce")?;
    if nonce.len() != VAULT_NONCE_LEN {
        return Err(AppError::bad_request(
            "vault_record_invalid",
            "a nonce is 24 bytes",
        ));
    }
    let ciphertext = decode_b64(&record.ciphertext, "vault_record_invalid", "a ciphertext")?;
    if !padded_size_ok(ciphertext.len()) {
        return Err(AppError::bad_request(
            "vault_record_too_large",
            "a record is padded to 256 bytes and holds at most 16 KiB",
        ));
    }
    // A tombstone names what it deleted, never the note (DESIGN §4.3), so
    // the 250,000 kept per account stay small.
    if record.deleted && ciphertext.len() - VAULT_TAG_LEN > VAULT_MAX_TOMBSTONE_PADDED {
        return Err(AppError::bad_request(
            "vault_record_too_large",
            "a delete holds at most 1 KiB",
        ));
    }
    Ok(Decoded {
        edit_id,
        nonce,
        ciphertext,
    })
}

// ---------------------------------------------------------------------------
// Switch
// ---------------------------------------------------------------------------

/// `GET /v1/vault/switch`: the vault switch and its revision.
pub(crate) async fn get_switch(
    State(state): State<AppState>,
    authed: Authed,
) -> Result<Json<VaultSwitchResponse>> {
    let (vault_sync, revision) = sqlx::query_as::<_, (bool, i64)>(
        "SELECT vault_sync, vault_sync_revision FROM users WHERE id = $1",
    )
    .bind(authed.user.id)
    .fetch_one(&state.store.pool)
    .await?;
    Ok(Json(VaultSwitchResponse {
        vault_sync,
        revision,
    }))
}

/// `PUT /v1/vault/switch`: only an app a person signed in to may turn it.
/// Every daemon hears it with the revision.
pub(crate) async fn put_switch(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<VaultSwitchRequest>,
) -> Result<Json<VaultSwitchResponse>> {
    if !authed.is_person_app() {
        return Err(AppError::forbidden(
            "app_required",
            "only an app you signed in to can turn vault sync on or off",
        ));
    }
    let (vault_sync, revision) = sqlx::query_as::<_, (bool, i64)>(
        "UPDATE users
            SET vault_sync = $2, vault_sync_revision = vault_sync_revision + 1,
                updated_at = now()
          WHERE id = $1
      RETURNING vault_sync, vault_sync_revision",
    )
    .bind(authed.user.id)
    .bind(request.vault_sync)
    .fetch_one(&state.store.pool)
    .await?;
    announce_library_change(
        &state,
        authed.user.id,
        None,
        LibrarySyncKind::Vault,
        None,
        Some((vault_sync, revision)),
    );
    state
        .store
        .audit(
            Some(authed.user.id),
            Some(authed.device.id),
            "account.vault_sync",
            None,
            None,
            serde_json::json!({ "vault_sync": vault_sync }),
        )
        .await
        .ok();
    Ok(Json(VaultSwitchResponse {
        vault_sync,
        revision,
    }))
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct KeyRow {
    epoch: i32,
    key_id: Vec<u8>,
    created_by: Option<Uuid>,
    created_at: DateTime<Utc>,
}

async fn current_key(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<Option<KeyRow>> {
    Ok(sqlx::query_as::<_, KeyRow>(
        "SELECT epoch, key_id, created_by, created_at FROM vault_keys
          WHERE user_id = $1 ORDER BY epoch DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn key_of(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    epoch: u32,
) -> Result<Option<KeyRow>> {
    Ok(sqlx::query_as::<_, KeyRow>(
        "SELECT epoch, key_id, created_by, created_at FROM vault_keys
          WHERE user_id = $1 AND epoch = $2",
    )
    .bind(user_id)
    .bind(epoch.min(i32::MAX as u32) as i32)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The answer to a claim of `epoch` with `key_id`: won when that epoch holds
/// this key id, whatever happened since (review round 1: a retry after a
/// lost answer must win even once another daemon rotated past it); else the
/// current epoch, which the loser waits for a wrap of.
async fn answer_claim(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    epoch: u32,
    key_id: &[u8],
) -> Result<VaultKeyClaim> {
    let current = current_key(tx, user_id)
        .await?
        .ok_or_else(|| AppError::internal("the vault key just stored is missing"))?;
    let current_epoch = current.epoch as u32;
    let (won, row) = match key_of(tx, user_id, epoch).await? {
        Some(row) if row.key_id == key_id => (true, row),
        _ => (false, current),
    };
    Ok(VaultKeyClaim {
        won,
        epoch: row.epoch as u32,
        key_id: URL_SAFE_NO_PAD.encode(&row.key_id),
        current_epoch,
        created_by: row.created_by.map(|device| device.to_string()),
    })
}

/// `POST /v1/vault/genesis`: the first key id stored for the account is
/// epoch 1; a claim of that key id wins, now or on any retry.
pub(crate) async fn genesis(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<VaultGenesis>,
) -> Result<Json<VaultKeyClaim>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    let key_id = decode_key_id(&request.key_id)?;
    let user_id = authed.user.id;
    let mut tx = state.store.pool.begin().await?;
    lock_account(&mut tx, user_id).await?;
    live_device(&mut tx, user_id, authed.device.id).await?;
    let created = key_of(&mut tx, user_id, 1).await?.is_none();
    if created {
        sqlx::query(
            "INSERT INTO vault_keys (user_id, epoch, key_id, created_by) VALUES ($1, 1, $2, $3)",
        )
        .bind(user_id)
        .bind(&key_id)
        .bind(authed.device.id)
        .execute(&mut *tx)
        .await?;
    }
    let answer = answer_claim(&mut tx, user_id, 1, &key_id).await?;
    tx.commit().await?;
    if created {
        announce_library_change(
            &state,
            user_id,
            Some(authed.device.id),
            LibrarySyncKind::Vault,
            None,
            None,
        );
    }
    Ok(Json(answer))
}

/// `POST /v1/vault/epoch`: moves the account from `from` to `from + 1` only
/// while `from` is the current epoch. Of two daemons rotating at once, the
/// first wins and the other learns the new epoch; a retry of a winning claim
/// wins again however many epochs came since.
pub(crate) async fn epoch(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<VaultEpochChange>,
) -> Result<Json<VaultKeyClaim>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    let key_id = decode_key_id(&request.key_id)?;
    if request.from < 1
        || request.to != request.from.saturating_add(1)
        || request.to > i32::MAX as u32
    {
        return Err(AppError::bad_request(
            "vault_epoch_invalid",
            "a new epoch is the current one plus one",
        ));
    }
    let user_id = authed.user.id;
    let mut tx = state.store.pool.begin().await?;
    lock_account(&mut tx, user_id).await?;
    live_device(&mut tx, user_id, authed.device.id).await?;
    let Some(current) = current_key(&mut tx, user_id).await? else {
        return Err(AppError::conflict(
            "vault_no_key",
            "the account has no vault key yet",
        ));
    };
    let created = current.epoch as u32 == request.from;
    if created {
        sqlx::query(
            "INSERT INTO vault_keys (user_id, epoch, key_id, created_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(user_id)
        .bind(request.to as i32)
        .bind(&key_id)
        .bind(authed.device.id)
        .execute(&mut *tx)
        .await?;
        // The rotation a revoke asked for is done once the account is past
        // the epoch the revoked machine could hold.
        sqlx::query(
            "UPDATE vault_clock SET rekey_from = NULL WHERE user_id = $1 AND rekey_from < $2",
        )
        .bind(user_id)
        .bind(request.to as i32)
        .execute(&mut *tx)
        .await?;
    }
    let answer = answer_claim(&mut tx, user_id, request.to, &key_id).await?;
    tx.commit().await?;
    if created {
        announce_library_change(
            &state,
            user_id,
            Some(authed.device.id),
            LibrarySyncKind::Vault,
            None,
            None,
        );
    }
    Ok(Json(answer))
}

/// `POST /v1/vault/reset {confirm: "RESET"}`: forgets the account's vault on
/// rein-connect, for when no computer holds epoch 1's key any more (its only
/// holder was lost) and nothing can be sealed again. Only an app a person
/// signed in to may ask. Under the account's lock, every key epoch (and so
/// every wrap), record and edit decision goes; the write sequence is kept so
/// a daemon's cursor never meets a reused sequence. The switch revision moves
/// on, so a push prepared before the reset is refused, and every daemon hears
/// it. Each daemon keeps its replica: it sees a new epoch-1 key id, detaches,
/// claims a new genesis or waits for a wrap, and seeds again (ADR-249).
pub(crate) async fn reset(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<VaultResetRequest>,
) -> Result<Json<VaultSwitchResponse>> {
    if !authed.is_person_app() {
        return Err(AppError::forbidden(
            "app_required",
            "only an app you signed in to can reset the vault",
        ));
    }
    if request.confirm != VAULT_RESET_CONFIRM {
        return Err(AppError::bad_request(
            "confirmation_required",
            "send {\"confirm\": \"RESET\"} to forget the account's synced vault",
        ));
    }
    let user_id = authed.user.id;
    let mut tx = state.store.pool.begin().await?;
    // Lock order: the user row, then the account's advisory lock. A push
    // takes the user row FOR SHARE before the advisory lock too, so the two
    // never wait on each other in opposite orders; keep it that way.
    let (vault_sync, revision) = sqlx::query_as::<_, (bool, i64)>(
        "UPDATE users SET vault_sync_revision = vault_sync_revision + 1, updated_at = now()
          WHERE id = $1
      RETURNING vault_sync, vault_sync_revision",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    lock_account(&mut tx, user_id).await?;
    for statement in [
        "DELETE FROM vault_keys WHERE user_id = $1",
        "DELETE FROM vault_records WHERE user_id = $1",
        "DELETE FROM vault_edits WHERE user_id = $1",
        "UPDATE vault_clock SET live_records = 0, deleted_records = 0, edit_decisions = 0,
                rekey_from = NULL
          WHERE user_id = $1",
    ] {
        sqlx::query(statement)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    announce_library_change(
        &state,
        user_id,
        None,
        LibrarySyncKind::Vault,
        None,
        Some((vault_sync, revision)),
    );
    state
        .store
        .audit(
            Some(user_id),
            Some(authed.device.id),
            "account.vault_reset",
            None,
            None,
            serde_json::json!({}),
        )
        .await
        .ok();
    Ok(Json(VaultSwitchResponse {
        vault_sync,
        revision,
    }))
}

/// `PUT /v1/vault/wraps`: stores each wrap whose epoch exists, whose
/// recipient is an approved daemon of the account other than the pusher,
/// sealed to the recipient's current key with the pusher's current key.
/// Anything else is dropped: a wrap no machine could open would only stand
/// in for one it can.
pub(crate) async fn put_wraps(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<VaultWrapsPut>,
) -> Result<Json<VaultWrapsPutResponse>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    if request.wraps.len() > VAULT_MAX_WRAPS {
        return Err(AppError::bad_request(
            "vault_wraps_invalid",
            "too many wraps in one request",
        ));
    }
    let mut decoded = Vec::with_capacity(request.wraps.len());
    for wrap in &request.wraps {
        let packet = decode_b64(&wrap.packet, "vault_wraps_invalid", "a wrap")?;
        if packet.is_empty() || packet.len() > VAULT_MAX_WRAP {
            return Err(AppError::bad_request(
                "vault_wraps_invalid",
                "a wrap is empty or too large",
            ));
        }
        let recipient_key = decode_b64(&wrap.recipient_key, "vault_wraps_invalid", "a key")?;
        let sender_key = decode_b64(&wrap.sender_key, "vault_wraps_invalid", "a key")?;
        decoded.push((
            Uuid::parse_str(&wrap.recipient_device_id).ok(),
            recipient_key,
            sender_key,
            packet,
        ));
    }
    let user_id = authed.user.id;
    let device_id = authed.device.id;
    let mut tx = state.store.pool.begin().await?;
    lock_account(&mut tx, user_id).await?;
    let own_key = live_device(&mut tx, user_id, device_id).await?;
    let mut stored = 0u32;
    for (wrap, (recipient, recipient_key, sender_key, packet)) in request.wraps.iter().zip(&decoded)
    {
        let Some(recipient) = *recipient else {
            continue;
        };
        if recipient == device_id || own_key.as_deref() != Some(sender_key.as_slice()) {
            continue;
        }
        if approved_daemon(&mut tx, user_id, recipient)
            .await?
            .as_deref()
            != Some(recipient_key.as_slice())
        {
            continue;
        }
        let epoch_exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM vault_keys WHERE user_id = $1 AND epoch = $2)",
        )
        .bind(user_id)
        .bind(wrap.epoch.min(i32::MAX as u32) as i32)
        .fetch_one(&mut *tx)
        .await?;
        if !epoch_exists {
            continue;
        }
        sqlx::query(
            "INSERT INTO vault_key_wraps
                (user_id, epoch, recipient_device_id, sender_device_id, recipient_key,
                 sender_key, packet)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (user_id, epoch, recipient_device_id, sender_device_id) DO UPDATE SET
                recipient_key = excluded.recipient_key, sender_key = excluded.sender_key,
                packet = excluded.packet, created_at = now()",
        )
        .bind(user_id)
        .bind(wrap.epoch as i32)
        .bind(recipient)
        .bind(device_id)
        .bind(recipient_key)
        .bind(sender_key)
        .bind(packet)
        .execute(&mut *tx)
        .await?;
        stored += 1;
    }
    tx.commit().await?;
    if stored > 0 {
        announce_library_change(
            &state,
            user_id,
            Some(device_id),
            LibrarySyncKind::Vault,
            None,
            None,
        );
    }
    Ok(Json(VaultWrapsPutResponse { stored }))
}

#[derive(FromRow)]
struct WrapRow {
    epoch: i32,
    recipient_device_id: Uuid,
    sender_device_id: Uuid,
    recipient_key: Vec<u8>,
    sender_key: Vec<u8>,
    packet: Vec<u8>,
}

/// `GET /v1/vault/wraps`: every epoch, the wraps the caller can open (sealed
/// to its current key by a machine with its current key), which other
/// daemons lack a wrap **from the caller** of which epochs, and whether a
/// revoke asked for a rotation. The epoch's creator holds its key already
/// and never needs one. Needs are per sender (final council C P1-10): a
/// wrap from a machine the recipient does not trust gives it nothing, so it
/// must not stop a machine it does trust from wrapping too.
pub(crate) async fn get_wraps(
    State(state): State<AppState>,
    authed: Authed,
) -> Result<Json<VaultWrapsResponse>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    let user_id = authed.user.id;
    let device_id = authed.device.id;
    let mut tx = state.store.pool.begin().await?;
    let keys = sqlx::query_as::<_, KeyRow>(
        "SELECT epoch, key_id, created_by, created_at FROM vault_keys
          WHERE user_id = $1 ORDER BY epoch",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let wraps = sqlx::query_as::<_, WrapRow>(
        "SELECT w.epoch, w.recipient_device_id, w.sender_device_id, w.recipient_key,
                w.sender_key, w.packet
           FROM vault_key_wraps w
           JOIN devices r ON r.id = w.recipient_device_id
           JOIN devices s ON s.id = w.sender_device_id
          WHERE w.user_id = $1 AND w.recipient_device_id = $2
            AND w.recipient_key = r.noise_static_public_key
            AND w.sender_key = s.noise_static_public_key
            AND s.revoked_at IS NULL
          ORDER BY w.epoch, w.sender_device_id",
    )
    .bind(user_id)
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    let needs = sqlx::query_as::<_, (Uuid, i32)>(
        "SELECT d.id, k.epoch
           FROM devices d
           JOIN vault_keys k ON k.user_id = d.user_id
          WHERE d.user_id = $1 AND d.id <> $2 AND d.kind = 'daemon'
            AND d.revoked_at IS NULL AND d.noise_static_public_key IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
            AND k.created_by IS DISTINCT FROM d.id
            AND NOT EXISTS (
                SELECT 1 FROM vault_key_wraps w
                  JOIN devices s ON s.id = w.sender_device_id
                 WHERE w.user_id = d.user_id AND w.epoch = k.epoch
                   AND w.recipient_device_id = d.id
                   AND w.sender_device_id = $2
                   AND w.recipient_key = d.noise_static_public_key
                   AND w.sender_key = s.noise_static_public_key
                   AND s.revoked_at IS NULL)
          ORDER BY d.id, k.epoch",
    )
    .bind(user_id)
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    let rekey_from: Option<i32> =
        sqlx::query_scalar("SELECT rekey_from FROM vault_clock WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    tx.commit().await?;
    let mut grouped: Vec<VaultWrapNeed> = Vec::new();
    for (device, epoch) in needs {
        let device = device.to_string();
        match grouped.last_mut() {
            Some(need) if need.device_id == device => need.epochs.push(epoch as u32),
            _ => grouped.push(VaultWrapNeed {
                device_id: device,
                epochs: vec![epoch as u32],
            }),
        }
    }
    Ok(Json(VaultWrapsResponse {
        keys: keys
            .into_iter()
            .map(|row| VaultKeyInfo {
                epoch: row.epoch as u32,
                key_id: URL_SAFE_NO_PAD.encode(&row.key_id),
                created_by: row.created_by.map(|device| device.to_string()),
                created_at: row.created_at,
            })
            .collect(),
        wraps: wraps
            .into_iter()
            .map(|row| VaultWrap {
                epoch: row.epoch as u32,
                recipient_device_id: row.recipient_device_id.to_string(),
                sender_device_id: Some(row.sender_device_id.to_string()),
                recipient_key: URL_SAFE_NO_PAD.encode(row.recipient_key),
                sender_key: URL_SAFE_NO_PAD.encode(row.sender_key),
                packet: URL_SAFE_NO_PAD.encode(row.packet),
            })
            .collect(),
        needs: grouped,
        rekey_from: rekey_from.map(|epoch| epoch.max(0) as u32),
    }))
}

// ---------------------------------------------------------------------------
// Push and pull
// ---------------------------------------------------------------------------

fn vault_revision(headers: &HeaderMap) -> Result<i64> {
    headers
        .get(VAULT_SYNC_REVISION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| {
            AppError::bad_request(
                "vault_sync_revision_required",
                "a vault push carries the switch revision it was prepared under",
            )
        })
}

/// `POST /v1/vault/push`.
///
/// Rate limited per daemon, then the switch is checked against the revision
/// the daemon read before the body is read, and again inside the one
/// transaction every record is decided in.
pub(crate) async fn push(
    State(state): State<AppState>,
    authed: Authed,
    headers: HeaderMap,
    body: axum::extract::Request,
) -> Result<Json<VaultPushResponse>> {
    require_daemon(&authed)?;
    state.rate.check(
        "vault_push",
        &authed.device.id.to_string(),
        VAULT_PUSHES_PER_MINUTE,
        Duration::from_secs(60),
    )?;
    require_enabled_daemon(&state, &authed).await?;
    let revision = vault_revision(&headers)?;
    let user_id = authed.user.id;
    let (on, stored_revision) = sqlx::query_as::<_, (bool, i64)>(
        "SELECT vault_sync, vault_sync_revision FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_one(&state.store.pool)
    .await?;
    if !on || stored_revision != revision {
        return Err(vault_sync_refused());
    }
    let Json(request) =
        <Json<VaultPush> as axum::extract::FromRequest<AppState>>::from_request(body, &state)
            .await
            .map_err(|rejection| {
                AppError::bad_request("vault_push_invalid", rejection.body_text())
            })?;
    let response = push_as(&state, user_id, authed.device.id, revision, &request).await?;
    Ok(Json(response))
}

/// The push for an authenticated daemon `device_id` of `user_id`, decided in
/// one transaction at switch `revision`.
#[doc(hidden)]
pub async fn push_as(
    state: &AppState,
    user_id: Uuid,
    device_id: Uuid,
    revision: i64,
    request: &VaultPush,
) -> Result<VaultPushResponse> {
    if request.records.len() > VAULT_MAX_PUSH_RECORDS {
        return Err(AppError::bad_request(
            "vault_push_too_large",
            "at most 256 records in one push",
        ));
    }
    let mut decoded = Vec::with_capacity(request.records.len());
    let mut bytes = 0usize;
    for record in &request.records {
        let one = decode_record(record, device_id)?;
        bytes += one.ciphertext.len();
        decoded.push(one);
    }
    if bytes > VAULT_MAX_PUSH_BYTES {
        return Err(AppError::bad_request(
            "vault_push_too_large",
            "at most 4 MiB in one push",
        ));
    }

    let mut tx = state.store.pool.begin().await?;
    vault_gate_in(&mut tx, user_id, Some(revision)).await?;
    lock_account(&mut tx, user_id).await?;
    live_device(&mut tx, user_id, device_id).await?;
    let current_epoch = current_key(&mut tx, user_id)
        .await?
        .map(|row| row.epoch as u32)
        .ok_or_else(|| AppError::conflict("vault_no_key", "the account has no vault key yet"))?;
    sqlx::query("INSERT INTO vault_clock (user_id) VALUES ($1) ON CONFLICT (user_id) DO NOTHING")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let (mut last_seq, mut live, mut deleted, mut edits, rekey_from) =
        sqlx::query_as::<_, (i64, i64, i64, i64, Option<i32>)>(
            "SELECT last_seq, live_records, deleted_records, edit_decisions, rekey_from
               FROM vault_clock WHERE user_id = $1 FOR UPDATE",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    let start_seq = last_seq;
    // The oldest epoch a write may be sealed under: none up to the one a
    // revoked machine could hold (final council C P1-8).
    let oldest_allowed = match rekey_from {
        Some(from) => (from.max(0) as u32).saturating_add(1),
        None => 0,
    };
    let mut acks = Vec::with_capacity(request.records.len());
    for (record, decoded) in request.records.iter().zip(&decoded) {
        let outcome = push_record(
            &mut tx,
            user_id,
            device_id,
            current_epoch,
            oldest_allowed,
            record,
            decoded,
            Counters {
                seq: &mut last_seq,
                live: &mut live,
                deleted: &mut deleted,
                edits: &mut edits,
            },
        )
        .await?;
        acks.push(VaultAck {
            kind: record.kind,
            rid: record.rid.clone(),
            edit_id: record.edit_id.clone(),
            outcome,
        });
    }
    let changed = last_seq != start_seq;
    if changed {
        sqlx::query(
            "UPDATE vault_clock SET last_seq = $2, live_records = $3, deleted_records = $4,
                    edit_decisions = $5
              WHERE user_id = $1",
        )
        .bind(user_id)
        .bind(last_seq)
        .bind(live)
        .bind(deleted)
        .bind(edits)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    if changed {
        announce_library_change(
            state,
            user_id,
            Some(device_id),
            LibrarySyncKind::Vault,
            Some(last_seq.to_string()),
            None,
        );
    }
    Ok(VaultPushResponse {
        acks,
        last_seq: last_seq as u64,
    })
}

/// The account's clock and record counts, moved by accepted records.
struct Counters<'a> {
    seq: &'a mut i64,
    live: &'a mut i64,
    deleted: &'a mut i64,
    edits: &'a mut i64,
}

/// Decides one record inside the push's transaction.
///
/// An edit accepted before on the same base gets the same answer. Otherwise
/// the record is accepted only when it is based on the stored revision (or
/// is new and based on 0), under the account's current epoch, and within the
/// limits; it becomes `base_rev + 1` at the next sequence. Nothing else is
/// recorded (review round 1): a stale edit stays stale because revisions only
/// grow, and its merged record may reuse the edit id on the new base; a
/// refusal (limit, old epoch) may come again once its reason is gone. So
/// only accepted edits, which the edit limit bounds, take a row.
#[allow(clippy::too_many_arguments)]
async fn push_record(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device_id: Uuid,
    current_epoch: u32,
    oldest_allowed: u32,
    record: &VaultRecord,
    decoded: &Decoded,
    counters: Counters<'_>,
) -> Result<VaultPushOutcome> {
    let kind = record.kind.as_str();
    let decided = sqlx::query_as::<_, (i64, i64)>(
        "SELECT rev, seq FROM vault_edits
          WHERE user_id = $1 AND kind = $2 AND rid = $3 AND edit_id = $4 AND base_rev = $5",
    )
    .bind(user_id)
    .bind(kind)
    .bind(&record.rid)
    .bind(decoded.edit_id)
    .bind(record.base_rev as i64)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((rev, seq)) = decided {
        return Ok(VaultPushOutcome::Accepted {
            rev: rev as u64,
            seq: seq as u64,
        });
    }
    if record.epoch > current_epoch {
        return Err(AppError::bad_request(
            "vault_epoch_unknown",
            "a record is sealed under an epoch the account does not have",
        ));
    }
    let stored = sqlx::query_as::<_, (i64, bool)>(
        "SELECT rev, deleted FROM vault_records
          WHERE user_id = $1 AND kind = $2 AND rid = $3 FOR UPDATE",
    )
    .bind(user_id)
    .bind(kind)
    .bind(&record.rid)
    .fetch_optional(&mut **tx)
    .await?;
    let stored_rev = stored.map_or(0, |(rev, _)| rev as u64);
    if stored_rev != record.base_rev {
        return Ok(VaultPushOutcome::Stale { stored_rev });
    }
    if record.epoch < current_epoch || record.epoch < oldest_allowed {
        return Ok(VaultPushOutcome::Refused {
            reason: VaultRefusal::OldEpoch,
            epoch: Some(current_epoch),
        });
    }
    // How the record changes the account's counts.
    let was = stored.map(|(_, deleted)| deleted);
    let (live_delta, deleted_delta): (i64, i64) = match (was, record.deleted) {
        (None, false) => (1, 0),
        (None, true) => (0, 1),
        (Some(false), true) => (-1, 1),
        (Some(true), false) => (1, -1),
        (Some(_), _) => (0, 0),
    };
    if live_delta > 0 && *counters.live as u64 >= VAULT_MAX_LIVE_RECORDS {
        return Ok(VaultPushOutcome::Refused {
            reason: VaultRefusal::LiveLimit,
            epoch: None,
        });
    }
    if deleted_delta > 0 && *counters.deleted as u64 >= VAULT_MAX_DELETED_RECORDS {
        return Ok(VaultPushOutcome::Refused {
            reason: VaultRefusal::DeletedLimit,
            epoch: None,
        });
    }
    if *counters.edits as u64 >= VAULT_MAX_EDIT_DECISIONS {
        return Ok(VaultPushOutcome::Refused {
            reason: VaultRefusal::EditLimit,
            epoch: None,
        });
    }
    let rev = record.base_rev as i64 + 1;
    *counters.seq += 1;
    *counters.edits += 1;
    *counters.live += live_delta;
    *counters.deleted += deleted_delta;
    let seq = *counters.seq;
    sqlx::query(
        "INSERT INTO vault_records
            (user_id, kind, rid, rev, seq, epoch, edit_id, author_device, deleted, nonce,
             ciphertext, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11, now())
         ON CONFLICT (user_id, kind, rid) DO UPDATE SET
            rev = excluded.rev, seq = excluded.seq, epoch = excluded.epoch,
            edit_id = excluded.edit_id, author_device = excluded.author_device,
            deleted = excluded.deleted, nonce = excluded.nonce,
            ciphertext = excluded.ciphertext, updated_at = now()",
    )
    .bind(user_id)
    .bind(kind)
    .bind(&record.rid)
    .bind(rev)
    .bind(seq)
    .bind(record.epoch as i32)
    .bind(decoded.edit_id)
    .bind(device_id)
    .bind(record.deleted)
    .bind(&decoded.nonce)
    .bind(&decoded.ciphertext)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO vault_edits (user_id, kind, rid, edit_id, base_rev, rev, seq)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(user_id)
    .bind(kind)
    .bind(&record.rid)
    .bind(decoded.edit_id)
    .bind(record.base_rev as i64)
    .bind(rev)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    Ok(VaultPushOutcome::Accepted {
        rev: rev as u64,
        seq: seq as u64,
    })
}

#[derive(FromRow)]
struct RecordRow {
    kind: String,
    rid: String,
    rev: i64,
    seq: i64,
    epoch: i32,
    edit_id: Uuid,
    author_device: Uuid,
    deleted: bool,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    updated_at: DateTime<Utc>,
}

/// `POST /v1/vault/pull`.
pub(crate) async fn pull(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<VaultPull>,
) -> Result<Json<VaultPullResponse>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    pull_as(&state, authed.user.id, &request).await.map(Json)
}

/// Records after `after_seq` in sequence order, at most `limit`.
///
/// Read in one transaction with the switch, and bounded by the account's
/// clock read first (the 0018 rule): every sequence up to it was committed
/// before the read, so a push that commits during the pull can never move
/// the cursor past a record this answer left out. A record overwritten since
/// it was last pulled comes again with its new sequence.
#[doc(hidden)]
pub async fn pull_as(
    state: &AppState,
    user_id: Uuid,
    request: &VaultPull,
) -> Result<VaultPullResponse> {
    let limit = request
        .limit
        .unwrap_or(VAULT_MAX_PULL)
        .clamp(1, VAULT_MAX_PULL) as i64;
    let after = request.after_seq.min(i64::MAX as u64) as i64;
    let mut tx = state.store.pool.begin().await?;
    let switch_revision = vault_gate_in(&mut tx, user_id, None).await?;
    let clock: i64 = sqlx::query_scalar("SELECT last_seq FROM vault_clock WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(0);
    let mut rows = sqlx::query_as::<_, RecordRow>(
        "SELECT kind, rid, rev, seq, epoch, edit_id, author_device, deleted, nonce,
                ciphertext, updated_at
           FROM vault_records
          WHERE user_id = $1 AND seq > $2 AND seq <= $3
          ORDER BY seq
          LIMIT $4",
    )
    .bind(user_id)
    .bind(after)
    .bind(clock)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await?;
    let epoch = current_key(&mut tx, user_id)
        .await?
        .map(|row| row.epoch as u32);
    tx.commit().await?;
    let has_more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    // Every sequence up to the clock has been seen once nothing more waits;
    // never behind the caller's own cursor.
    let next_seq = match (has_more, rows.last()) {
        (true, Some(last)) => last.seq,
        _ => clock.max(after),
    };
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        let kind = VaultKind::parse(&row.kind)
            .ok_or_else(|| AppError::internal("a stored vault record has an unknown kind"))?;
        records.push(VaultStoredRecord {
            kind,
            rid: row.rid,
            rev: row.rev as u64,
            seq: row.seq as u64,
            epoch: row.epoch as u32,
            edit_id: row.edit_id.hyphenated().to_string(),
            author_device: row.author_device.hyphenated().to_string(),
            deleted: row.deleted,
            nonce: URL_SAFE_NO_PAD.encode(row.nonce),
            ciphertext: URL_SAFE_NO_PAD.encode(row.ciphertext),
            updated_at: row.updated_at,
        });
    }
    Ok(VaultPullResponse {
        records,
        next_seq: next_seq as u64,
        has_more,
        switch_revision,
        epoch,
    })
}

// ---------------------------------------------------------------------------
// Revocation and retention
// ---------------------------------------------------------------------------

/// Inside a revocation's transaction: deletes every wrap sealed to or by the
/// device. A revoked machine is never served a key again, and what it sealed
/// stops counting as delivered, so a machine that still holds the key wraps
/// it again. A revoked daemon may hold the current epoch, so the account is
/// marked for a rotation past it (`vault_clock.rekey_from`), durably: the
/// rotation happens even when no other daemon was running to see the
/// machine go (final council C P1-8). No advisory lock here: a push takes
/// it before the pusher's device row, and this transaction holds that row.
pub(crate) async fn revoke_device_wraps_in(
    tx: &mut Transaction<'_, Postgres>,
    device_id: Uuid,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO vault_clock (user_id, rekey_from)
         SELECT d.user_id, k.epoch FROM devices d
           JOIN LATERAL (SELECT max(epoch) AS epoch FROM vault_keys
                          WHERE user_id = d.user_id) k ON k.epoch IS NOT NULL
          WHERE d.id = $1 AND d.kind = 'daemon'
         ON CONFLICT (user_id) DO UPDATE
            SET rekey_from = GREATEST(vault_clock.rekey_from, excluded.rekey_from)",
    )
    .bind(device_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM vault_key_wraps WHERE recipient_device_id = $1 OR sender_device_id = $1",
    )
    .bind(device_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Deletes edit decisions made before `before`, in batches, and takes them
/// off each account's count.
pub async fn sweep_edits(store: &Store, before: DateTime<Utc>) -> Result<u64> {
    const BATCH: i64 = 5_000;
    let mut total = 0;
    loop {
        let deleted: i64 = sqlx::query_scalar(
            "WITH gone AS (
                 DELETE FROM vault_edits WHERE ctid IN (
                     SELECT ctid FROM vault_edits WHERE decided_at < $1 LIMIT $2)
                 RETURNING user_id),
             counted AS (SELECT user_id, count(*) AS n FROM gone GROUP BY user_id),
             moved AS (
                 UPDATE vault_clock c SET edit_decisions = greatest(c.edit_decisions - counted.n, 0)
                   FROM counted WHERE c.user_id = counted.user_id
                 RETURNING 1)
             SELECT coalesce(sum(n), 0)::bigint FROM counted",
        )
        .bind(before)
        .bind(BATCH)
        .fetch_one(&store.pool)
        .await?;
        total += deleted.max(0) as u64;
        if deleted < BATCH {
            return Ok(total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_sizes_are_whole_blocks_up_to_sixteen_kib() {
        assert!(!padded_size_ok(0));
        assert!(!padded_size_ok(VAULT_TAG_LEN));
        assert!(padded_size_ok(VAULT_PAD + VAULT_TAG_LEN));
        assert!(!padded_size_ok(VAULT_PAD + VAULT_TAG_LEN + 1));
        assert!(!padded_size_ok(100 + VAULT_TAG_LEN));
        assert!(padded_size_ok(VAULT_MAX_PADDED + VAULT_TAG_LEN));
        assert!(!padded_size_ok(
            VAULT_MAX_PADDED + VAULT_PAD + VAULT_TAG_LEN
        ));
    }

    /// Final council C P0-1: only the spelling a pull serves back is taken.
    #[test]
    fn uuids_are_taken_only_in_their_canonical_spelling() {
        let uuid = Uuid::now_v7();
        assert_eq!(canonical_uuid(&uuid.to_string()), Some(uuid));
        assert_eq!(canonical_uuid(&uuid.simple().to_string()), None);
        assert_eq!(canonical_uuid(&uuid.to_string().to_uppercase()), None);
        assert_eq!(canonical_uuid(&uuid.braced().to_string()), None);
        assert_eq!(canonical_uuid(&uuid.urn().to_string()), None);
    }

    #[test]
    fn record_ids_are_22_base64url_characters() {
        assert!(valid_rid(&"A".repeat(22)));
        assert!(valid_rid("abcdefghij-_0123456789"));
        assert!(!valid_rid(&"A".repeat(21)));
        assert!(!valid_rid("abcdefghij+/0123456789"));
    }
}
