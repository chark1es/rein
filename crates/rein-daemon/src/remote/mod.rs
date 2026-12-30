//! Remote access glue: connect login, the authenticated relay connector,
//! pairing, Tailscale detection and the remote-action audit trail.
//!
//! Everything here is daemon-side. The UI remains a local client; these modules
//! make the same daemon reachable from another device over the rein transport
//! (ADR-009, ADR-010, ADR-018). The relay is a dumb, untrusted byte forwarder:
//! Noise authenticates both ends on every path.

pub mod audit;
pub mod connect;
pub mod credentials;
mod dial;
pub mod network;
pub mod pairing;
pub mod peer_relay;
pub mod peers;
pub mod registry;
pub mod relay;
pub mod sign_in;
pub mod tailnet;
pub mod tailscale;

use rein_transport::keys::KEY_LEN;

pub use audit::{AuditRecord, RemoteAudit};
pub use connect::{
    ConnectClient, ConnectStatusError, DeviceGrantSummary, GrantFailure, IdentityObserver,
    LoginOutcome, ProofKey, SessionChanged, SessionRefused,
};
pub use credentials::{Credentials, SessionIdentity};
pub use network::{advertised_addresses, local_ipv4};
pub use pairing::{DirectPairingFile, render_qr};
pub use peer_relay::PeerRelayConnector;
pub use registry::{
    Authorization, Clock, ConnectEntry, DeviceRegistry, DirectGrant, LINK_EXPIRY_SKEW, Provenance,
    Role,
};
pub use relay::{RelayDialer, apply_snapshot as apply_connect_snapshot, run_relay};
pub use sign_in::{ConnectSignIn, SignInRequest};
pub use tailscale::TailscaleMode;

/// What some keys could do before a registry change: each key with its
/// effective scopes, or `None` when it was not admitted. Taken with
/// [`DeviceRegistry::grants_before`] and handed to [`settle_grants`].
pub type GrantsBefore = Vec<([u8; KEY_LEN], Option<Vec<rein_protocol::PairScope>>)>;

/// Brings the transport in line with the registry after a change to `before`'s
/// keys: a grant added, dropped, narrowed, expired or left pending.
///
/// Scopes are read from the registry on every request, so a live session
/// already does exactly what the key may do now. What is left is the session
/// itself:
///
/// - a key nothing admits any more leaves the allowlist and its sessions end;
/// - a key whose remaining grants still allow everything it could do keeps
///   its sessions: a LAN pairing that covers the account link's scopes stays
///   up when the account signs out;
/// - a key that can now do less has its sessions ended and is admitted
///   again, so it reconnects with what is left;
/// - a key that is newly admitted is allowed.
pub fn settle_grants(
    service: &rein_transport::server::SecureService,
    devices: &DeviceRegistry,
    before: GrantsBefore,
) {
    for (key, before) in before {
        let after = devices.authorization(&key).map(|grant| grant.scopes);
        match (before, after) {
            (_, None) if devices.explicitly_removed(&key) => service.revoke(key),
            (_, None) => service.unpair(key),
            (None, Some(_)) => service.allow(key),
            (Some(before), Some(after)) => {
                if before.iter().all(|scope| after.contains(scope)) {
                    if !service.is_allowed(&key) {
                        service.allow(key);
                    }
                } else {
                    service.unpair(key);
                    service.allow(key);
                }
            }
        }
    }
}

/// How long the expiry timer sleeps at most. It re-reads the clock at least
/// this often, so a wall-clock jump (a laptop waking from sleep) is noticed
/// within it.
const EXPIRY_TICK: std::time::Duration = std::time::Duration::from_secs(60);

/// Drops the account grants that lapsed and settles their keys' sessions
/// (ADR-097): a key whose only grant lapsed leaves the transport and its
/// sessions end; one whose direct pairing still covers what it could do
/// keeps them. [`run_grant_expiry`] calls it when the earliest expiry comes.
pub fn expire_account_grants(
    service: &rein_transport::server::SecureService,
    devices: &DeviceRegistry,
) {
    let lapsed = devices.expire_grants();
    if lapsed.is_empty() {
        return;
    }
    tracing::info!(
        devices = lapsed.len(),
        "a signed-out device's account link lapsed; it can no longer reach this computer"
    );
    settle_grants(service, devices, lapsed);
}

