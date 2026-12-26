//! How much room another computer has for work, over the peer link.
//!
//! One read-only request, `machine_load`, beside `threads_list` on the same
//! authenticated session (ADR-157). A computer answers only while its own
//! `environment_management` switch is on, and sends the request only while it
//! is on here, so turning it off on either one ends it. The switch is read
//! per request.
//!
//! What leaves is whole-machine totals from the last sample. No process,
//! agent, thread, folder, address or credential travels, and asking makes the
//! other computer read nothing.

use std::sync::Arc;
use std::time::Duration;

use rein_protocol::{HostId, ThreadFilter};

use super::follow::CallError;
use super::wire::RemoteMachineLoad;
use super::{Inner, SubagentError, SubagentManager};
use crate::host_load::HostLoadService;

const METHOD: &str = "machine_load";
/// Covers opening the link as well as the answer. Short: a computer that
/// takes longer is not one to start work on.
const TIMEOUT: Duration = Duration::from_secs(8);
/// The longest system or architecture name kept from an answer.
const MAX_WORD: usize = 32;

/// How much room another computer has.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteLoad {
    /// The computer, as its authenticated key names it.
    pub host: HostId,
    /// Its name.
    pub name: String,
    /// What it answered.
    pub load: RemoteMachineLoad,
}

impl SubagentManager {
    /// Lets the account's other computers read this one's load, while the
    /// person's switch is on. Called once, when the sampler starts.
    pub fn set_machine_load(&self, load: Arc<HostLoadService>) {
        let _ = self.inner.machine_load.set(load);
    }

    /// Asks `computer`, by host id, machine id or name, how much room it has.
    pub async fn remote_machine_load(&self, computer: &str) -> Result<RemoteLoad, SubagentError> {
        self.inner.allowed_machine_load()?;
        let peer = self.inner.resolve_peer(&HostId::new(computer))?;
        if !peer.online {
            return Err(SubagentError::Conflict(format!("{} is offline", peer.name)));
        }
        let answer = self
            .inner
            .call(&peer.host, METHOD, serde_json::json!({}), TIMEOUT)
            .await
            .map_err(|error| match error {
                CallError::Refused(error) => error.into_error(&peer.name),
                CallError::NotSent(reason) | CallError::Lost(reason) => {
                    SubagentError::Conflict(format!("can't reach {}: {reason}", peer.name))
                }
            })?;
        // Turned off here while the other computer answered.
        self.inner.allowed_machine_load()?;
        let load = serde_json::from_value(answer).map_err(|_| {
            SubagentError::Internal(format!(
                "{} sent a load this rein cannot read; update rein on both computers",
                peer.name
            ))
        })?;
        Ok(RemoteLoad {
            host: peer.host,
            name: peer.name,
            load: bounded(load),
        })
    }
}

/// `load` with its words held to what a system or architecture is called.
fn bounded(mut load: RemoteMachineLoad) -> RemoteMachineLoad {
    for word in [&mut load.platform, &mut load.arch] {
        word.retain(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        word.truncate(MAX_WORD);
    }
    load
}

impl Inner {
    /// Whether the person lets agents manage computers from this one.
    fn allowed_machine_load(&self) -> Result<(), SubagentError> {
        let on = self
            .listing
            .get()
            .is_some_and(|here| here.settings.settings().environment_management == Some(true));
        if on {
            return Ok(());
        }
        Err(SubagentError::Conflict(
            "agents may not manage computers here (Settings → Sharing & access)".into(),
        ))
    }

    /// Answers another computer's `machine_load`.
    pub(super) async fn machine_load_for_peer(&self) -> Result<RemoteMachineLoad, SubagentError> {
        self.allowed_machine_load()?;
        let running = self
            .threads
            .list_threads(&ThreadFilter {
                host: Some(self.threads.local_host()),
                include_snoozed: true,
                include_children: true,
                include_side_chats: true,
                ..ThreadFilter::default()
            })
            .await
            .iter()
            .filter(|thread| thread.active_turn_id.is_some())
            .count();
        // Turned off while the threads were counted: nothing leaves.
        self.allowed_machine_load()?;
        Ok(RemoteMachineLoad {
            platform: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            running_threads: u32::try_from(running).unwrap_or(u32::MAX),
            capacity: self.machine_load.get().and_then(|load| load.capacity()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::ThreadListing;
    use super::*;
    use crate::mcp_server::{AgentToolSettingsStore, Redactor};
    use crate::threads::{ThreadManager, ThreadManagerOptions};
    use rein_protocol::mcp::AgentCapability;

    async fn studio() -> (
        SubagentManager,
        Arc<AgentToolSettingsStore>,
        tempfile::TempDir,
    ) {
        let data = tempfile::tempdir().expect("data");
        let host = HostId::new("host_studio");
        let catalog: Arc<dyn crate::harnesses::HarnessCatalog> =
            Arc::new(crate::harnesses::StaticHarnessCatalog::new());
        let threads = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                host.clone(),
                ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        let manager = SubagentManager::in_memory(
            threads,
            catalog,
            data.path().to_path_buf(),
            Default::default(),
        )
        .await
        .expect("subagents");
        let settings = Arc::new(AgentToolSettingsStore::open(data.path(), host.clone()));
        manager.set_thread_listing(ThreadListing {
            settings: Arc::clone(&settings),
            redactor: Arc::new(Redactor::new()),
            host,
        });
        manager.set_machine_load(Arc::new(HostLoadService::new()));
        (manager, settings, data)
    }

    #[tokio::test]
    async fn load_is_answered_only_while_the_person_allows_it_here() {
        let (manager, settings, _data) = studio().await;
        assert!(manager.inner.machine_load_for_peer().await.is_err());
        // Another switch does not stand in for this one.
        settings
            .set_capability(AgentCapability::ThreadCoordination, true)
            .expect("switch");
        assert!(manager.inner.machine_load_for_peer().await.is_err());

        settings
            .set_capability(AgentCapability::EnvironmentManagement, true)
            .expect("switch");
        let load = manager.inner.machine_load_for_peer().await.expect("load");
        assert_eq!(load.platform, std::env::consts::OS);
        assert_eq!(load.running_threads, 0);
        assert_eq!(load.capacity, None, "nothing sampled yet");

        settings
            .set_capability(AgentCapability::EnvironmentManagement, false)
            .expect("switch");
        assert!(manager.inner.machine_load_for_peer().await.is_err());
    }

    #[tokio::test]
    async fn asking_needs_the_switch_before_any_computer_is_looked_up() {
        let (manager, _settings, _data) = studio().await;
        let error = manager.remote_machine_load("Attic").await.expect_err("off");
        assert!(error.to_string().contains("Sharing & access"), "{error}");
    }

    #[test]
    fn an_answer_is_read_from_a_newer_computer_and_held_to_plain_words() {
        let load: RemoteMachineLoad = serde_json::from_value(serde_json::json!({
            "platform": format!("linux\n{}", "x".repeat(100)),
            "arch": "aarch64",
            "running_threads": 2,
            "capacity": {"age_ms": 10, "memory": "none", "later": true},
            "later": {},
        }))
        .expect("readable");
        let load = bounded(load);
        assert!(load.platform.starts_with("linuxx"), "{}", load.platform);
        assert_eq!(load.platform.len(), MAX_WORD);
        assert_eq!(load.arch, "aarch64");
        assert_eq!(load.capacity.expect("capacity").age_ms, 10);
    }
}
