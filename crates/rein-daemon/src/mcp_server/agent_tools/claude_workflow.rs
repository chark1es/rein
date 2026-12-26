//! Stopping a workflow Claude Code runs by itself (its `Workflow` tool),
//! while the conversation around it goes on.

use rein_harness::NativeWorkflow;
use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, ToolAnnotations, ToolDefinition};
use rein_protocol::{NativeSubagentStatus, ThreadId};
use serde_json::{Value, json};

use super::{AgentToolsProvider, structured, write_tool};
use crate::threads::{ManagerError, NativeWorkflowStop};

const STOP: &str = "claude_workflow_stop";

/// The tools this module answers.
pub(super) const NAMES: &[&str] = &[STOP];

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    task_id: String,
    thread_id: Option<String>,
}

impl StopArgs {
    fn parse(args: &Value) -> Result<Self, ToolError> {
        let mut parsed: Self = serde_json::from_value(args.clone())
            .map_err(|_| ToolError::invalid("Expected task_id, and optionally thread_id"))?;
        parsed.task_id = parsed.task_id.trim().to_owned();
        if parsed.task_id.is_empty() {
            return Err(ToolError::invalid("`task_id` is required"));
        }
        parsed.thread_id = parsed
            .thread_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        Ok(parsed)
    }
}

pub(super) fn definitions() -> Vec<ToolDefinition> {
    let mut stop = write_tool(
        STOP,
        "Stop one running Claude Code workflow (started with Claude's Workflow tool) and the agents it coordinates. Only the workflow stops: the conversation, its turn and its other background work go on. An unknown `task_id` stops nothing and lists the workflows that run. `status` is `stopped` once Claude reported the end; `stop_requested` means it has not yet.",
        json!({
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "The workflow's coordinator task id, as the Workflow tool's result or thread_status names it. The id of the tool call that launched it also works."
                },
                "thread_id": {
                    "type": "string",
                    "description": "The thread whose Claude session runs the workflow. Omit for this thread."
                }
            },
            "required": ["task_id"],
            "additionalProperties": false
        }),
    );
    stop.annotations = Some(ToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(true),
        idempotent_hint: Some(true),
        ..ToolAnnotations::default()
    });
    vec![stop]
}

impl AgentToolsProvider {
    pub(super) async fn call_claude_workflow(
        &self,
        scope: &McpScope,
        name: &str,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        if name != STOP {
            return Err(ToolError::invalid(format!("unknown tool `{name}`")));
        }
        let args = StopArgs::parse(args)?;
        let caller = Self::calling_thread(scope)?;
        let thread_id = args.thread_id.map_or_else(|| caller.clone(), ThreadId::new);
        if thread_id != caller {
            self.authorized_target(scope, &thread_id).await?;
        }
        match self
            .manager
            .stop_native_workflow(&thread_id, &args.task_id)
            .await
        {
            Ok(mut stop) => {
                // The label is the agent's own words and can hold anything.
                stop.workflow.label = stop.workflow.label.map(|label| self.redactor.title(&label));
                Ok(stop_result(&thread_id, &stop))
            }
            Err(error @ ManagerError::NotFound(_)) => {
                let running = self
                    .manager
                    .native_workflows(&thread_id)
                    .await
                    .unwrap_or_default();
                Err(ToolError::tool(
                    self.redactor
                        .redact(&format!("{error}. {}", running_text(&running))),
                ))
            }
            Err(error) => Err(ToolError::tool(self.redactor.redact(&error.to_string()))),
        }
    }
}

fn named(workflow: &NativeWorkflow) -> String {
    match &workflow.label {
        Some(label) => format!("{} ({label})", workflow.task_id),
        None => workflow.task_id.clone(),
    }
}

fn running_text(workflows: &[NativeWorkflow]) -> String {
    let running = workflows
        .iter()
        .filter(|workflow| !workflow.status.is_terminal())
        .map(named)
        .collect::<Vec<_>>();
    if running.is_empty() {
        "No workflow is running there.".into()
    } else {
        format!("Running workflows: {}", running.join(", "))
    }
}

