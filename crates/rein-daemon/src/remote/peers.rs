//! Sibling daemons of the signed-in account, from rein-connect.
//!
//! The MCP sharing target needs three facts about each other daemon: which
//! host id a share names, its pinned Noise key and where to dial it. connect
//! already holds all three (the account's devices, machines, hosts and the
//! advertised addresses). The refresh is triggered by relay events (snapshot,
//! presence, pairing, revocation) rather than a timer.
//!
//! The same machine list carries each host's account-wide switch (ADR-057).
//! A machine whose main host is switched off is not a peer, a switched-off
//! daemon has no peers, and this daemon's own switches are handed to its host
//! inventory. Connect pushes a presence event when a switch changes, which
//! wakes this loop.

use std::sync::Arc;

use rein_protocol::{ConnectDeviceKind, HostId, MachineSummary};
use rein_transport::keys::KEY_LEN;

use super::{ConnectClient, DeviceRegistry};
use crate::computer_name::ComputerNames;
use crate::hosts::{HostInventory, host_id_for};
use crate::mcp_peers::{Peer, PeerDirectory};

/// How long a failed read waits before the first retry, and at most.
const RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(5);
const RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(300);

/// Rebuilds the connect-sourced peers whenever the relay signals a change.
///
/// The list belongs to the session it was read with. After a sign-out, or a
/// sign-in to another account that cannot be read yet, the old computers are
/// forgotten rather than kept until a read succeeds. A read that fails while
/// the session stands keeps the list and is tried again: it may be the one
/// that says a computer was removed.
pub async fn run_peer_sync(
    client: Arc<ConnectClient>,
    peers: Arc<PeerDirectory>,
    devices: Arc<DeviceRegistry>,
    hosts: Arc<HostInventory>,
    names: Arc<ComputerNames>,
) {
    // `notify_one` stores a permit, so the first pass runs immediately.
    devices.topology().notify_one();
    let mut retry: Option<std::time::Duration> = None;
    loop {
        match retry {
            Some(wait) => {
                let _ = tokio::time::timeout(wait, devices.topology().notified()).await;
            }
            None => devices.topology().notified().await,
        }
        let owner = devices.with_connect_owner(|current| {
            peers.discard_stale_connect(current);
            current.cloned()
        });
        let Some(owner) = owner else {
            retry = None;
            continue;
        };
        // Taken before asking, so a read cannot undo a later rename (ADR-141).
        let names_at = names.generation();
        match client.peer_machines().await {
            Ok(listing) => {
                let applied = peers.replace_connect(&devices, &owner, || {
                    apply_listing(listing, Some(&owner.machine_id), &hosts, &names, names_at)
                });
                retry = (!applied).then_some(RETRY_FIRST);
            }
            Err(error) => {
                tracing::debug!(%error, "could not refresh peer daemons from connect");
                retry =
                    Some(retry.map_or(RETRY_FIRST, |last| last.saturating_mul(2).min(RETRY_MAX)));
            }
        }
    }
}

#[cfg(test)]
pub(crate) async fn refresh(
    client: &ConnectClient,
    hosts: &HostInventory,
    names: &ComputerNames,
) -> anyhow::Result<Vec<Peer>> {
    let names_at = names.generation();
    let listing = client.peer_machines().await?;
    Ok(apply_listing(
        listing,
        client.machine_id().as_deref(),
        hosts,
        names,
        names_at,
    ))
}

fn apply_listing(
    (machines, keys): (Vec<MachineSummary>, PeerKeys),
    own: Option<&str>,
    hosts: &HostInventory,
    names: &ComputerNames,
    names_at: u64,
) -> Vec<Peer> {
    if let Some(mine) = own.and_then(|own| machines.iter().find(|machine| machine.id == own)) {
        if hosts.apply_switches(&mine.hosts) {
            tracing::info!("host switches changed in connect");
        }
        // The relay connected or the account's machines changed: a rename
        // made through rein-connect while this computer was away is taken
        // now, and one made here is pushed (ADR-141).
        names.relay_name_read(&mine.name, names_at);
    }
    peers_with_keys(&keys, &machines, own)
}

