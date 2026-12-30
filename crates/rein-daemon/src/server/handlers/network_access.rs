//! Network access and direct pairing requests.
//!
//! The daemon owns the listener, so these requests are the only supported way
//! to turn it on and open a pairing window. Turning it off drops the listener
//! without a restart; the persisted setting is what a headless `reind serve`
//! and the desktop both read.

use rein_protocol::{ClientRequest, DirectDevice, ProtoError, ProtoErrorCode, ResponseBody};
use rein_transport::keys::KEY_LEN;
use tokio::task::JoinHandle;

use crate::network_access::NetworkAccessSnapshot;
use crate::server::Connection;

/// How long a device that revoked itself keeps its sessions, so the answer
/// to its revoke reaches it before they end.
const SELF_REVOKE_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetNetworkAccess
            | ClientRequest::SetNetworkAccess { .. }
            | ClientRequest::CreateDirectPairing { .. }
            | ClientRequest::CancelDirectPairing
            | ClientRequest::ListDirectDevices
            | ClientRequest::RevokeDirectDevice { .. }
    )
}

/// Handles one network access or direct pairing request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GetNetworkAccess => Ok(snapshot(conn, conn.state.network.snapshot())),
        ClientRequest::SetNetworkAccess { enabled } => {
            let state = conn.state.network.set_enabled(enabled).await?;
            conn.audit(
                "network_access.changed",
                Some("setting"),
                Some("network_access"),
                serde_json::json!({
                    "enabled": state.enabled,
                    "listening": state.listening,
                    "port": state.port,
                }),
            );
            Ok(snapshot(conn, state))
        }
        ClientRequest::CreateDirectPairing { scopes, label } => {
            // A device hands out only what it holds itself (ADR-289).
            for scope in crate::direct_scopes(&scopes) {
                crate::remote::authorize_scope(&conn.state.devices, &conn.origin, scope)?;
            }
            let offer = conn.state.network.create_direct_pairing(scopes, label)?;
            // Never audit the URI: it carries the one-time secret.
            conn.audit(
                "pairing.direct_created",
                Some("device"),
                None,
                serde_json::json!({
                    "scopes": offer.scopes.iter().map(|scope| scope.as_str()).collect::<Vec<_>>(),
                    "expires_at": offer.expires_at,
                    "addresses": offer.addresses,
                }),
            );
            Ok(ResponseBody::DirectPairingOffer {
                uri: offer.uri,
                expires_at: offer.expires_at,
                addresses: offer.addresses,
                scopes: offer.scopes,
            })
        }
        ClientRequest::CancelDirectPairing => {
            conn.state.network.cancel_direct_pairing();
            conn.audit(
                "pairing.direct_cancelled",
                Some("device"),
                None,
                serde_json::json!({}),
            );
            Ok(ResponseBody::Ack)
        }
        ClientRequest::ListDirectDevices => Ok(direct_devices(conn)),
        ClientRequest::RevokeDirectDevice { key } => {
            let bytes: [u8; KEY_LEN] = hex::decode(key.trim())
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| {
                    ProtoError::new(
                        ProtoErrorCode::InvalidRequest,
                        "the device key is not a 32-byte hex key",
                        "Refresh the paired devices list and try again",
                    )
                })?;
            let before = conn.state.devices.grants_before([bytes]);
            let (removed, persisted) = conn.state.devices.remove_direct(&bytes);
            if !removed {
                return Err(ProtoError::new(
                    ProtoErrorCode::NotFound,
                    "no device paired directly with that key",
                    "Refresh the paired devices list; it may already be removed",
                ));
            }
            // Drop it from the transport allowlist and end its live sessions
            // even when the registry write failed: the removal is in memory.
            // A key also signed in through rein-connect keeps that grant: its
            // sessions stay when that grant allows everything they could do,
            // and restart with what is left otherwise.
            //
            // A device revoking itself (Remove on a computer added over SSH,
            // ADR-142) hears the answer that says the removal is saved
            // before its own sessions end, so a revocation that worked is
            // never reported as one that could not be confirmed. The
            // registry already refuses it everything meanwhile.
            if let Some(service) = &conn.state.secure {
                if conn.origin.device_key == Some(bytes) {
                    let service = std::sync::Arc::clone(service);
                    let devices = std::sync::Arc::clone(&conn.state.devices);
                    tokio::spawn(async move {
                        tokio::time::sleep(SELF_REVOKE_GRACE).await;
                        crate::remote::settle_grants(&service, &devices, before);
                    });
                } else {
                    crate::remote::settle_grants(service, &conn.state.devices, before);
                }
            }
            conn.audit(
                "pairing.direct_revoked",
                Some("device"),
                None,
                serde_json::json!({"key": hex::encode(bytes)}),
            );
            persisted.map_err(|error| {
                ProtoError::new(
                    ProtoErrorCode::Internal,
                    format!("the removal could not be saved: {error}"),
                    "Free disk space or fix the data directory before restarting. Rein will retry saving the removal.",
                )
            })?;
            Ok(direct_devices(conn))
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns this service's transient-event forwarder.
///
/// Network access changes are request/response only: there is no background
/// stream a client has to follow, so this connection has nothing to forward.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}

/// The directly paired devices, with whether each is connected now.
fn direct_devices(conn: &Connection) -> ResponseBody {
    let connected = conn
        .state
        .secure
        .as_ref()
        .map(|service| service.connected_devices())
        .unwrap_or_default();
    let devices = conn
        .state
        .devices
        .direct_devices()
        .into_iter()
        .map(|entry| {
            let is_connected = hex::decode(&entry.key)
                .ok()
                .is_some_and(|bytes| connected.iter().any(|key| key.as_slice() == bytes));
            DirectDevice {
                key: entry.key,
                scopes: entry.scopes,
                paired_at: entry.paired_at,
                connected: is_connected,
            }
        })
        .collect();
    ResponseBody::DirectDevices { devices }
}

fn snapshot(conn: &Connection, state: NetworkAccessSnapshot) -> ResponseBody {
    let warning = conn.state.devices.pairing_warning(&conn.origin);
    ResponseBody::NetworkAccess {
        enabled: state.enabled,
        listening: state.listening,
        port: state.port,
        addresses: state.addresses,
        error: match (state.error, warning) {
            (Some(bind), Some(pairing)) => Some(format!("{bind} {pairing}")),
            (bind, pairing) => bind.or(pairing),
        },
    }
}
