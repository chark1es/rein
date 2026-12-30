//! Carrying out an `agent` step: starting or finding its work, waiting for
//! the answer, and asking again when the answer does not fit the step's
//! `result`.
//!
//! What the step owns is saved before anything is sent ([`AgentWork`]), each
//! correction included, so a restarted daemon goes on with the same turn and
//! asks for no correction twice. Another computer's word that it has the work
//! is saved too: without it, a restarted daemon asks before it starts the work
//! again under the same id.

use std::sync::atomic::AtomicBool;

use rein_protocol::{ThreadId, WorkflowStepStatus};
use tokio::sync::watch;

use super::agent::{AgentEnd, Launch};
use super::definition::{AgentStep, Step};
use super::store::{RunRow, StepOutcome, StepRow};
use super::template::{Context, Mode};
use super::work::AgentWork;
use super::{DriveEnd, WorkflowService, describe_duration, remaining_time};

/// One agent step as its run reached it.
pub(super) struct AgentTurn<'a> {
    pub(super) run: &'a RunRow,
    pub(super) step: &'a Step,
    pub(super) agent: &'a AgentStep,
    pub(super) context: &'a Context,
    pub(super) cancel: &'a watch::Receiver<bool>,
    pub(super) shell_cancel: &'a AtomicBool,
}

impl WorkflowService {
    /// Runs an agent step, or goes on with the work `existing` had started.
    /// `None` when the run is to be read again.
    pub(super) async fn drive_agent(
        &self,
        turn: AgentTurn<'_>,
        existing: Option<&StepRow>,
        mut row: StepRow,
    ) -> Option<DriveEnd> {
        let AgentTurn {
            run,
            step,
            agent,
            context,
            cancel,
            shell_cancel,
        } = turn;
        let run_id = &run.run_id;
        let index = row.step_index;
        let agents = &self.inner.agents;
        let ended = || Some(DriveEnd::Ended(run.workflow.clone()));
        let next = |saved: Option<bool>| match saved {
            Some(true) => None,
            Some(false) => ended(),
            None => Some(DriveEnd::Stranded),
        };
        let saved = existing.and_then(AgentWork::of);
        // Placed below, so nothing of it was ever sent.
        let fresh = saved.is_none();
        let mut work = match saved {
            Some(work) => work,
            None => {
                let placed = match continued_thread(agent, context) {
                    Ok(thread) => agents.place(agent, thread).await,
                    Err(error) => Err(error),
                };
                let work = match placed {
                    Ok(work) => work,
                    Err(error) => {
                        let outcome = Self::failed(step, error, None, None, index);
                        return next(self.finish_attempt(run, &row, step, outcome).await);
                    }
                };
                row.thread_id = Some(work.thread_id.as_str().to_owned());
                row.work = Some(work.save());
                row.status = Some(WorkflowStepStatus::Running);
                row.started_at = Some(self.now());
                match self.begin_step(run, &row).await {
                    Some(true) => {}
                    saved => return next(saved),
                }
                work
            }
        };
        // A checkpoint may already have launched, even when the journal
        // cannot answer. Hold its slot and stop until the next recovery.
        let cancelled = Self::cancelled(cancel, shell_cancel);
        let exists = if (!fresh || work.continues) && (cancelled || work.computer.is_none()) {
            match agents.exists(&work).await {
                Ok(exists) => exists,
                Err(error) => {
                    tracing::warn!(%error, run = %run_id, "holding workflow step until the thread can be read");
                    return Some(DriveEnd::Held);
                }
            }
        } else {
            false
        };
        if cancelled {
            // A resumed step's thread may already be working.
            if !fresh
                && exists
                && !self
                    .halt_agent(run_id, &run.workflow, &work, cancel, None)
                    .await
            {
                return Some(DriveEnd::Held);
            }
            return ended();
        }
        // Whether another computer that did not answer has the work is for the
        // launch to find out, never assumed.
        let started = match &work.computer {
            Some(_) => work.confirmed(),
            None => !fresh && exists,
        };
        // How the step ended while its start was still unanswered.
        let mut cut_short = None;
        if !started {
            let prompt = match agent_prompt(run, step, agent, context) {
                Ok(prompt) => prompt,
                Err(error) => {
                    let outcome =
                        Self::failed(step, format!("`prompt`: {error}"), None, None, index);
                    return Some(self.finish_and_end(run, &row, outcome).await);
                }
            };
            let limit = remaining_time(agent.timeout, row.started_at, self.now());
            match agents
                .launch(&work, fresh, agent, prompt, cancel.clone(), limit)
                .await
            {
                // Another computer's thread keeps its own links.
                Launch::Started if work.computer.is_none() => {
                    self.attach_triggering_issue(run, &work.thread_id).await;
                }
                Launch::Started => {
                    work.acknowledged = true;
                    // The work runs whether or not this is saved: unsaved, a
                    // restart asks that computer again, and a run cancelled
                    // meanwhile is stopped by the wait below.
                    let _ = self
                        .durably("acknowledgement", || {
                            self.inner
                                .store
                                .save_work(run_id, index, work.save(), self.now())
                        })
                        .await;
                }
                Launch::Refused(error) => {
                    let outcome = Self::failed(step, error, None, None, index);
                    return next(self.finish_attempt(run, &row, step, outcome).await);
                }
                Launch::Dropped => return ended(),
                Launch::Unsettled(end) => cut_short = Some(end),
            }
        }
        // A correction saved before a restart may not have been sent.
        let mut unsent = work.correction.is_some();
        let outcome = loop {
            if std::mem::take(&mut unsent)
                && let Err(error) = agents.correct(&work).await
            {
                break Self::failed(step, error, None, None, index);
            }
            // The limit counts from the step's durable start, so a restart (an
            // update, say) never gives a resumed step its full time again; the
            // time the daemon was down counts. Corrections share it.
            let end = match cut_short.take() {
                Some(end) => end,
                None => {
                    let remaining = remaining_time(agent.timeout, row.started_at, self.now());
                    agents.wait(&work, cancel.clone(), remaining).await
                }
            };
            if matches!(
                end,
                AgentEnd::TimedOut | AgentEnd::Cancelled | AgentEnd::Unconfirmed(_)
            ) {
                let reason = match &end {
                    AgentEnd::Unconfirmed(error) => Some(error.as_str()),
                    _ => None,
                };
                if !self
                    .halt_agent(run_id, &run.workflow, &work, cancel, reason)
                    .await
                {
                    return Some(DriveEnd::Held);
                }
            }
            let reply = match end {
                AgentEnd::Replied(reply) => reply,
                AgentEnd::Failed(error) | AgentEnd::Unconfirmed(error) => {
                    break Self::failed(step, error, None, None, index);
                }
                AgentEnd::TimedOut => {
                    let error = format!(
                        "The agent ran longer than its {} limit and its turn was stopped.",
                        describe_duration(agent.timeout)
                    );
                    break Self::failed(step, error, None, None, index);
                }
                AgentEnd::Cancelled => return ended(),
                AgentEnd::Detached => return Some(DriveEnd::Held),
            };
            let Some(wanted) = &agent.result else {
                break Self::succeeded(Some(reply), None, index);
            };
            let problem = match wanted.schema.read(&reply) {
                Ok(result) => break Self::succeeded(Some(result), None, index),
                Err(problem) => problem,
            };
            let refused = |why: &str| -> StepOutcome {
                Self::failed(
                    step,
                    format!("The agent's result does not fit `result`{why}:\n{problem}"),
                    Some(reply.clone()),
                    None,
                    index,
                )
            };
            if work.round >= wanted.corrections {
                break refused("");
            }
            let finished = match agents.finished_at(&work).await {
                Ok(finished) => finished,
                Err(error) => {
                    break refused(&format!(", and no correction could be asked for ({error})"));
                }
            };
            work = work.corrected(wanted.schema.correction(&problem), finished);
            let saved = self
                .durably("correction", || {
                    self.inner
                        .store
                        .save_work(run_id, index, work.save(), self.now())
                })
                .await;
            match saved {
                Some(true) => unsent = true,
                saved => return next(saved),
            }
        };
        next(self.finish_attempt(run, &row, step, outcome).await)
    }
}

