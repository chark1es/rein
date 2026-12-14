//! This computer's colour (ADR-150).
//!
//! The person picks it from any device, and it is kept here so every device
//! that connects shows the same mark. A change reaches connected clients at
//! once through [`MachineAppearanceStore::subscribe`].

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use rein_protocol::MachineAppearance;
use tokio::sync::broadcast;

/// The computer's look, saved in `<data_dir>/machine-appearance.json`.
pub struct MachineAppearanceStore {
    path: PathBuf,
    value: RwLock<MachineAppearance>,
    changes: broadcast::Sender<MachineAppearance>,
}

impl MachineAppearanceStore {
    /// Opens `<data_dir>/machine-appearance.json`.
    ///
    /// An unreadable or malformed file reads as no colour, with a warning: a
    /// cosmetic preference must never stop the daemon from starting.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("machine-appearance.json");
        let value = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "ignoring unreadable machine appearance");
                MachineAppearance::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                MachineAppearance::default()
            }
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read machine appearance");
                MachineAppearance::default()
            }
        };
        Self::with(path, value)
    }

    /// An in-memory store for tests and embedders without a data directory.
    pub fn in_memory() -> Self {
        Self::with(PathBuf::new(), MachineAppearance::default())
    }

    fn with(path: PathBuf, value: MachineAppearance) -> Self {
        Self {
            path,
            value: RwLock::new(value),
            changes: broadcast::channel(8).0,
        }
    }

    /// What is saved now.
    pub fn get(&self) -> MachineAppearance {
        *self
            .value
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Saves `appearance` and tells every subscriber when it changed.
    pub fn set(&self, appearance: MachineAppearance) -> Result<MachineAppearance, String> {
        let mut value = self
            .value
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *value == appearance {
            return Ok(appearance);
        }
        if !self.path.as_os_str().is_empty() {
            let bytes = serde_json::to_vec_pretty(&appearance)
                .map_err(|error| format!("could not encode machine appearance: {error}"))?;
            crate::rewind::write_atomic(&self.path, &bytes)?;
        }
        *value = appearance;
        drop(value);
        // No subscriber (no client connected) is fine.
        let _ = self.changes.send(appearance);
        Ok(appearance)
    }

    /// Each change after the moment of subscribing.
    pub fn subscribe(&self) -> broadcast::Receiver<MachineAppearance> {
        self.changes.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::MachineColor;

    fn teal() -> MachineAppearance {
        MachineAppearance {
            color: Some(MachineColor::Teal),
        }
    }

    #[test]
    fn a_colour_survives_a_restart_and_a_bad_file_reads_as_none() {
        let dir = tempfile::tempdir().expect("dir");
        let store = MachineAppearanceStore::open(dir.path());
        assert_eq!(store.get().color, None);
        store.set(teal()).expect("save");
        assert_eq!(MachineAppearanceStore::open(dir.path()).get(), teal());
        std::fs::write(
            dir.path().join("machine-appearance.json"),
            "{\"color\":\"#f00\"}",
        )
        .expect("write");
        assert_eq!(MachineAppearanceStore::open(dir.path()).get().color, None);
    }

    #[test]
    fn subscribers_hear_each_change_once() {
        let store = MachineAppearanceStore::in_memory();
        let mut changes = store.subscribe();
        store.set(teal()).expect("save");
        // Saving the same colour again is not news.
        store.set(teal()).expect("save");
        store.set(MachineAppearance::default()).expect("clear");
        assert_eq!(changes.try_recv().expect("first"), teal());
        assert_eq!(changes.try_recv().expect("second").color, None);
        assert!(changes.try_recv().is_err());
    }
}
