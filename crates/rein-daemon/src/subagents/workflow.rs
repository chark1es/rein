//! Workflow steps on the account's other computers (ADR-152, ADR-157).
//!
//! A step travels as a subagent does: the same peer route, checked by the same
//! keys, answered by the same requests (`spawn`, `get`, `follow_up`,
//! `cancel`). Older peers understand these requests. Both computers need
//! the start registry changes for a lookup or cancellation to wait for a
//! concurrent start after a lost reply. A step has no parent thread and so
//! no record here: the workflow's own store remembers it, and
//! the subagent id it chose makes a repeated `spawn` answer with the child it
//! already started. Approvals are asked on the other computer, where the child
//! is an ordinary thread.

use std::time::Duration;

use rein_protocol::{
    HostId, RuntimeMode, SubagentBudget, SubagentContext, SubagentId, SubagentIsolation,
    SubagentLaunch, ThreadId,
};
use serde_json::Value;

use super::SubagentManager;
use super::follow::CallError;
use super::wire::{RemoteFollowUp, RemoteSpawn, RemoteState, RemoteWorkspace, SubagentRef};
use crate::workflows::remote::{Computers, LinkError, RemoteRun, RemoteStart};

/// How long starting a child may take there.
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// How long any other request may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Turns and tokens a step may use. A step is limited by its time, as one on
/// this computer is; without a number the other computer would apply the
/// limits it has for subagents.
const MAX_TURNS: u32 = 10_000;
const MAX_TOKENS: u64 = 1_000_000_000_000;

impl From<CallError> for LinkError {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Refused(error) if error.kind == "not_found" => Self::Gone(error.message),
            CallError::Refused(error) => Self::Refused(error.message),
            CallError::NotSent(reason) => Self::NotSent(reason),
            CallError::Lost(reason) => Self::Lost(reason),
        }
    }
}

impl SubagentManager {
    async fn ask<T: serde::Serialize>(
        &self,
        host: &HostId,
        method: &'static str,
        params: &T,
        timeout: Duration,
    ) -> Result<Value, LinkError> {
        let params =
            serde_json::to_value(params).map_err(|error| LinkError::Refused(error.to_string()))?;
        Ok(self.inner.call(host, method, params, timeout).await?)
    }
}

#[async_trait::async_trait]
impl Computers for SubagentManager {
    fn resolve(&self, computer: &str) -> Result<Option<HostId>, String> {
        if self
            .is_this_computer(computer)
            .map_err(|error| error.to_string())?
        {
            return Ok(None);
        }
        self.inner
            .resolve_peer(&HostId::new(computer))
            .map(|peer| Some(peer.host))
            .map_err(|error| error.to_string())
    }

    fn name(&self, host: &HostId) -> Option<String> {
        self.computers()
            .into_iter()
            .find(|(_, known, _)| known == host)
            .map(|(name, _, _)| name)
    }

    async fn start(
        &self,
        host: &HostId,
        id: &SubagentId,
        start: RemoteStart,
    ) -> Result<(), LinkError> {
        let spawn = RemoteSpawn {
            subagent_id: id.clone(),
            // No thread here started it; the id only fills the child's record.
            parent_thread_id: ThreadId::new(id.as_str()),
            task: start.prompt.clone(),
            prompt: start.prompt,
            harness: start.harness,
            chosen: super::capabilities::Chosen {
                model: super::names_a_model(Some(&start.model)),
                ..Default::default()
            },
            model: start.model,
            isolation: SubagentIsolation::Shared,
            context: SubagentContext::None,
            budget: SubagentBudget {
                max_turns: Some(MAX_TURNS),
                // This computer stops the step at its limit. If it is gone by
                // then, the child still ends by itself.
                max_wall_time_secs: Some(start.limit.as_secs().saturating_add(60)),
                max_tokens: Some(MAX_TOKENS),
            },
            runtime_mode: start.mode,
            grant: None,
            reasoning_effort: None,
            fast: false,
            launch: SubagentLaunch {
                agent_id: start.agent_id,
                ..SubagentLaunch::default()
            },
            parent_depth: 0,
            workspace: RemoteWorkspace {
                requested: Some(start.project),
                ..RemoteWorkspace::default()
            },
        };
        self.ask(host, "spawn", &spawn, START_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn state(&self, host: &HostId, id: &SubagentId) -> Result<RemoteRun, LinkError> {
        let params = SubagentRef {
            subagent_id: id.clone(),
        };
        let answer = self.ask(host, "get", &params, CALL_TIMEOUT).await?;
        let view = serde_json::from_value::<RemoteState>(answer)
            .map_err(|_| {
                LinkError::Refused("its answer is not one this rein can read; update rein".into())
            })?
            .view;
        let result = view.result.unwrap_or_default();
        Ok(RemoteRun {
            state: view.state,
            finished_at: view.finished_at,
            text: result.text,
            error: result.error,
        })
    }

    async fn follow_up(
        &self,
        host: &HostId,
        id: &SubagentId,
        message: String,
        mode: RuntimeMode,
    ) -> Result<(), LinkError> {
        let params = RemoteFollowUp {
            subagent_id: id.clone(),
            message,
            runtime_mode: mode,
            grant: None,
        };
        self.ask(host, "follow_up", &params, CALL_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn stop(&self, host: &HostId, id: &SubagentId) -> Result<(), LinkError> {
        let params = SubagentRef {
            subagent_id: id.clone(),
        };
        self.ask(host, "cancel", &params, CALL_TIMEOUT)
            .await
            .map(|_| ())
    }

    fn hold(&self, host: &HostId) {
        self.inner.followers.hold_for_workflow(host);
    }

    fn release(&self, host: &HostId, id: &SubagentId) {
        self.inner.followers.release_from_workflow(host);
        // A link looks whether it is still needed when an answer arrives, so
        // one last question lets it close.
        let (manager, host, id) = (self.clone(), host.clone(), id.clone());
        tokio::spawn(async move {
            let _ = manager.state(&host, &id).await;
        });
    }
}
