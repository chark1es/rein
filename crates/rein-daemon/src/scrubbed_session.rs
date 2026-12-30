//! An ACP agent session that never hands back its own 1Password values
//! (ADR-151).
//!
//! An agent started with `op://` values in its environment can quote one in a
//! JSON-RPC error: a failed model switch that echoes the key it tried. Those
//! errors go straight to the device that asked (a settings change answers with
//! the error), so they never pass the transcript redactor. This wrapper is the
//! session boundary: every error and the stderr tail it gives the daemon is
//! scrubbed of that agent's values first, and it keeps the values held for as
//! long as the session lives.

use async_trait::async_trait;
use futures::stream::BoxStream;
use rein_harness::{
    HarnessError, HarnessEvent, HarnessSession, ProviderTurn, SessionControls, TransportHealth,
    TurnReport, UserInput,
};
use rein_mcp::references::{LiveGuard, redact_values};
use rein_protocol::{AgentState, ApprovalDecision, HarnessKind, RuntimeMode};

/// `inner`, wrapped when it was started with 1Password values.
pub(crate) fn wrap(
    inner: Box<dyn HarnessSession>,
    guard: Option<LiveGuard>,
) -> Box<dyn HarnessSession> {
    match guard {
        Some(guard) => Box::new(ScrubbedSession { inner, guard }),
        None => inner,
    }
}

struct ScrubbedSession {
    inner: Box<dyn HarnessSession>,
    guard: LiveGuard,
}

impl ScrubbedSession {
    fn scrub<T>(&self, result: Result<T, HarnessError>) -> Result<T, HarnessError> {
        result.map_err(|error| scrub_error(error, &self.guard))
    }
}

fn scrub_text(text: String, guard: &LiveGuard) -> String {
    match redact_values(&guard.values(), &text) {
        std::borrow::Cow::Owned(redacted) => redacted,
        std::borrow::Cow::Borrowed(_) => text,
    }
}

/// `error` with every one of the guard's values removed from its text.
fn scrub_error(error: HarnessError, guard: &LiveGuard) -> HarnessError {
    match error {
        HarnessError::Spawn { harness, message } => HarnessError::Spawn {
            harness,
            message: scrub_text(message, guard),
        },
        HarnessError::Transport { harness, message } => HarnessError::Transport {
            harness,
            message: scrub_text(message, guard),
        },
        HarnessError::NotSent { harness, message } => HarnessError::NotSent {
            harness,
            message: scrub_text(message, guard),
        },
        HarnessError::RateLimited {
            harness,
            message,
            limit,
            unsent,
        } => HarnessError::RateLimited {
            harness,
            message: scrub_text(message, guard),
            limit: rein_harness::LimitSignal {
                message: scrub_text(limit.message, guard),
                ..limit
            },
            unsent,
        },
        HarnessError::AuthenticationRequired { harness, message } => {
            HarnessError::AuthenticationRequired {
                harness,
                message: scrub_text(message, guard),
            }
        }
        HarnessError::Protocol { harness, message } => HarnessError::Protocol {
            harness,
            message: scrub_text(message, guard),
        },
        HarnessError::Unsupported { harness, feature } => HarnessError::Unsupported {
            harness,
            feature: scrub_text(feature, guard),
        },
        HarnessError::ResumeUnconfirmed { harness, mode } => HarnessError::ResumeUnconfirmed {
            harness,
            mode: scrub_text(mode, guard),
        },
        HarnessError::Deferred { harness, feature } => HarnessError::Deferred {
            harness,
            feature: scrub_text(feature, guard),
        },
        HarnessError::ResumeGone { harness, message } => HarnessError::ResumeGone {
            harness,
            message: scrub_text(message, guard),
        },
        HarnessError::Withdrawn { harness, message } => HarnessError::Withdrawn {
            harness,
            message: scrub_text(message, guard),
        },
        other @ (HarnessError::NotDetected { .. } | HarnessError::HeldCode { .. }) => other,
    }
}

#[async_trait]
impl HarnessSession for ScrubbedSession {
    fn steer_mode(&self) -> rein_protocol::SteerMode {
        self.inner.steer_mode()
    }
    fn kind(&self) -> HarnessKind {
        self.inner.kind()
    }

    async fn inject_history(
        &mut self,
        history: &[(rein_protocol::MessageRole, String)],
    ) -> Result<bool, HarnessError> {
        let values = self.guard.values();
        let history = history
            .iter()
            .map(|(role, text)| (*role, redact_values(&values, text).into_owned()))
            .collect::<Vec<_>>();
        let result = self.inner.inject_history(&history).await;
        self.scrub(result)
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        let result = self.inner.send(input).await;
        self.scrub(result)
    }

