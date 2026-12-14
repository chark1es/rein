//! This computer's Labs switch for workflows.
//!
//! **Workflows** is off by default. While it is off no run starts or
//! advances, schedules do not fire and webhook paths answer 404; runs that
//! were active hold at their next step. Turning it on is a deliberate choice
//! in Settings → Labs, made on each computer.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use rein_protocol::WorkflowSettings;

/// The switch, saved in `<data_dir>/workflow-settings.json`.
pub struct WorkflowSettingsStore {
    path: PathBuf,
    value: RwLock<WorkflowSettings>,
}

impl WorkflowSettingsStore {
    /// Opens the file. An unreadable or malformed file reads as off, with a
    /// warning: a bad preference must neither stop the daemon nor turn the
    /// feature on.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("workflow-settings.json");
        let value = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "ignoring unreadable workflow settings");
                WorkflowSettings::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => WorkflowSettings::default(),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read workflow settings");
                WorkflowSettings::default()
            }
        };
        Self {
            path,
            value: RwLock::new(value),
        }
    }

    /// The current settings.
    pub fn get(&self) -> WorkflowSettings {
        self.value
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Saves the settings.
    pub fn set(&self, settings: WorkflowSettings) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&settings)
            .map_err(|error| format!("could not encode workflow settings: {error}"))?;
        crate::rewind::write_atomic(&self.path, &bytes)?;
        *self
            .value
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_and_kept_across_a_restart() {
        let dir = tempfile::tempdir().expect("dir");
        let store = WorkflowSettingsStore::open(dir.path());
        assert!(!store.get().enabled);
        store
            .set(WorkflowSettings { enabled: true })
            .expect("save");
        assert!(WorkflowSettingsStore::open(dir.path()).get().enabled);
        std::fs::write(dir.path().join("workflow-settings.json"), "{").expect("write");
        assert!(!WorkflowSettingsStore::open(dir.path()).get().enabled);
    }
}
