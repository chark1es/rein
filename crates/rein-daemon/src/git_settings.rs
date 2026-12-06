//! This machine's Labs switch for git actions.
//!
//! **Open fork pull requests in the main project** is off by default. While
//! it is off, a status names no fork candidates and no unknown counts, so the
//! git button opens every pull request on the repository the branch is
//! pushed to, exactly as before forks were routed, and the daemon refuses a
//! pinned open that names any other repository. Turning it on is a deliberate
//! choice in Settings → Labs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rein_protocol::GitSettings;

/// The machine-wide git Labs switch, saved in `<data_dir>/git-settings.json`.
pub struct GitSettingsStore {
    path: PathBuf,
    value: Arc<RwLock<GitSettings>>,
}

impl GitSettingsStore {
    /// Opens `<data_dir>/git-settings.json`.
    ///
    /// An unreadable or malformed file falls back to the defaults (off) with a
    /// warning: a bad preference must not stop the daemon from starting.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("git-settings.json");
        let value = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<GitSettings>(&bytes).unwrap_or_else(|error| {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "ignoring unreadable git settings; using defaults"
                );
                GitSettings::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => GitSettings::default(),
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "could not read git settings; using defaults"
                );
                GitSettings::default()
            }
        };
        Self {
            path,
            value: Arc::new(RwLock::new(value)),
        }
    }

    /// An in-memory store for tests and embedders without a data directory.
    pub fn in_memory() -> Self {
        Self {
            path: PathBuf::new(),
            value: Arc::new(RwLock::new(GitSettings::default())),
        }
    }

    /// The current settings.
    pub fn get(&self) -> GitSettings {
        *self
            .value
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether fork pull requests open in the main project on this machine.
    pub fn fork_prs(&self) -> bool {
        self.get().fork_prs
    }

    /// Saves the fork switch, returning what was saved.
    pub fn set_fork_prs(&self, enabled: bool) -> Result<GitSettings, String> {
        let settings = GitSettings { fork_prs: enabled };
        if !self.path.as_os_str().is_empty() {
            let bytes = serde_json::to_vec_pretty(&settings)
                .map_err(|error| format!("could not encode git settings: {error}"))?;
            crate::rewind::write_atomic(&self.path, &bytes)?;
        }
        *self
            .value
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fork_switch_is_off_by_default_and_survives_a_restart() {
        let dir = tempfile::tempdir().expect("dir");
        let store = GitSettingsStore::open(dir.path());
        assert!(!store.fork_prs());
        store.set_fork_prs(true).expect("save");
        assert!(GitSettingsStore::open(dir.path()).fork_prs());
        std::fs::write(dir.path().join("git-settings.json"), "not json").expect("write");
        assert!(
            !GitSettingsStore::open(dir.path()).fork_prs(),
            "a bad file reads as off"
        );
    }
}
