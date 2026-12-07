//! Pairing: the `rein://pair?...` QR and its single-use claim (ADR-010).
//!
//! A daemon creates a pairing for its machine. The relay stores only a BLAKE3
//! digest of the one-time secret, embeds the daemon's Noise static public key
//! in the QR, and expires the record after five minutes. Claiming it is a
//! single transaction: the QR becomes dead, the claiming device is linked to
//! the machine, and the daemon is told over the relay.
//!
//! The relay is not part of the trust chain. The Noise handshake authenticates
//! the daemon with the key from the QR and the client with the key it registered
//! at login, so a relay that lies about a pairing still cannot impersonate
//! either end.

use chrono::Utc;
use rein_protocol::{
    MachineSummary, PairScope, PairingClaimCodeRequest, PairingClaimRequest, PairingClaimResponse,
    PairingCreateResponse, PairingPayload, normalize_short_code,
};
use uuid::Uuid;

use crate::api::{AppState, Authed};
use crate::crypto::{b64, b64_decode, hash_pairing_code, hash_pairing_secret, random_b64};
use crate::error::{AppError, Result};

/// Creates a pairing and renders its QR payload.
pub async fn create(
    state: &AppState,
    authed: &Authed,
    machine_id: Uuid,
    scopes: Option<Vec<PairScope>>,
) -> Result<PairingCreateResponse> {
    // Handing out scopes is itself an admin act: a device cannot mint a
    // pairing more powerful than the one it holds *on this machine*.
    let scopes = PairScope::normalize(scopes.unwrap_or_else(|| PairScope::DEFAULT.to_vec()));
    let machine = state.store.machine(machine_id).await?;
    if machine.user_id != authed.user.id {
        return Err(AppError::forbidden(
            "machine_forbidden",
            "machine belongs to another user",
        ));
    }
    authed
        .require_on(state, machine_id, PairScope::Admin)
        .await?;
    let daemon_device_id = machine.daemon_device_id.ok_or_else(|| {
        AppError::conflict(
            "machine_has_no_daemon",
            "the machine has no daemon to pair with",
        )
    })?;
    let daemon = state.store.device(daemon_device_id).await?;
    let noise_key = daemon
        .noise_static_public_key
        .as_deref()
        .map(b64)
        .ok_or_else(|| {
            AppError::conflict(
                "daemon_key_missing",
                "the daemon did not register a Noise static public key",
            )
        })?;

    let secret = random_b64(32);
    let (pairing, short_code) = state
        .store
        .create_pairing(
            machine_id,
            authed.device.id,
            &hash_pairing_secret(&secret),
            &scopes,
            state.config.pairing_ttl(),
        )
        .await?;

    let payload = PairingPayload {
        connect_url: state.config.public_base_url.clone(),
        machine_id: machine_id.to_string(),
        daemon_noise_public_key: noise_key,
        secret,
        expires_at: pairing.expires_at,
        scopes: crate::store::parse_scopes(&pairing.scopes),
    };
    let qr = payload.to_url();

    state
        .store
        .audit(
            Some(authed.user.id),
            Some(authed.device.id),
            "pairing.created",
            Some("machine"),
            Some(&machine_id.to_string()),
            serde_json::json!({
                "pairing_id": pairing.id.to_string(),
                "scopes": pairing.scopes,
            }),
        )
        .await
        .ok();

    Ok(PairingCreateResponse {
        pairing: pairing.to_wire(Utc::now()),
        qr,
        short_code,
    })
}

/// Refuses a pairing made for another relay.
///
/// The QR names the relay by the URL its daemon was told. That is this
/// relay's public base URL or one of its aliases, for example the domain a
/// 1.x daemon still uses after the relay was renamed (ADR-066).
fn ensure_this_relay(config: &crate::config::Config, connect_url: &str) -> Result<()> {
    if config.is_relay_url(connect_url) {
        return Ok(());
    }
    Err(AppError::bad_request_hint(
        "pairing_wrong_relay",
        "the pairing was created for a different relay",
        format!("This device is signed in to {}.", config.public_base_url),
    ))
}

