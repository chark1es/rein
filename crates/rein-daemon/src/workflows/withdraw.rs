//! Taking back an open question without answering it.
//!
//! A withdrawn question ends the way its own time limit would: with
//! `on_timeout = "continue"` the step is skipped and the run goes on, and
//! otherwise the run fails at the question, where Retry asks it again. No
//! choice is ever recorded, so a withdrawal cannot pass for an answer.

use rein_protocol::{WorkflowRunId, WorkflowRunStatus, WorkflowStepStatus};

use super::{Action, Result, StepOutcome, WorkflowError, WorkflowService, definition};

fn not_open() -> WorkflowError {
    WorkflowError::Conflict(
        "This question is not open: it was answered or its run moved on.".into(),
    )
}

impl WorkflowService {
    /// Withdraws the question `step_id` of a run is waiting on. `reason` is
    /// shown as the step's error; it is not the person's own words, so the run
    /// counts as untrusted once it carries one.
    pub async fn withdraw(
        &self,
        run_id: &WorkflowRunId,
        step_id: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        self.require_on()?;
        let run = self.known_run(run_id).await?;
        if run.status != WorkflowRunStatus::Waiting {
            return Err(not_open());
        }
        let index = run.step_index;
        let row = self
            .inner
            .store
            .step(run_id, index)
            .await?
            .filter(|row| row.step_id == step_id && Self::ask_of(&run, row).is_some())
            .ok_or_else(not_open)?;
        let definition = definition::parse(&run.workflow, &run.definition).map_err(|error| {
            WorkflowError::Conflict(format!(
                "The definition this run started with cannot be read: {error}"
            ))
        })?;
        let step = definition.steps.get(index).ok_or_else(not_open)?;
        let Action::Ask(ask) = &step.action else {
            return Err(not_open());
        };
        let error = match reason {
            Some(reason) => format!("The question was withdrawn: {reason}"),
            None => "The question was withdrawn.".to_owned(),
        };
        let outcome = if ask.limit.is_some_and(|limit| limit.carry_on) {
            StepOutcome {
                status: WorkflowStepStatus::Skipped,
                error: Some(error),
                ..Self::succeeded(None, None, index)
            }
        } else {
            Self::failed(step, error, None, None, index)
        };
        if reason.is_some() {
            self.inner.store.mark_untrusted(run_id).await?;
        }
        // Refused by the store when an answer, a timeout or a cancel landed
        // first.
        if !self
            .inner
            .store
            .step_finished(run_id, &row, &outcome, self.now())
            .await?
        {
            return Err(not_open());
        }
        self.move_on(run_id).await?;
        if outcome.run_status.is_terminal() {
            // The run's driver does this too as it ends, but a run left
            // without one would keep its parent and the queue waiting.
            if let Some(parent) = &run.parent {
                self.wake(&parent.run_id);
            }
            self.prune_and_pump(&run.workflow).await;
        }
        Ok(())
    }
}
