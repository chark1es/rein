//! The computers this desktop added over SSH, kept in the app's config
//! folder (ADR-142). No secret is kept here: the one-time pairing secret goes
//! to the app once and is spent on the first handshake, and SSH keys stay in
//! the person's own SSH setup.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file name in the app's config folder.
pub const STORE_FILE: &str = "ssh-computers.json";

/// One computer added over SSH.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshComputer {
    /// rein's own id for it (16 hex characters), never the host name, so a
    /// renamed alias keeps its threads.
    pub id: String,
    /// The SSH destination as typed.
    pub target: String,
    /// The name to show until its daemon says its own.
    pub label: String,
    /// The daemon's address on the host, as the forward reaches it.
    pub remote_host: String,
    /// The daemon's port there.
    pub remote_port: u16,
    /// The loopback port on this computer the forward listens on. Kept, so
    /// the app dials the same address after a restart when it is free.
    pub local_port: u16,
    /// The daemon's Noise key, hex: the computer's identity.
    pub daemon_key: String,
    /// When it was added, Unix seconds.
    pub added_at: i64,
    /// The reind rein runs there: `None` for its own `~/.rein/bin/reind`,
    /// else the absolute path of one the person installed and rein kept.
    #[serde(default)]
    pub binary: Option<String>,
}

/// The store's file under `dir`.
pub fn store_path(dir: &Path) -> PathBuf {
    dir.join(STORE_FILE)
}

/// Every stored computer. A missing or unreadable file reads as none; one
/// this version cannot use is kept beside it, so the next save does not
/// replace it ([`crate::settings::read_json`]).
pub fn load(path: &Path) -> Vec<SshComputer> {
    crate::settings::read_json(path).unwrap_or_default()
}

/// Writes the list through a temporary file and a rename, readable only by
/// this user.
pub fn save(path: &Path, computers: &[SshComputer]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(computers).map_err(std::io::Error::other)?;
    let staging = path.with_extension("json.part");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&staging)?;
        file.write_all(&body)?;
        file.sync_all()?;
    }
    std::fs::rename(&staging, path)
}

/// Forgets `id`. A write that fails leaves the file as it was and returns
/// the error, so the computer is still listed and Remove can be tried again,
/// rather than reporting success and coming back at the next start.
pub fn forget(path: &Path, id: &str) -> std::io::Result<()> {
    let mut computers = load(path);
    computers.retain(|computer| computer.id != id);
    save(path, &computers)
}

