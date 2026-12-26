//! Per-harness switches for rein's own MCP tools.
//!
//! The hub's upstream servers have an enable matrix per server; the built-in
//! tools are not an upstream server, so they keep a small matrix of their own.
//! A missing entry means enabled, exactly like [`McpEnabledMatrix`], so a new
//! harness sees the tools until the person turns them off.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rein_managed_policy::{ManagedPolicy, Section};
use rein_protocol::mcp::AgentCapability;
use rein_protocol::{AgentToolSettings, HarnessKind, HostId, McpEnabledMatrix};
use serde::{Deserialize, Serialize};

use crate::managed_policy::ManagedSettings;

/// File inside the data directory.
const FILE: &str = "mcp-agent-tools.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SettingsFile {
    #[serde(default)]
    enabled: McpEnabledMatrix,
    #[serde(default)]
    forge_actions: bool,
    #[serde(default)]
    thread_coordination: bool,
    #[serde(default)]
    project_management: bool,
    #[serde(default)]
    environment_management: bool,
    #[serde(default)]
    thread_moves: bool,
    #[serde(default)]
    app_appearance: bool,
    #[serde(default)]
    home_widgets: bool,
    #[serde(default)]
    issue_actions: bool,
    #[serde(default)]
    workflow_actions: bool,
}

impl From<&AgentToolSettings> for SettingsFile {
    fn from(settings: &AgentToolSettings) -> Self {
        Self {
            enabled: settings.enabled.clone(),
            forge_actions: settings.forge_actions.unwrap_or(false),
            thread_coordination: settings.thread_coordination.unwrap_or(false),
            project_management: settings.project_management.unwrap_or(false),
            environment_management: settings.environment_management.unwrap_or(false),
            thread_moves: settings.thread_moves.unwrap_or(false),
            app_appearance: settings.app_appearance.unwrap_or(false),
            home_widgets: settings.home_widgets.unwrap_or(false),
            issue_actions: settings.issue_actions.unwrap_or(false),
            workflow_actions: settings.workflow_actions.unwrap_or(false),
        }
    }
}

/// Reads and persists [`AgentToolSettings`] atomically.
pub struct AgentToolSettingsStore {
    path: PathBuf,
    host: HostId,
    settings: Mutex<AgentToolSettings>,
    /// What an administrator set for this machine.
    managed: ManagedSettings,
}

impl AgentToolSettingsStore {
    /// Loads the settings, treating a missing or unreadable file as defaults.
    pub fn open(data_dir: &Path, host: HostId) -> Self {
        Self::open_managed(data_dir, host, &Arc::default()).expect("no policy to apply")
    }