/// Ends account grants when they lapse, for as long as the daemon runs.
///
/// Each request already checks a grant's expiry; this ends the live sessions
/// too, at the earliest expiry, without waiting for rein-connect (whose own
/// clean-up a self-hosted relay may run rarely or never). It wakes at that
/// time, when a new list moves it, and at least every [`EXPIRY_TICK`].
pub async fn run_grant_expiry(
    service: std::sync::Arc<rein_transport::server::SecureService>,
    devices: std::sync::Arc<DeviceRegistry>,
) {
    let mut retry =
        tokio::time::interval_at(tokio::time::Instant::now() + EXPIRY_TICK, EXPIRY_TICK);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let wait = devices.next_expiry().map_or(EXPIRY_TICK, |at| {
            (at - devices.now())
                .to_std()
                .unwrap_or_default()
                .min(EXPIRY_TICK)
                // A grant lapses only once the clock is past its time; at the
                // exact boundary a zero wait would spin until the clock moves.
                .max(std::time::Duration::from_millis(1))
        });
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = devices.expiry_changed().notified() => {}
            _ = retry.tick() => devices.retry_revocations(),
        }
        expire_account_grants(&service, &devices);
    }
}

/// Makes `devices` follow the session `client` holds (ADR-097).
///
/// The session the daemon starts with owns the connect grants it loaded.
/// From then on, the moment the client holds another session (a sign-in
/// committing, a `reind login` or `reind logout` picked up, a sign-out, a
/// session rein-connect refused), the previous session's devices leave the
/// registry and the transport, and their live sessions end. Direct pairings
/// stay, with their sessions.
pub fn follow_connect_owner(
    client: &ConnectClient,
    devices: &std::sync::Arc<DeviceRegistry>,
    service: Option<std::sync::Arc<rein_transport::server::SecureService>>,
) {
    if let Some(service) = &service {
        devices.restore_removals(service);
    }
    devices.init_connect_owner(client.credentials().map(|stored| stored.identity()));
    let devices = std::sync::Arc::clone(devices);
    client.observe_identity(std::sync::Arc::new(move |owner| {
        let before = devices.set_connect_owner(owner);
        // The peer list follows the session too (`run_peer_sync`).
        devices.topology().notify_one();
        if before.is_empty() {
            return;
        }
        tracing::info!(
            devices = before.len(),
            "this computer's rein-connect session changed; the previous account's devices can no longer reach it"
        );
        if let Some(service) = &service {
            settle_grants(service, &devices, before);
        }
    }));
}

/// Which physical path a daemon session arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginPath {
    /// The loopback `/ws` endpoint, authenticated by the local access token.
    Local,
    /// A Noise session dialled directly (LAN or tailnet) or through the relay.
    Secure,
    /// A Noise session whose outer frames arrived through rein-connect.
    Relay,
}

impl OriginPath {
    /// Stable spelling used in the audit log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Secure => "secure",
            Self::Relay => "relay",
        }
    }
}

/// Who opened a daemon session.
///
/// A local session is the user at the machine; a remote session is identified
/// by its authenticated Noise static key and, when the relay told us, by the
/// connect device id. This is what the audit trail records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOrigin {
    /// Physical path.
    pub path: OriginPath,
    /// Connect device id, when known.
    pub device_id: Option<String>,
    /// Authenticated device X25519 static key, when remote.
    pub device_key: Option<[u8; KEY_LEN]>,
    /// Whether what the client sends is private to this daemon: a Noise
    /// session, or this computer's own loopback socket authenticated with the
    /// local token. Secret values are taken only on such a channel (ADR-151).
    pub private_channel: bool,
}

impl SessionOrigin {
    /// A loopback session whose channel nothing vouches for.
    pub fn local() -> Self {
        Self {
            path: OriginPath::Local,
            device_id: None,
            device_key: None,
            private_channel: false,
        }
    }

    /// The loopback WebSocket of this computer, after the local token was
    /// checked on a loopback peer: the desktop app's own connection.
    pub fn local_authenticated() -> Self {
        Self {
            private_channel: true,
            ..Self::local()
        }
    }

    /// A direct Noise session.
    pub fn secure(device_key: [u8; KEY_LEN]) -> Self {
        Self {
            path: OriginPath::Secure,
            device_id: None,
            device_key: Some(device_key),
            private_channel: true,
        }
    }

    /// A relayed Noise session; the relay supplies the device id.
    pub fn relay(device_id: Option<String>, device_key: Option<[u8; KEY_LEN]>) -> Self {
        Self {
            path: OriginPath::Relay,
            device_id,
            device_key,
            private_channel: true,
        }
    }

