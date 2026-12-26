//! Which provider a child runs on: a built-in harness, or one configured ACP
//! agent by its instance id.
//!
//! An ACP agent is the one harness that has instances, each with its own
//! command, models, modes and effort levels. Naming one is checked against
//! what that agent itself advertised, on the computer that runs it, before a
//! worktree, record or thread exists. An agent never checked before is
//! probed, as switching a thread to it does (the child would start it next
//! anyway).

use std::sync::Arc;

use rein_protocol::{HarnessKind, RuntimeMode, SubagentIsolation};

use super::capabilities::{Chosen, HarnessCapability, tool_slug};
use super::launch::mode_name;
use super::{Inner, SubagentError, SubagentManager};
use crate::acp_agents::AcpAgentService;
use crate::threads::AcpCapabilitySource as _;

/// What runs a child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    /// The harness.
    pub(super) harness: HarnessKind,
    /// The configured agent, for [`HarnessKind::Acp`] and only for it.
    pub(super) agent_id: Option<String>,
    /// Whether the parent runs on the very same one, so its model, effort
    /// and speed mean the same there.
    pub(super) same_as_parent: bool,
}

/// A spawn whose target and limits are settled, before it goes to the
/// computer that runs it.
pub(super) struct Settled {
    /// What runs the child.
    pub(super) target: Target,
    /// The mode it runs in.
    pub(super) runtime_mode: RuntimeMode,
    /// The request, hashed, when it named a request id.
    pub(super) request_hash: Option<String>,
}

impl Target {
    /// Resolves what the caller named. `here` is whether the child runs on
    /// the parent's computer: an agent id is that computer's own, so another
    /// computer's child never inherits one.
    pub(super) fn resolve(
        harness: Option<HarnessKind>,
        agent_id: Option<&str>,
        parent: (HarnessKind, Option<&str>),
        here: bool,
    ) -> Result<Self, SubagentError> {
        let harness = harness.unwrap_or(match agent_id {
            Some(_) => HarnessKind::Acp,
            None => parent.0,
        });
        if harness != HarnessKind::Acp {
            if let Some(agent_id) = agent_id {
                return Err(SubagentError::Invalid(format!(
                    "agent \"{agent_id}\" names a configured ACP agent, but harness is {}; omit \
                     one of them",
                    harness.slug()
                )));
            }
            return Ok(Self {
                harness,
                agent_id: None,
                same_as_parent: harness == parent.0,
            });
        }
        let inherited = parent.1.filter(|_| here && parent.0 == HarnessKind::Acp);
        let Some(agent_id) = agent_id.or(inherited) else {
            return Err(needs_agent());
        };
        Ok(Self {
            harness,
            agent_id: Some(agent_id.to_owned()),
            same_as_parent: inherited == Some(agent_id),
        })
    }

    /// What a request from another computer names, checked the same way.
    pub(super) fn from_peer(
        harness: HarnessKind,
        agent_id: Option<&str>,
    ) -> Result<Self, SubagentError> {
        Self::resolve(Some(harness), agent_id, (harness, None), false)
    }
}

fn needs_agent() -> SubagentError {
    SubagentError::Invalid(
        "harness acp needs agent, the id of a configured ACP agent on the computer that runs the \
         child; subagent_capabilities lists them"
            .into(),
    )
}

impl SubagentManager {
    /// Lets a child run on one of this computer's configured ACP agents.
    pub fn set_agents(&self, agents: Arc<AcpAgentService>) {
        let _ = self.inner.agents.set(agents);
    }
}