/// Machine id to approved daemon device id and pinned public key.
pub(super) type PeerKeys = std::collections::HashMap<String, (String, String)>;

pub(super) fn legacy_keys(me: &rein_protocol::ConnectMeResponse) -> PeerKeys {
    me.devices
        .iter()
        .filter(|device| {
            device.kind == ConnectDeviceKind::Daemon
                && device.revoked_at.is_none()
                && !me.pending_approval.contains(&device.id)
        })
        .filter_map(|device| {
            Some((
                device.machine_id.clone()?,
                (device.id.clone(), device.noise_static_public_key.clone()?),
            ))
        })
        .collect()
}

/// Maps connect's device and machine lists onto the peer directory.
///
/// The peer daemon's connect device id is carried into [`Peer::device_id`] so
/// `McpSharePolicy::allowed_devices` compares the id the owner recorded for
/// that daemon, never a caller-supplied claim. The `relay:` marker is split
/// out of the address list: the daemon opens relay sessions through its own
/// authenticated socket, so it needs the connect base URL, not a `ws://`
/// candidate.
fn peers_with_keys(
    keys: &PeerKeys,
    machines: &[rein_protocol::MachineSummary],
    own: Option<&str>,
) -> Vec<Peer> {
    // A switched-off daemon shares with no one and uses no one's shares; the
    // relay refuses its peer sessions too.
    if own
        .and_then(|own| machines.iter().find(|machine| machine.id == own))
        .is_some_and(|machine| !machine.main_host_enabled())
    {
        return Vec::new();
    }
    let mut peers = Vec::new();
    for machine in machines {
        if own == Some(machine.id.as_str()) || !machine.main_host_enabled() {
            continue;
        }
        let Some((device, encoded)) = keys.get(&machine.id) else {
            continue;
        };
        if machine
            .daemon_device_id
            .as_ref()
            .is_some_and(|id| id != device)
        {
            // A replacement between the two legacy reads.
            continue;
        }
        let Some(key) = decode_key(encoded) else {
            continue;
        };
        let relay = machine
            .addresses
            .iter()
            .find_map(|address| address.strip_prefix("relay:").map(str::to_owned));
        peers.push(Peer {
            host: primary_host(machine),
            name: machine.name.clone(),
            noise_public: key,
            endpoints: machine
                .addresses
                .iter()
                .filter(|address| !address.starts_with("relay:"))
                .cloned()
                .collect(),
            machine_id: Some(machine.id.clone()),
            relay,
            device_id: Some(device.clone()),
            online: machine.online,
        });
    }
    peers
}

/// The host id of the daemon's own host: connect lists it first.
fn primary_host(machine: &MachineSummary) -> HostId {
    match machine.hosts.first() {
        Some(host) => host_id_for(&host.name, host.distro.as_deref()),
        None => host_id_for(&machine.name, None),
    }
}

