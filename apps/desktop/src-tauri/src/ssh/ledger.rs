//! Every key this desktop paired with a computer over SSH, until that
//! computer confirms it revoked it (ADR-142).
//!
//! The app writes a key here before the pairing that uses it leaves the
//! desktop, so a computer may trust a key only the ledger knows of, never one
//! it forgot: not after a first hello that timed out, nor after an Add tried
//! again, a Remove made while the computer was offline, or a keychain that
//! lost the private half. An entry goes only once the computer answered its
//! revoke (or said no device has that key).
//!
//! Entries belong to the computer, not to one attempt at adding it: its SSH
//! destination and its daemon's key. An Add tried again finds the earlier
//! attempt's keys, and revokes them over the new session.
//!
//! Reads are strict: a ledger that cannot be read or parsed is an error,
//! never "no keys", so nothing is dropped on a bad read.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file name in the app's config folder.
pub const LEDGER_FILE: &str = "ssh-keys.json";

/// The format this module writes.
const VERSION: u32 = 1;

/// One key a computer may trust.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The computer's SSH destination, as typed.
    pub target: String,
    /// Its daemon's Noise key, hex: the daemon that holds the grant.
    pub daemon_key: String,
    /// This device's public key on it, hex.
    pub key: String,
    /// When it was written, Unix seconds.
    pub added_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LedgerFile {
    version: u32,
    entries: Vec<Entry>,
}

/// The computer a key belongs to.
#[derive(Clone, Copy, Debug)]
pub struct Computer<'a> {
    /// Its SSH destination.
    pub target: &'a str,
    /// Its daemon's key, hex.
    pub daemon_key: &'a str,
}

impl Entry {
    fn of(&self, computer: Computer<'_>) -> bool {
        self.target == computer.target && self.daemon_key.eq_ignore_ascii_case(computer.daemon_key)
    }
}

/// The ledger's file under `dir`.
pub fn ledger_path(dir: &Path) -> PathBuf {
    dir.join(LEDGER_FILE)
}

/// Every entry. A missing file is an empty ledger; a file that cannot be
/// read, or does not parse, is an error.
pub fn read(path: &Path) -> std::io::Result<Vec<Entry>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let file: LedgerFile = serde_json::from_slice(&bytes).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the SSH key ledger could not be read: {error}"),
        )
    })?;
    if file.version > VERSION {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the SSH key ledger was written by a newer rein",
        ));
    }
    Ok(file.entries)
}

/// The keys `computer` may still trust, oldest first.
pub fn keys(path: &Path, computer: Computer<'_>) -> std::io::Result<Vec<String>> {
    Ok(read(path)?
        .into_iter()
        .filter(|entry| entry.of(computer))
        .map(|entry| entry.key)
        .collect())
}

/// Writes `key` for `computer`, durably, before the caller uses it. A key
/// already there is left as it is.
pub fn record(path: &Path, computer: Computer<'_>, key: &str, now: i64) -> std::io::Result<()> {
    let mut entries = read(path)?;
    if entries
        .iter()
        .any(|entry| entry.of(computer) && entry.key.eq_ignore_ascii_case(key))
    {
        return Ok(());
    }
    entries.push(Entry {
        target: computer.target.to_owned(),
        daemon_key: computer.daemon_key.to_ascii_lowercase(),
        key: key.to_ascii_lowercase(),
        added_at: now,
    });
    write(path, &entries)
}

/// Drops `key` for `computer`: the computer confirmed it is revoked.
pub fn confirm_revoked(path: &Path, computer: Computer<'_>, key: &str) -> std::io::Result<()> {
    let mut entries = read(path)?;
    let before = entries.len();
    entries.retain(|entry| !(entry.of(computer) && entry.key.eq_ignore_ascii_case(key)));
    if entries.len() == before {
        return Ok(());
    }
    write(path, &entries)
}

/// Whether `key` is a public key as the app sends it: 32 bytes, hex.
pub fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Writes through a synced temporary file and a rename, then syncs the
/// folder, readable only by this user: once this returns, the entry survives
/// a crash or a power cut.
fn write(path: &Path, entries: &[Entry]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let body = serde_json::to_vec_pretty(&LedgerFile {
        version: VERSION,
        entries: entries.to_vec(),
    })
    .map_err(std::io::Error::other)?;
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
    std::fs::rename(&staging, path)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOX: Computer<'static> = Computer {
        target: "me@box",
        daemon_key: "aa",
    };

    fn key(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    #[test]
    fn keys_outlive_attempts_and_go_only_once_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let path = ledger_path(dir.path());
        assert!(keys(&path, BOX).unwrap().is_empty(), "never paired");

        // The first attempt's key, then the second's: both belong to the
        // computer, whatever id each attempt had.
        record(&path, BOX, &key('1'), 1).unwrap();
        record(&path, BOX, &key('2'), 2).unwrap();
        record(&path, BOX, &key('1'), 3).unwrap();
        assert_eq!(keys(&path, BOX).unwrap(), vec![key('1'), key('2')]);

        // Another alias of the same daemon keeps its own keys.
        let other = Computer {
            target: "box-alias",
            daemon_key: "aa",
        };
        record(&path, other, &key('3'), 4).unwrap();
        assert_eq!(keys(&path, other).unwrap(), vec![key('3')]);

        confirm_revoked(&path, BOX, &key('1')).unwrap();
        assert_eq!(keys(&path, BOX).unwrap(), vec![key('2')]);
        assert_eq!(keys(&path, other).unwrap(), vec![key('3')]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "private: {mode:o}");
        }
    }

    #[test]
    fn a_ledger_that_cannot_be_read_is_an_error_never_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = ledger_path(dir.path());
        record(&path, BOX, &key('1'), 1).unwrap();

        std::fs::write(&path, b"{not json").unwrap();
        assert!(keys(&path, BOX).is_err(), "corrupt is not empty");
        assert!(record(&path, BOX, &key('2'), 2).is_err(), "nor overwritten");
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");

        // A folder where the file should be cannot be read either.
        let dir = tempfile::tempdir().unwrap();
        let path = ledger_path(dir.path());
        std::fs::create_dir(&path).unwrap();
        assert!(keys(&path, BOX).is_err());
    }

    #[test]
    fn only_public_keys_are_accepted() {
        assert!(valid_key(&key('a')));
        assert!(!valid_key("ab"));
        assert!(!valid_key(&"g".repeat(64)));
    }
}
