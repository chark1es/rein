//! MCP servers synced between the account's machines (ADR-136).
//!
//! `POST /v1/mcp/sync/push` and `POST /v1/mcp/sync/pull`, for daemons only,
//! behind the account's "Sync skills and MCP servers" switch with the rules
//! skills sync settled on (ADR-135): the switch is checked against the
//! revision the daemon read before the body is read, and again inside every
//! write's transaction; a pull is read in one transaction with the switch
//! and names the revision it was served under.
//!
//! Definitions are stored sealed with the relay's key. Secret values arrive
//! already sealed by one machine to another machine's key: connect checks
//! where a packet may go (an approved, unrevoked daemon of the same account,
//! for the server's current revision) and stores the ciphertext. It has no
//! key that opens it.

use axum::Json;
use axum::extract::State;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rein_protocol::{
    LibrarySyncKind, McpEditDecision, McpEditQuery, McpPacketNeed, McpSealedConfirmation,
    McpSealedPacket, McpSyncAck, McpSyncDefinition, McpSyncEntry, McpSyncPull, McpSyncPullResponse,
    McpSyncPush, McpSyncPushResponse, McpSyncRefusal,
    mcp_sync::{MAX_CONFIRMATIONS, MAX_EDIT_QUERIES},
};
use sqlx::{FromRow, Postgres, Transaction};
use uuid::Uuid;

use crate::api::{
    AppState, Authed, announce_library_change, library_sync_revision, require_enabled_daemon,
    require_library_sync,
};
use crate::crypto::SealedSecret;
use crate::error::{AppError, Result};
use crate::store::Store;

/// The longest sealed packet connect stores.
const MAX_PACKET: usize = 96 * 1024;
/// The longest sealed confirmation statement connect stores: one names a
/// single key (ADR-136).
const MAX_CONFIRMATION: usize = 1024;
/// How long connect keeps what it decided for an edit, in days.
const EDIT_DECISIONS_KEPT_DAYS: i32 = 30;

#[derive(FromRow)]
struct EntryRow {
    server_id: String,
    name: String,
    revision: i64,
    version: String,
    edit_id: String,
    deleted: bool,
    dek_nonce: Vec<u8>,
    wrapped_dek: Vec<u8>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    updated_at: DateTime<Utc>,
    updated_by_device: Option<Uuid>,
}

#[derive(FromRow)]
struct ConfirmationRow {
    sender_device_id: Uuid,
    recipient_device_id: Uuid,
    sealed: Vec<u8>,
}

#[derive(FromRow)]
struct PacketRow {
    server_id: String,
    recipient_device_id: Uuid,
    recipient_key: Vec<u8>,
    sender_device_id: Uuid,
    sender_key: Vec<u8>,
    revision: i64,
    version: String,
    edit_id: String,
    sealed: Vec<u8>,
}

fn definition_aad(user_id: Uuid, server_id: &str, revision: i64, version: &str) -> Vec<u8> {
    format!("rein-connect-mcp-v1/{user_id}/{server_id}/{revision}/{version}").into_bytes()
}

/// MCP sync is for an account's computers, not its apps.
fn require_daemon(authed: &Authed) -> Result<()> {
    if authed.device.kind == "daemon" {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "mcp_sync_daemon_only",
            "only a computer's daemon syncs MCP servers",
        ))
    }
}

/// An edit id: 1-64 characters, no surrounding space.
fn valid_edit(edit_id: &str) -> bool {
    !edit_id.is_empty() && edit_id.len() <= 64 && edit_id.trim() == edit_id
}

fn validate(entry: &McpSyncEntry) -> Result<()> {
    let id = entry.server_id.trim();
    if id.is_empty() || id.len() > 128 || id != entry.server_id {
        return Err(AppError::bad_request(
            "mcp_server_id_invalid",
            "a server id must be 1-128 characters",
        ));
    }
    if !valid_edit(&entry.edit_id) {
        return Err(AppError::bad_request(
            "mcp_edit_invalid",
            "an edit id must be 1-64 characters",
        ));
    }
    if entry.revision < 1 {
        return Err(AppError::bad_request(
            "mcp_revision_invalid",
            "a revision starts at 1",
        ));
    }
    let expected = McpSyncDefinition::version_of(&entry.server_id, entry.definition.as_ref());
    if entry.version != expected {
        return Err(AppError::bad_request(
            "mcp_version_mismatch",
            "the version does not match the definition",
        ));
    }
    match (&entry.definition, entry.deleted) {
        (None, true) => Ok(()),
        (Some(definition), false)
            if definition.name == entry.name
                && !entry.name.is_empty()
                && entry.name.len() <= 128 =>
        {
            Ok(())
        }
        _ => Err(AppError::bad_request(
            "mcp_entry_invalid",
            "a live entry carries its definition under its own name; a tombstone carries none",
        )),
    }
}

async fn next_seq(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar::<_, i64>(
        "INSERT INTO mcp_sync_clock (user_id, last_seq) VALUES ($1, 1)
         ON CONFLICT (user_id) DO UPDATE SET last_seq = mcp_sync_clock.last_seq + 1
         RETURNING last_seq",
    )
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?)
}