/// A new random id.
pub fn new_id() -> String {
    let mut bytes = [0u8; 8];
    // A failing OS random source is not worth refusing an add over: the id
    // only has to differ from this desktop's other SSH computers.
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        bytes = (nanos as u64).to_le_bytes();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `id` is one this store would have made: the app passes it back,
/// and it names files and keys.
pub fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// `computer` after Pair again minted a pairing on the daemon whose Noise key
/// is `daemon_key`, now at `host`:`port`.
///
/// The keys this desktop paired with the computer are on the ledger under its
/// destination and daemon key (ADR-142). A daemon with another key is a
/// different rein (a second service, or a reset data folder): taking its key
/// would leave the first daemon's keys out of reach, never revoked or shown,
/// so it is refused and nothing changes. The person removes the computer,
/// which revokes what it can, and adds it again.
pub fn paired_again(
    computer: &SshComputer,
    daemon_key: &str,
    host: &str,
    port: u16,
) -> Result<SshComputer, super::errors::Failure> {
    if !computer.daemon_key.eq_ignore_ascii_case(daemon_key) {
        return Err(super::errors::Failure::new(
            super::errors::FailureKind::DaemonChanged,
            "",
        ));
    }
    Ok(SshComputer {
        remote_host: host.to_owned(),
        remote_port: port,
        ..computer.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn computer(id: &str) -> SshComputer {
        SshComputer {
            id: id.into(),
            target: "me@box".into(),
            label: "box".into(),
            remote_host: "127.0.0.1".into(),
            remote_port: 47800,
            local_port: 52011,
            daemon_key: "ab".repeat(32),
            added_at: 1_700_000_000,
            binary: None,
        }
    }

    #[test]
    fn computers_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = store_path(dir.path());
        assert!(load(&path).is_empty());
        let saved = vec![computer(&new_id()), computer(&new_id())];
        save(&path, &saved).unwrap();
        assert_eq!(load(&path), saved);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "private: {mode:o}");
        }
    }

    #[test]
    fn a_list_this_version_cannot_use_outlives_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = store_path(dir.path());
        let kept = dir.path().join("ssh-computers.unread.json");
        let newer = br#"[{"id":7}]"#;
        std::fs::write(&path, newer).unwrap();
        assert!(load(&path).is_empty());
        save(&path, &[computer("0123456789abcdef")]).unwrap();
        assert_eq!(load(&path).len(), 1);
        assert_eq!(std::fs::read(&kept).unwrap(), newer);

        std::fs::write(&path, b"[{\"id").unwrap();
        assert!(load(&path).is_empty());
        assert_eq!(
            crate::settings::set_aside_in(dir.path()),
            [b"[{\"id".to_vec()]
        );
    }

    #[test]
    fn pair_again_keeps_every_key_reachable_and_refuses_another_daemon() {
        use super::super::errors::FailureKind;
        use super::super::ledger;
        let dir = tempfile::tempdir().unwrap();
        let path = ledger::ledger_path(dir.path());
        let added = computer("0123456789abcdef");
        let of = |computer: &SshComputer| -> Vec<String> {
            ledger::keys(
                &path,
                ledger::Computer {
                    target: &computer.target,
                    daemon_key: &computer.daemon_key,
                },
            )
            .unwrap()
        };
        // The key this desktop paired with the daemon it was added with.
        let paired = "cd".repeat(32);
        ledger::record(
            &path,
            ledger::Computer {
                target: &added.target,
                daemon_key: &added.daemon_key,
            },
            &paired,
            1,
        )
        .unwrap();

        // The same daemon, moved to another port: kept, and its keys with it.
        let moved = paired_again(&added, &"AB".repeat(32), "127.0.0.1", 48123).unwrap();
        assert_eq!(
            (moved.remote_port, moved.daemon_key.as_str()),
            (48123, added.daemon_key.as_str())
        );
        assert_eq!(of(&moved), std::slice::from_ref(&paired));

        // Another daemon answers there now: refused, so nothing it holds
        // drops out of `keys`, revoke and Remove.
        let refused = paired_again(&added, &"ef".repeat(32), "127.0.0.1", 47800).unwrap_err();
        assert_eq!(refused.kind, FailureKind::DaemonChanged);
        assert_eq!(of(&added), [paired]);
    }

    #[test]
    fn a_broken_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = store_path(dir.path());
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load(&path).is_empty());
    }

    #[test]
    fn ids_are_hex_and_checked() {
        let id = new_id();
        assert!(valid_id(&id), "{id}");
        assert_ne!(id, new_id());
        assert!(!valid_id("../../etc"));
        assert!(!valid_id("abc"));
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_that_cannot_be_written_fails_and_keeps_the_computer() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("config");
        let path = store_path(&folder);
        save(
            &path,
            &[computer("0123456789abcdef"), computer("fedcba9876543210")],
        )
        .unwrap();

        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = forget(&path, "0123456789abcdef");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(failed.is_err(), "the error goes back to the caller");
        assert_eq!(
            load(&path).len(),
            2,
            "still listed, so Remove can be retried"
        );

        forget(&path, "0123456789abcdef").unwrap();
        let left: Vec<String> = load(&path)
            .into_iter()
            .map(|computer| computer.id)
            .collect();
        assert_eq!(left, vec!["fedcba9876543210".to_owned()]);
    }
}
