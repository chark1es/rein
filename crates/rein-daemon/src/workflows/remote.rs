//! Agent steps on a linked computer (`machine = "Studio"`).
//!
//! The step's work has an id chosen and saved before it is sent, and the other
//! computer answers a repeated start with the child it already has, so a
//! restart here never runs a step twice. This side asks how it goes every few
//! seconds and rides out a lost connection until the step's time is up.
//!
//! A start whose answer was lost, or that a restart here cut short, may have
//! arrived. Only that computer can say, so it is asked until it does: it has
//! the work, or it has not and the same start is sent again. A step fails at
//! once for a computer out of reach only while nothing was sent.
//!
//! A cancelled step keeps its run's slot until the other computer says the
//! turn has ended, as a local one does. Nothing is assumed while it cannot be
//! reached: the agent there may still be working.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_protocol::{HarnessKind, HostId, RuntimeMode, SubagentId, SubagentState};
use tokio::sync::watch;

use super::agent::{AgentEnd, Launch};
use super::definition::AgentStep;
use super::work::AgentWork;

/// How often a running step is asked about.
const POLL: Duration = Duration::from_secs(3);
/// How often a step being stopped is.
const STOP_POLL: Duration = Duration::from_secs(1);
/// How long after the daemon started the other computers may still be
/// unknown: the links come up after the workflows do.
const STARTUP: Duration = Duration::from_secs(60);
/// How long a computer must have been unknown before a stop stops waiting for
/// it: it left the account, so it can never confirm.
const LEFT_ACCOUNT: Duration = Duration::from_secs(600);
/// How often a start or a correction is tried.
const TRIES: u32 = 3;

/// Why a request to another computer failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LinkError {
    /// It has no record of the work.
    Gone(String),
    /// It said no.
    Refused(String),
    /// It could not be reached; nothing was sent.
    NotSent(String),
    /// The connection dropped before the answer; the request may have run.
    Lost(String),
}

impl LinkError {
    fn describe(&self, computer: &str) -> String {
        match self {
            Self::Gone(message) | Self::Refused(message) => format!("{computer}: {message}"),
            Self::NotSent(reason) | Self::Lost(reason) => {
                format!("can't reach {computer}: {reason}")
            }
        }
    }
}

/// How the work on another computer stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteRun {
    pub(crate) state: SubagentState,
    pub(crate) finished_at: Option<DateTime<Utc>>,
    pub(crate) text: String,
    pub(crate) error: Option<String>,
}

/// What another computer needs to start a step.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RemoteStart {
    pub(crate) harness: HarnessKind,
    pub(crate) agent_id: Option<String>,
    pub(crate) model: String,
    /// A project there: its path, name or id.
    pub(crate) project: String,
    pub(crate) prompt: String,
    pub(crate) mode: RuntimeMode,
    /// The step's time limit.
    pub(crate) limit: Duration,
}

/// The account's other computers. The daemon uses its subagent links; tests
/// use a fake.
#[async_trait]
pub(crate) trait Computers: Send + Sync {
    /// The computer `computer` names (its name, host id or machine id);
    /// `Ok(None)` for this one.
    fn resolve(&self, computer: &str) -> Result<Option<HostId>, String>;
    /// The name of a computer that is still on the account.
    fn name(&self, host: &HostId) -> Option<String>;
    /// Starts the work. The same id again answers for the work it started.
    async fn start(
        &self,
        host: &HostId,
        id: &SubagentId,
        start: RemoteStart,
    ) -> Result<(), LinkError>;
    /// How the work stands.
    async fn state(&self, host: &HostId, id: &SubagentId) -> Result<RemoteRun, LinkError>;
    /// Gives finished work one more message.
    async fn follow_up(
        &self,
        host: &HostId,
        id: &SubagentId,
        message: String,
        mode: RuntimeMode,
    ) -> Result<(), LinkError>;
    /// Stops the work.
    async fn stop(&self, host: &HostId, id: &SubagentId) -> Result<(), LinkError>;
    /// Keeps the connection to `host` open while a step runs there.
    fn hold(&self, host: &HostId);
    /// Ends one [`Self::hold`].
    fn release(&self, host: &HostId, id: &SubagentId);
}

/// [`AgentHost`](super::AgentHost) for work whose [`AgentWork::computer`] is set.
pub(super) struct RemoteAgents {
    computers: Option<Arc<dyn Computers>>,
    since: Instant,
}

/// Keeps a connection open until dropped.
struct Held<'a>(&'a dyn Computers, HostId, SubagentId);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.release(&self.1, &self.2);
    }
}

/// Waits for what ends a step early: a cancel, the daemon stopping, or the
/// step's time limit.
async fn cut_short(cancel: &mut watch::Receiver<bool>, deadline: tokio::time::Instant) -> AgentEnd {
    let cancelled = async { cancel.wait_for(|cancelled| *cancelled).await.is_ok() };
    tokio::select! {
        cancelled = cancelled => if cancelled {
            AgentEnd::Cancelled
        } else {
            AgentEnd::Detached
        },
        () = tokio::time::sleep_until(deadline) => AgentEnd::TimedOut,
    }
}