    /// Whether this session came from another device.
    pub fn is_remote(&self) -> bool {
        self.path != OriginPath::Local
    }

    /// A short label for logs and audit entries.
    pub fn label(&self) -> String {
        match (&self.device_id, &self.device_key) {
            (Some(id), _) => format!("{}:{}", self.path.as_str(), id),
            (None, Some(key)) => format!("{}:{}", self.path.as_str(), hex::encode(key)),
            (None, None) => self.path.as_str().to_owned(),
        }
    }
}

/// Shared remote state: the connect client, the audit trail and the device map.
pub struct RemoteState {
    /// Authenticated connect session and API client.
    pub client: std::sync::Arc<ConnectClient>,
    /// Local-first audit trail mirrored to connect.
    pub audit: std::sync::Arc<RemoteAudit>,
    /// Paired devices learned from the relay snapshot and events.
    pub devices: std::sync::Arc<DeviceRegistry>,
}

impl RemoteState {
    /// Loads the connect session, if the daemon is signed in.
    pub fn open(
        data_dir: impl Into<std::path::PathBuf>,
        identity: rein_transport::keys::DeviceIdentity,
        proof_key: ProofKey,
        devices: std::sync::Arc<DeviceRegistry>,
    ) -> anyhow::Result<Option<std::sync::Arc<Self>>> {
        let data_dir = data_dir.into();
        let client =
            std::sync::Arc::new(ConnectClient::new(data_dir.clone(), identity, proof_key)?);
        Ok(Self::with_client(data_dir, client, devices))
    }

    /// Wraps an existing connect client, if it is signed in.
    pub fn with_client(
        data_dir: impl Into<std::path::PathBuf>,
        client: std::sync::Arc<ConnectClient>,
        devices: std::sync::Arc<DeviceRegistry>,
    ) -> Option<std::sync::Arc<Self>> {
        let data_dir = data_dir.into();
        if !client.is_logged_in() {
            return None;
        }
        let audit = std::sync::Arc::new(RemoteAudit::new(
            data_dir,
            std::sync::Arc::clone(&client),
            std::sync::Arc::clone(&devices),
        ));
        Some(std::sync::Arc::new(Self {
            client,
            audit,
            devices,
        }))
    }
}

/// Checks that the device behind `origin` may send `request`.
///
/// See [`authorize_scope`].
pub fn authorize_scopes(
    devices: &DeviceRegistry,
    origin: &SessionOrigin,
    request: &rein_protocol::ClientRequest,
) -> Result<(), rein_protocol::ProtoError> {
    use rein_protocol::ClientRequest::*;
    // A `once` copy is checked as the request it wraps (ADR-210).
    if let Once { request, .. } = request {
        return authorize_scopes(devices, origin, request);
    }
    authorize_scope(devices, origin, request.required_scope())?;
    if matches!(
        request,
        ListDamagedThreads | ExportDamagedThread { .. } | RetryDamagedThread { .. }
    ) && !may_recover_threads(devices, origin)
    {
        return Err(rein_protocol::ProtoError::new(
            rein_protocol::ProtoErrorCode::Forbidden,
            "Thread recovery requires full access to this computer.",
            "Use the desktop app or a fully authorised device.",
        ));
    }
    if matches!(
        request,
        ThreadMoveOptions { .. }
            | MoveThreadToComputer { .. }
            | CancelThreadMove { .. }
            | SetThreadMovesEnabled { .. }
    ) && !account_or_admin(devices, origin)
    {
        return Err(rein_protocol::ProtoError::new(
            rein_protocol::ProtoErrorCode::Forbidden,
            "moving threads needs an app signed in to this computer's account",
            "Sign in to the same account on both computers",
        ));
    }
    Ok(())
}

pub(crate) fn may_recover_threads(devices: &DeviceRegistry, origin: &SessionOrigin) -> bool {
    !origin.is_remote()
        || origin
            .device_key
            .and_then(|key| devices.authorization(&key))
            .is_some_and(|auth| {
                auth.role == Role::Client
                    && rein_protocol::PairScope::ALL
                        .iter()
                        .all(|scope| auth.scopes.contains(scope))
            })
}