/// The existing thread the step goes on in, when it names one.
fn continued_thread(agent: &AgentStep, context: &Context) -> Result<Option<ThreadId>, String> {
    let Some(template) = &agent.thread else {
        return Ok(None);
    };
    let thread = context
        .render(template, Mode::Plain)
        .map_err(|error| format!("`thread`: {error}"))?;
    match thread.trim() {
        "" => Err("`thread` is empty: the step it names did not run.".into()),
        thread => Ok(Some(ThreadId::new(thread))),
    }
}

/// The step's prompt, with what its `result` asks for. In a thread that has
/// other messages it says where it comes from.
fn agent_prompt(
    run: &RunRow,
    step: &Step,
    agent: &AgentStep,
    context: &Context,
) -> Result<String, String> {
    let mut prompt = context.render(&agent.prompt, Mode::Prompt)?;
    if agent.thread.is_some() {
        let title = run.title.split_whitespace().collect::<Vec<_>>().join(" ");
        prompt = format!(
            "[Message from the rein workflow \"{title}\", step {}, not typed by the person]\n\n{prompt}",
            step.id
        );
    }
    if let Some(wanted) = &agent.result {
        prompt.push_str("\n\n");
        prompt.push_str(&wanted.schema.instructions());
    }
    Ok(prompt)
}