impl Inner {
    /// Checks that this computer can run `target` in `mode`, before anything
    /// is made for it.
    pub(super) async fn check_runs(
        &self,
        target: &Target,
        mode: RuntimeMode,
        isolation: SubagentIsolation,
        chosen: Chosen,
        effort: Option<&str>,
    ) -> Result<(), SubagentError> {
        let Some(agent_id) = target.agent_id.as_deref() else {
            let offered = rein_harness::thread_controls(target.harness).modes;
            return offers_mode(target.harness.slug(), mode, &offered);
        };
        let configured = self
            .catalog
            .get(HarnessKind::Acp)
            .filter(|harness| harness.has_instance(agent_id));
        let (Some(harness), Some(agents)) = (configured, self.agents.get()) else {
            return Err(self.unknown_agent(agent_id));
        };
        if isolation == SubagentIsolation::Worktree && harness.instance_fixes_workspace(agent_id) {
            return Err(SubagentError::Invalid(format!(
                "the ACP agent {agent_id} always runs in its own configured folder, so it cannot \
                 run in a worktree; use isolation \"shared\""
            )));
        }
        let Some(agent) = agents.list().into_iter().find(|agent| agent.id == agent_id) else {
            return Err(self.unknown_agent(agent_id));
        };
        if !agent.installed {
            return Err(SubagentError::Unsupported(format!(
                "the command of the ACP agent {agent_id} is not installed on this computer"
            )));
        }
        let capabilities = agents
            .resolve(agent_id)
            .await
            .map_err(SubagentError::Conflict)?
            .ok_or_else(|| self.unknown_agent(agent_id))?;
        // An agent that names no modes at all is only ever run supervised;
        // its session refuses to start in any other.
        let offered = if capabilities.modes.is_empty() && capabilities.other_modes.is_empty() {
            vec![RuntimeMode::ApprovalRequired]
        } else {
            capabilities.modes
        };
        offers_mode(&format!("the ACP agent {agent_id}"), mode, &offered)?;
        if chosen.effort
            && let Some(effort) = effort
            && capabilities.efforts.is_empty()
        {
            return Err(SubagentError::Invalid(format!(
                "the ACP agent {agent_id} has no effort setting, so \"{effort}\" cannot apply; \
                 omit effort"
            )));
        }
        if chosen.fast {
            return Err(SubagentError::Invalid(format!(
                "the ACP agent {agent_id} has no fast tier; omit fast"
            )));
        }
        Ok(())
    }

    fn unknown_agent(&self, agent_id: &str) -> SubagentError {
        let ids: Vec<String> = self
            .agents
            .get()
            .map(|agents| agents.list().into_iter().map(|agent| agent.id).collect())
            .unwrap_or_default();
        SubagentError::Unsupported(format!(
            "no ACP agent \"{agent_id}\" is configured on this computer; configured: {}",
            if ids.is_empty() {
                "none".to_owned()
            } else {
                ids.join(", ")
            }
        ))
    }

    /// Each configured ACP agent as a target, from its last check. Listing
    /// starts none of them.
    pub(super) fn agent_capabilities(&self) -> Vec<HarnessCapability> {
        let Some(agents) = self.agents.get() else {
            return Vec::new();
        };
        if self.catalog.get(HarnessKind::Acp).is_none() {
            return Vec::new();
        }
        let lists = self
            .models
            .get()
            .map(|models| models.list(false, Some(HarnessKind::Acp), None, false))
            .unwrap_or_default();
        agents
            .list()
            .into_iter()
            .map(|agent| {
                let list = lists
                    .iter()
                    .find(|list| list.agent_id.as_deref() == Some(agent.id.as_str()));
                let mut modes = Vec::new();
                for mode in &agent.modes {
                    if let Some(mode) = rein_harness::runtime_mode_for_acp_mode_id(&mode.id)
                        && !modes.contains(&mode)
                    {
                        modes.push(mode);
                    }
                }
                HarnessCapability {
                    harness: tool_slug(HarnessKind::Acp).to_owned(),
                    agent: Some(agent.id),
                    agent_name: Some(agent.name),
                    modes,
                    models_status: match list {
                        // Never checked: it is, when a child first names it.
                        Some(list)
                            if list.status == rein_protocol::HarnessModelStatus::Detecting
                                && !list.refreshing =>
                        {
                            "unchecked"
                        }
                        Some(list) => super::capabilities::status_word(list.status),
                        None => "unavailable",
                    }
                    .to_owned(),
                    models: list
                        .map(|list| {
                            list.models
                                .iter()
                                .map(|model| super::capabilities::model_capability(model, None))
                                .collect()
                        })
                        .unwrap_or_default(),
                }
            })
            .collect()
    }
}