pub(crate) fn account_or_admin(devices: &DeviceRegistry, origin: &SessionOrigin) -> bool {
    !origin.is_remote()
        || origin
            .device_key
            .and_then(|key| devices.authorization(&key))
            .is_some_and(|auth| {
                auth.role == Role::Client
                    && (auth.account || auth.scopes.contains(&rein_protocol::PairScope::Admin))
            })
}

/// Who may rename this computer (ADR-141): a loopback client, or a device
/// holding `admin` or admitted through the account, the rule rein-connect's
/// rename route follows (an app of the account, never just any device paired
/// with `approve`). The scope gate has already let the request in.
pub fn authorize_computer_rename(
    devices: &DeviceRegistry,
    origin: &SessionOrigin,
) -> Result<(), rein_protocol::ProtoError> {
    use rein_protocol::{ProtoError, ProtoErrorCode};
    if account_or_admin(devices, origin) {
        return Ok(());
    }
    Err(ProtoError::new(
        ProtoErrorCode::Forbidden,
        "renaming this computer needs the `admin` permission or an app signed in to its account",
        "Rename it from an app signed in to the same account, or pair this device with `admin`",
    ))
}

/// Scope gate shared by text requests, binary frames and their tests.
///
/// Only a loopback session passes unconditionally. A remote session is
/// identified by the Noise key its handshake authenticated; a relay-supplied
/// device id is never consulted. A key without a registry entry, or one that is
/// a peer daemon rather than a client device, is denied: authorisation that is
/// missing is never assumed.
pub fn authorize_scope(
    devices: &DeviceRegistry,
    origin: &SessionOrigin,
    needed: rein_protocol::PairScope,
) -> Result<(), rein_protocol::ProtoError> {
    use rein_protocol::{ProtoError, ProtoErrorCode};
    if !origin.is_remote() {
        return Ok(());
    }
    let Some(key) = origin.device_key else {
        return Err(ProtoError::new(
            ProtoErrorCode::Forbidden,
            "this session has no authenticated device key",
            "Pair the device again",
        ));
    };
    let Some(scopes) = devices.scopes_for_key(&key) else {
        return Err(ProtoError::new(
            ProtoErrorCode::Forbidden,
            "this device has no recorded authorisation on this daemon",
            "Pair the device again; a pairing must record what the device may do",
        ));
    };
    if scopes.contains(&needed) {
        return Ok(());
    }
    Err(ProtoError::new(
        ProtoErrorCode::Forbidden,
        format!(
            "this device was paired without the `{}` permission",
            needed.as_str()
        ),
        "Remove the device in Settings → Devices, then pair it again with that permission",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{ApprovalDecision, ClientRequest, PairScope, ProtoErrorCode, ThreadId};

    fn approve() -> ClientRequest {
        ClientRequest::RespondApproval {
            thread_id: ThreadId::new("t1"),
            approval_id: "a1".into(),
            decision: ApprovalDecision::Approve,
            option_id: None,
        }
    }

    #[test]
    fn a_view_only_device_cannot_approve_but_can_read() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped("phone", [1u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        let origin = SessionOrigin::secure([1u8; KEY_LEN]);
        let denied = authorize_scopes(&devices, &origin, &approve()).unwrap_err();
        assert_eq!(denied.code, ProtoErrorCode::Forbidden);
        assert!(denied.message.contains("approve"), "{}", denied.message);
        assert!(authorize_scopes(&devices, &origin, &ClientRequest::ListHosts).is_ok());
    }

    #[test]
    fn thread_moves_are_unavailable_to_a_scoped_pairing() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped(
                "shared",
                [1u8; KEY_LEN],
                vec![PairScope::View, PairScope::Approve, PairScope::Files],
            )
            .unwrap();
        let request = ClientRequest::ThreadMoveOptions {
            thread_id: ThreadId::new("t1"),
        };
        assert!(
            authorize_scopes(&devices, &SessionOrigin::secure([1u8; KEY_LEN]), &request).is_err()
        );
        assert!(authorize_scopes(&devices, &SessionOrigin::local(), &request).is_ok());
    }

    #[test]
    fn a_partial_admin_cannot_inspect_or_retry_damaged_threads() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped(
                "phone",
                [1u8; KEY_LEN],
                vec![PairScope::View, PairScope::Admin],
            )
            .unwrap();
        devices
            .insert_scoped("desk", [2u8; KEY_LEN], PairScope::ALL.to_vec())
            .unwrap();
        for ask in [
            ClientRequest::ListDamagedThreads,
            ClientRequest::ExportDamagedThread {
                thread_id: ThreadId::new("th"),
                after_seq: None,
            },
            ClientRequest::RetryDamagedThread {
                thread_id: ThreadId::new("th"),
            },
        ] {
            assert!(
                authorize_scopes(&devices, &SessionOrigin::secure([1; KEY_LEN]), &ask).is_err()
            );
            assert!(authorize_scopes(&devices, &SessionOrigin::secure([2; KEY_LEN]), &ask).is_ok());
            assert!(
                authorize_scopes(&devices, &SessionOrigin::local_authenticated(), &ask).is_ok()
            );
        }
    }

    #[test]
    fn only_an_admin_device_merges_usage_models() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped("phone", [1u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices
            .insert_scoped("desk", [2u8; KEY_LEN], PairScope::ALL.to_vec())
            .expect("persist");
        let merge = ClientRequest::SetUsageModelMerges {
            changes: std::collections::BTreeMap::from([("a".to_owned(), Some("b".to_owned()))]),
            seen_rows: None,
        };
        let viewer = SessionOrigin::secure([1u8; KEY_LEN]);
        let denied = authorize_scopes(&devices, &viewer, &merge).unwrap_err();
        assert_eq!(denied.code, ProtoErrorCode::Forbidden);
        assert!(denied.message.contains("admin"), "{}", denied.message);
        let admin = SessionOrigin::secure([2u8; KEY_LEN]);
        assert!(authorize_scopes(&devices, &admin, &merge).is_ok());
    }

    /// Renaming the computer follows rein-connect's rule (ADR-141): an app
    /// of the account or a device with `admin` (with or without `approve`),
    /// never a device that holds only the default `view` and `approve` a
    /// pairing gives.
    #[test]
    fn only_admin_or_the_account_may_rename_the_computer() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped(
                "paired",
                [1u8; KEY_LEN],
                vec![PairScope::View, PairScope::Approve],
            )
            .expect("persist");
        devices
            .insert_scoped(
                "admin",
                [2u8; KEY_LEN],
                vec![PairScope::View, PairScope::Admin],
            )
            .expect("persist");
        devices
            .insert_account(
                "account-phone",
                [3u8; KEY_LEN],
                vec![PairScope::View, PairScope::Approve],
                None,
            )
            .expect("persist");
        let rename = ClientRequest::SetComputerName {
            name: Some("Studio".into()),
        };
        let paired = SessionOrigin::secure([1u8; KEY_LEN]);
        // `view` lets the request in at both gates, so `admin` alone (no
        // `approve`) renames; `view` + `approve` alone is refused.
        assert_eq!(rename.required_scope(), PairScope::View);
        for origin in [
            &paired,
            &SessionOrigin::secure([2u8; KEY_LEN]),
            &SessionOrigin::secure([3u8; KEY_LEN]),
        ] {
            assert!(authorize_scopes(&devices, origin, &rename).is_ok());
        }
        assert_eq!(
            authorize_computer_rename(&devices, &paired)
                .unwrap_err()
                .code,
            ProtoErrorCode::Forbidden
        );
        for allowed in [
            SessionOrigin::local(),
            SessionOrigin::secure([2u8; KEY_LEN]),
            SessionOrigin::secure([3u8; KEY_LEN]),
        ] {
            assert!(authorize_computer_rename(&devices, &allowed).is_ok());
        }
        let unknown = SessionOrigin::secure([9u8; KEY_LEN]);
        assert!(authorize_computer_rename(&devices, &unknown).is_err());
    }

    #[test]
    fn granted_scopes_pass_and_others_stay_blocked() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped(
                "phone",
                [1u8; KEY_LEN],
                vec![PairScope::View, PairScope::Approve],
            )
            .expect("persist");
        let origin = SessionOrigin::secure([1u8; KEY_LEN]);
        assert!(authorize_scopes(&devices, &origin, &approve()).is_ok());
        let terminal = ClientRequest::TerminalList { thread_id: None };
        assert_eq!(
            authorize_scopes(&devices, &origin, &terminal)
                .unwrap_err()
                .code,
            ProtoErrorCode::Forbidden
        );
    }

    #[test]
    fn a_key_without_a_registry_entry_is_denied() {
        // Previously a failed lookup granted unrestricted access.
        let devices = DeviceRegistry::in_memory();
        assert!(authorize_scopes(&devices, &SessionOrigin::local(), &approve()).is_ok());
        let unknown = SessionOrigin::secure([9u8; KEY_LEN]);
        assert_eq!(
            authorize_scopes(&devices, &unknown, &ClientRequest::ListHosts)
                .unwrap_err()
                .code,
            ProtoErrorCode::Forbidden
        );
        // A remote session that somehow lacks a key is denied too.
        let keyless = SessionOrigin::relay(Some("phone".into()), None);
        assert!(authorize_scopes(&devices, &keyless, &ClientRequest::ListHosts).is_err());
    }

    #[test]
    fn a_relay_claimed_device_id_cannot_borrow_another_devices_scopes() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped("admin", [1u8; KEY_LEN], PairScope::ALL.to_vec())
            .expect("persist");
        devices
            .insert_scoped("viewer", [2u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        // The viewer's handshake key, but the relay claims the admin's id.
        let origin = SessionOrigin::relay(Some("admin".into()), Some([2u8; KEY_LEN]));
        assert!(authorize_scopes(&devices, &origin, &approve()).is_err());
    }

    #[test]
    fn a_peer_daemon_key_is_not_a_client_device() {
        let devices = DeviceRegistry::in_memory();
        devices
            .register_host(rein_protocol::HostId::new("b"), [4u8; KEY_LEN], None)
            .expect("persist");
        let origin = SessionOrigin::secure([4u8; KEY_LEN]);
        assert!(authorize_scopes(&devices, &origin, &ClientRequest::ListHosts).is_err());
    }

    #[test]
    fn a_direct_pairing_carries_the_armed_scopes() {
        let devices = DeviceRegistry::in_memory();
        devices.arm_direct(vec![PairScope::View]);
        devices.complete_direct([5u8; KEY_LEN]).expect("persist");
        let origin = SessionOrigin::secure([5u8; KEY_LEN]);
        assert!(authorize_scopes(&devices, &origin, &approve()).is_err());
        assert!(authorize_scopes(&devices, &origin, &ClientRequest::ListHosts).is_ok());
        let auth = devices.authorization(&[5u8; KEY_LEN]).unwrap();
        assert_eq!(auth.provenance, Provenance::Direct);
    }

    #[test]
    fn an_unarmed_direct_pairing_gets_the_safe_default() {
        // An operator PSK with nothing armed grants read and reply, never the
        // full set: widening needs an explicit arm.
        let devices = DeviceRegistry::in_memory();
        devices.complete_direct([5u8; KEY_LEN]).expect("persist");
        let origin = SessionOrigin::secure([5u8; KEY_LEN]);
        let devices_scopes = devices.scopes_for_key(&[5u8; KEY_LEN]).unwrap();
        assert_eq!(
            devices_scopes,
            vec![PairScope::View, PairScope::Approve],
            "an unarmed direct pairing must not grant terminal, files or admin"
        );
        assert!(authorize_scopes(&devices, &origin, &approve()).is_ok());
        assert!(
            authorize_scopes(
                &devices,
                &origin,
                &ClientRequest::TerminalList { thread_id: None }
            )
            .is_err()
        );
    }

    #[test]
    fn cleared_direct_scopes_do_not_leak_into_the_next_pairing() {
        // `pending_direct` must not outlive its secret: if the window closes,
        // the next arm-less pairing gets the safe default, not the stale set.
        let devices = DeviceRegistry::in_memory();
        devices.arm_direct(PairScope::ALL.to_vec());
        devices.clear_direct();
        devices.complete_direct([6u8; KEY_LEN]).expect("persist");
        assert_eq!(
            devices.scopes_for_key(&[6u8; KEY_LEN]),
            Some(vec![PairScope::View, PairScope::Approve])
        );
    }

    #[test]
    fn re_pairing_replaces_scopes() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped("d", [3u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        let origin = SessionOrigin::secure([3u8; KEY_LEN]);
        assert!(authorize_scopes(&devices, &origin, &approve()).is_err());
        devices
            .insert_scoped(
                "d",
                [3u8; KEY_LEN],
                vec![PairScope::View, PairScope::Approve],
            )
            .expect("persist");
        assert!(authorize_scopes(&devices, &origin, &approve()).is_ok());
    }

    #[test]
    fn the_registry_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let devices = DeviceRegistry::open(&path);
        devices
            .insert_scoped("phone", [1u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices.arm_direct(vec![PairScope::View, PairScope::Files]);
        devices.complete_direct([2u8; KEY_LEN]).expect("persist");
        drop(devices);
        let reopened = DeviceRegistry::open(&path);
        // H2: connect entries load unverified until their authoritative source
        // reports them, so a revocation made while the daemon was offline is
        // not undone by a restart.
        assert_eq!(reopened.scopes_for_key(&[1u8; KEY_LEN]), None);
        assert!(!reopened.is_admitted(&[1u8; KEY_LEN]));
        assert_eq!(reopened.key_for_device("phone"), Some([1u8; KEY_LEN]));
        // A direct pairing does not depend on connect.
        assert_eq!(
            reopened.scopes_for_key(&[2u8; KEY_LEN]),
            Some(vec![PairScope::View, PairScope::Files])
        );
    }

    #[test]
    fn a_corrupt_registry_denies_everyone_instead_of_opening_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        std::fs::write(&path, b"not a registry").unwrap();
        let devices = DeviceRegistry::open(&path);
        assert!(devices.is_empty());
    }

    #[test]
    fn a_connect_snapshot_is_authoritative_for_connect_devices_only() {
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_scoped("old", [1u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices
            .insert_scoped("kept", [2u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices
            .insert_direct([3u8; KEY_LEN], PairScope::ALL.to_vec())
            .expect("persist");
        devices
            .register_host(rein_protocol::HostId::new("b"), [4u8; KEY_LEN], None)
            .expect("persist");
        let (removed, persisted) = devices.reconcile_connect(&[ConnectEntry {
            device_id: "kept".into(),
            key: [2u8; KEY_LEN],
            scopes: vec![PairScope::View, PairScope::Approve],
            account_trusted: false,
            expires_at: None,
        }]);
        persisted.expect("persist");
        assert_eq!(removed, vec![[1u8; KEY_LEN]]);
        assert!(devices.authorization(&[1u8; KEY_LEN]).is_none());
        assert_eq!(
            devices.scopes_for_key(&[2u8; KEY_LEN]),
            Some(vec![PairScope::View, PairScope::Approve])
        );
        assert!(devices.authorization(&[3u8; KEY_LEN]).is_some());
        assert!(devices.authorization(&[4u8; KEY_LEN]).is_some());
    }

    #[test]
    fn origins_are_labelled_unambiguously() {
        assert!(!SessionOrigin::local().is_remote());
        let secure = SessionOrigin::secure([7u8; KEY_LEN]);
        assert!(secure.is_remote());
        assert!(secure.label().starts_with("secure:"));
        let relay = SessionOrigin::relay(Some("device-1".into()), None);
        assert_eq!(relay.label(), "relay:device-1");
    }

    /// A clock the test moves by hand, starting now.
    fn held_clock(
        devices: &DeviceRegistry,
    ) -> (
        chrono::DateTime<chrono::Utc>,
        std::sync::Arc<std::sync::atomic::AtomicI64>,
    ) {
        let start = chrono::Utc::now();
        let offset = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
        devices.set_clock(std::sync::Arc::new({
            let offset = std::sync::Arc::clone(&offset);
            move || {
                start + chrono::TimeDelta::seconds(offset.load(std::sync::atomic::Ordering::SeqCst))
            }
        }));
        (start, offset)
    }

    fn account_entry(
        id: &str,
        key: [u8; KEY_LEN],
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> ConnectEntry {
        ConnectEntry {
            device_id: id.into(),
            key,
            scopes: PairScope::DEFAULT.to_vec(),
            account_trusted: true,
            expires_at,
        }
    }

    fn may(devices: &DeviceRegistry, key: [u8; KEY_LEN], scope: PairScope) -> bool {
        authorize_scope(devices, &SessionOrigin::secure(key), scope).is_ok()
    }

    /// An account link lapses on the daemon's own clock, whatever rein-connect
    /// does: requests are refused the moment it lapses, and the timer drops
    /// the key and ends its sessions at the earliest expiry. A direct pairing
    /// on the same key stays.
    #[tokio::test(start_paused = true)]
    async fn an_account_grant_lapses_on_the_daemons_clock() {
        use std::sync::atomic::Ordering;
        let service = std::sync::Arc::new(rein_transport::server::SecureService::new(
            rein_transport::server::SecureOptions::new(
                rein_transport::keys::DeviceIdentity::generate().unwrap(),
            ),
        ));
        let devices = std::sync::Arc::new(DeviceRegistry::in_memory());
        let (start, offset) = held_clock(&devices);
        let phone = [31u8; KEY_LEN];
        let both = [32u8; KEY_LEN];
        devices
            .insert_direct(both, vec![PairScope::View])
            .expect("persist");
        let expires = start + chrono::TimeDelta::minutes(10);
        let (_, persisted) = devices.reconcile_connect(&[
            account_entry("phone", phone, Some(expires)),
            account_entry("both", both, Some(expires)),
        ]);
        persisted.expect("persist");
        service.allow(phone);
        service.allow(both);
        assert_eq!(devices.next_expiry(), Some(expires + LINK_EXPIRY_SKEW));
        let timer = tokio::spawn(run_grant_expiry(
            std::sync::Arc::clone(&service),
            std::sync::Arc::clone(&devices),
        ));
        tokio::task::yield_now().await;
        assert!(may(&devices, phone, PairScope::Terminal));

        // Within the skew allowance it still holds.
        offset.store(10 * 60 + 59, Ordering::SeqCst);
        assert!(may(&devices, phone, PairScope::Terminal));

        // Past it, the very next request is refused, before any timer runs.
        offset.store(11 * 60 + 1, Ordering::SeqCst);
        assert!(!may(&devices, phone, PairScope::View));
        assert!(may(&devices, both, PairScope::View), "the direct pairing");
        assert!(!may(&devices, both, PairScope::Terminal));

        // The timer wakes within its tick and drops the lapsed grants.
        tokio::time::sleep(EXPIRY_TICK + std::time::Duration::from_secs(1)).await;
        assert!(devices.authorization(&phone).is_none());
        assert!(!service.is_allowed(&phone), "its sessions ended");
        assert!(
            !service.is_revoked(&phone),
            "an expired link is not a removal"
        );
        assert!(service.is_allowed(&both), "the direct pairing admits it");
        assert_eq!(devices.scopes_for_key(&both), Some(vec![PairScope::View]));
        assert_eq!(devices.direct_devices().len(), 1);
        assert_eq!(devices.next_expiry(), None);
        timer.abort();
    }

    /// A list from rein-connect that renews the expiry (a session rotated)
    /// keeps the link, and wakes the timer early when it brings the expiry
    /// closer. An older relay sends no expiry: its links never lapse here.
    #[tokio::test(start_paused = true)]
    async fn a_renewed_expiry_keeps_the_link_and_an_older_relay_never_lapses() {
        use std::sync::atomic::Ordering;
        let service = std::sync::Arc::new(rein_transport::server::SecureService::new(
            rein_transport::server::SecureOptions::new(
                rein_transport::keys::DeviceIdentity::generate().unwrap(),
            ),
        ));
        let devices = std::sync::Arc::new(DeviceRegistry::in_memory());
        let (start, offset) = held_clock(&devices);
        let phone = [33u8; KEY_LEN];
        let older = [34u8; KEY_LEN];
        let list = |expires| {
            devices
                .reconcile_connect(&[
                    account_entry("phone", phone, Some(expires)),
                    account_entry("older", older, None),
                ])
                .1
                .expect("persist");
            service.allow(phone);
            service.allow(older);
        };
        list(start + chrono::TimeDelta::days(30));
        let timer = tokio::spawn(run_grant_expiry(
            std::sync::Arc::clone(&service),
            std::sync::Arc::clone(&devices),
        ));

        // Renewed before it lapses: still in effect afterwards.
        offset.store(29 * 24 * 3600, Ordering::SeqCst);
        list(start + chrono::TimeDelta::days(60));
        offset.store(31 * 24 * 3600, Ordering::SeqCst);
        tokio::time::sleep(EXPIRY_TICK * 2).await;
        assert!(may(&devices, phone, PairScope::Terminal));
        assert!(service.is_allowed(&phone));

        // A list that brings the expiry to just past now wakes the timer
        // without waiting for its tick.
        let now = start + chrono::TimeDelta::seconds(offset.load(Ordering::SeqCst));
        list(now - LINK_EXPIRY_SKEW - chrono::TimeDelta::seconds(1));
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        assert!(!service.is_allowed(&phone));
        assert!(devices.authorization(&phone).is_none());

        // The older relay's link: years later, still in effect.
        offset.store(5 * 365 * 24 * 3600, Ordering::SeqCst);
        tokio::time::sleep(EXPIRY_TICK * 2).await;
        assert!(may(&devices, older, PairScope::Terminal));
        assert!(service.is_allowed(&older));
        timer.abort();
    }
}