/// Claims a scanned QR for the authenticated device.
pub async fn claim(
    state: &AppState,
    authed: &Authed,
    request: PairingClaimRequest,
) -> Result<PairingClaimResponse> {
    let payload = PairingPayload::parse(&request.payload).map_err(|error| {
        AppError::bad_request_hint(
            "pairing_invalid",
            error.to_string(),
            "Scan the QR code shown on the daemon.",
        )
    })?;

    ensure_this_relay(&state.config, &payload.connect_url)?;
    if payload.expires_at <= Utc::now() {
        return Err(AppError::bad_request_hint(
            "pairing_expired",
            "the pairing code has expired",
            "Generate a new pairing on the daemon.",
        ));
    }
    let machine_id = Uuid::parse_str(&payload.machine_id).map_err(|_| {
        AppError::bad_request_hint(
            "pairing_invalid",
            "pairing machine id is invalid",
            "Scan a fresh QR code.",
        )
    })?;

    let supplied_key = b64_decode(&request.device_public_key).ok_or_else(|| {
        AppError::bad_request("device_key_invalid", "device_public_key is not base64")
    })?;
    if supplied_key != authed.device.proof_public_key {
        return Err(AppError::forbidden(
            "device_key_mismatch",
            "device_public_key does not match the authenticated device",
        ));
    }
    let noise_key = match request.noise_static_public_key.as_deref() {
        Some(value) => Some(b64_decode(value).ok_or_else(|| {
            AppError::bad_request(
                "device_key_invalid",
                "noise_static_public_key is not base64",
            )
        })?),
        None => None,
    };
    if let Some(key) = noise_key {
        record_noise_key(state, authed, &key).await?;
    }

    let (pairing, machine) = state
        .store
        .claim_pairing(
            machine_id,
            authed.user.id,
            authed.device.id,
            &payload.secret,
            state.config.rate_limits.pairing_attempts as i32,
        )
        .await?;
    finish(
        state,
        authed,
        request.device_name.as_deref(),
        pairing,
        machine,
    )
    .await
}

/// Claims a pairing by its typed short code for the authenticated device.
pub async fn claim_by_code(
    state: &AppState,
    authed: &Authed,
    request: PairingClaimCodeRequest,
) -> Result<PairingClaimResponse> {
    let code = normalize_short_code(&request.code).ok_or_else(|| {
        AppError::bad_request_hint(
            "pairing_code_invalid",
            "the pairing code must be 8 letters and digits",
            "Type the code exactly as the daemon shows it.",
        )
    })?;
    let supplied_key = b64_decode(&request.device_public_key).ok_or_else(|| {
        AppError::bad_request("device_key_invalid", "device_public_key is not base64")
    })?;
    if supplied_key != authed.device.proof_public_key {
        return Err(AppError::forbidden(
            "device_key_mismatch",
            "device_public_key does not match the authenticated device",
        ));
    }
    if let Some(value) = request.noise_static_public_key.as_deref() {
        let key = b64_decode(value).ok_or_else(|| {
            AppError::bad_request(
                "device_key_invalid",
                "noise_static_public_key is not base64",
            )
        })?;
        record_noise_key(state, authed, &key).await?;
    }
    let (pairing, machine) = state
        .store
        .claim_pairing_by_code(authed.user.id, authed.device.id, &hash_pairing_code(&code))
        .await?;
    finish(
        state,
        authed,
        request.device_name.as_deref(),
        pairing,
        machine,
    )
    .await
}

/// Records the claimant's Noise key, then reconciles its account's links
/// (ADR-097), so a key registered (or replaced) at claim time reaches every
/// computer that admits account devices, not only the one being claimed.
async fn record_noise_key(state: &AppState, authed: &Authed, key: &[u8]) -> Result<()> {
    state
        .store
        .set_device_noise_key(authed.device.id, key)
        .await?;
    state.store.reconcile_account_links(authed.user.id).await?;
    Ok(())
}

