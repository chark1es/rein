//! The daemon's connect session, persisted as an encrypted secret file.
//!
//! `reind login` stores the refresh token and the non-secret routing ids in
//! `<data_dir>/connect-credentials.json`. The file is written with
//! [`rein_transport::keys::write_secret_file`], which encrypts it under a
//! sibling `0600` key file on headless Linux/WSL and is the same fallback the
//! transport identity uses. This is deliberate: the daemon usually runs without
//! a desktop session, so there is no keychain to use, and the encrypted file
//! keeps a stray backup or dotfile sync from becoming a credential leak.

use std::path::Path;

use anyhow::{Context, Result};
use chrono::Utc;
use rein_transport::keys::{read_secret_file, remove_secret_file, write_secret_file};
use serde::{Deserialize, Serialize};

/// File name inside the daemon data directory.
pub const CREDENTIALS_FILE: &str = "connect-credentials.json";

/// Serialises every write of the credentials file across processes.
///
/// `reind login` and `reind logout` run beside a serving daemon whose token
/// refresh also writes the file. Each write takes this lock, so a refresh
/// that finishes after a logout or a new login can check what the file holds
/// and leave it alone instead of bringing the old session back.
const CREDENTIALS_LOCK_FILE: &str = "connect-credentials.lock";

/// Who a stored session belongs to: what stays the same when tokens rotate.
///
/// Everything the relay connector holds (the socket, the alerts waiting for
/// it) belongs to one identity and is dropped when it changes (ADR-090).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionIdentity {
    /// The rein-connect base URL.
    pub connect_url: String,
    /// The signed-in account.
    pub user_id: String,
    /// This daemon's connect device.
    pub device_id: String,
    /// This daemon's machine.
    pub machine_id: String,
    /// The sign-in (approved grant) this session came from; see
    /// [`Credentials::sign_in_id`].
    pub sign_in_id: String,
}

impl SessionIdentity {
    /// The Connect session library sync belongs to (ADR-135): one sign-in
    /// of this device to this account on this rein-connect. A token refresh
    /// keeps it; a sign-out, another account, or signing in again (even to
    /// the same account, which keeps the device) is another session, and
    /// skill sync starts over for it.
    pub fn sync_session(&self) -> String {
        format!(
            "{} user:{} device:{} sign-in:{}",
            self.connect_url, self.user_id, self.device_id, self.sign_in_id
        )
    }
}

/// Holds the credentials lock until dropped (or the process exits).
struct CredentialsLock {
    _file: std::fs::File,
}

impl CredentialsLock {
    #[cfg(unix)]
    fn acquire(data_dir: &Path) -> Result<Self> {
        use std::os::unix::io::AsRawFd;
        let path = data_dir.join(CREDENTIALS_LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open the credentials lock {}", path.display()))?;
        loop {
            // SAFETY: `file` owns a valid descriptor for this call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(Self { _file: file });
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error)
                    .with_context(|| format!("lock the credentials file {}", path.display()));
            }
        }
    }

    #[cfg(windows)]
    fn acquire(data_dir: &Path) -> Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        let path = data_dir.join(CREDENTIALS_LOCK_FILE);
        // Windows has no flock; an open that shares nothing is the same
        // exclusion, released when the handle closes. Writers hold it for a
        // file write, so a short wait covers any contention.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
            {
                Ok(file) => return Ok(Self { _file: file }),
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("lock the credentials file {}", path.display()));
                }
            }
        }
    }
}

#[cfg(unix)]
impl Drop for CredentialsLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // Closing releases the lock too; unlocking first hands it over at once.
        // SAFETY: the descriptor is still open here.
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// A persisted rein-connect session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    /// Public base URL of the connect deployment, without a trailing slash.
    pub connect_url: String,
    /// Signed-in user.
    pub user_id: String,
    /// This daemon's connect device id.
    pub device_id: String,
    /// The machine this daemon owns.
    pub machine_id: String,
    /// Short-lived bearer token.
    pub access_token: String,
    /// Rotating refresh token.
    pub refresh_token: String,
    /// Access-token expiry, Unix seconds.
    pub expires_at: i64,
    /// Token type, normally `Bearer`.
    pub token_type: String,
    /// Names the sign-in this session came from: new for every approved
    /// grant (`reind login`, a sign-in from the app), kept by every token
    /// refresh. Signing in again to the same account keeps the device id,
    /// so this is what tells the two sign-ins apart (ADR-135). Sessions
    /// saved before it existed read as empty, which stays stable until the
    /// next sign-in.
    #[serde(default)]
    pub sign_in_id: String,
}

