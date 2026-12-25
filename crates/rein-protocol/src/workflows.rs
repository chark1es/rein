//! Durable multi-stage workflows (ADR-152).
//!
//! A workflow is a TOML file in the daemon's `workflows` folder that chains
//! agent turns, shell commands, questions for the person and conditional
//! stops. The daemon owns the definitions, the runs and every checkpoint;
//! these types are the wire view of them. Clients start, answer, cancel and
//! retry runs; they never send a definition, so a step's command only ever
//! comes from a file on the computer itself.
//!
//! Workflows ship behind Settings → Labs → Workflows, per computer and off by
//! default. While it is off, reads still answer (so the page can explain what
//! is there) and every request that would start or advance work is refused.

use std::collections::BTreeMap;

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::ThreadId;

/// Most runs one `Runs` request returns.
pub const WORKFLOW_RUNS_PAGE_MAX: u32 = 200;

/// A durable run id (`wfr_` followed by a UUID v7, so ids sort by start).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub struct WorkflowRunId(pub String);

impl WorkflowRunId {
    /// A new time-sortable id.
    pub fn generate() -> Self {
        Self(format!("wfr_{}", uuid::Uuid::now_v7()))
    }

    /// Borrows the id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for WorkflowRunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// This computer's workflow settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowSettings {
    /// Settings → Labs → Workflows. Off by default. While off no run starts or
    /// advances; runs that were active hold at their next step and continue
    /// when it is turned on again.
    #[serde(default)]
    pub enabled: bool,
}

/// The settings, with what this connection may do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowSettingsView {
    /// The settings.
    pub settings: WorkflowSettings,
    /// The folder the daemon reads definitions from, as the computer names it.
    pub dir: String,
    /// Whether this connection may change the settings and reveal webhook
    /// paths (it holds `admin`).
    pub editable: bool,
    /// Whether this connection may start, answer, cancel and retry runs (it
    /// holds `approve`).
    pub can_run: bool,
}

/// What a step does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepKind {
    /// Start a thread with a harness and wait for its turn to finish.
    Agent,
    /// Run a command in a project folder.
    Shell,
    /// Ask the person to pick one of a few choices.
    Ask,
    /// End the run here.
    Stop,
}

/// One input on the start form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowPayloadField {
    /// Key under `payload.` in templates.
    pub name: String,
    /// Label on the form; the name when the file gives none.
    pub label: String,
    /// The form refuses to start without it.
    pub required: bool,
    /// Several lines.
    pub multiline: bool,
    /// Prefilled value, and the value scheduled runs use.
    pub default: Option<String>,
}

/// One step as the definition lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowStepInfo {
    /// The step's id, unique in its workflow.
    pub id: String,
    /// What it does.
    pub kind: WorkflowStepKind,
    /// A short description: the harness, the command, the question or the
    /// stop reason.
    pub summary: String,
    /// Whether it carries an `if` condition.
    pub conditional: bool,
}

/// One definition file, parsed or not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowDefinition {
    /// The file name without `.toml`; how runs, the CLI and the webhook name
    /// the workflow.
    pub name: String,
    /// The file's name in the workflows folder.
    pub file: String,
    /// Why the file cannot be used, in plain words with a line number when
    /// the TOML parser gave one. Everything below is empty when set.
    pub error: Option<String>,
    /// The definition's `version`.
    pub version: u32,
    /// Display title; the name when the file gives none.
    pub title: String,
    /// One or two sentences from the file.
    pub description: Option<String>,
    /// The steps in order.
    pub steps: Vec<WorkflowStepInfo>,
    /// The start form.
    pub payload: Vec<WorkflowPayloadField>,
    /// The schedule, described in English ("Daily at 09:30 (Europe/Berlin)")
    /// for the CLI. A client formats `schedule_spec` in its own language.
    pub schedule: Option<String>,
    /// The schedule itself. Absent from a daemon that predates it.
    #[serde(default)]
    #[ts(optional)]
    pub schedule_spec: Option<crate::schedules::ScheduleSpec>,
    /// The IANA zone the schedule runs in. Absent from a daemon that
    /// predates it.
    #[serde(default)]
    #[ts(optional)]
    pub schedule_timezone: Option<String>,
    /// The next scheduled run.
    pub next_run_at: Option<DateTime<Utc>>,
    /// Whether the file turns its webhook on.
    pub webhook: bool,
    /// How many runs may be active at once.
    pub concurrency: u32,
    /// Runs running or waiting for an answer.
    pub active_runs: u32,
    /// Runs waiting for a free slot.
    pub queued_runs: u32,
}

