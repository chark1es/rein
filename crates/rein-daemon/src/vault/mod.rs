//! Vault sync (ADR-249): memory notes, project records and instruction
//! layers kept the same on every computer the person trusts, end to end
//! encrypted under the account vault key (ADR-248).
//!
//! - [`worker`]: one sync task per daemon. It attaches `memory.db` to the
//!   signed-in account, gets or makes the vault key, pulls and applies pages,
//!   and seals and pushes the outbox, with the account's switch read once
//!   per round.
//! - [`trust`]: whom the key travels to and from: the computers the person
//!   confirmed with ADR-136's fingerprint comparison, one decision that
//!   covers MCP secrets, memory and instructions.
//!
//! Everything works offline; changes wait in the outbox. Phones and
//! browsers never hold the key.

use std::path::Path;
use std::sync::Arc;

use rein_mcp::sync::SyncDevice;
use rein_vault::VaultKeyStore;
use rein_vault::client::{ClientError, VaultRequest, VaultResponse, VaultTransport};

pub(crate) mod trust;
pub mod worker;

pub use worker::VaultService;

/// Who this daemon is in a Connect session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultAccount {
    /// The rein-connect base URL.
    pub connect_url: String,
    /// The account.
    pub user_id: String,
    /// This daemon's connect device.
    pub device_id: String,
}

impl VaultAccount {
    /// The `(relay, user)` label vault state belongs to (DESIGN §4.4): a
    /// sign-in to another account, or another rein-connect, is another
    /// vault.
    pub fn label(&self) -> String {
        format!(
            "{} user:{}",
            self.connect_url.trim_end_matches('/'),
            self.user_id
        )
    }
}

/// What the vault needs from the daemon's rein-connect client. Every call
/// names the Connect session the round started with and goes out only while
/// it is still the one signed in (ADR-135).
#[async_trait::async_trait]
pub trait VaultApi: Send + Sync {
    /// The session signed in now; `None` when signed out.
    fn session(&self) -> Option<String>;
    /// This daemon's account in `session`, while it is signed in.
    fn account(&self, session: &str) -> Option<VaultAccount>;
    /// The account's daemons that are approved and not revoked.
    async fn devices(&self, session: &str) -> Result<Vec<SyncDevice>, String>;
    /// Sends one `/v1/vault/*` request as `session`.
    async fn send(
        &self,
        session: &str,
        request: VaultRequest,
    ) -> Result<VaultResponse, ClientError>;
}

#[async_trait::async_trait]
impl VaultApi for crate::remote::ConnectClient {
    fn session(&self) -> Option<String> {
        rein_mcp::sync::McpSyncApi::session(self)
    }

    fn account(&self, session: &str) -> Option<VaultAccount> {
        let (connect_url, user_id, device_id) = self.vault_account(session)?;
        Some(VaultAccount {
            connect_url,
            user_id,
            device_id,
        })
    }

    async fn devices(&self, session: &str) -> Result<Vec<SyncDevice>, String> {
        rein_mcp::sync::McpSyncApi::devices(self, session)
            .await
            .map_err(|error| error.to_string())
    }

    async fn send(
        &self,
        session: &str,
        request: VaultRequest,
    ) -> Result<VaultResponse, ClientError> {
        self.vault_send(session, request).await
    }
}

/// The vault client's transport for one session.
pub(crate) struct SessionTransport {
    pub(crate) api: Arc<dyn VaultApi>,
    pub(crate) session: String,
}

#[async_trait::async_trait]
impl VaultTransport for SessionTransport {
    async fn send(&self, request: VaultRequest) -> Result<VaultResponse, ClientError> {
        self.api.send(&self.session, request).await
    }
}

/// Where each account's vault keys live.
pub type KeyStores = Arc<dyn Fn(&str) -> Arc<dyn VaultKeyStore> + Send + Sync>;

/// The production key stores: the OS keychain holds a file key for a sealed
/// `0600` file per account under `<data_dir>/vault/`.
pub fn key_stores(data_dir: &Path) -> KeyStores {
    let dir = data_dir.join("vault");
    Arc::new(move |account: &str| {
        let name = blake3::hash(account.as_bytes()).to_hex();
        let path = dir.join(format!("keys-{}.sealed", &name[..16]));
        Arc::new(rein_vault::keystore::KeychainOrFileVaultStore::new(
            account.to_owned(),
            path,
        )) as Arc<dyn VaultKeyStore>
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vault_belongs_to_a_relay_and_a_user() {
        let account = VaultAccount {
            connect_url: "https://connect.example/".into(),
            user_id: "u1".into(),
            device_id: "d1".into(),
        };
        assert_eq!(account.label(), "https://connect.example user:u1");
        let other_device = VaultAccount {
            device_id: "d2".into(),
            ..account.clone()
        };
        assert_eq!(other_device.label(), account.label());
    }
}