    /// [`Self::open`] on a computer an administrator manages.
    pub fn open_managed(
        data_dir: &Path,
        host: HostId,
        policy: &Arc<ManagedPolicy>,
    ) -> Result<Self, String> {
        let managed = ManagedSettings::new(policy, Section::AgentTools);
        let path = data_dir.join(FILE);
        let file: SettingsFile = crate::atomic_file::read_json(&path)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "could not read rein tool switches");
                None
            })
            .unwrap_or_default();
        // Policy needs the original keys to distinguish omissions from defaults.
        let stored = std::fs::read(&path);
        let file = managed.effective(stored.as_deref().ok(), file)?;
        Ok(Self {
            path,
            host,
            managed,
            settings: Mutex::new(AgentToolSettings {
                enabled: file.enabled,
                forge_actions: Some(file.forge_actions),
                thread_coordination: Some(file.thread_coordination),
                project_management: Some(file.project_management),
                environment_management: Some(file.environment_management),
                thread_moves: Some(file.thread_moves),
                app_appearance: Some(file.app_appearance),
                home_widgets: Some(file.home_widgets),
                issue_actions: Some(file.issue_actions),
                workflow_actions: Some(file.workflow_actions),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AgentToolSettings> {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether `harness` sessions on this machine get rein's own tools.
    pub fn is_enabled(&self, harness: HarnessKind) -> bool {
        self.lock().enabled.is_enabled(harness, &self.host)
    }

    /// Current settings.
    pub fn settings(&self) -> AgentToolSettings {
        self.lock().clone()
    }

    /// Stores one harness switch and returns the new settings.
    pub fn set_harness(
        &self,
        harness: HarnessKind,
        enabled: bool,
    ) -> std::io::Result<AgentToolSettings> {
        self.update(|candidate| candidate.enabled.set_harness(harness, enabled))
    }

    /// Store an explicit machine-wide opt-in. Never infer these grants from the harness switch.
    pub fn set_capability(
        &self,
        capability: AgentCapability,
        enabled: bool,
    ) -> std::io::Result<AgentToolSettings> {
        self.update(|candidate| match capability {
            AgentCapability::ForgeActions => candidate.forge_actions = Some(enabled),
            AgentCapability::ThreadCoordination => candidate.thread_coordination = Some(enabled),
            AgentCapability::ProjectManagement => candidate.project_management = Some(enabled),
            AgentCapability::EnvironmentManagement => {
                candidate.environment_management = Some(enabled)
            }
            AgentCapability::ThreadMoves => candidate.thread_moves = Some(enabled),
            AgentCapability::AppAppearance => candidate.app_appearance = Some(enabled),
            AgentCapability::HomeWidgets => candidate.home_widgets = Some(enabled),
            AgentCapability::IssueActions => candidate.issue_actions = Some(enabled),
            AgentCapability::WorkflowActions => candidate.workflow_actions = Some(enabled),
        })
    }

    fn update(
        &self,
        change: impl FnOnce(&mut AgentToolSettings),
    ) -> std::io::Result<AgentToolSettings> {
        let mut current = self.lock();
        // Build the candidate, put it on disk, and only then make it the value
        // the daemon answers with. A setting the file does not hold must not be
        // reported as on: it would look saved until the next restart.
        let mut candidate = current.clone();
        change(&mut candidate);
        self.managed
            .check(&SettingsFile::from(&candidate))
            .map_err(|refusal| {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, refusal)
            })?;
        self.write(&candidate)?;
        *current = candidate.clone();
        Ok(candidate)
    }

    fn write(&self, settings: &AgentToolSettings) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = self
            .managed
            .encode(&self.path, &SettingsFile::from(settings))
            .map_err(std::io::Error::other)?;
        crate::atomic_file::write_atomic(&self.path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_tools_require_independent_persisted_opt_ins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(&path, "{}").unwrap();
        let open = || AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
        let store = open();
        assert_eq!(store.settings().forge_actions, Some(false));
        assert_eq!(store.settings().thread_coordination, Some(false));
        store
            .set_capability(AgentCapability::ForgeActions, true)
            .unwrap();
        store.set_harness(HarnessKind::Codex, false).unwrap();
        assert_eq!(open().settings().forge_actions, Some(true));
        assert_eq!(open().settings().thread_coordination, Some(false));
        store
            .set_capability(AgentCapability::ThreadCoordination, true)
            .unwrap();
        store
            .set_capability(AgentCapability::ForgeActions, false)
            .unwrap();
        let store = open();
        assert_eq!(store.settings().thread_coordination, Some(true));
        assert_eq!(store.settings().forge_actions, Some(false));
        assert!(!store.is_enabled(HarnessKind::Codex));
    }

    /// A switch the file cannot hold must not look saved in memory.
    #[test]
    fn a_failed_write_leaves_the_setting_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The data directory is a regular file, so the settings write fails.
        let blocked = dir.path().join("not-a-directory");
        std::fs::write(&blocked, b"x").expect("write");
        let store = AgentToolSettingsStore::open(&blocked, HostId::new("host_test"));
        assert!(store.is_enabled(HarnessKind::Codex));
        store
            .set_harness(HarnessKind::Codex, false)
            .expect_err("the write must fail");
        assert!(
            store.is_enabled(HarnessKind::Codex),
            "a failed write was reported as a saved switch"
        );

        let store = AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
        store
            .set_harness(HarnessKind::Codex, false)
            .expect("the write succeeds");
        assert!(!store.is_enabled(HarnessKind::Codex));
        let reopened = AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
        assert!(!reopened.is_enabled(HarnessKind::Codex));
    }

    #[test]
    fn a_damaged_file_is_set_aside_before_the_next_save() {
        for damaged in crate::atomic_file::DAMAGED {
            let dir = tempfile::tempdir().expect("tempdir");
            std::fs::write(dir.path().join(FILE), damaged).expect("damage");
            let store = AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
            assert!(store.is_enabled(HarnessKind::Codex));
            store
                .set_harness(HarnessKind::Codex, false)
                .expect("the write succeeds");
            assert_eq!(
                crate::atomic_file::set_aside_in(dir.path()),
                [damaged.to_vec()]
            );
            let reopened = AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
            assert!(!reopened.is_enabled(HarnessKind::Codex));
        }
    }
}