impl Credentials {
    /// A new id for a sign-in that was just approved.
    pub fn new_sign_in_id() -> String {
        uuid::Uuid::now_v7().simple().to_string()
    }

    /// Reads credentials from `data_dir`, returning `None` when signed out.
    pub fn load(data_dir: &Path) -> Result<Option<Self>> {
        let path = data_dir.join(CREDENTIALS_FILE);
        let Some(bytes) = read_secret_file(&path)
            .with_context(|| format!("read connect credentials {}", path.display()))?
        else {
            return Ok(None);
        };
        let credentials: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse connect credentials {}", path.display()))?;
        Ok(Some(credentials))
    }

    /// [`Self::load`] for the daemon's start: a file that is damaged, or that
    /// a newer rein wrote, is moved out of the way and reads as signed out, so
    /// it cannot keep the daemon from starting. The newer rein takes its own
    /// back (ADR-262). A file that cannot be read is still an error.
    pub fn load_or_set_aside(data_dir: &Path) -> Result<Option<Self>> {
        let path = data_dir.join(CREDENTIALS_FILE);
        match Self::load(data_dir) {
            Ok(Some(credentials)) => return Ok(Some(credentials)),
            Ok(None) if !crate::atomic_file::kept_path(&path).exists() => return Ok(None),
            _ => {}
        }
        // Read again under the lock: `reind login` may have replaced the file.
        let _lock = CredentialsLock::acquire(data_dir)?;
        crate::atomic_file::read_secret_json(&path)
            .with_context(|| format!("read connect credentials {}", path.display()))
    }

    /// Writes credentials into `data_dir` with private permissions.
    pub fn save(&self, data_dir: &Path) -> Result<()> {
        let _lock = CredentialsLock::acquire(data_dir)?;
        self.write(data_dir)
    }

    /// Replaces the stored session with `self` only while the file still
    /// holds `expected` (same identity and refresh token). Returns whether it
    /// wrote: `false` means another process signed out or in meanwhile, and
    /// its session stands.
    pub fn save_if_current(&self, data_dir: &Path, expected: &Credentials) -> Result<bool> {
        let _lock = CredentialsLock::acquire(data_dir)?;
        let current = Self::load(data_dir)?;
        let Some(current) = current else {
            return Ok(false);
        };
        if current.identity() != expected.identity() {
            return Ok(false);
        }
        if current.refresh_token == self.refresh_token {
            // Another process ran the same refresh (connect's grace window
            // hands both the same successor): the file already holds it.
            return Ok(true);
        }
        if current.refresh_token != expected.refresh_token {
            return Ok(false);
        }
        self.write(data_dir)?;
        Ok(true)
    }

    /// The identity this session belongs to.
    pub fn identity(&self) -> SessionIdentity {
        SessionIdentity {
            connect_url: self.connect_url.trim_end_matches('/').to_owned(),
            user_id: self.user_id.clone(),
            device_id: self.device_id.clone(),
            machine_id: self.machine_id.clone(),
            sign_in_id: self.sign_in_id.clone(),
        }
    }

    fn write(&self, data_dir: &Path) -> Result<()> {
        let path = data_dir.join(CREDENTIALS_FILE);
        let body = serde_json::to_vec(self).context("serialise connect credentials")?;
        write_secret_file(&path, &body)
            .with_context(|| format!("write connect credentials {}", path.display()))?;
        Ok(())
    }