/// Where a run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    /// Waiting for a free slot under the workflow's concurrency limit.
    Queued,
    /// A step is running, or the next one is about to.
    Running,
    /// An `ask` step waits for the person.
    Waiting,
    /// Every step finished.
    Succeeded,
    /// A `stop` step ended it.
    Stopped,
    /// A step failed or was interrupted; Retry runs that step again.
    Failed,
    /// The person cancelled it.
    Cancelled,
}

impl WorkflowRunStatus {
    /// Whether the run is over.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Stopped | Self::Failed | Self::Cancelled
        )
    }

    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Succeeded => "succeeded",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Reads the stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "succeeded" => Self::Succeeded,
            "stopped" => Self::Stopped,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
}

/// Where one step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepStatus {
    /// Not reached yet.
    Pending,
    /// Running now.
    Running,
    /// An `ask` waiting for the person.
    Waiting,
    /// Finished and checkpointed.
    Succeeded,
    /// Its `if` condition was false.
    Skipped,
    /// It ran and failed.
    Failed,
    /// The daemon stopped while it ran, so its result is unknown.
    Interrupted,
    /// The run was cancelled while it ran.
    Cancelled,
}

impl WorkflowStepStatus {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Succeeded => "succeeded",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }

    /// Reads the stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "succeeded" => Self::Succeeded,
            "skipped" => Self::Skipped,
            "failed" => Self::Failed,
            "interrupted" => Self::Interrupted,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
}

/// What started a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTrigger {
    /// The person, from the page or `reind workflow run`.
    Manual,
    /// The workflow's schedule.
    Schedule,
    /// A POST to the workflow's webhook path.
    Webhook,
}

impl WorkflowTrigger {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Schedule => "schedule",
            Self::Webhook => "webhook",
        }
    }

    /// Reads the stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "manual" => Self::Manual,
            "schedule" => Self::Schedule,
            "webhook" => Self::Webhook,
            _ => return None,
        })
    }
}

/// A question a run is waiting on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowAsk {
    /// The run.
    pub run_id: WorkflowRunId,
    /// The workflow's name.
    pub workflow: String,
    /// The workflow's title.
    pub workflow_title: String,
    /// The `ask` step.
    pub step_id: String,
    /// The question.
    pub title: String,
    /// More context, when the step gives some.
    pub body: Option<String>,
    /// The answers, in the file's order.
    pub choices: Vec<String>,
    /// When the run started waiting.
    pub asked_at: DateTime<Utc>,
}

/// One run in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowRunSummary {
    /// The run.
    pub run_id: WorkflowRunId,
    /// The workflow's name.
    pub workflow: String,
    /// The workflow's title when the run started.
    pub title: String,
    /// The definition version the run executes.
    pub version: u32,
    /// What started it.
    pub trigger: WorkflowTrigger,
    /// Where it is.
    pub status: WorkflowRunStatus,
    /// The step running, waiting or failed, when there is one.
    pub current_step: Option<String>,
    /// Why it failed or stopped.
    pub detail: Option<String>,
    /// Its open question.
    pub ask: Option<WorkflowAsk>,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// Its last change.
    pub updated_at: DateTime<Utc>,
    /// When it ended.
    pub finished_at: Option<DateTime<Utc>>,
}

/// One step of one run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowStepRun {
    /// The step's id.
    pub id: String,
    /// What it does.
    pub kind: WorkflowStepKind,
    /// The definition's summary of it.
    pub summary: String,
    /// Where it is.
    pub status: WorkflowStepStatus,
    /// The agent's final message, the command's output, the chosen answer or
    /// the stop reason. Long output keeps its end.
    pub output: Option<String>,
    /// A shell step's exit code.
    pub exit_code: Option<i32>,
    /// An agent step's thread.
    pub thread_id: Option<ThreadId>,
    /// Why it failed or was interrupted.
    pub error: Option<String>,
    /// When it started.
    pub started_at: Option<DateTime<Utc>>,
    /// When it ended.
    pub finished_at: Option<DateTime<Utc>>,
}

/// A run with every step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowRunDetail {
    /// The run.
    pub summary: WorkflowRunSummary,
    /// The payload as JSON. A webhook's credentials and secret path are
    /// already removed.
    pub payload: String,
    /// The steps in order, including the ones not reached.
    pub steps: Vec<WorkflowStepRun>,
}

/// Why a [`crate::Event::WorkflowChanged`] was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowChangeReason {
    /// A definition file was added, edited or removed.
    Definitions,
    /// A run changed state.
    Run,
    /// A run is waiting for an answer; the event carries the question.
    Ask,
    /// The Labs switch changed.
    Settings,
}