fn decode_key(value: &str) -> Option<[u8; KEY_LEN]> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value.trim())
        .ok()?;
    bytes.as_slice().try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use rein_protocol::{ConnectDevice, ConnectMeResponse, ConnectUser};

    fn peers_from(
        me: &ConnectMeResponse,
        machines: &[MachineSummary],
        own: Option<&str>,
    ) -> Vec<Peer> {
        peers_with_keys(&legacy_keys(me), machines, own)
    }

    fn device(
        id: &str,
        kind: ConnectDeviceKind,
        machine: &str,
        key: [u8; KEY_LEN],
        revoked: bool,
    ) -> ConnectDevice {
        ConnectDevice {
            id: id.into(),
            kind,
            name: id.into(),
            machine_id: Some(machine.into()),
            proof_public_key: "proof".into(),
            noise_static_public_key: Some(
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key),
            ),
            platform: None,
            created_at: chrono::Utc::now(),
            last_seen: None,
            revoked_at: revoked.then(chrono::Utc::now),
            scopes: Vec::new(),
            account_trusted: false,
            link_expires_at: None,
            host_machine_id: None,
        }
    }

    fn machine(id: &str, online: bool, addresses: &[&str]) -> rein_protocol::MachineSummary {
        rein_protocol::MachineSummary {
            id: id.into(),
            name: id.into(),
            online,
            last_seen: None,
            last_seen_at: None,
            online_since: None,
            daemon_device_id: None,
            hosts: Vec::new(),
            addresses: addresses
                .iter()
                .map(|address| address.to_string())
                .collect(),
            account_trusted: false,
        }
    }

    #[test]
    fn discovery_carries_the_peer_device_id_machine_and_relay() {
        let me = ConnectMeResponse {
            user: ConnectUser {
                id: "user_1".into(),
                email: None,
                display_name: None,
                avatar_url: None,
            },
            devices: vec![
                device(
                    "dev_b",
                    ConnectDeviceKind::Daemon,
                    "machine_b",
                    [7; KEY_LEN],
                    false,
                ),
                device(
                    "dev_self",
                    ConnectDeviceKind::Daemon,
                    "machine_a",
                    [8; KEY_LEN],
                    false,
                ),
                device(
                    "dev_client",
                    ConnectDeviceKind::Desktop,
                    "machine_b",
                    [9; KEY_LEN],
                    false,
                ),
                device(
                    "dev_revoked",
                    ConnectDeviceKind::Daemon,
                    "machine_b",
                    [10; KEY_LEN],
                    true,
                ),
            ],
            waiting: Vec::new(),
            pending_approval: Vec::new(),
            require_device_approval: false,
            library_sync: Some(true),
            library_sync_revision: Some(0),
        };
        let machines = vec![
            machine(
                "machine_b",
                true,
                &["192.168.1.9:7000", "relay:https://connect.example"],
            ),
            machine("machine_a", true, &["192.168.1.10:7000"]),
        ];
        let peers = peers_from(&me, &machines, Some("machine_a"));
        assert_eq!(
            peers.len(),
            1,
            "only the other live daemon is a peer: {peers:?}"
        );
        let peer = &peers[0];
        assert_eq!(peer.device_id.as_deref(), Some("dev_b"));
        assert_eq!(peer.machine_id.as_deref(), Some("machine_b"));
        assert_eq!(peer.relay.as_deref(), Some("https://connect.example"));
        assert_eq!(peer.endpoints, ["192.168.1.9:7000"]);
        assert_eq!(peer.noise_public, [7; KEY_LEN]);
        assert!(peer.online);
    }

    fn me_with_daemons(daemons: &[(&str, &str, u8)]) -> ConnectMeResponse {
        ConnectMeResponse {
            user: ConnectUser {
                id: "user_1".into(),
                email: None,
                display_name: None,
                avatar_url: None,
            },
            devices: daemons
                .iter()
                .map(|(id, machine, key)| {
                    device(
                        id,
                        ConnectDeviceKind::Daemon,
                        machine,
                        [*key; KEY_LEN],
                        false,
                    )
                })
                .collect(),
            waiting: Vec::new(),
            pending_approval: Vec::new(),
            require_device_approval: false,
            library_sync: Some(true),
            library_sync_revision: Some(0),
        }
    }

    fn with_main_host(
        mut machine: rein_protocol::MachineSummary,
        enabled: bool,
    ) -> rein_protocol::MachineSummary {
        machine.hosts = vec![
            rein_protocol::MachineHost {
                id: format!("{}-host", machine.id),
                name: machine.name.clone(),
                kind: rein_protocol::MachineHostKind::Host,
                distro: None,
                enabled,
            },
            // A distro's own switch never decides whether the machine is a peer.
            rein_protocol::MachineHost {
                id: format!("{}-wsl", machine.id),
                name: "Ubuntu".into(),
                kind: rein_protocol::MachineHostKind::Wsl,
                distro: Some("Ubuntu".into()),
                enabled: !enabled,
            },
        ];
        machine
    }

    #[test]
    fn a_computer_waiting_for_approval_is_not_a_peer() {
        let mut me = me_with_daemons(&[("dev_a", "machine_a", 1), ("dev_b", "machine_b", 2)]);
        let machines = [
            machine("machine_a", true, &["192.168.1.9:7000"]),
            machine("machine_b", true, &["192.168.1.10:7000"]),
        ];
        assert_eq!(peers_from(&me, &machines, None).len(), 2);
        me.pending_approval = vec!["dev_b".into()];
        let peers = peers_from(&me, &machines, None);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].device_id.as_deref(), Some("dev_a"));
    }

    #[test]
    fn a_switched_off_machine_is_not_a_peer() {
        let me = me_with_daemons(&[
            ("dev_a", "machine_a", 1),
            ("dev_b", "machine_b", 2),
            ("dev_c", "machine_c", 3),
        ]);
        let machines = vec![
            with_main_host(machine("machine_a", true, &[]), true),
            with_main_host(machine("machine_b", true, &["10.0.0.2:7000"]), false),
            with_main_host(machine("machine_c", true, &["10.0.0.3:7000"]), true),
        ];
        let peers = peers_from(&me, &machines, Some("machine_a"));
        let ids: Vec<_> = peers
            .iter()
            .filter_map(|peer| peer.machine_id.as_deref())
            .collect();
        assert_eq!(ids, ["machine_c"], "machine_b is switched off");
    }

    /// A machine whose main host is of a kind this build does not know keeps
    /// that host's switch through the lenient read: switched off, it is never
    /// a peer, and this daemon's own switched-off host stays off instead of
    /// being cleared by an empty list. An unknown secondary decides nothing.
    #[test]
    fn an_unknown_main_host_kind_never_turns_a_machine_on() {
        let raw = |id: &str, hosts: serde_json::Value| {
            serde_json::json!({"id": id, "name": id, "online": true, "last_seen": null,
                "daemon_device_id": null, "addresses": ["10.0.0.9:7000"], "hosts": hosts})
        };
        let machines = crate::remote::connect::lenient_machines(vec![
            raw(
                "machine_a",
                serde_json::json!([{"id": "a", "name": "atlas", "kind": "pod",
                    "distro": null, "enabled": false}]),
            ),
            raw(
                "machine_b",
                serde_json::json!([{"id": "b", "name": "box", "kind": "pod",
                    "distro": null, "enabled": false}]),
            ),
            raw(
                "machine_c",
                serde_json::json!([
                    {"id": "c", "name": "cube", "kind": "host", "distro": null, "enabled": true},
                    {"id": "c2", "name": "pod", "kind": "pod", "distro": null, "enabled": false}
                ]),
            ),
        ]);
        let me = me_with_daemons(&[
            ("dev_a", "machine_a", 1),
            ("dev_b", "machine_b", 2),
            ("dev_c", "machine_c", 3),
        ]);

        // From a third machine: b is off, c (unknown secondary) is a peer.
        let peers = peers_from(&me, &machines, Some("machine_z"));
        let ids: Vec<_> = peers
            .iter()
            .filter_map(|peer| peer.machine_id.as_deref())
            .collect();
        assert!(
            !ids.contains(&"machine_b"),
            "a switched-off machine: {ids:?}"
        );
        assert!(ids.contains(&"machine_c"), "an unknown secondary: {ids:?}");
        // machine_a itself is switched off, so it has no peers.
        assert!(peers_from(&me, &machines, Some("machine_a")).is_empty());

        // machine_a's own switch survives: its host stays disabled.
        let catalog = std::sync::Arc::new(crate::harnesses::StaticHarnessCatalog::new());
        let inventory =
            HostInventory::detect(catalog).with_local(HostId::new("host_atlas"), "atlas");
        let mine = machines
            .iter()
            .find(|machine| machine.id == "machine_a")
            .expect("machine_a is listed");
        assert!(!mine.hosts.is_empty(), "the list must not come back empty");
        inventory.apply_switches(&mine.hosts);
        assert!(!inventory.is_enabled(&inventory.local_id()));
    }

    #[test]
    fn a_switched_off_daemon_has_no_peers() {
        let me = me_with_daemons(&[("dev_a", "machine_a", 1), ("dev_c", "machine_c", 3)]);
        let machines = vec![
            with_main_host(machine("machine_a", true, &[]), false),
            with_main_host(machine("machine_c", true, &["10.0.0.3:7000"]), true),
        ];
        assert!(peers_from(&me, &machines, Some("machine_a")).is_empty());
    }
}