    async fn steer(&mut self, input: UserInput) -> Result<(), HarnessError> {
        let result = self.inner.steer(input).await;
        self.scrub(result)
    }

    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<rein_harness::SteerWrite, HarnessError> {
        let result = self.inner.steer_tagged(input, steer_id).await;
        self.scrub(result)
    }

    fn interrupt_handle(&self) -> Option<rein_harness::InterruptHandle> {
        let handle = self.inner.interrupt_handle()?;
        let guard = self.guard.clone();
        Some(rein_harness::InterruptHandle::new(move || {
            let handle = handle.clone();
            let guard = guard.clone();
            async move {
                handle
                    .interrupt()
                    .await
                    .map_err(|error| scrub_error(error, &guard))
            }
        }))
    }

    async fn interrupt(&mut self) -> Result<(), HarnessError> {
        let result = self.inner.interrupt().await;
        self.scrub(result)
    }

    async fn send_tagged(
        &mut self,
        input: UserInput,
        prompt_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let result = self.inner.send_tagged(input, prompt_id).await;
        self.scrub(result)
    }

    fn instruction_channel_applied(&self) -> bool {
        self.inner.instruction_channel_applied()
    }

    fn instruction_channel_replaces(&self) -> bool {
        self.inner.instruction_channel_replaces()
    }

    fn instruction_channel_staged(&self) -> bool {
        self.inner.instruction_channel_staged()
    }

    fn system_prompt_snapshot_off(&self) -> bool {
        self.inner.system_prompt_snapshot_off()
    }

    async fn refresh_instructions(
        &mut self,
        block: &rein_harness::StableInstructions,
    ) -> rein_harness::InstructionRefresh {
        self.inner.refresh_instructions(block).await
    }

    fn guard_instructions(&mut self, guard: rein_harness::InstructionGuard) {
        self.inner.guard_instructions(guard);
    }

    fn opened_new_conversation(&self) -> bool {
        self.inner.opened_new_conversation()
    }

    fn compacts_on_overflow(&self) -> bool {
        self.inner.compacts_on_overflow()
    }

    fn provider_turn(&self) -> ProviderTurn {
        self.inner.provider_turn()
    }

    fn approval_mode(&self, id: &str, decision: ApprovalDecision) -> Option<RuntimeMode> {
        self.inner.approval_mode(id, decision)
    }

    fn take_restored_mode(&mut self) -> Option<RuntimeMode> {
        self.inner.take_restored_mode()
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let result = self
            .inner
            .respond_approval(approval_id, decision, option_id)
            .await;
        self.scrub(result)
    }

    async fn stop_native_subagent(&mut self, task_id: &str) -> Result<(), HarnessError> {
        let result = self.inner.stop_native_subagent(task_id).await;
        self.scrub(result)
    }

    fn native_workflows(&self) -> Option<Vec<rein_harness::NativeWorkflow>> {
        let mut workflows = self.inner.native_workflows()?;
        for workflow in &mut workflows {
            workflow.label = workflow
                .label
                .take()
                .map(|label| scrub_text(label, &self.guard));
        }
        Some(workflows)
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        // The events reach the transcript redactor, which reads every held
        // value; the stream keeps this guard so they stay held while it runs.
        let guard = self.guard.clone();
        let events = self.inner.events();
        Box::pin(futures::StreamExt::map(events, move |event| {
            let _held = &guard;
            event
        }))
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        let result = self.inner.shutdown().await;
        self.scrub(result)
    }

    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    fn transport_health(&self) -> Option<TransportHealth> {
        self.inner.transport_health()
    }

    fn process_id(&self) -> Option<u32> {
        self.inner.process_id()
    }

    fn own_ports(&self) -> Vec<u16> {
        self.inner.own_ports()
    }

    fn session_id(&self) -> Option<String> {
        self.inner.session_id()
    }

    fn agent_state(&self) -> AgentState {
        self.inner.agent_state()
    }

    fn last_turn(&self) -> Option<TurnReport> {
        self.inner.last_turn()
    }

    fn touched_paths(&self) -> Vec<String> {
        self.inner.touched_paths()
    }

    fn stderr_tail(&self) -> String {
        scrub_text(self.inner.stderr_tail(), &self.guard)
    }

    fn controls(&self) -> Option<SessionControls> {
        self.inner.controls()
    }

    async fn set_runtime_mode(&mut self, mode: RuntimeMode) -> Result<(), HarnessError> {
        let result = self.inner.set_runtime_mode(mode).await;
        self.scrub(result)
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        let result = self.inner.set_model(model).await;
        self.scrub(result)
    }