/// Refuses a mode `who` does not offer, naming the ones it does.
fn offers_mode(who: &str, mode: RuntimeMode, offered: &[RuntimeMode]) -> Result<(), SubagentError> {
    if offered.contains(&mode) {
        return Ok(());
    }
    let names: Vec<&str> = offered.iter().map(|mode| mode_name(*mode)).collect();
    Err(SubagentError::Unsupported(format!(
        "{who} has no {} mode; it offers {}",
        mode_name(mode),
        if names.is_empty() {
            "none rein can run a subagent in".to_owned()
        } else {
            names.join(", ")
        }
    )))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rein_harness::{FakeHarness, Harness};
    use rein_protocol::{HostId, SpawnSubagentRequest, SubagentLaunch, ThreadId};
    use serde_json::json;

    use super::*;
    use crate::harnesses::{HarnessCatalog, StaticHarnessCatalog};
    use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

    const CLAUDE: (HarnessKind, Option<&str>) = (HarnessKind::ClaudeCode, None);
    const ON_DEEPSEEK: (HarnessKind, Option<&str>) = (HarnessKind::Acp, Some("deepseek"));

    #[test]
    fn an_agent_names_the_acp_harness_and_no_other() {
        let target = Target::resolve(None, Some("deepseek"), CLAUDE, true).unwrap();
        assert_eq!(target.harness, HarnessKind::Acp);
        assert_eq!(target.agent_id.as_deref(), Some("deepseek"));
        assert!(!target.same_as_parent);
        assert!(Target::resolve(Some(HarnessKind::Codex), Some("deepseek"), CLAUDE, true).is_err());
        let error = Target::resolve(Some(HarnessKind::Acp), None, CLAUDE, true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("subagent_capabilities"), "{error}");
        assert!(Target::from_peer(HarnessKind::Acp, None).is_err());
        assert!(Target::from_peer(HarnessKind::ClaudeCode, None).is_ok());
    }

    #[test]
    fn an_agents_child_inherits_it_only_on_its_own_computer() {
        let here = Target::resolve(None, None, ON_DEEPSEEK, true).unwrap();
        assert_eq!(here.agent_id.as_deref(), Some("deepseek"));
        assert!(here.same_as_parent);
        // Another agent is another provider: nothing carries over.
        let other = Target::resolve(None, Some("kimi"), ON_DEEPSEEK, true).unwrap();
        assert!(!other.same_as_parent);
        assert!(Target::resolve(None, None, ON_DEEPSEEK, false).is_err());
    }

    /// A supervisor over a fake ACP adapter with three configured agents,
    /// each checked before: `deepseek` (every mode, two models, two effort
    /// levels), `careful` (no full access, no effort) and `fixed` (its own
    /// folder).
    async fn agents_bench() -> (
        SubagentManager,
        Arc<ThreadManager>,
        ThreadId,
        [tempfile::TempDir; 2],
    ) {
        let data = tempfile::tempdir().expect("data");
        let workspace = tempfile::tempdir().expect("workspace");
        let command = std::env::current_exe()
            .expect("a real executable")
            .display()
            .to_string();
        let mode = |id: &str| json!({"id": id, "name": id});
        let agent = |id: &str, modes: serde_json::Value, efforts: serde_json::Value| {
            json!({
                "id": id,
                "name": id.to_uppercase(),
                "command": command,
                "models": [
                    {"id": "chat", "name": "Chat"},
                    {"id": "coder", "name": "Coder"}
                ],
                "modes": modes,
                "efforts": efforts,
                "current_model": "chat"
            })
        };
        let mut fixed = agent("fixed", json!([mode("default")]), json!([]));
        fixed["working_dir"] =
            json!({"kind": "fixed_path", "path": workspace.path().display().to_string()});
        std::fs::write(
            data.path().join("acp-agents.json"),
            json!({"agents": [
                agent(
                    "deepseek",
                    json!([mode("default"), mode("accept-edits"), mode("plan"), mode("auto")]),
                    json!(["low", "high"]),
                ),
                agent("careful", json!([mode("default")]), json!([])),
                fixed,
            ]})
            .to_string(),
        )
        .expect("agent list");
        let agents = Arc::new(AcpAgentService::open(data.path()).expect("agents"));
        assert_eq!(agents.list().len(), 3, "every configured agent was read");

        let mut catalog = StaticHarnessCatalog::new();
        for harness in [
            Arc::new(FakeHarness::new()) as Arc<dyn Harness>,
            Arc::new(
                FakeHarness::new()
                    .with_kind(HarnessKind::Acp)
                    .with_model_efforts([
                        ("chat".into(), vec!["low".into(), "high".into()]),
                        ("coder".into(), vec!["low".into(), "high".into()]),
                    ])
                    .with_instances(["deepseek".to_owned(), "careful".to_owned()]),
            ),
        ] {
            catalog.register(harness);
        }
        let catalog: Arc<dyn HarnessCatalog> = Arc::new(catalog);
        let threads = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                HostId::new("host_local"),
                ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        let manager = SubagentManager::in_memory(
            Arc::clone(&threads),
            Arc::clone(&catalog),
            data.path().to_path_buf(),
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("subagents");
        manager.set_agents(Arc::clone(&agents));
        manager.set_models(Arc::new(crate::harness_models::HarnessModelService::new(
            catalog,
            None,
            Some(agents as Arc<dyn crate::harness_models::AgentModelSource>),
            None,
        )));
        manager.start();
        let parent = threads
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: HostId::new("host_local"),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: workspace.path().display().to_string(),
                model: "default".into(),
                prompt: "parent".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::FullAccess,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("parent")
            .thread_id;
        (manager, threads, parent, [data, workspace])
    }

    fn on(parent: &ThreadId, agent: &str) -> SpawnSubagentRequest {
        SpawnSubagentRequest {
            parent_thread: parent.clone(),
            task: "look into it".into(),
            harness: None,
            host: None,
            workspace: None,
            model: None,
            reasoning_effort: None,
            fast: None,
            isolation: SubagentIsolation::Shared,
            context: Default::default(),
            budget: Default::default(),
            launch: SubagentLaunch {
                agent_id: Some(agent.into()),
                ..SubagentLaunch::default()
            },
        }
    }

    #[tokio::test]
    async fn a_child_runs_on_the_configured_agent_it_names() {
        let (manager, threads, parent, _dirs) = agents_bench().await;
        let mut request = on(&parent, "deepseek");
        request.model = Some("chat".into());
        request.reasoning_effort = Some("high".into());
        let child = manager.spawn(request).await.expect("spawn");
        assert_eq!(child.harness, HarnessKind::Acp);
        assert_eq!(child.launch.agent_id.as_deref(), Some("deepseek"));
        assert!(!child.credential.shared_with_parent);
        let thread = child.child_thread_id.clone().expect("child");
        let meta = threads.thread_meta(&thread).await.expect("child thread");
        assert_eq!(meta.agent_id.as_deref(), Some("deepseek"));
        assert_eq!(meta.model, "chat");
        assert_eq!(meta.reasoning_effort.as_deref(), Some("high"));
        manager
            .wait(&child.subagent_id, Duration::from_secs(10))
            .await
            .expect("wait");

        // A plan child on an agent that advertises a plan mode.
        let mut request = on(&parent, "deepseek");
        request.launch.plan = true;
        let planner = manager.spawn(request).await.expect("plan");
        let thread = planner.child_thread_id.expect("child");
        let meta = threads.thread_meta(&thread).await.expect("child thread");
        assert_eq!(meta.runtime_mode, RuntimeMode::Plan);
        assert_eq!(meta.model, "default", "never the Claude parent's model");
        threads.shutdown().await;
    }

    #[tokio::test]
    async fn what_an_agent_does_not_offer_is_refused_before_anything_is_made() {
        let (manager, threads, parent, _dirs) = agents_bench().await;
        let refusal = |request: SpawnSubagentRequest| {
            let manager = manager.clone();
            async move {
                manager
                    .spawn(request)
                    .await
                    .expect_err("refused")
                    .to_string()
            }
        };

        let unknown = refusal(on(&parent, "nope")).await;
        assert!(unknown.contains("deepseek, careful, fixed"), "{unknown}");

        // The parent's full access is not one of its modes; a stricter
        // choice makes it runnable.
        let mode = refusal(on(&parent, "careful")).await;
        assert!(mode.contains("it offers approval_required"), "{mode}");
        let mut plan = on(&parent, "careful");
        plan.launch.plan = true;
        assert!(refusal(plan).await.contains("no plan mode"));

        let mut effort = on(&parent, "careful");
        effort.launch.mode = Some(RuntimeMode::ApprovalRequired);
        effort.reasoning_effort = Some("high".into());
        assert!(refusal(effort).await.contains("no effort setting"));
        let mut effort = on(&parent, "deepseek");
        effort.reasoning_effort = Some("max".into());
        assert!(refusal(effort).await.contains("low, high"));
        let mut fast = on(&parent, "deepseek");
        fast.fast = Some(true);
        assert!(refusal(fast).await.contains("no fast tier"));
        let mut model = on(&parent, "deepseek");
        model.model = Some("gpt".into());
        let model = refusal(model).await;
        assert!(model.contains("chat, coder"), "{model}");

        assert!(manager.list(None, true).await.is_empty());

        let mut careful = on(&parent, "careful");
        careful.launch.mode = Some(RuntimeMode::ApprovalRequired);
        manager.spawn(careful).await.expect("a mode it offers");
        threads.shutdown().await;
    }

    #[tokio::test]
    async fn an_agent_with_its_own_folder_takes_no_worktree() {
        let data = tempfile::tempdir().expect("data");
        let folder = tempfile::tempdir().expect("folder");
        let spec = rein_protocol::AcpAgentSpec {
            id: "fixed".into(),
            name: "Fixed".into(),
            command: std::env::current_exe()
                .expect("a real executable")
                .display()
                .to_string(),
            args: Vec::new(),
            env: Default::default(),
            working_dir: rein_protocol::AcpWorkingDir::FixedPath {
                path: folder.path().display().to_string(),
            },
        };
        let agents = Arc::new(AcpAgentService::open(data.path()).expect("agents"));
        agents.add(spec).expect("add");
        let catalog: Arc<dyn HarnessCatalog> = Arc::new(StaticHarnessCatalog::with(Arc::new(
            rein_harness::GenericAcpHarness::new(
                Arc::clone(&agents) as Arc<dyn rein_harness::AcpAgentConfigSource>
            ),
        )));
        let threads = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                HostId::new("host_local"),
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
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("subagents");
        manager.set_agents(agents);
        let target = Target::from_peer(HarnessKind::Acp, Some("fixed")).expect("target");
        let error = manager
            .inner
            .check_runs(
                &target,
                RuntimeMode::ApprovalRequired,
                SubagentIsolation::Worktree,
                Chosen::default(),
                None,
            )
            .await
            .expect_err("no worktree");
        assert!(
            error.to_string().contains("own configured folder"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn configured_agents_are_listed_as_targets() {
        let (manager, threads, _parent, _dirs) = agents_bench().await;
        let listed = manager.inner.local_capabilities().await;
        let deepseek = listed
            .iter()
            .find(|entry| entry.agent.as_deref() == Some("deepseek"))
            .expect("deepseek");
        assert_eq!(deepseek.harness, "acp");
        assert_eq!(deepseek.agent_name.as_deref(), Some("DEEPSEEK"));
        assert!(deepseek.modes.contains(&RuntimeMode::Plan));
        assert_eq!(deepseek.models_status, "ready");
        let chat = &deepseek.models[0];
        assert_eq!((chat.id.as_str(), chat.default), ("chat", true));
        assert_eq!(chat.efforts, ["low", "high"]);
        let claude = listed
            .iter()
            .find(|entry| entry.harness == "claude-code")
            .expect("claude");
        assert_eq!(claude.agent, None);
        assert!(claude.modes.contains(&RuntimeMode::Plan));
        threads.shutdown().await;
    }
}
