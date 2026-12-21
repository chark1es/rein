//! `memory-settings.json`: this machine's memory settings.
//!
//! One small JSON file, replaced atomically after `fsync`, like the rewind and
//! worktree settings. A missing or unreadable file means the defaults, which
//! keep Labs → Memory off: a bad file must never turn memory on.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rein_protocol::memory::memory_limits::{
    MAX_CORE_BUDGET_TOKENS, MAX_RELEVANT_BUDGET_TOKENS, MAX_RETENTION_DAYS, MIN_BUDGET_TOKENS,
    MIN_RETENTION_DAYS,
};
use rein_protocol::{MemorySettings, MemorySettingsUpdate};

/// The settings file inside the data directory.
pub const FILE: &str = "memory-settings.json";

/// Reads and persists [`MemorySettings`].
pub struct MemorySettingsStore {
    path: PathBuf,
    value: Arc<RwLock<MemorySettings>>,
    /// Serialises read-modify-write updates.
    write: std::sync::Mutex<()>,
}

impl MemorySettingsStore {
    /// Opens `<data_dir>/memory-settings.json`.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let value = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<MemorySettings>(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "ignoring unreadable memory settings; memory stays off");
                MemorySettings::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => MemorySettings::default(),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read memory settings; memory stays off");
                MemorySettings::default()
            }
        };
        Self {
            path,
            value: Arc::new(RwLock::new(value)),
            write: std::sync::Mutex::new(()),
        }
    }

    /// The current settings.
    pub fn get(&self) -> MemorySettings {
        self.value
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Whether Labs → Memory is on.
    pub fn enabled(&self) -> bool {
        self.value
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .enabled
    }

    /// Validates and saves an update; the file holds it before the daemon
    /// answers with it.
    pub fn update(&self, update: &MemorySettingsUpdate) -> Result<MemorySettings, String> {
        let _guard = self
            .write
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = self.get();
        if let Some(enabled) = update.enabled {
            next.enabled = enabled;
        }
        if let Some(automatic) = update.automatic_retrieval {
            next.automatic_retrieval = automatic;
        }
        if let Some(budget) = update.core_budget_tokens {
            next.core_budget_tokens = check_range(
                budget,
                MIN_BUDGET_TOKENS,
                MAX_CORE_BUDGET_TOKENS,
                "the core budget",
                "tokens",
            )?;
        }
        if let Some(budget) = update.relevant_budget_tokens {
            next.relevant_budget_tokens = check_range(
                budget,
                MIN_BUDGET_TOKENS,
                MAX_RELEVANT_BUDGET_TOKENS,
                "the relevant budget",
                "tokens",
            )?;
        }
        if let Some(days) = update.working_retention_days {
            next.working_retention_days = check_range(
                days,
                MIN_RETENTION_DAYS,
                MAX_RETENTION_DAYS,
                "working-memory retention",
                "days",
            )?;
        }
        if let Some(policy) = update.archive_unused_after_days {
            next.archive_unused_after_days = match policy {
                Some(days) => Some(check_range(
                    days,
                    7,
                    MAX_RETENTION_DAYS,
                    "the archive policy",
                    "days",
                )?),
                None => None,
            };
        }
        if let Some(review) = update.review_agent_project_memories {
            next.review_agent_project_memories = review;
        }
        if let Some(replace) = update.replace_claude_auto_memory {
            next.replace_claude_auto_memory = Some(replace);
        }
        let bytes = serde_json::to_vec_pretty(&next)
            .map_err(|error| format!("could not encode memory settings: {error}"))?;
        write_atomic(&self.path, &bytes)?;
        *self
            .value
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next.clone();
        Ok(next)
    }
}

fn check_range(value: u32, min: u32, max: u32, what: &str, unit: &str) -> Result<u32, String> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(format!("{what} is {min} to {max} {unit}"))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent folder", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let staged = path.with_file_name(format!(".{FILE}.{}.tmp", std::process::id()));
    {
        let mut file = std::fs::File::create(&staged)
            .map_err(|error| format!("could not write {}: {error}", staged.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("could not write {}: {error}", staged.display()))?;
        file.sync_all()
            .map_err(|error| format!("could not flush {}: {error}", staged.display()))?;
    }
    std::fs::rename(&staged, path).map_err(|error| {
        let _ = std::fs::remove_file(&staged);
        format!("could not save {}: {error}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_off_until_turned_on_and_the_switch_persists() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySettingsStore::open(dir.path());
        assert!(!store.enabled());
        store
            .update(&MemorySettingsUpdate {
                enabled: Some(true),
                core_budget_tokens: Some(600),
                ..MemorySettingsUpdate::default()
            })
            .unwrap();
        let reopened = MemorySettingsStore::open(dir.path());
        assert!(reopened.enabled());
        assert_eq!(reopened.get().core_budget_tokens, 600);
    }

    #[test]
    fn out_of_range_values_are_refused_and_nothing_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySettingsStore::open(dir.path());
        let error = store
            .update(&MemorySettingsUpdate {
                enabled: Some(true),
                relevant_budget_tokens: Some(1),
                ..MemorySettingsUpdate::default()
            })
            .unwrap_err();
        assert!(error.contains("relevant budget"), "{error}");
        assert!(!store.enabled(), "a refused update changed nothing");
    }

    #[test]
    fn a_corrupt_file_keeps_memory_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), b"{not json").unwrap();
        assert!(!MemorySettingsStore::open(dir.path()).enabled());
    }

    #[test]
    fn the_claude_auto_memory_answer_is_unset_until_given_and_then_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySettingsStore::open(dir.path());
        assert_eq!(store.get().replace_claude_auto_memory, None);
        store
            .update(&MemorySettingsUpdate {
                replace_claude_auto_memory: Some(true),
                ..MemorySettingsUpdate::default()
            })
            .unwrap();
        // Another change keeps the answer.
        store
            .update(&MemorySettingsUpdate {
                automatic_retrieval: Some(false),
                ..MemorySettingsUpdate::default()
            })
            .unwrap();
        let reopened = MemorySettingsStore::open(dir.path());
        assert_eq!(reopened.get().replace_claude_auto_memory, Some(true));
        // A file from before the setting existed reads as "not asked yet".
        std::fs::write(
            dir.path().join(FILE),
            br#"{"enabled":true,"automatic_retrieval":true,"core_budget_tokens":800,
                "relevant_budget_tokens":1500,"working_retention_days":7,
                "archive_unused_after_days":null,"review_agent_project_memories":false}"#,
        )
        .unwrap();
        assert_eq!(
            MemorySettingsStore::open(dir.path())
                .get()
                .replace_claude_auto_memory,
            None
        );
    }

    #[test]
    fn the_archive_policy_can_be_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySettingsStore::open(dir.path());
        store
            .update(&MemorySettingsUpdate {
                archive_unused_after_days: Some(Some(30)),
                ..MemorySettingsUpdate::default()
            })
            .unwrap();
        assert_eq!(store.get().archive_unused_after_days, Some(30));
        store
            .update(&MemorySettingsUpdate {
                archive_unused_after_days: Some(None),
                ..MemorySettingsUpdate::default()
            })
            .unwrap();
        assert_eq!(store.get().archive_unused_after_days, None);
    }
}