fn stop_result(thread_id: &ThreadId, stop: &NativeWorkflowStop) -> CallToolResult {
    let name = named(&stop.workflow);
    let (status, ended) = match stop.workflow.status {
        NativeSubagentStatus::Completed => ("completed", "completed"),
        NativeSubagentStatus::Failed => ("failed", "failed"),
        NativeSubagentStatus::Stopped => ("stopped", "been stopped"),
        NativeSubagentStatus::Running | NativeSubagentStatus::AwaitingApproval => {
            ("stop_requested", "")
        }
    };
    let text = if status == "stop_requested" {
        format!(
            "Claude took the request to stop workflow {name} but has not reported it stopped yet. Call this again to check."
        )
    } else if stop.already_ended {
        format!("Workflow {name} had already {ended}; nothing was stopped.")
    } else if status == "stopped" {
        format!("Stopped workflow {name}. The conversation goes on.")
    } else {
        format!("Workflow {name} {ended} before the stop reached it.")
    };
    structured(
        text,
        json!({
            "thread_id": thread_id,
            "task_id": stop.workflow.task_id,
            "label": stop.workflow.label,
            "status": status,
            "already_ended": stop.already_ended,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(status: NativeSubagentStatus, already_ended: bool) -> (String, Value) {
        let result = stop_result(
            &ThreadId::new("thr_a"),
            &NativeWorkflowStop {
                workflow: NativeWorkflow {
                    task_id: "w1".into(),
                    tool_call_id: Some("toolu_W".into()),
                    label: Some("review".into()),
                    status,
                },
                already_ended,
            },
        );
        (
            result.text_output(),
            result.structured_content.expect("structured"),
        )
    }

    #[test]
    fn the_definitions_match_the_names() {
        let tools = definitions();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, NAMES);
        let hints = tools[0].annotations.as_ref().expect("annotations");
        assert!(!hints.read_only());
        assert_eq!(hints.destructive_hint, Some(true));
    }

    #[test]
    fn arguments_are_trimmed_and_checked() {
        let parsed = StopArgs::parse(&json!({"task_id": " w1 ", "thread_id": " "})).expect("args");
        assert_eq!(
            parsed,
            StopArgs {
                task_id: "w1".into(),
                thread_id: None
            }
        );
        for bad in [
            Value::Null,
            json!({}),
            json!({"task_id": "  "}),
            json!({"task_id": 3}),
            json!({"task_id": "w1", "force": true}),
        ] {
            assert!(StopArgs::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_reported_end_reads_as_stopped() {
        let (text, value) = stop(NativeSubagentStatus::Stopped, false);
        assert_eq!(value["status"], "stopped");
        assert!(text.starts_with("Stopped workflow w1 (review)"), "{text}");

        let (text, value) = stop(NativeSubagentStatus::Running, false);
        assert_eq!(value["status"], "stop_requested");
        assert!(text.contains("has not reported it stopped"), "{text}");

        let (text, value) = stop(NativeSubagentStatus::Completed, false);
        assert_eq!(value["status"], "completed");
        assert!(text.contains("before the stop reached it"), "{text}");

        let (text, value) = stop(NativeSubagentStatus::Completed, true);
        assert_eq!(value["already_ended"], true);
        assert!(text.contains("had already completed"), "{text}");
    }

    #[test]
    fn an_unknown_id_lists_only_running_workflows() {
        let workflow = |id: &str, status| NativeWorkflow {
            task_id: id.into(),
            tool_call_id: None,
            label: None,
            status,
        };
        assert_eq!(
            running_text(&[
                workflow("w1", NativeSubagentStatus::Stopped),
                workflow("w2", NativeSubagentStatus::Running),
            ]),
            "Running workflows: w2"
        );
        assert_eq!(running_text(&[]), "No workflow is running there.");
    }
}