/// Serializes every MCP write of one account, and every pull that asks
/// what became of an edit (ADR-136 rule 5, review round 3).
///
/// Taken before a push reads any server row, including one that does not
/// exist yet: two first pushes of one server (a push that timed out and is
/// still running, and the change made after it) can no longer both read "no
/// row" and both be accepted as revision 1. One lock per account rather than
/// per server: a push writes several servers and takes the account's clock
/// row with its first write, so per-server locks taken one by one could
/// deadlock against it; taken first and alone, this one cannot. Released
/// when the transaction ends.
async fn lock_account(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("rein-connect mcp sync {user_id}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// What connect decided for one edit ([`decision`]).
#[derive(FromRow)]
struct Decision {
    accepted: bool,
    /// Accepted as this revision and version.
    revision: Option<i64>,
    version: Option<String>,
    /// Refused because this server (id, revision, version) had the name;
    /// any other refusal is stale.
    taken_server_id: Option<String>,
    taken_revision: Option<i64>,
    taken_version: Option<String>,
}

/// Why connect refused an edit, as [`decide`] records it.
enum Refused<'a> {
    Stale,
    /// Another live server has the name: (its id, revision, version).
    NameTaken(&'a str, i64, &'a str),
}

/// What connect decided for `edit_id` of `server_id`, if anything.
async fn decision(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    server_id: &str,
    edit_id: &str,
) -> Result<Option<Decision>> {
    Ok(sqlx::query_as::<_, Decision>(
        "SELECT accepted, revision, version, taken_server_id, taken_revision, taken_version
           FROM mcp_sync_edits
          WHERE user_id = $1 AND server_id = $2 AND edit_id = $3",
    )
    .bind(user_id)
    .bind(server_id)
    .bind(edit_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Records what connect decided for an edit: accepted as (revision,
/// version), or refused and why. An edit is decided once: a decision
/// already recorded stays, its reason included, so a retry of the edit
/// gets the same answer (review round 4).
async fn decide(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    server_id: &str,
    edit_id: &str,
    decided: std::result::Result<(i64, &str), Refused<'_>>,
) -> Result<()> {
    let accepted = decided.as_ref().ok();
    let taken = match &decided {
        Err(Refused::NameTaken(server, revision, version)) => Some((*server, *revision, *version)),
        _ => None,
    };
    sqlx::query(
        "INSERT INTO mcp_sync_edits (user_id, server_id, edit_id, accepted, revision, version,
                                     taken_server_id, taken_revision, taken_version)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
         ON CONFLICT (user_id, server_id, edit_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(server_id)
    .bind(edit_id)
    .bind(accepted.is_some())
    .bind(accepted.map(|(revision, _)| *revision))
    .bind(accepted.map(|(_, version)| *version))
    .bind(taken.map(|(server, _, _)| server))
    .bind(taken.map(|(_, revision, _)| revision))
    .bind(taken.map(|(_, _, version)| version))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `POST /v1/mcp/sync/push`.
///
/// The push must carry the switch revision the daemon read
/// (`x-rein-library-sync-revision`); one without it is refused, unlike a
/// skills push from an older daemon, because no MCP daemon predates the rule.
/// Every write of the push (definitions and packets) is decided in one
/// transaction that holds the switch at that revision: a switch write waits
/// for it, and it either commits whole or not at all, so a switch change
/// mid-push can never leave a committed definition whose answer the daemon
/// never got.
pub(crate) async fn push(
    State(state): State<AppState>,
    authed: Authed,
    headers: axum::http::HeaderMap,
    body: axum::extract::Request,
) -> Result<Json<McpSyncPushResponse>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    let Some(revision) = library_sync_revision(&headers)? else {
        return Err(AppError::bad_request(
            "library_sync_revision_required",
            "an MCP push carries the sync switch revision it was prepared under",
        ));
    };
    require_library_sync(&authed, Some(revision))?;
    let Json(request) =
        <Json<McpSyncPush> as axum::extract::FromRequest<AppState>>::from_request(body, &state)
            .await
            .map_err(|rejection| {
                AppError::bad_request("mcp_push_invalid", rejection.body_text())
            })?;
    for entry in &request.entries {
        validate(entry)?;
    }
    let user_id = authed.user.id;
    let device_id = authed.device.id;
    // Sealing with the relay's key needs no database; do it before the
    // transaction so the switch is held only for the writes.
    let mut sealed = Vec::with_capacity(request.entries.len());
    for entry in &request.entries {
        let plaintext = serde_json::to_vec(&entry.definition)
            .map_err(|_| AppError::internal("serialise an MCP definition"))?;
        sealed.push(state.envelope.seal(
            &plaintext,
            &definition_aad(user_id, &entry.server_id, entry.revision, &entry.version),
        )?);
    }
    let mut packets = Vec::with_capacity(request.packets.len());
    for packet in &request.packets {
        packets.push(decode_packet(packet)?);
    }
    if request.confirmations.len() > MAX_CONFIRMATIONS {
        return Err(AppError::bad_request(
            "mcp_confirmations_invalid",
            "too many confirmations in one push",
        ));
    }
    let mut confirmations = Vec::with_capacity(request.confirmations.len());
    for confirmation in &request.confirmations {
        confirmations.push(decode_confirmation(confirmation)?);
    }

    let mut tx = state.store.pool.begin().await?;
    Store::library_sync_gate_in(&mut tx, user_id, Some(revision)).await?;
    lock_account(&mut tx, user_id).await?;
    sqlx::query(
        "DELETE FROM mcp_sync_edits
          WHERE user_id = $1 AND decided_at < now() - make_interval(days => $2)",
    )
    .bind(user_id)
    .bind(EDIT_DECISIONS_KEPT_DAYS)
    .execute(&mut *tx)
    .await?;
    // The pusher's own row, held for the whole push: revoking it waits for
    // the push, and a push after the revocation finds it revoked, so no
    // packet it sent outlives the transaction that revoked it (ADR-136).
    let live = sqlx::query_as::<_, (bool, Option<Vec<u8>>)>(
        "SELECT revoked_at IS NULL, noise_static_public_key FROM devices
          WHERE id = $1 AND user_id = $2 FOR SHARE",
    )
    .bind(device_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((true, sender_key)) = live else {
        return Err(AppError::forbidden(
            "device_revoked",
            "this machine was removed from the account",
        ));
    };
    let mut acks = Vec::with_capacity(request.entries.len());
    let mut changed = false;
    for (entry, sealed) in request.entries.iter().zip(&sealed) {
        let (ack, wrote) = push_entry(&mut tx, user_id, device_id, entry, sealed).await?;
        changed |= wrote;
        acks.push(ack);
    }
    let mut stored = 0;
    for (packet, bytes) in request.packets.iter().zip(&packets) {
        if let Some(bytes) = bytes
            && let Some(sender_key) = &sender_key
            && push_packet(&mut tx, user_id, device_id, sender_key, packet, bytes).await?
        {
            stored += 1;
            changed = true;
        }
    }
    for (recipient, sealed) in confirmations.iter().flatten() {
        if push_confirmation(&mut tx, user_id, device_id, *recipient, sealed).await? {
            changed = true;
        }
    }
    let etag =
        sqlx::query_scalar::<_, i64>("SELECT last_seq FROM mcp_sync_clock WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|seq| seq.to_string());
    tx.commit().await?;
    if changed {
        announce_library_change(
            &state,
            user_id,
            Some(device_id),
            LibrarySyncKind::Mcp,
            etag.clone(),
            None,
        );
    }
    Ok(Json(McpSyncPushResponse {
        acks,
        packets_stored: stored,
        etag,
        server_time: Utc::now(),
    }))
}

/// A packet's sealed bytes; `None` when it is addressed to nobody connect
/// could store it for (not a device id, or the pusher itself).
fn decode_packet(packet: &McpSealedPacket) -> Result<Option<Vec<u8>>> {
    let sealed = URL_SAFE_NO_PAD
        .decode(packet.sealed.trim())
        .map_err(|_| AppError::bad_request("mcp_packet_invalid", "a packet is not base64url"))?;
    if sealed.is_empty() || sealed.len() > MAX_PACKET {
        return Err(AppError::bad_request(
            "mcp_packet_invalid",
            "a packet is empty or too large",
        ));
    }
    Ok(Uuid::parse_str(&packet.recipient_device_id)
        .is_ok()
        .then_some(sealed))
}

/// A confirmation's recipient and sealed bytes; `None` when its recipient
/// is not a device id.
fn decode_confirmation(confirmation: &McpSealedConfirmation) -> Result<Option<(Uuid, Vec<u8>)>> {
    let sealed = URL_SAFE_NO_PAD
        .decode(confirmation.sealed.trim())
        .map_err(|_| {
            AppError::bad_request(
                "mcp_confirmation_invalid",
                "a confirmation is not base64url",
            )
        })?;
    if sealed.is_empty() || sealed.len() > MAX_CONFIRMATION {
        return Err(AppError::bad_request(
            "mcp_confirmation_invalid",
            "a confirmation is empty or too large",
        ));
    }
    Ok(Uuid::parse_str(&confirmation.recipient_device_id)
        .ok()
        .map(|recipient| (recipient, sealed)))
}

/// The key of `device` when it is an approved, unrevoked daemon of the
/// account, holding its row against a revocation (and a key change) until
/// the transaction ends.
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

/// Stores one "I confirmed you" inside the push's transaction, when its
/// recipient is an approved, unrevoked daemon of the account other than the
/// pusher. One per (sender, recipient): it says the same every time, so a
/// newer one simply takes the place of the older. Returns whether it was
/// stored.
async fn push_confirmation(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    sender: Uuid,
    recipient: Uuid,
    sealed: &[u8],
) -> Result<bool> {
    if recipient == sender || approved_daemon(tx, user_id, recipient).await?.is_none() {
        return Ok(false);
    }
    let seq = next_seq(tx, user_id).await?;
    sqlx::query(
        "INSERT INTO mcp_sync_confirmations
            (user_id, sender_device_id, recipient_device_id, sealed, sync_seq)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (user_id, sender_device_id, recipient_device_id)
         DO UPDATE SET sealed = excluded.sealed, sync_seq = excluded.sync_seq,
            created_at = now()",
    )
    .bind(user_id)
    .bind(sender)
    .bind(recipient)
    .bind(sealed)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// Decides one definition inside the push's transaction: stored only when
/// newer than what connect has, and only under a name no other live server
/// has. The decision is recorded by its edit id ([`decide`]), and an edit
/// decided before is answered the same way again: a refused one (a pull
/// asked about it first, say) is never stored later.
async fn push_entry(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device_id: Uuid,
    entry: &McpSyncEntry,
    sealed: &SealedSecret,
) -> Result<(McpSyncAck, bool)> {
    let ack = |accepted: bool| McpSyncAck {
        server_id: entry.server_id.clone(),
        revision: entry.revision,
        edit_id: entry.edit_id.clone(),
        accepted,
        refusal: None,
        stored_revision: None,
        stored_server_id: None,
        stored_version: None,
    };
    let stored = sqlx::query_as::<_, (i64, String)>(
        "SELECT revision, edit_id FROM mcp_sync_entries
          WHERE user_id = $1 AND server_id = $2 FOR UPDATE",
    )
    .bind(user_id)
    .bind(&entry.server_id)
    .fetch_optional(&mut **tx)
    .await?;
    let stale = |stored_revision: Option<i64>| McpSyncAck {
        refusal: Some(McpSyncRefusal::Stale),
        stored_revision,
        ..ack(false)
    };
    let name_taken = |server: String, revision: i64, version: String| McpSyncAck {
        refusal: Some(McpSyncRefusal::NameTaken),
        stored_revision: Some(revision),
        stored_server_id: Some(server),
        stored_version: Some(version),
        ..ack(false)
    };
    match decision(tx, user_id, &entry.server_id, &entry.edit_id).await? {
        // Refused before: the same answer again, its reason included, so a
        // machine whose answer was lost learns the name was taken, not
        // that someone changed the server (review round 4).
        Some(Decision {
            accepted: false,
            taken_server_id: Some(server),
            taken_revision: Some(revision),
            taken_version: Some(version),
            ..
        }) => return Ok((name_taken(server, revision, version), false)),
        Some(Decision {
            accepted: false, ..
        }) => {
            return Ok((stale(stored.map(|(revision, _)| revision)), false));
        }
        Some(Decision {
            accepted: true,
            revision: Some(revision),
            ..
        }) if revision == entry.revision => {
            return Ok((ack(true), false));
        }
        _ => {}
    }
    if let Some((stored_revision, stored_edit)) = stored
        && entry.revision <= stored_revision
    {
        // This very edit is already stored (a push whose answer was lost,
        // sent again): nothing to store. Any other edit lost to a newer
        // change, even one with the same definition: two machines rotating
        // one token are two edits, and only one of them is the revision
        // (ADR-136 rule 2).
        let same = stored_revision == entry.revision && stored_edit == entry.edit_id;
        let decided = if same {
            Ok((entry.revision, entry.version.as_str()))
        } else {
            Err(Refused::Stale)
        };
        decide(tx, user_id, &entry.server_id, &entry.edit_id, decided).await?;
        return Ok((
            if same {
                ack(true)
            } else {
                stale(Some(stored_revision))
            },
            false,
        ));
    }
    if !entry.deleted {
        let other = sqlx::query_as::<_, (String, i64, String)>(
            "SELECT server_id, revision, version FROM mcp_sync_entries
              WHERE user_id = $1 AND name = $2 AND NOT deleted AND server_id <> $3",
        )
        .bind(user_id)
        .bind(&entry.name)
        .bind(&entry.server_id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((other, other_revision, other_version)) = other {
            decide(
                tx,
                user_id,
                &entry.server_id,
                &entry.edit_id,
                Err(Refused::NameTaken(&other, other_revision, &other_version)),
            )
            .await?;
            return Ok((name_taken(other, other_revision, other_version), false));
        }
    }
    decide(
        tx,
        user_id,
        &entry.server_id,
        &entry.edit_id,
        Ok((entry.revision, &entry.version)),
    )
    .await?;
    let seq = next_seq(tx, user_id).await?;
    sqlx::query(
        "INSERT INTO mcp_sync_entries
            (user_id, server_id, name, revision, version, deleted, dek_nonce, wrapped_dek,
             nonce, ciphertext, updated_at, updated_by_device, sync_seq, edit_id,
             server_updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14, now())
         ON CONFLICT (user_id, server_id) DO UPDATE SET
            name = excluded.name, revision = excluded.revision, version = excluded.version,
            edit_id = excluded.edit_id, deleted = excluded.deleted, dek_nonce = excluded.dek_nonce,
            wrapped_dek = excluded.wrapped_dek, nonce = excluded.nonce,
            ciphertext = excluded.ciphertext, updated_at = excluded.updated_at,
            updated_by_device = excluded.updated_by_device, sync_seq = excluded.sync_seq,
            server_updated_at = now()",
    )
    .bind(user_id)
    .bind(&entry.server_id)
    .bind(&entry.name)
    .bind(entry.revision)
    .bind(&entry.version)
    .bind(entry.deleted)
    .bind(&sealed.dek_nonce)
    .bind(&sealed.wrapped_dek)
    .bind(&sealed.nonce)
    .bind(&sealed.ciphertext)
    .bind(entry.updated_at)
    .bind(device_id)
    .bind(seq)
    .bind(&entry.edit_id)
    .execute(&mut **tx)
    .await?;
    // Packets of an older revision are of no use to anyone now. A removal
    // travels with packets of its own (ADR-136 rule 3), like a definition.
    sqlx::query(
        "DELETE FROM mcp_sync_packets
          WHERE user_id = $1 AND server_id = $2 AND revision < $3",
    )
    .bind(user_id)
    .bind(&entry.server_id)
    .bind(entry.revision)
    .execute(&mut **tx)
    .await?;
    Ok((ack(true), true))
}

/// Stores one packet inside the push's transaction, when it is for the
/// server's current revision, version and edit (a removal's too: it is
/// authenticated the same way), its recipient is an approved, unrevoked
/// daemon of the same account other than the pusher, sealed to the key the
/// recipient has now, and the recipient opens the pusher's packets
/// ([`opens_from`]): one it could not open would only take the place of one
/// it can. Stored with both keys, so it stops counting once either machine's
/// key changes (review round 6). The packet names the key it was sealed with
/// (review round 7); one sealed with a key the pusher no longer has (it
/// changed while the packet was on its way), or naming none, is not stored:
/// it would be recorded under the new key and stand in for a packet the
/// recipient can open. Returns whether it was stored.
async fn push_packet(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device_id: Uuid,
    sender_key: &[u8],
    packet: &McpSealedPacket,
    sealed: &[u8],
) -> Result<bool> {
    let Ok(recipient) = Uuid::parse_str(&packet.recipient_device_id) else {
        return Ok(false);
    };
    if recipient == device_id {
        return Ok(false);
    }
    let current = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT 1 FROM mcp_sync_entries
             WHERE user_id = $1 AND server_id = $2 AND revision = $3 AND version = $4
               AND edit_id = $5
             FOR SHARE)",
    )
    .bind(user_id)
    .bind(&packet.server_id)
    .bind(packet.revision)
    .bind(&packet.version)
    .bind(&packet.edit_id)
    .fetch_one(&mut **tx)
    .await?;
    let Some(recipient_key) = approved_daemon(tx, user_id, recipient).await? else {
        return Ok(false);
    };
    // Sealed to a key the recipient no longer has (it changed while the
    // packet was being made): it could never open it.
    let sealed_to = packet
        .recipient_key
        .as_deref()
        .map(|key| URL_SAFE_NO_PAD.decode(key.trim()));
    if sealed_to.is_some_and(|key| key.ok().as_deref() != Some(recipient_key.as_slice())) {
        return Ok(false);
    }
    let sealed_with = packet
        .sender_key
        .as_deref()
        .and_then(|key| URL_SAFE_NO_PAD.decode(key.trim()).ok());
    if sealed_with.as_deref() != Some(sender_key) {
        return Ok(false);
    }
    if !current || !opens_from(tx, user_id, recipient, device_id).await? {
        return Ok(false);
    }
    let seq = next_seq(tx, user_id).await?;
    sqlx::query(
        "INSERT INTO mcp_sync_packets
            (user_id, server_id, recipient_device_id, sender_device_id, revision, version,
             sealed, sync_seq, edit_id, recipient_key, sender_key)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
         ON CONFLICT (user_id, server_id, recipient_device_id) DO UPDATE SET
            sender_device_id = excluded.sender_device_id, revision = excluded.revision,
            version = excluded.version, edit_id = excluded.edit_id, sealed = excluded.sealed,
            sync_seq = excluded.sync_seq, recipient_key = excluded.recipient_key,
            sender_key = excluded.sender_key, created_at = now()",
    )
    .bind(user_id)
    .bind(&packet.server_id)
    .bind(recipient)
    .bind(device_id)
    .bind(packet.revision)
    .bind(&packet.version)
    .bind(sealed)
    .bind(seq)
    .bind(&packet.edit_id)
    .bind(&recipient_key)
    .bind(sender_key)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// Whether `recipient` opens packets `sender` seals, with both machines'
/// keys as they are now (`mcp_sync_opens_from`, migration 0018; ADR-136
/// rule 3).
async fn opens_from(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    recipient: Uuid,
    sender: Uuid,
) -> Result<bool> {
    Ok(
        sqlx::query_scalar::<_, bool>("SELECT mcp_sync_opens_from($1, $2, $3)")
            .bind(user_id)
            .bind(recipient)
            .bind(sender)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// Records whose packets `device` opens, as its pull says: the account's
/// machines among `senders`, in place of what it said before, each with the
/// key it has now, under `device`'s own key now (review round 6). Returns
/// whether that changed what rein-connect keeps for it.
async fn set_opens(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device: Uuid,
    senders: &[Uuid],
) -> Result<bool> {
    let before = receive_list(tx, user_id, device).await?;
    sqlx::query(
        "INSERT INTO mcp_sync_receivers (user_id, device_id, device_key)
         SELECT $1, d.id, d.noise_static_public_key FROM devices d
          WHERE d.id = $2 AND d.user_id = $1 AND d.noise_static_public_key IS NOT NULL
         ON CONFLICT (user_id, device_id) DO UPDATE SET device_key = excluded.device_key",
    )
    .bind(user_id)
    .bind(device)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM mcp_sync_opens WHERE user_id = $1 AND device_id = $2")
        .bind(user_id)
        .bind(device)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO mcp_sync_opens (user_id, device_id, sender_device_id, sender_key)
         SELECT $1, $2, d.id, d.noise_static_public_key FROM devices d
          WHERE d.user_id = $1 AND d.id = ANY($3) AND d.id <> $2
            AND d.noise_static_public_key IS NOT NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(device)
    .bind(senders)
    .execute(&mut **tx)
    .await?;
    Ok(receive_list(tx, user_id, device).await? != before)
}

/// What `device` last said about whose packets it opens: the key it said it
/// under, and each machine it named with that machine's key then.
type ReceiveList = Vec<(Option<Vec<u8>>, Option<Uuid>, Option<Vec<u8>>)>;

async fn receive_list(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device: Uuid,
) -> Result<ReceiveList> {
    Ok(sqlx::query_as(
        "SELECT r.device_key, o.sender_device_id, o.sender_key
           FROM mcp_sync_receivers r
           LEFT JOIN mcp_sync_opens o ON o.user_id = r.user_id AND o.device_id = r.device_id
          WHERE r.user_id = $1 AND r.device_id = $2
          ORDER BY o.sender_device_id",
    )
    .bind(user_id)
    .bind(device)
    .fetch_all(&mut **tx)
    .await?)
}

/// How long a machine that keeps waiting for values goes between telling the
/// others again (ADR-136 rule 8): the first time is at once, so a new
/// machine is served within seconds when a holder is online; after that a
/// machine that nobody can serve yet (none confirmed it) does not wake the
/// others with every pull.
const WAITING_ANNOUNCE_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// When each waiting machine last made connect tell the others.
static WAITING_ANNOUNCED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<Uuid, std::time::Instant>>,
> = std::sync::LazyLock::new(Default::default);

/// Whether `device`, waiting for values, may wake the others now; records it
/// when it may.
fn waiting_announce_due(device: Uuid) -> bool {
    let now = std::time::Instant::now();
    let mut announced = WAITING_ANNOUNCED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    announced.retain(|_, at| now.duration_since(*at) < WAITING_ANNOUNCE_EVERY);
    if announced.contains_key(&device) {
        return false;
    }
    announced.insert(device, now);
    true
}

/// `POST /v1/mcp/sync/pull`: definitions after the cursor, the pulling
/// machine's packets (after the cursor, or for the servers it waits for),
/// and which approved machines lack a current packet. Read in one
/// transaction with the switch, which it names.
pub(crate) async fn pull(
    State(state): State<AppState>,
    authed: Authed,
    Json(request): Json<McpSyncPull>,
) -> Result<Json<McpSyncPullResponse>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    require_library_sync(&authed, None)?;
    pull_as(
        &state,
        authed.user.id,
        authed.device.id,
        request,
        std::future::ready(()),
    )
    .await
    .map(Json)
}

/// The pull for an authenticated daemon `device_id` of `user_id`.
///
/// Every cursor-bearing read (definitions, packets, statements) is bounded
/// by the account's clock read first, and the cursor it answers is that
/// clock (ADR-136, review round 2): every sequence up to it was committed
/// before the read, and anything committed later has a higher one and comes
/// with the next pull. Without the bound, each read saw whatever had
/// committed by the time it ran, so a push landing between the definitions
/// read and the packets read could move the cursor past a definition this
/// answer left out, for good.
///
/// `between` runs after the definitions are read and before the rest: tests
/// commit a push there. The route passes a future that does nothing.
#[doc(hidden)]
pub async fn pull_as(
    state: &AppState,
    user_id: Uuid,
    device_id: Uuid,
    request: McpSyncPull,
    between: impl std::future::Future<Output = ()>,
) -> Result<McpSyncPullResponse> {
    let since = request
        .since
        .as_deref()
        .map(str::trim)
        .and_then(|since| since.parse::<i64>().ok());
    let waiting: Vec<String> = request.waiting.into_iter().take(1024).collect();
    let queries = asked_edits(request.edits);
    let opens: Option<Vec<Uuid>> = request.opens_from.map(|senders| {
        senders
            .iter()
            .take(rein_protocol::mcp_sync::MAX_OPENS_FROM)
            .filter_map(|sender| Uuid::parse_str(sender).ok())
            .collect()
    });

    let mut tx = state.store.pool.begin().await?;
    let (on, switch_revision) = sqlx::query_as::<_, (bool, i64)>(
        "SELECT library_sync, library_sync_revision FROM users WHERE id = $1 FOR SHARE",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    if !on {
        return Err(crate::store::library_sync_refused());
    }
    let edits = decide_asked(&mut tx, user_id, &queries).await?;
    // An empty list is exact too: this machine opens nobody's packets yet.
    // Only a pull that says nothing (an older daemon) leaves it as it was.
    let opens_changed = match &opens {
        Some(opens) => set_opens(&mut tx, user_id, device_id, opens).await?,
        None => false,
    };
    // Every sequence up to this one is committed: the clock row is locked
    // from a write's first sequence until it commits. Every read below is
    // bounded by it, so later commits (higher sequences) wait for the next
    // pull rather than slipping into one read and not another.
    let clock_seq: i64 =
        sqlx::query_scalar("SELECT last_seq FROM mcp_sync_clock WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0);
    let rows = sqlx::query_as::<_, EntryRow>(
        "SELECT server_id, name, revision, version, edit_id, deleted, dek_nonce, wrapped_dek,
                nonce, ciphertext, updated_at, updated_by_device
           FROM mcp_sync_entries
          WHERE user_id = $1 AND ($2::bigint IS NULL OR sync_seq > $2) AND sync_seq <= $3
          ORDER BY sync_seq",
    )
    .bind(user_id)
    .bind(since)
    .bind(clock_seq)
    .fetch_all(&mut *tx)
    .await?;
    between.await;
    let packets = sqlx::query_as::<_, PacketRow>(
        "SELECT p.server_id, p.recipient_device_id, p.recipient_key, p.sender_device_id,
                p.sender_key, p.revision, p.version, p.edit_id, p.sealed
           FROM mcp_sync_packets p
           JOIN mcp_sync_entries e ON e.user_id = p.user_id AND e.server_id = p.server_id
           JOIN devices r ON r.id = p.recipient_device_id
           JOIN devices s ON s.id = p.sender_device_id
          WHERE p.user_id = $1 AND p.recipient_device_id = $2
            AND p.revision = e.revision AND p.edit_id = e.edit_id
            AND p.recipient_key = r.noise_static_public_key
            AND p.sender_key = s.noise_static_public_key
            AND p.sync_seq <= $5
            AND ($3::bigint IS NULL OR p.sync_seq > $3 OR p.server_id = ANY($4))
          ORDER BY p.sync_seq",
    )
    .bind(user_id)
    .bind(device_id)
    .bind(since)
    .bind(&waiting)
    .bind(clock_seq)
    .fetch_all(&mut *tx)
    .await?;
    let confirmations = sqlx::query_as::<_, ConfirmationRow>(
        "SELECT sender_device_id, recipient_device_id, sealed
           FROM mcp_sync_confirmations
          WHERE user_id = $1 AND recipient_device_id = $2
            AND ($3::bigint IS NULL OR sync_seq > $3) AND sync_seq <= $4
          ORDER BY sync_seq",
    )
    .bind(user_id)
    .bind(device_id)
    .bind(since)
    .bind(clock_seq)
    .fetch_all(&mut *tx)
    .await?;
    // A machine lacks a server's values until a machine it opens packets
    // from sealed them to the key it has now, from the key that machine has
    // now; each need says whether the puller is one it opens.
    let needs = sqlx::query_as::<_, (String, i64, String, String, Uuid, bool)>(
        "SELECT e.server_id, e.revision, e.version, e.edit_id, d.id,
                mcp_sync_opens_from($1, d.id, $2)
           FROM mcp_sync_entries e
           JOIN devices d ON d.user_id = e.user_id AND d.kind = 'daemon'
                AND d.revoked_at IS NULL AND d.noise_static_public_key IS NOT NULL
          WHERE e.user_id = $1
            AND d.id IS DISTINCT FROM e.updated_by_device
            AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
            AND NOT EXISTS (
                SELECT 1 FROM mcp_sync_packets p
                  JOIN devices s ON s.id = p.sender_device_id
                 WHERE p.user_id = e.user_id AND p.server_id = e.server_id
                   AND p.recipient_device_id = d.id AND p.revision = e.revision
                   AND p.edit_id = e.edit_id
                   AND p.recipient_key = d.noise_static_public_key
                   AND p.sender_key = s.noise_static_public_key
                   AND mcp_sync_opens_from($1, d.id, p.sender_device_id))
          ORDER BY e.server_id, d.id",
    )
    .bind(user_id)
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    // This machine waits for values another machine holds (it is new, or
    // missed a revision): tell the others, so one that holds them seals
    // them for it now rather than at its next timed sync.
    // Whose packets it opens changed (it was confirmed, took its first
    // confirmer, or confirmed a machine): a machine it opens now may hold
    // what it lacks, so the others hear of it now rather than at their next
    // timed sync (review round 6).
    let own = device_id;
    let waits = needs
        .iter()
        .any(|(_, _, _, _, recipient, _)| *recipient == own);
    if opens_changed || (waits && waiting_announce_due(own)) {
        announce_library_change(state, user_id, Some(own), LibrarySyncKind::Mcp, None, None);
    }

    // The clock read first: never past a sequence a read above could not
    // see. `since` may be ahead of a fresh account's clock (0).
    let cursor = Some(since.map_or(clock_seq, |since| since.max(clock_seq)));
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let sealed = SealedSecret {
            dek_nonce: row.dek_nonce,
            wrapped_dek: row.wrapped_dek,
            nonce: row.nonce,
            ciphertext: row.ciphertext,
        };
        let plaintext = state.envelope.open(
            &sealed,
            &definition_aad(user_id, &row.server_id, row.revision, &row.version),
        )?;
        let definition: Option<McpSyncDefinition> = serde_json::from_slice(&plaintext)
            .map_err(|_| AppError::internal("decode an MCP definition"))?;
        entries.push(McpSyncEntry {
            server_id: row.server_id,
            name: row.name,
            revision: row.revision,
            version: row.version,
            edit_id: row.edit_id,
            definition: if row.deleted { None } else { definition },
            deleted: row.deleted,
            updated_at: row.updated_at,
            updated_by: row.updated_by_device.map(|device| device.to_string()),
        });
    }
    Ok(McpSyncPullResponse {
        entries,
        packets: packets
            .into_iter()
            .map(|packet| McpSealedPacket {
                server_id: packet.server_id,
                revision: packet.revision,
                version: packet.version,
                edit_id: packet.edit_id,
                recipient_device_id: packet.recipient_device_id.to_string(),
                recipient_key: Some(URL_SAFE_NO_PAD.encode(packet.recipient_key)),
                sender_device_id: packet.sender_device_id.to_string(),
                sender_key: Some(URL_SAFE_NO_PAD.encode(packet.sender_key)),
                sealed: URL_SAFE_NO_PAD.encode(packet.sealed),
            })
            .collect(),
        needs: needs
            .into_iter()
            .map(
                |(server_id, revision, version, edit_id, recipient, opens_yours)| McpPacketNeed {
                    server_id,
                    revision,
                    version,
                    edit_id,
                    recipient_device_id: recipient.to_string(),
                    opens_yours,
                },
            )
            .collect(),
        confirmations: confirmations
            .into_iter()
            .map(|confirmation| McpSealedConfirmation {
                recipient_device_id: confirmation.recipient_device_id.to_string(),
                sender_device_id: confirmation.sender_device_id.to_string(),
                sealed: URL_SAFE_NO_PAD.encode(confirmation.sealed),
            })
            .collect(),
        edits,
        etag: cursor.map(|seq| seq.to_string()),
        server_time: Utc::now(),
        library_sync: Some(rein_protocol::LibrarySyncResponse {
            library_sync: true,
            revision: switch_revision,
        }),
    })
}

/// The decision for every edit a pull asks about (ADR-136 rule 5). Taken
/// under the lock every push takes, so each answer is final: an edit with no
/// decision yet is the server's current one (stored by a push, accepted), or
/// it is refused now, and a push of it that arrives later is refused too.
/// The daemon never has to guess from what a pull happened to show.
async fn decide_asked(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    queries: &[McpEditQuery],
) -> Result<Vec<McpEditDecision>> {
    if queries.is_empty() {
        return Ok(Vec::new());
    }
    lock_account(tx, user_id).await?;
    let mut decisions = Vec::with_capacity(queries.len());
    for query in queries {
        let decided = match decision(tx, user_id, &query.server_id, &query.edit_id).await? {
            Some(decided) => (decided.accepted, decided.revision, decided.version),
            None => {
                let current = sqlx::query_as::<_, (i64, String)>(
                    "SELECT revision, version FROM mcp_sync_entries
                      WHERE user_id = $1 AND server_id = $2 AND edit_id = $3",
                )
                .bind(user_id)
                .bind(&query.server_id)
                .bind(&query.edit_id)
                .fetch_optional(&mut **tx)
                .await?;
                decide(
                    tx,
                    user_id,
                    &query.server_id,
                    &query.edit_id,
                    current
                        .as_ref()
                        .map(|(revision, version)| (*revision, version.as_str()))
                        .ok_or(Refused::Stale),
                )
                .await?;
                match current {
                    Some((revision, version)) => (true, Some(revision), Some(version)),
                    None => (false, None, None),
                }
            }
        };
        let (accepted, revision, version) = decided;
        decisions.push(McpEditDecision {
            server_id: query.server_id.clone(),
            edit_id: query.edit_id.clone(),
            accepted,
            revision: revision.filter(|_| accepted),
            version: version.filter(|_| accepted),
        });
    }
    Ok(decisions)
}

/// The edits a pull answers: the valid ones, sorted and without repeats,
/// then the first [`MAX_EDIT_QUERIES`] (review round 4). Sorting and
/// removing repeats before cutting means repeats never crowd out an edit,
/// and the answered window does not depend on the order asked; the daemon
/// moves its window on from pull to pull, so every edit is answered.
fn asked_edits(edits: Vec<McpEditQuery>) -> Vec<McpEditQuery> {
    let mut queries: Vec<McpEditQuery> = edits
        .into_iter()
        .filter(|query| {
            !query.server_id.is_empty()
                && query.server_id.len() <= 128
                && valid_edit(&query.edit_id)
        })
        .collect();
    queries.sort();
    queries.dedup();
    queries.truncate(MAX_EDIT_QUERIES);
    queries
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review round 4: repeats never crowd an edit out of the answer, and
    /// with more edits than the limit the first in sorted order are
    /// answered, whatever order they were asked in.
    #[test]
    fn asked_edits_are_sorted_and_deduplicated_before_the_limit() {
        let query = |server: &str| McpEditQuery {
            server_id: server.to_owned(),
            edit_id: format!("{:032x}", 7),
        };
        let mut asked = vec![query("srv_a"); MAX_EDIT_QUERIES];
        asked.push(query("srv_b"));
        assert_eq!(asked_edits(asked), vec![query("srv_a"), query("srv_b")]);

        let mut many: Vec<McpEditQuery> = (0..MAX_EDIT_QUERIES + 300)
            .map(|n| query(&format!("srv_{n:05}")))
            .collect();
        many.reverse();
        let answered = asked_edits(many);
        assert_eq!(answered.len(), MAX_EDIT_QUERIES);
        assert_eq!(answered[0], query("srv_00000"));
        assert_eq!(
            answered[MAX_EDIT_QUERIES - 1],
            query(&format!("srv_{:05}", MAX_EDIT_QUERIES - 1))
        );
    }

    #[test]
    fn a_waiting_machine_wakes_the_others_once_then_backs_off() {
        let device = Uuid::now_v7();
        assert!(waiting_announce_due(device));
        assert!(!waiting_announce_due(device));
        assert!(!waiting_announce_due(device));
        assert!(
            waiting_announce_due(Uuid::now_v7()),
            "another machine is its own"
        );
    }
}
