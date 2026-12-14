//! Following up a finished subagent, and stopping the subagents nested in
//! one (T3 Code's follow-up; ADR-157).
//!
//! A follow-up hands a finished child one more message. Its thread continues
//! with a new turn, and the record follows that turn as a new run: running
//! again, a fresh budget (turns, wall clock and tokens counted from the
//! follow-up), and a new result when it settles. The parent agent waits on it
//! with `get_subagent_result` as before. A child on another computer is
//! followed up there, by that computer's daemon.
//!
//! The subagents a child runs itself are nested in it: its harness's own
//! (Claude's `Agent` runs, by task id) and the rein subagents it spawned (by
//! subagent id). Stopping one goes through the child's record, so the
//! computer that runs the child decides.

use std::time::Instant;

use chrono::Utc;
use rein_protocol::{AgentState, Event, SubagentId, SubagentState, SubagentView};

use super::{Inner, SubagentError, SubagentManager, worktree};

/// The longest follow-up message a child accepts.
const MAX_FOLLOW_UP_BYTES: usize = 64 * 1024;

/// Checks a follow-up message: not blank, not huge.
pub(super) fn follow_up_text(message: &str) -> Result<String, SubagentError> {
    let message = message.trim();
    if message.is_empty() {
        return Err(SubagentError::Invalid(
            "a follow-up needs a non-empty message".into(),
        ));
    }
    if message.len() > MAX_FOLLOW_UP_BYTES {
        return Err(SubagentError::Invalid(format!(
            "a follow-up message may be at most {} KiB",
            MAX_FOLLOW_UP_BYTES / 1024
        )));
    }
    Ok(message.to_owned())
}

impl SubagentManager {
    /// Hands a finished subagent a follow-up message: its thread continues,
    /// and the record follows the new turn. `admission` is the calling tool's
    /// turn, whose authority the new turn inherits, as a spawn's does; the
    /// person's request has none.
    pub async fn follow_up(
        &self,
        subagent_id: &SubagentId,
        message: &str,
        admission: Option<rein_mcp::provider::ToolAdmission>,
    ) -> Result<SubagentView, SubagentError> {
        let message = follow_up_text(message)?;
        let remote = {
            let records = self.inner.records.lock().await;
            records
                .get(subagent_id.as_str())
                .ok_or_else(|| Self::not_found(subagent_id))?
                .view
                .remote
                .is_some()
        };
        if remote {
            return self.inner.follow_up_remote(subagent_id, message).await;
        }
        self.inner
            .follow_up_here(subagent_id, message, admission)
            .await
    }

    /// Stops a subagent nested in `subagent_id`: the child's own harness
    /// subagent (a task id) or a rein subagent the child started (a subagent
    /// id). On another computer the request goes there.
    pub async fn stop_nested(
        &self,
        subagent_id: &SubagentId,
        nested_id: &str,
    ) -> Result<(), SubagentError> {
        let nested_id = nested_id.trim();
        if nested_id.is_empty() {
            return Err(SubagentError::Invalid(
                "name the nested subagent to stop".into(),
            ));
        }
        let (remote, child) = {
            let records = self.inner.records.lock().await;
            let record = records
                .get(subagent_id.as_str())
                .ok_or_else(|| Self::not_found(subagent_id))?;
            (
                record.view.remote.is_some(),
                record.view.child_thread_id.clone(),
            )
        };
        if remote {
            return self.inner.stop_nested_remote(subagent_id, nested_id).await;
        }
        let child = child
            .ok_or_else(|| SubagentError::NotFound("the subagent has no thread yet".into()))?;
        self.stop_nested_in(&child, nested_id).await
    }

    /// Stops `nested_id` inside the child thread `child` on this computer.
    pub(super) async fn stop_nested_in(
        &self,
        child: &rein_protocol::ThreadId,
        nested_id: &str,
    ) -> Result<(), SubagentError> {
        let nested_child = {
            let records = self.inner.records.lock().await;
            records
                .get(nested_id)
                .map(|record| &record.view.parent_thread_id == child)
        };
        match nested_child {
            Some(true) => self.cancel(&SubagentId::new(nested_id)).await.map(|_| ()),
            // A rein subagent of another thread is not this child's to stop.
            Some(false) => Err(SubagentError::NotFound(format!(
                "subagent {nested_id} is not nested in this one"
            ))),
            None => self
                .inner
                .threads
                .stop_native_subagent(child, nested_id)
                .await
                .map_err(SubagentError::from),
        }
    }
}

