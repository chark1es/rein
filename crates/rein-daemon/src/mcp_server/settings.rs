//! Per-harness switches for rein's own MCP tools.
//!
//! The hub's upstream servers have an enable matrix per server; the built-in
//! tools are not an upstream server, so they keep a small matrix of their own.
//! A missing entry means enabled, exactly like [`McpEnabledMatrix`], so a new
//! harness sees the tools until the person turns them off.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rein_managed_policy::{ManagedPolicy, Section};
use rein_protocol::mcp::{AgentCapability, CouncilReviewer, CouncilSettings};
use rein_protocol::{AgentToolSettings, HarnessKind, HostId, McpEnabledMatrix};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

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
    /// [`CouncilSettings::enabled`], at the top level so a policy can name it.
    #[serde(default, deserialize_with = "or_default")]
    council_review: bool,
    #[serde(default, deserialize_with = "or_default")]
    council: CouncilChoices,
}

/// The rest of [`CouncilSettings`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct CouncilChoices {
    threshold: u8,
    reviewers: Vec<CouncilReviewer>,
}

impl Default for CouncilChoices {
    fn default() -> Self {
        CouncilSettings::default().into()
    }
}

impl From<CouncilSettings> for CouncilChoices {
    fn from(council: CouncilSettings) -> Self {
        Self {
            threshold: council.threshold,
            reviewers: council.reviewers,
        }
    }
}

/// Reads a council value this version does not understand as its default. An
/// error would drop the whole file, and with it every tool a person turned off.
fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_else(|_| {
        tracing::warn!("the saved council review settings are unreadable; using the defaults");
        T::default()
    }))
}

impl SettingsFile {
    fn council(&self) -> CouncilSettings {
        CouncilSettings {
            enabled: self.council_review,
            threshold: self.council.threshold,
            reviewers: self.council.reviewers.clone(),
        }
    }
}

impl From<&AgentToolSettings> for SettingsFile {
    fn from(settings: &AgentToolSettings) -> Self {
        let council = settings.council.clone().unwrap_or_default();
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
            council_review: council.enabled,
            council: council.into(),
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
        // Preserve an explicit opt-in even if the panel needs repair. The
        // tool validates it before dispatch so the caller gets the fix.
        // Policy needs the original keys to distinguish omissions from defaults.
        let stored = std::fs::read(&path);
        let file = managed.effective(stored.as_deref().ok(), file)?;
        let council = file.council();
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
                council: Some(council),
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

    /// Stores the council review settings. One that is on must be able to run.
    pub fn set_council(
        &self,
        council: CouncilSettings,
        opt_in: bool,
    ) -> std::io::Result<AgentToolSettings> {
        council
            .validate()
            .map_err(|problem| std::io::Error::new(std::io::ErrorKind::InvalidInput, problem))?;
        let mut current = self.lock();
        // A pending panel edit cannot undo a disable from another device.
        if council.enabled && !opt_in && !current.council.as_ref().is_some_and(|c| c.enabled) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Council review was turned off elsewhere. Cancel this edit and turn it on again to enable it.",
            ));
        }
        self.update_locked(&mut current, |candidate| candidate.council = Some(council))
    }

    fn update(
        &self,
        change: impl FnOnce(&mut AgentToolSettings),
    ) -> std::io::Result<AgentToolSettings> {
        self.update_locked(&mut self.lock(), change)
    }

    fn update_locked(
        &self,
        current: &mut AgentToolSettings,
        change: impl FnOnce(&mut AgentToolSettings),
    ) -> std::io::Result<AgentToolSettings> {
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

    fn council() -> CouncilSettings {
        CouncilSettings {
            enabled: true,
            threshold: 7,
            reviewers: vec![
                CouncilReviewer::Generator {
                    generator_id: "tg_1".into(),
                },
                CouncilReviewer::Harness {
                    harness: HarnessKind::Acp,
                    model: "m".into(),
                    agent_id: Some("agent".into()),
                },
            ],
        }
    }

    #[test]
    fn the_council_is_off_until_saved_and_outlives_other_changes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), r#"{"forge_actions":true}"#).unwrap();
        let open = || AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
        let store = open();
        assert_eq!(store.settings().council, Some(CouncilSettings::default()));

        let saved = store.set_council(council(), true).unwrap();
        assert_eq!(saved.council, Some(council()));
        assert_eq!(saved.forge_actions, Some(true));
        store.set_harness(HarnessKind::Codex, false).unwrap();
        store
            .set_capability(AgentCapability::ForgeActions, false)
            .unwrap();
        assert_eq!(store.settings().council, Some(council()));
        assert_eq!(open().settings().council, Some(council()));

        let empty = CouncilSettings {
            reviewers: Vec::new(),
            ..council()
        };
        let refused = store.set_council(empty.clone(), false).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(open().settings().council, Some(council()));

        let off = CouncilSettings {
            enabled: false,
            ..empty
        };
        store.set_council(off.clone(), false).unwrap();
        let stale = store.set_council(council(), false).unwrap_err();
        assert!(stale.to_string().contains("turned off elsewhere"));
        assert_eq!(open().settings().council, Some(off));
    }

    #[test]
    fn an_unusable_council_keeps_the_opt_in_and_other_tool_settings() {
        for (review, choices, kept) in [
            ("true", r#"{"threshold":"high"}"#, 0),
            (
                "true",
                r#"{"reviewers":[{"kind":"harness","harness":"newer","model":"m"}]}"#,
                0,
            ),
            ("true", "null", 0),
            (
                "\"yes\"",
                r#"{"reviewers":[{"kind":"generator","generator_id":"tg_1"}]}"#,
                1,
            ),
            (
                "true",
                r#"{"threshold":0,"reviewers":[{"kind":"generator","generator_id":"tg_1"}]}"#,
                1,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let file = format!(
                r#"{{"enabled":{{"by_harness":[{{"harness":"codex","enabled":false}}],"by_machine":[]}},"council_review":{review},"council":{choices}}}"#
            );
            std::fs::write(dir.path().join(FILE), &file).unwrap();
            let store = AgentToolSettingsStore::open(dir.path(), HostId::new("host_test"));
            assert!(!store.is_enabled(HarnessKind::Codex), "{file}");
            let read = store.settings().council.unwrap();
            assert_eq!(read.enabled, review == "true", "{file}");
            assert_eq!(read.validate().is_err(), read.enabled, "{file}");
            assert_eq!(read.reviewers.len(), kept, "{file}");
            store.set_council(council(), true).unwrap();
        }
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