    /// Removes the credentials file, ignoring a missing file, and with it a
    /// session kept for another version: a sign-out ends that one too.
    pub fn remove(data_dir: &Path) -> Result<()> {
        let _lock = CredentialsLock::acquire(data_dir)?;
        let path = data_dir.join(CREDENTIALS_FILE);
        remove_secret_file(&path)
            .with_context(|| format!("remove connect credentials {}", path.display()))?;
        Self::forget_kept(data_dir)
    }

    /// Removes a session that waits for a version that can read it, so that
    /// version does not sign in with it.
    pub fn forget_kept(data_dir: &Path) -> Result<()> {
        let kept = crate::atomic_file::kept_path(&data_dir.join(CREDENTIALS_FILE));
        remove_secret_file(&kept)
            .with_context(|| format!("remove connect credentials {}", kept.display()))
    }

    /// Whether the access token expires within `skew_secs`.
    pub fn expires_within(&self, skew_secs: i64) -> bool {
        self.expires_at <= Utc::now().timestamp() + skew_secs
    }

    /// The connect base URL with no trailing slash.
    pub fn base_url(&self) -> &str {
        self.connect_url.trim_end_matches('/')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> Credentials {
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: "https://connect.example.com".into(),
            user_id: "user-1".into(),
            device_id: "device-1".into(),
            machine_id: "machine-1".into(),
            access_token: "access".into(),
            refresh_token: "refresh".into(),
            expires_at: Utc::now().timestamp() + 600,
            token_type: "Bearer".into(),
        }
    }

    #[test]
    fn credentials_round_trip_through_the_encrypted_file() {
        let dir = tempfile::tempdir().unwrap();
        let credentials = credentials();
        credentials.save(dir.path()).unwrap();
        let raw = std::fs::read_to_string(dir.path().join(CREDENTIALS_FILE)).unwrap();
        assert!(raw.starts_with("h4rn-encv1:"));
        assert!(!raw.contains("refresh"));
        assert_eq!(
            Credentials::load(dir.path()).unwrap().as_ref(),
            Some(&credentials)
        );
        Credentials::remove(dir.path()).unwrap();
        assert!(Credentials::load(dir.path()).unwrap().is_none());
    }

    #[test]
    fn damaged_credentials_are_set_aside_and_read_as_signed_out() {
        for damaged in crate::atomic_file::DAMAGED {
            for file in [
                CREDENTIALS_FILE.to_owned(),
                format!("{CREDENTIALS_FILE}.key"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                credentials().save(dir.path()).unwrap();
                std::fs::write(dir.path().join(file), damaged).unwrap();
                assert!(Credentials::load(dir.path()).is_err());
                assert!(
                    Credentials::load_or_set_aside(dir.path())
                        .unwrap()
                        .is_none()
                );
                assert_eq!(crate::atomic_file::set_aside_in(dir.path()).len(), 1);
                // Signing in again works.
                credentials().save(dir.path()).unwrap();
                assert!(Credentials::load(dir.path()).unwrap().is_some());
            }
        }
        // Encrypted correctly, but not a session.
        let dir = tempfile::tempdir().unwrap();
        write_secret_file(&dir.path().join(CREDENTIALS_FILE), b"{\"trunc").unwrap();
        assert!(
            Credentials::load_or_set_aside(dir.path())
                .unwrap()
                .is_none()
        );
        assert_eq!(crate::atomic_file::set_aside_in(dir.path()).len(), 1);
        // A read failure is no reason to sign the person out.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(CREDENTIALS_FILE)).unwrap();
        assert!(Credentials::load_or_set_aside(dir.path()).is_err());
    }

    /// Going back a version signs out, and the next update signs in again,
    /// unless the person signed out in between.
    #[test]
    fn a_newer_versions_session_waits_for_it_until_a_sign_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIALS_FILE);
        let kept = crate::atomic_file::kept_path(&path);
        let start = || Credentials::load_or_set_aside(dir.path()).unwrap();
        // Whole JSON that lacks what this version needs.
        write_secret_file(&path, br#"{"session":2}"#).unwrap();
        for _ in 0..2 {
            assert!(start().is_none());
            assert_eq!(
                read_secret_file(&kept).unwrap().unwrap(),
                br#"{"session":2}"#
            );
        }
        assert!(crate::atomic_file::set_aside_in(dir.path()).is_empty());
        // This version can read what waits here.
        let body = serde_json::to_vec(&credentials()).unwrap();
        write_secret_file(&kept, &body).unwrap();
        assert!(Credentials::load(dir.path()).unwrap().is_none());
        assert_eq!(start().unwrap().user_id, "user-1");
        assert!(path.exists() && !kept.exists());

        // Signed in and out while another one waits.
        write_secret_file(&kept, &body).unwrap();
        Credentials::remove(dir.path()).unwrap();
        assert!(start().is_none(), "the sign-out stands");
    }

