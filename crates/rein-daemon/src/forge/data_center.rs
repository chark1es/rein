//! Hosts of the Bitbucket Data Center servers a person connected.
//!
//! No list can know a company's own server, and rein never guesses one from
//! its name. The account names it: its base URL is the web host, and the
//! server itself says which host it serves SSH from. That answer is kept
//! beside the accounts, so remotes are recognised while the server is away.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use rein_forge::ForgeHosts;
use rein_protocol::{ForgeAccount, ForgeKind};

/// File holding each account's SSH host, keyed by account id.
pub(super) const SSH_HOSTS_FILE: &str = "forge-ssh-hosts.json";

/// The SSH hosts servers named when their accounts were added.
pub(super) struct SshHosts {
    path: PathBuf,
    hosts: RwLock<BTreeMap<String, String>>,
}

impl SshHosts {
    /// Reads the file. One that is missing or unreadable is empty: remotes on
    /// the web host still work, and adding the account again writes it anew.
    pub(super) fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(SSH_HOSTS_FILE);
        let hosts = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read {SSH_HOSTS_FILE}");
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        Self {
            path,
            hosts: RwLock::new(hosts),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, BTreeMap<String, String>> {
        self.hosts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, BTreeMap<String, String>> {
        self.hosts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keeps or, with `None`, drops an account's SSH host.
    pub(super) fn set(&self, account_id: &str, host: Option<String>) {
        let mut hosts = self.write();
        let changed = match host {
            Some(host) => hosts.insert(account_id.to_owned(), host.clone()) != Some(host),
            None => hosts.remove(account_id).is_some(),
        };
        if !changed {
            return;
        }
        let saved = serde_json::to_vec_pretty(&*hosts)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&self.path, bytes));
        if let Err(error) = saved {
            tracing::warn!(%error, "could not save {SSH_HOSTS_FILE}");
        }
    }

    /// `base` plus the hosts of every connected Data Center server. A host
    /// `forge-hosts.json` or an earlier account names already stays as it is.
    pub(super) fn extend(&self, base: &ForgeHosts, accounts: &[ForgeAccount]) -> ForgeHosts {
        let mut all = base.clone();
        let ssh_hosts = self.read();
        for account in accounts {
            if account.forge != ForgeKind::BitbucketDataCenter {
                continue;
            }
            let web_host = url::Url::parse(&account.base_url)
                .ok()
                .and_then(|url| url.host_str().map(ToOwned::to_owned));
            let ssh_host = ssh_hosts.get(&account.account_id).cloned();
            for host in web_host.into_iter().chain(ssh_host) {
                if all.get(&host).is_none() {
                    all.insert(&host, account.forge, &account.base_url);
                }
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::ForgeCredentialSource;

    fn account(id: &str, base_url: &str) -> ForgeAccount {
        ForgeAccount {
            account_id: id.into(),
            forge: ForgeKind::BitbucketDataCenter,
            base_url: base_url.into(),
            username: Some("ada".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn a_connected_server_is_recognised_by_both_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = SshHosts::open(dir.path());
        ssh.set("acct_1", Some("ssh.acme.test".into()));
        let accounts = [account("acct_1", "https://acme.test/bitbucket")];

        // A restart reads the SSH host back.
        let hosts = SshHosts::open(dir.path()).extend(&ForgeHosts::default(), &accounts);
        for host in ["acme.test", "ssh.acme.test"] {
            assert_eq!(
                hosts.get(host).map(|host| host.base_url.as_str()),
                Some("https://acme.test/bitbucket"),
                "{host}"
            );
        }
        // Removing the account forgets both.
        ssh.set("acct_1", None);
        let hosts = SshHosts::open(dir.path()).extend(&ForgeHosts::default(), &[]);
        assert!(hosts.get("acme.test").is_none());
        assert!(hosts.get("ssh.acme.test").is_none());
    }

    #[test]
    fn a_declared_host_wins_over_an_account() {
        let dir = tempfile::tempdir().unwrap();
        let mut declared = ForgeHosts::default();
        declared.insert("acme.test", ForgeKind::GitLab, "https://acme.test");
        let accounts = [account("acct_1", "https://acme.test/bitbucket")];
        let hosts = SshHosts::open(dir.path()).extend(&declared, &accounts);
        assert_eq!(
            hosts.get("acme.test").map(|host| host.kind),
            Some(ForgeKind::GitLab)
        );
    }
}