/// Shared tail of both claims: name the device, audit and tell the daemon.
async fn finish(
    state: &AppState,
    authed: &Authed,
    device_name: Option<&str>,
    pairing: crate::store::PairingRow,
    machine: crate::store::MachineRow,
) -> Result<PairingClaimResponse> {
    let machine_id = machine.id;
    if let Some(name) = device_name {
        state
            .store
            .rename_device(authed.user.id, authed.device.id, name)
            .await?;
    }

    let mut summary = machine_summary(state, &machine).await?;
    // The claimant owns the machine, so the account vouches for the link
    // (ADR-097) once the machine's daemon admits such devices: a current
    // client then skips the code comparison. An older daemon keeps it.
    let vouched = state.store.machine_account_links(machine_id).await?;
    summary.account_trusted = vouched;
    let daemon_noise_public_key = daemon_noise_key(state, &machine).await?;

    state
        .store
        .audit(
            Some(authed.user.id),
            Some(authed.device.id),
            "device.paired",
            Some("machine"),
            Some(&machine_id.to_string()),
            serde_json::json!({
                "pairing_id": pairing.id.to_string(),
                "scopes": pairing.scopes,
            }),
        )
        .await
        .ok();

    // The daemon learns of the new link the one ordered way (ADR-097): a
    // list read after the claim committed, under the machine's lock.
    crate::api::publish_devices(
        &state.store,
        &state.relay,
        machine_id,
        crate::api::DeviceAudience::Daemon,
        None,
    )
    .await;

    Ok(PairingClaimResponse {
        pairing: pairing.to_wire(Utc::now()),
        machine: summary,
        daemon_noise_public_key,
    })
}

async fn daemon_noise_key(state: &AppState, machine: &crate::store::MachineRow) -> Result<String> {
    let daemon_device_id = machine.daemon_device_id.ok_or_else(|| {
        AppError::conflict(
            "machine_has_no_daemon",
            "the machine has no daemon to pair with",
        )
    })?;
    state
        .store
        .device(daemon_device_id)
        .await?
        .noise_static_public_key
        .as_deref()
        .map(b64)
        .ok_or_else(|| {
            AppError::conflict(
                "daemon_key_missing",
                "the daemon did not register a Noise static public key",
            )
        })
}

/// Builds the consistent machine representation used by every endpoint.
pub async fn machine_summary(
    state: &AppState,
    machine: &crate::store::MachineRow,
) -> Result<MachineSummary> {
    let hosts = state.store.hosts(machine.id).await?;
    let (last_seen, last_seen_at) = match machine.daemon_device_id {
        Some(device_id) => (
            state
                .store
                .device(device_id)
                .await
                .ok()
                .and_then(|device| device.last_seen),
            state.store.presence_last_seen(device_id).await?,
        ),
        None => (None, None),
    };
    let online_since = state.relay.machine_online_since(machine.id).await;
    Ok(MachineSummary {
        id: machine.id.to_string(),
        name: machine.name.clone(),
        online: online_since.is_some(),
        last_seen,
        last_seen_at,
        online_since,
        daemon_device_id: machine.daemon_device_id.map(|id| id.to_string()),
        hosts: hosts.iter().map(|host| host.to_wire()).collect(),
        addresses: state.store.addresses(machine.id).await?,
        account_trusted: false,
    })
}

#[cfg(test)]
mod tests {
    use super::ensure_this_relay;
    use crate::config::Config;

    fn config() -> Config {
        Config {
            public_base_url: "https://rein.example".to_string(),
            // Not normalised: the check must not depend on Config::normalise.
            public_base_url_aliases: vec!["https://h4rn.example/".to_string()],
            ..Config::default()
        }
    }

    #[test]
    fn a_pairing_for_the_base_url_or_an_alias_is_this_relay_s() {
        let config = config();
        ensure_this_relay(&config, "https://rein.example").unwrap();
        ensure_this_relay(&config, "https://rein.example/").unwrap();
        // A 1.x daemon still signed in on the relay's old domain.
        ensure_this_relay(&config, "https://h4rn.example").unwrap();
        ensure_this_relay(&config, "https://h4rn.example/").unwrap();
    }

    #[test]
    fn a_pairing_for_another_relay_is_refused() {
        let config = config();
        for url in [
            "https://other.example",
            "http://h4rn.example",
            "https://h4rn.example.evil.test",
            "https://rein.example/elsewhere",
            "",
        ] {
            let error = ensure_this_relay(&config, url).unwrap_err();
            assert_eq!(error.body().code, "pairing_wrong_relay", "{url}");
        }
    }
}