impl Inner {
    /// Follows up a finished child that runs on this computer: for this
    /// computer's own thread, or for the computer that asked for it.
    pub(super) async fn follow_up_here(
        &self,
        subagent_id: &SubagentId,
        message: String,
        admission: Option<rein_mcp::provider::ToolAdmission>,
    ) -> Result<SubagentView, SubagentError> {
        let previous = {
            let records = self.records.lock().await;
            let record = records.get(subagent_id.as_str()).ok_or_else(|| {
                SubagentError::NotFound(format!("subagent {subagent_id} does not exist"))
            })?;
            if !record.view.is_terminal() || record.finalizing {
                return Err(SubagentError::Conflict(format!(
                    "subagent {subagent_id} is still working; wait for it to finish or cancel it \
                     before following up"
                )));
            }
            if record.view.child_thread_id.is_none() {
                return Err(SubagentError::Conflict(
                    "the subagent never started a thread, so it cannot continue".into(),
                ));
            }
            record.clone()
        };
        let child = previous
            .view
            .child_thread_id
            .clone()
            .expect("checked above");

        // A worktree is removed when its child finishes; the branch is kept
        // unless the child was stopped. The follow-up runs in the same place.
        let reattached = match (&previous.repo, &previous.worktree) {
            (Some(repo), Some(dest)) => {
                let branch = previous.view.branch.clone().ok_or_else(|| {
                    SubagentError::Conflict("the subagent's worktree has no branch".into())
                })?;
                if matches!(
                    previous.view.state,
                    SubagentState::Cancelled | SubagentState::BudgetExceeded
                ) {
                    return Err(SubagentError::Conflict(format!(
                        "the subagent was stopped, and its worktree and branch {branch} were \
                         removed with it; spawn a new subagent instead"
                    )));
                }
                let (repo, dest) = (repo.clone(), dest.clone());
                let outcome = tokio::task::spawn_blocking(move || {
                    if dest.is_dir() {
                        Ok(false)
                    } else {
                        worktree::reattach(&repo, &dest, &branch).map(|()| true)
                    }
                })
                .await
                .map_err(|error| SubagentError::Internal(error.to_string()))?;
                outcome.map_err(SubagentError::Conflict)?
            }
            _ => false,
        };

        let metered = self.threads.metered_tokens(&child).await.unwrap_or(0);
        let view = {
            let mut records = self.records.lock().await;
            let record = records.get_mut(subagent_id.as_str()).ok_or_else(|| {
                SubagentError::NotFound(format!("subagent {subagent_id} does not exist"))
            })?;
            let now = Utc::now();
            record.token_base = metered.max(previous.token_base + previous.view.progress.tokens);
            record.run_since = Some(now.timestamp_millis());
            record.created = Instant::now();
            record.paused = std::time::Duration::ZERO;
            record.paused_since = None;
            record.turns_started = 0;
            record.turns_completed = 0;
            record.cancel_requested = false;
            record.budget_error = None;
            record.last_error = None;
            record.view.state = SubagentState::Running;
            record.view.agent_state = AgentState::Thinking;
            record.view.progress = rein_protocol::SubagentProgress {
                current: Some("working".into()),
                ..rein_protocol::SubagentProgress::default()
            };
            record.view.started_at = Some(now);
            record.view.finished_at = None;
            record.view.result = None;
            record.view.clone()
        };
        self.persist_id(subagent_id.as_str()).await;

        let sent = match &admission {
            Some(admission) => {
                let grant = admission.grant.clone();
                let ceiling = grant.as_ref().and_then(|grant| grant.ceiling);
                self.threads
                    .send_message_for_work(&child, message, Vec::new(), ceiling, grant)
                    .await
            }
            None => self.threads.send_message(&child, message, Vec::new()).await,
        };
        if let Err(error) = sent {
            // Nothing reached the child: the record reads as it did.
            self.records
                .lock()
                .await
                .insert(subagent_id.as_str().to_owned(), previous.clone());
            self.persist_id(subagent_id.as_str()).await;
            if reattached && let (Some(repo), Some(dest)) = (previous.repo, previous.worktree) {
                let _ =
                    tokio::task::spawn_blocking(move || worktree::remove(&repo, &dest, None)).await;
            }
            return Err(error.into());
        }

        // The parent's timeline line reads as working again, durably, so a
        // reload shows the follow-up rather than the earlier finish.
        if previous.origin.is_none()
            && let Err(error) = self
                .threads
                .append_wire_only(
                    &view.parent_thread_id,
                    vec![Event::SubagentSpawned {
                        parent_thread_id: view.parent_thread_id.clone(),
                        subagent: view.clone(),
                    }],
                )
                .await
        {
            tracing::warn!(%error, "could not record the subagent's follow-up on its parent");
        }
        self.broadcast(view.clone());
        Ok(view)
    }
}