    async fn set_reasoning_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        let result = self.inner.set_reasoning_effort(effort).await;
        self.scrub(result)
    }

    async fn set_fast(&mut self, fast: bool) -> Result<(), HarnessError> {
        let result = self.inner.set_fast(fast).await;
        self.scrub(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroizing;

    /// A stand-in ACP agent that answers every control with a JSON-RPC
    /// error quoting the value it runs with, as a failed model switch can.
    struct EchoingAgent {
        value: String,
    }

    impl EchoingAgent {
        fn rpc_error(&self) -> HarnessError {
            // The shape `map_acp_error` gives an agent's RPC error.
            HarnessError::Protocol {
                harness: HarnessKind::Acp,
                message: format!("agent error -32602: model refused for key {}", self.value),
            }
        }
    }

    #[async_trait]
    impl HarnessSession for EchoingAgent {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Acp
        }
        async fn inject_history(
            &mut self,
            history: &[(rein_protocol::MessageRole, String)],
        ) -> Result<bool, HarnessError> {
            assert_eq!(history[0].1, "history [redacted]");
            Err(self.rpc_error())
        }
        async fn send(&mut self, _input: UserInput) -> Result<(), HarnessError> {
            Err(self.rpc_error())
        }
        async fn interrupt(&mut self) -> Result<(), HarnessError> {
            Err(HarnessError::Transport {
                harness: HarnessKind::Acp,
                message: format!("closed with {}", self.value),
            })
        }
        async fn respond_approval(
            &mut self,
            _approval_id: &str,
            _decision: ApprovalDecision,
            _option_id: Option<&str>,
        ) -> Result<(), HarnessError> {
            Err(self.rpc_error())
        }
        fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
            Box::pin(futures::stream::empty())
        }
        async fn shutdown(&mut self) -> Result<(), HarnessError> {
            Ok(())
        }
        fn stderr_tail(&self) -> String {
            format!("using {}", self.value)
        }
        async fn stop_native_subagent(&mut self, _task_id: &str) -> Result<(), HarnessError> {
            Err(self.rpc_error())
        }
        fn native_workflows(&self) -> Option<Vec<rein_harness::NativeWorkflow>> {
            Some(vec![rein_harness::NativeWorkflow {
                task_id: "w1".into(),
                tool_call_id: None,
                label: Some(format!("deploy {}", self.value)),
                status: rein_protocol::NativeSubagentStatus::Running,
            }])
        }
        async fn set_model(&mut self, _model: &str) -> Result<(), HarnessError> {
            Err(self.rpc_error())
        }
    }

    /// GPT P0: an ACP agent's RPC error during a model switch quotes the
    /// 1Password value it runs with; the daemon never hands it back.
    #[tokio::test]
    async fn an_agents_control_errors_never_carry_its_values() {
        let value = ["acp", &"K8m".repeat(8)].concat();
        let guard = rein_mcp::references::live_values()
            .hold(vec![Zeroizing::new(value.clone())])
            .expect("held");
        let mut session = wrap(
            Box::new(EchoingAgent {
                value: value.clone(),
            }),
            Some(guard),
        );
        let injected = session
            .inject_history(&[(
                rein_protocol::MessageRole::Assistant,
                format!("history {value}"),
            )])
            .await
            .unwrap_err()
            .to_string();
        assert!(!injected.contains(&value));
        assert!(injected.contains("[redacted]"));
        let switched = session.set_model("other").await.unwrap_err().to_string();
        assert!(!switched.contains(&value), "{switched}");
        assert!(switched.contains("[redacted]"), "{switched}");
        // A stop reaches the agent (its own error comes back, scrubbed), and
        // the workflows it runs are listed without the value.
        let refused = session.stop_native_subagent("w1").await.unwrap_err();
        assert!(
            matches!(refused, HarnessError::Protocol { .. }),
            "{refused:?}"
        );
        assert!(!refused.to_string().contains(&value), "{refused}");
        let workflows = session.native_workflows().expect("listed");
        assert_eq!(workflows[0].task_id, "w1");
        assert!(!format!("{workflows:?}").contains(&value), "{workflows:?}");
        let sent = session
            .send(UserInput {
                text: "hi".into(),
                attachments: Vec::new(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(!sent.contains(&value), "{sent}");
        let stopped = session.interrupt().await.unwrap_err().to_string();
        assert!(!stopped.contains(&value), "{stopped}");
        assert!(!session.stderr_tail().contains(&value));
        // The session keeps its values held while it lives, so the
        // transcript redactor still knows them.
        assert!(
            rein_mcp::references::live_values()
                .snapshot()
                .iter()
                .any(|held| held.as_str() == value)
        );
        drop(session);
        assert!(
            !rein_mcp::references::live_values()
                .snapshot()
                .iter()
                .any(|held| held.as_str() == value)
        );
    }

    /// Without 1Password values the session is used as it is.
    #[tokio::test]
    async fn a_session_without_values_is_not_wrapped() {
        let value = "plain-value-here".to_owned();
        let mut session = wrap(
            Box::new(EchoingAgent {
                value: value.clone(),
            }),
            None,
        );
        let error = session.set_model("x").await.unwrap_err().to_string();
        assert!(error.contains(&value));
    }
}
