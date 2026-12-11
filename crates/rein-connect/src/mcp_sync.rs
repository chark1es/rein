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
    LibrarySyncKind, McpPacketNeed, McpSealedPacket, McpSyncAck, McpSyncDefinition, McpSyncEntry,
    McpSyncPull, McpSyncPullResponse, McpSyncPush, McpSyncPushResponse, McpSyncRefusal,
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

#[derive(FromRow)]
struct EntryRow {
    server_id: String,
    name: String,
    revision: i64,
    version: String,
    deleted: bool,
    dek_nonce: Vec<u8>,
    wrapped_dek: Vec<u8>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    updated_at: DateTime<Utc>,
    updated_by_device: Option<Uuid>,
    sync_seq: i64,
}

#[derive(FromRow)]
struct PacketRow {
    server_id: String,
    recipient_device_id: Uuid,
    sender_device_id: Uuid,
    revision: i64,
    version: String,
    sealed: Vec<u8>,
    sync_seq: i64,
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

fn validate(entry: &McpSyncEntry) -> Result<()> {
    let id = entry.server_id.trim();
    if id.is_empty() || id.len() > 128 || id != entry.server_id {
        return Err(AppError::bad_request(
            "mcp_server_id_invalid",
            "a server id must be 1-128 characters",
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

/// `POST /v1/mcp/sync/push`.
pub(crate) async fn push(
    State(state): State<AppState>,
    authed: Authed,
    headers: axum::http::HeaderMap,
    body: axum::extract::Request,
) -> Result<Json<McpSyncPushResponse>> {
    require_daemon(&authed)?;
    require_enabled_daemon(&state, &authed).await?;
    let revision = library_sync_revision(&headers)?;
    require_library_sync(&authed, revision)?;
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
    let mut acks = Vec::with_capacity(request.entries.len());
    let mut changed = false;
    for entry in &request.entries {
        let (ack, wrote) = push_entry(&state, user_id, device_id, entry, revision).await?;
        changed |= wrote;
        acks.push(ack);
    }
    let mut stored = 0;
    for packet in &request.packets {
        if push_packet(&state, user_id, device_id, packet, revision).await? {
            stored += 1;
            changed = true;
        }
    }
    let etag = clock(&state.store, user_id)
        .await?
        .map(|seq| seq.to_string());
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

/// Decides one definition in one transaction holding the switch at the
/// push's revision: stored only when newer than what connect has, and only
/// under a name no other live server has.
async fn push_entry(
    state: &AppState,
    user_id: Uuid,
    device_id: Uuid,
    entry: &McpSyncEntry,
    revision: Option<i64>,
) -> Result<(McpSyncAck, bool)> {
    let plaintext = serde_json::to_vec(&entry.definition)
        .map_err(|_| AppError::internal("serialise an MCP definition"))?;
    let sealed = state.envelope.seal(
        &plaintext,
        &definition_aad(user_id, &entry.server_id, entry.revision, &entry.version),
    )?;
    let ack = |accepted: bool| McpSyncAck {
        server_id: entry.server_id.clone(),
        revision: entry.revision,
        accepted,
        refusal: None,
        stored_revision: None,
        stored_server_id: None,
        stored_version: None,
    };

    let mut tx = state.store.pool.begin().await?;
    Store::library_sync_gate_in(&mut tx, user_id, revision).await?;
    let seq = next_seq(&mut tx, user_id).await?;
    let stored = sqlx::query_as::<_, (i64, String)>(
        "SELECT revision, version FROM mcp_sync_entries
          WHERE user_id = $1 AND server_id = $2 FOR UPDATE",
    )
    .bind(user_id)
    .bind(&entry.server_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((stored_revision, stored_version)) = stored
        && entry.revision <= stored_revision
    {
        tx.rollback().await?;
        // The very same definition is already stored (a machine that signed
        // in again pushes what it has): nothing to store, and the answer
        // says at which revision. Anything else lost to a newer change.
        let same = stored_version == entry.version;
        return Ok((
            McpSyncAck {
                refusal: (!same).then_some(McpSyncRefusal::Stale),
                stored_revision: Some(stored_revision),
                ..ack(same)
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
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((other, other_revision, other_version)) = other {
            tx.rollback().await?;
            return Ok((
                McpSyncAck {
                    refusal: Some(McpSyncRefusal::NameTaken),
                    stored_revision: Some(other_revision),
                    stored_server_id: Some(other),
                    stored_version: Some(other_version),
                    ..ack(false)
                },
                false,
            ));
        }
    }
    sqlx::query(
        "INSERT INTO mcp_sync_entries
            (user_id, server_id, name, revision, version, deleted, dek_nonce, wrapped_dek,
             nonce, ciphertext, updated_at, updated_by_device, sync_seq, server_updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13, now())
         ON CONFLICT (user_id, server_id) DO UPDATE SET
            name = excluded.name, revision = excluded.revision, version = excluded.version,
            deleted = excluded.deleted, dek_nonce = excluded.dek_nonce,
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
    .execute(&mut *tx)
    .await?;
    // Packets of an older revision are of no use to anyone now.
    sqlx::query(
        "DELETE FROM mcp_sync_packets
          WHERE user_id = $1 AND server_id = $2 AND revision < $3",
    )
    .bind(user_id)
    .bind(&entry.server_id)
    .bind(if entry.deleted {
        i64::MAX
    } else {
        entry.revision
    })
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((ack(true), true))
}

/// Stores one packet, in a transaction holding the switch, when it is for
/// the server's current revision and version and its recipient is an
/// approved, unrevoked daemon of the same account. Returns whether it was
/// stored.
async fn push_packet(
    state: &AppState,
    user_id: Uuid,
    device_id: Uuid,
    packet: &McpSealedPacket,
    revision: Option<i64>,
) -> Result<bool> {
    let Ok(recipient) = Uuid::parse_str(&packet.recipient_device_id) else {
        return Ok(false);
    };
    if recipient == device_id {
        return Ok(false);
    }
    let sealed = URL_SAFE_NO_PAD
        .decode(packet.sealed.trim())
        .map_err(|_| AppError::bad_request("mcp_packet_invalid", "a packet is not base64url"))?;
    if sealed.is_empty() || sealed.len() > MAX_PACKET {
        return Err(AppError::bad_request(
            "mcp_packet_invalid",
            "a packet is empty or too large",
        ));
    }
    let mut tx = state.store.pool.begin().await?;
    Store::library_sync_gate_in(&mut tx, user_id, revision).await?;
    let seq = next_seq(&mut tx, user_id).await?;
    let current = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT 1 FROM mcp_sync_entries
             WHERE user_id = $1 AND server_id = $2 AND revision = $3 AND version = $4
               AND NOT deleted
             FOR SHARE)",
    )
    .bind(user_id)
    .bind(&packet.server_id)
    .bind(packet.revision)
    .bind(&packet.version)
    .fetch_one(&mut *tx)
    .await?;
    let approved = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT 1 FROM devices d
             WHERE d.id = $1 AND d.user_id = $2 AND d.kind = 'daemon'
               AND d.revoked_at IS NULL AND d.noise_static_public_key IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
             FOR SHARE OF d)",
    )
    .bind(recipient)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    if !current || !approved {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO mcp_sync_packets
            (user_id, server_id, recipient_device_id, sender_device_id, revision, version,
             sealed, sync_seq)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
         ON CONFLICT (user_id, server_id, recipient_device_id) DO UPDATE SET
            sender_device_id = excluded.sender_device_id, revision = excluded.revision,
            version = excluded.version, sealed = excluded.sealed,
            sync_seq = excluded.sync_seq, created_at = now()",
    )
    .bind(user_id)
    .bind(&packet.server_id)
    .bind(recipient)
    .bind(device_id)
    .bind(packet.revision)
    .bind(&packet.version)
    .bind(&sealed)
    .bind(seq)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn clock(store: &Store, user_id: Uuid) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT last_seq FROM mcp_sync_clock WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(&store.pool)
            .await?,
    )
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
    let user_id = authed.user.id;
    let since = request
        .since
        .as_deref()
        .map(str::trim)
        .and_then(|since| since.parse::<i64>().ok());
    let waiting: Vec<String> = request.waiting.into_iter().take(1024).collect();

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
    // Every sequence up to this one is committed and visible below: the
    // clock row is locked until each write commits.
    let clock_seq: Option<i64> =
        sqlx::query_scalar("SELECT last_seq FROM mcp_sync_clock WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    let rows = sqlx::query_as::<_, EntryRow>(
        "SELECT server_id, name, revision, version, deleted, dek_nonce, wrapped_dek, nonce,
                ciphertext, updated_at, updated_by_device, sync_seq
           FROM mcp_sync_entries
          WHERE user_id = $1 AND ($2::bigint IS NULL OR sync_seq > $2)
          ORDER BY sync_seq",
    )
    .bind(user_id)
    .bind(since)
    .fetch_all(&mut *tx)
    .await?;
    let packets = sqlx::query_as::<_, PacketRow>(
        "SELECT p.server_id, p.recipient_device_id, p.sender_device_id, p.revision, p.version,
                p.sealed, p.sync_seq
           FROM mcp_sync_packets p
           JOIN mcp_sync_entries e ON e.user_id = p.user_id AND e.server_id = p.server_id
          WHERE p.user_id = $1 AND p.recipient_device_id = $2
            AND p.revision = e.revision AND NOT e.deleted
            AND ($3::bigint IS NULL OR p.sync_seq > $3 OR p.server_id = ANY($4))
          ORDER BY p.sync_seq",
    )
    .bind(user_id)
    .bind(authed.device.id)
    .bind(since)
    .bind(&waiting)
    .fetch_all(&mut *tx)
    .await?;
    let needs = sqlx::query_as::<_, (String, i64, String, Uuid)>(
        "SELECT e.server_id, e.revision, e.version, d.id
           FROM mcp_sync_entries e
           JOIN devices d ON d.user_id = e.user_id AND d.kind = 'daemon'
                AND d.revoked_at IS NULL AND d.noise_static_public_key IS NOT NULL
          WHERE e.user_id = $1 AND NOT e.deleted
            AND d.id IS DISTINCT FROM e.updated_by_device
            AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
            AND NOT EXISTS (
                SELECT 1 FROM mcp_sync_packets p
                 WHERE p.user_id = e.user_id AND p.server_id = e.server_id
                   AND p.recipient_device_id = d.id AND p.revision = e.revision)
          ORDER BY e.server_id, d.id",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    // This machine waits for values another machine holds (it is new, or
    // missed a revision): tell the others, so one that holds them seals
    // them for it now rather than at its next timed sync.
    let own = authed.device.id;
    if needs.iter().any(|(_, _, _, recipient)| *recipient == own) {
        announce_library_change(&state, user_id, Some(own), LibrarySyncKind::Mcp, None, None);
    }

    let cursor = rows
        .iter()
        .map(|row| row.sync_seq)
        .chain(packets.iter().map(|packet| packet.sync_seq))
        .chain(clock_seq)
        .chain(since)
        .max();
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
            definition: if row.deleted { None } else { definition },
            deleted: row.deleted,
            updated_at: row.updated_at,
            updated_by: row.updated_by_device.map(|device| device.to_string()),
        });
    }
    Ok(Json(McpSyncPullResponse {
        entries,
        packets: packets
            .into_iter()
            .map(|packet| McpSealedPacket {
                server_id: packet.server_id,
                revision: packet.revision,
                version: packet.version,
                recipient_device_id: packet.recipient_device_id.to_string(),
                sender_device_id: packet.sender_device_id.to_string(),
                sealed: URL_SAFE_NO_PAD.encode(packet.sealed),
            })
            .collect(),
        needs: needs
            .into_iter()
            .map(|(server_id, revision, version, recipient)| McpPacketNeed {
                server_id,
                revision,
                version,
                recipient_device_id: recipient.to_string(),
            })
            .collect(),
        etag: cursor.map(|seq| seq.to_string()),
        server_time: Utc::now(),
        library_sync: Some(rein_protocol::LibrarySyncResponse {
            library_sync: true,
            revision: switch_revision,
        }),
    }))
}
