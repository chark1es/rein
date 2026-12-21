//! Whom the vault key travels to and from (ADR-249 over ADR-136).
//!
//! The vault uses the person's decisions MCP sync records ("Trust this
//! computer with end-to-end data"): one decision per pair of computers. A
//! computer counts only while rein-connect lists it with exactly the key the
//! person compared; a declined one, or one whose key changed, does not.
//! Nothing rein-connect says ever adds to it.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rein_mcp::sync::SyncDevice;
use rein_mcp::sync_store::{SyncStore, Trust, TrustLevel};
use rein_protocol::vault_status::VaultTrustAsk;
use rein_vault::TrustedPeers;

/// The person's trust decisions, read from MCP sync's store.
pub(crate) struct TrustStore {
    store: SyncStore,
}

impl TrustStore {
    /// Opens the decisions in MCP's database (the tables exist once MCP sync
    /// opened).
    pub(crate) async fn open(pool: sqlx::SqlitePool) -> Option<Self> {
        match SyncStore::open(pool).await {
            Ok(store) => Some(Self { store }),
            Err(error) => {
                tracing::warn!(%error, "the trust decisions could not be read; the vault key stays here");
                None
            }
        }
    }

    async fn decisions(&self) -> BTreeMap<String, Trust> {
        self.store.trusts().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read the trust decisions");
            BTreeMap::new()
        })
    }

    /// The computers confirmed here, each with the key rein-connect lists for
    /// it now, which must be the key the person compared.
    pub(crate) async fn peers(&self, me: &str, listed: &[SyncDevice]) -> ConfirmedPeers {
        let decisions = self.decisions().await;
        ConfirmedPeers(confirmed(me, listed, &decisions))
    }

    /// The account's other computers the person has not decided about here,
    /// or confirmed with another key than they show now.
    pub(crate) async fn asks(&self, me: &str, listed: &[SyncDevice]) -> Vec<VaultTrustAsk> {
        asks(me, listed, &self.decisions().await)
    }
}

fn key_of(device: &SyncDevice) -> String {
    URL_SAFE_NO_PAD.encode(device.noise_public)
}

fn confirmed(
    me: &str,
    listed: &[SyncDevice],
    decisions: &BTreeMap<String, Trust>,
) -> BTreeMap<String, [u8; 32]> {
    listed
        .iter()
        .filter(|device| device.device_id != me)
        .filter(|device| {
            decisions.get(&device.device_id).is_some_and(|trust| {
                trust.level == TrustLevel::Confirmed && trust.key == key_of(device)
            })
        })
        .map(|device| (device.device_id.clone(), device.noise_public))
        .collect()
}

fn asks(
    me: &str,
    listed: &[SyncDevice],
    decisions: &BTreeMap<String, Trust>,
) -> Vec<VaultTrustAsk> {
    listed
        .iter()
        .filter(|device| device.device_id != me)
        .filter_map(|device| {
            let key_changed = match decisions.get(&device.device_id) {
                None => false,
                Some(trust) if trust.level == TrustLevel::Declined => return None,
                Some(trust) if trust.key == key_of(device) => return None,
                Some(_) => true,
            };
            Some(VaultTrustAsk {
                device_id: device.device_id.clone(),
                name: device.name.clone(),
                fingerprint: rein_protocol::mcp_sync::fingerprint(&device.noise_public),
                key_changed,
            })
        })
        .collect()
}

/// [`TrustedPeers`] over the computers confirmed here.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConfirmedPeers(pub(crate) BTreeMap<String, [u8; 32]>);

impl TrustedPeers for ConfirmedPeers {
    fn confirmed_key(&self, device_id: &str) -> Option<[u8; 32]> {
        self.0.get(device_id).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, key: u8) -> SyncDevice {
        SyncDevice {
            device_id: id.into(),
            name: id.to_uppercase(),
            noise_public: [key; 32],
        }
    }

    fn decision(id: &str, key: u8, level: TrustLevel) -> (String, Trust) {
        (
            id.into(),
            Trust {
                device_id: id.into(),
                key: URL_SAFE_NO_PAD.encode([key; 32]),
                level,
                told: None,
            },
        )
    }

    /// Only a computer confirmed with the key it shows now is trusted; a
    /// declined one is never asked about again; a changed key is asked about.
    #[test]
    fn trust_follows_the_compared_key() {
        let listed = vec![
            device("me", 1),
            device("desk", 2),
            device("laptop", 3),
            device("old", 4),
            device("new", 5),
        ];
        let decisions: BTreeMap<String, Trust> = [
            decision("desk", 2, TrustLevel::Confirmed),
            decision("laptop", 9, TrustLevel::Confirmed),
            decision("old", 4, TrustLevel::Declined),
        ]
        .into_iter()
        .collect();
        let trusted = confirmed("me", &listed, &decisions);
        assert_eq!(trusted.keys().collect::<Vec<_>>(), vec!["desk"]);
        let asked = asks("me", &listed, &decisions);
        let names: Vec<(&str, bool)> = asked
            .iter()
            .map(|ask| (ask.device_id.as_str(), ask.key_changed))
            .collect();
        assert_eq!(names, vec![("laptop", true), ("new", false)]);
        let peers = ConfirmedPeers(trusted);
        assert_eq!(peers.confirmed_key("desk"), Some([2; 32]));
        assert_eq!(peers.confirmed_key("laptop"), None);
    }
}