    #[test]
    fn a_refresh_never_overwrites_a_session_that_changed_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let started = credentials();
        started.save(dir.path()).unwrap();
        let refreshed = Credentials {
            access_token: format!("{}-2", started.access_token),
            refresh_token: format!("{}-2", started.refresh_token),
            ..started.clone()
        };
        // Unchanged: the refresh lands.
        assert!(refreshed.save_if_current(dir.path(), &started).unwrap());
        assert_eq!(
            Credentials::load(dir.path()).unwrap(),
            Some(refreshed.clone())
        );

        // `reind logout` ran while a second refresh was in flight: the file
        // stays gone.
        Credentials::remove(dir.path()).unwrap();
        let late = Credentials {
            refresh_token: format!("{}-3", refreshed.refresh_token),
            ..refreshed.clone()
        };
        assert!(!late.save_if_current(dir.path(), &refreshed).unwrap());
        assert!(Credentials::load(dir.path()).unwrap().is_none());

        // Another account signed in meanwhile: its session stands.
        let other = Credentials {
            user_id: "user-2".into(),
            ..credentials()
        };
        other.save(dir.path()).unwrap();
        assert!(!late.save_if_current(dir.path(), &refreshed).unwrap());
        assert_eq!(Credentials::load(dir.path()).unwrap(), Some(other));
    }

    #[test]
    fn a_refresh_another_process_already_saved_counts_as_saved() {
        let dir = tempfile::tempdir().unwrap();
        let started = credentials();
        started.save(dir.path()).unwrap();
        let successor = Credentials {
            access_token: format!("{}-2", started.access_token),
            refresh_token: format!("{}-2", started.refresh_token),
            ..started.clone()
        };
        // The other process wrote the same successor first.
        successor.save(dir.path()).unwrap();
        assert!(successor.save_if_current(dir.path(), &started).unwrap());
        assert_eq!(Credentials::load(dir.path()).unwrap(), Some(successor));
    }

    #[test]
    fn expiry_is_evaluated_with_a_skew() {
        let mut credentials = credentials();
        credentials.expires_at = Utc::now().timestamp() + 10;
        assert!(credentials.expires_within(60));
        assert!(!credentials.expires_within(1));
    }

    // ADR-135: all of library sync belongs to one Connect session. A token
    // refresh keeps it; another user, another rein-connect, another device
    // or another sign-in to the same account is another session.
    #[test]
    fn the_sync_session_is_this_device_signed_in_to_one_account() {
        let first = credentials();
        let mut refreshed = credentials();
        refreshed.access_token = "access-2".into();
        refreshed.refresh_token = "refresh-2".into();
        assert_eq!(
            first.identity().sync_session(),
            refreshed.identity().sync_session()
        );
        for other in [
            Credentials {
                user_id: "user-2".into(),
                ..credentials()
            },
            Credentials {
                connect_url: "https://other.example.com".into(),
                ..credentials()
            },
            Credentials {
                device_id: "device-2".into(),
                ..credentials()
            },
            // Signed in again to the same account: same device, new grant.
            Credentials {
                sign_in_id: Credentials::new_sign_in_id(),
                ..credentials()
            },
        ] {
            assert_ne!(
                first.identity().sync_session(),
                other.identity().sync_session()
            );
        }
    }
}