/// One workflow operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkflowRequest {
    /// The Labs switch and the definitions folder.
    GetSettings,
    /// Turn workflows on or off on this computer.
    SetSettings {
        /// The new settings.
        settings: WorkflowSettings,
    },
    /// Every definition file, with parse errors.
    List,
    /// Recent runs, newest first, plus every run that is still active.
    Runs {
        /// Only this workflow's runs.
        #[serde(default)]
        #[ts(optional = nullable)]
        workflow: Option<String>,
        /// At most this many finished runs, up to [`WORKFLOW_RUNS_PAGE_MAX`].
        #[serde(default)]
        #[ts(optional = nullable)]
        limit: Option<u32>,
    },
    /// One run with its steps.
    Run {
        /// The run.
        run_id: WorkflowRunId,
    },
    /// Every open question.
    Asks,
    /// Start a run.
    Start {
        /// The workflow's name.
        workflow: String,
        /// Form values by field name. Values are data: they reach a shell
        /// step only as environment variables or standard input.
        #[serde(default)]
        payload: BTreeMap<String, String>,
    },
    /// Answer a run's question.
    Answer {
        /// The run.
        run_id: WorkflowRunId,
        /// The `ask` step.
        step_id: String,
        /// One of the step's choices.
        choice: String,
    },
    /// Cancel a run: a running command is ended and an agent turn is stopped.
    Cancel {
        /// The run.
        run_id: WorkflowRunId,
    },
    /// Run a failed run's failed step again, keeping every earlier
    /// checkpoint.
    Retry {
        /// The run.
        run_id: WorkflowRunId,
    },
    /// Reveal a workflow's secret webhook path to an admin.
    WebhookUrl {
        /// The workflow's name.
        workflow: String,
    },
    /// Replace a workflow's webhook path; the old one answers 404.
    RotateWebhook {
        /// The workflow's name.
        workflow: String,
    },
}

impl WorkflowRequest {
    /// The pairing scope a device needs.
    ///
    /// Reading is `view`. Starting, answering, cancelling and retrying are
    /// `approve`: the steps are fixed by a file on the computer, and the
    /// request only supplies data or a decision, like answering an agent's
    /// approval. The Labs switch and the webhook secret are `admin`.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Approve, View};
        match self {
            Self::GetSettings | Self::List | Self::Runs { .. } | Self::Run { .. } | Self::Asks => {
                View
            }
            Self::Start { .. } | Self::Answer { .. } | Self::Cancel { .. } | Self::Retry { .. } => {
                Approve
            }
            Self::SetSettings { .. } | Self::WebhookUrl { .. } | Self::RotateWebhook { .. } => {
                Admin
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_round_trip_their_stored_spelling() {
        for status in [
            WorkflowRunStatus::Queued,
            WorkflowRunStatus::Running,
            WorkflowRunStatus::Waiting,
            WorkflowRunStatus::Succeeded,
            WorkflowRunStatus::Stopped,
            WorkflowRunStatus::Failed,
            WorkflowRunStatus::Cancelled,
        ] {
            assert_eq!(WorkflowRunStatus::parse(status.as_str()), Some(status));
        }
        for status in [
            WorkflowStepStatus::Pending,
            WorkflowStepStatus::Running,
            WorkflowStepStatus::Waiting,
            WorkflowStepStatus::Succeeded,
            WorkflowStepStatus::Skipped,
            WorkflowStepStatus::Failed,
            WorkflowStepStatus::Interrupted,
            WorkflowStepStatus::Cancelled,
        ] {
            assert_eq!(WorkflowStepStatus::parse(status.as_str()), Some(status));
        }
    }

    #[test]
    fn writes_need_more_than_view() {
        use crate::connect::PairScope;
        assert_eq!(WorkflowRequest::List.required_scope(), PairScope::View);
        assert_eq!(
            WorkflowRequest::Start {
                workflow: "w".into(),
                payload: BTreeMap::new(),
            }
            .required_scope(),
            PairScope::Approve
        );
        assert_eq!(
            WorkflowRequest::WebhookUrl {
                workflow: "w".into()
            }
            .required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            WorkflowRequest::SetSettings {
                settings: WorkflowSettings { enabled: true }
            }
            .required_scope(),
            PairScope::Admin
        );
    }

    #[test]
    fn an_empty_start_payload_is_optional_on_the_wire() {
        let request: WorkflowRequest =
            serde_json::from_value(serde_json::json!({ "type": "start", "workflow": "w" }))
                .expect("parse");
        assert_eq!(
            request,
            WorkflowRequest::Start {
                workflow: "w".into(),
                payload: BTreeMap::new()
            }
        );
    }
}