impl RemoteAgents {
    pub(super) fn new(computers: Option<Arc<dyn Computers>>) -> Self {
        Self {
            computers,
            since: Instant::now(),
        }
    }

    /// The computer a step's `machine` names; `None` for this one.
    pub(super) async fn resolve(&self, machine: &str) -> Result<Option<HostId>, String> {
        let Some(computers) = &self.computers else {
            return Err("this daemon is not linked to other computers".into());
        };
        loop {
            match computers.resolve(machine) {
                Err(_) if self.since.elapsed() < STARTUP => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                answer => return answer,
            }
        }
    }

    fn target<'a>(
        &'a self,
        work: &AgentWork,
    ) -> Result<(&'a dyn Computers, HostId, SubagentId), String> {
        match (&self.computers, &work.computer) {
            (Some(computers), Some(host)) => {
                Ok((computers.as_ref(), host.clone(), work.subagent_id()))
            }
            _ => Err("this daemon is not linked to other computers".into()),
        }
    }

    fn name(computers: &dyn Computers, host: &HostId) -> String {
        computers
            .name(host)
            .unwrap_or_else(|| "the other computer".to_owned())
    }

    /// The work's finish time, to tell its next answer from this one.
    pub(super) async fn finished_at(&self, work: &AgentWork) -> Result<DateTime<Utc>, String> {
        let (computers, host, id) = self.target(work)?;
        let mut problem = "it did not say when the work ended".to_owned();
        for _ in 0..TRIES {
            match computers.state(&host, &id).await {
                Ok(run) => {
                    if let Some(at) = run.finished_at {
                        return Ok(at);
                    }
                }
                Err(error) => problem = error.describe(&Self::name(computers, &host)),
            }
            tokio::time::sleep(STOP_POLL).await;
        }
        Err(problem)
    }

    /// Starts the work, once, under the id it was saved with.
    ///
    /// `fresh` work was never sent, so a computer that stays out of reach for
    /// every try has none of it and the step fails. Once a start may have
    /// arrived (its answer was lost, or a daemon stopped around it) that
    /// computer is asked first: the start is sent again only when it says it
    /// has no such work, and no answer is never taken for a no.
    ///
    /// A start on its way is always waited for, so a stop never overtakes it.
    pub(super) async fn launch(
        &self,
        work: &AgentWork,
        fresh: bool,
        step: &AgentStep,
        prompt: String,
        mut cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> Launch {
        let (computers, host, id) = match self.target(work) {
            Ok(target) => target,
            Err(error) => return Launch::Refused(error),
        };
        let Some(harness) = step.harness else {
            return Launch::Refused("a step on another computer needs a harness".into());
        };
        let name = Self::name(computers, &host);
        let start = RemoteStart {
            harness,
            agent_id: step.agent_id.clone(),
            model: step.model.clone(),
            project: step.project.clone(),
            prompt,
            mode: step.mode,
            limit: step.timeout,
        };
        let deadline = tokio::time::Instant::now() + timeout;
        computers.hold(&host);
        let _held = Held(computers, host.clone(), id.clone());
        // Whether a start may have arrived there.
        let mut unclear = !fresh;
        let mut tries = 0;
        let mut problem = String::from("its time ran out");
        loop {
            let missing = if unclear {
                let found = tokio::select! {
                    found = computers.state(&host, &id) => found,
                    end = cut_short(&mut cancel, deadline) => return Launch::Unsettled(end),
                };
                match found {
                    Ok(_) => return Launch::Started,
                    Err(LinkError::Gone(_)) => true,
                    Err(LinkError::NotSent(_) | LinkError::Lost(_)) => false,
                    Err(error @ LinkError::Refused(_)) => {
                        return Launch::Unsettled(AgentEnd::Unconfirmed(error.describe(&name)));
                    }
                }
            } else {
                true
            };
            if missing {
                // The peer waits for a pending reservation before it says
                // Gone. That settles an earlier lost start. A fresh failure
                // to send can now use the normal retry limit.
                // Cancellation or the durable deadline can have won during
                // the status lookup. Never send a new start in that case.
                if *cancel.borrow() {
                    return Launch::Dropped;
                }
                if cancel.has_changed().is_err() {
                    return Launch::Unsettled(AgentEnd::Detached);
                }
                if tokio::time::Instant::now() >= deadline {
                    return Launch::Refused(
                        "The step timed out before its agent could start.".into(),
                    );
                }
                match computers.start(&host, &id, start.clone()).await {
                    Ok(()) => return Launch::Started,
                    Err(error @ (LinkError::Gone(_) | LinkError::Refused(_))) => {
                        return Launch::Refused(format!(
                            "The agent could not start. {}",
                            error.describe(&name)
                        ));
                    }
                    Err(error) => {
                        unclear = matches!(error, LinkError::Lost(_));
                        problem = error.describe(&name);
                    }
                }
                tries += 1;
                if tries >= TRIES && !unclear {
                    return Launch::Refused(format!("The agent could not start: {problem}"));
                }
            }
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                end = cut_short(&mut cancel, deadline) => return match end {
                    end if unclear => Launch::Unsettled(end),
                    AgentEnd::Cancelled => Launch::Dropped,
                    AgentEnd::TimedOut => {
                        Launch::Refused(format!("The agent could not start: {problem}"))
                    }
                    end => Launch::Unsettled(end),
                },
            }
        }
    }

    /// Whether the other computer may have the work. Unknown counts as yes:
    /// starting beside it would be worse than waiting for an answer.
    pub(super) async fn exists(&self, work: &AgentWork) -> bool {
        let Ok((computers, host, id)) = self.target(work) else {
            return true;
        };
        !matches!(computers.state(&host, &id).await, Err(LinkError::Gone(_)))
    }

    pub(super) async fn stop(&self, work: &AgentWork) -> Result<(), String> {
        let (computers, host, id) = self.target(work)?;
        match computers.stop(&host, &id).await {
            Ok(()) | Err(LinkError::Gone(_)) => Ok(()),
            Err(error) => Err(error.describe(&Self::name(computers, &host))),
        }
    }

    pub(super) async fn settle(
        &self,
        work: &AgentWork,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool> {
        let deadline = tokio::time::Instant::now() + patience;
        loop {
            let over = match self.target(work) {
                Err(_) => false,
                Ok((computers, host, id)) => {
                    match tokio::time::timeout_at(deadline, computers.state(&host, &id)).await {
                        Ok(Ok(run)) => run.state.is_terminal(),
                        Ok(Err(LinkError::Gone(_))) => true,
                        _ => computers.name(&host).is_none() && self.since.elapsed() > LEFT_ACCOUNT,
                    }
                }
            };
            if over {
                return Some(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Some(false);
            }
            // A cancelled receiver stays cancelled: only its loss matters.
            if cancel.has_changed().is_err() {
                return None;
            }
            tokio::time::sleep(STOP_POLL).await;
        }
    }

    pub(super) async fn wait(
        &self,
        work: &AgentWork,
        mut cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> AgentEnd {
        let (computers, host, id) = match self.target(work) {
            Ok(target) => target,
            Err(error) => return AgentEnd::Failed(error),
        };
        let deadline = tokio::time::Instant::now() + timeout;
        computers.hold(&host);
        let _held = Held(computers, host.clone(), id.clone());
        let mut refusals = 0;
        loop {
            if *cancel.borrow() {
                return AgentEnd::Cancelled;
            }
            let next = self.look(computers, &host, &id, work, &mut refusals);
            // The question and the pause after it are cut short together.
            let round = async {
                let end = next.await;
                if end.is_none() {
                    tokio::time::sleep(POLL).await;
                }
                end
            };
            tokio::select! {
                end = round => if let Some(end) = end {
                    return end;
                },
                changed = cancel.changed() => if changed.is_err() {
                    return AgentEnd::Detached;
                },
                () = tokio::time::sleep_until(deadline) => return AgentEnd::TimedOut,
            }
        }
    }

    /// Asks once; `Some` when the work's current turn is over.
    async fn look(
        &self,
        computers: &dyn Computers,
        host: &HostId,
        id: &SubagentId,
        work: &AgentWork,
        refusals: &mut u32,
    ) -> Option<AgentEnd> {
        let name = Self::name(computers, host);
        let run = match computers.state(host, id).await {
            Ok(run) => run,
            Err(LinkError::NotSent(_) | LinkError::Lost(_)) => return None,
            Err(LinkError::Gone(reason)) => {
                return Some(AgentEnd::Failed(format!(
                    "{name} has no record of this step's work. {reason}"
                )));
            }
            Err(error @ LinkError::Refused(_)) => {
                return Some(AgentEnd::Unconfirmed(error.describe(&name)));
            }
        };
        if !run.state.is_terminal() {
            return None;
        }
        // Still the answer that was refused: the correction has not arrived.
        if let (Some(message), Some(rejected)) = (&work.correction, work.rejected)
            && run.finished_at == Some(rejected)
        {
            return match computers
                .follow_up(host, id, message.clone(), work.mode)
                .await
            {
                Err(error @ (LinkError::Gone(_) | LinkError::Refused(_))) => {
                    *refusals += 1;
                    (*refusals >= TRIES).then(|| AgentEnd::Failed(error.describe(&name)))
                }
                _ => None,
            };
        }
        Some(match run.state {
            SubagentState::Completed => AgentEnd::Replied(run.text.trim().to_owned()),
            SubagentState::Cancelled => {
                AgentEnd::Failed(format!("The agent's turn was stopped on {name}."))
            }
            _ => AgentEnd::Failed(match run.error {
                Some(error) => format!("The agent failed on {name}: {error}"),
                None => format!("The agent failed on {name}. Open its thread there."),
            }),
        })
    }
}
