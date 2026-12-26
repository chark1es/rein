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
use rein_protocol::{
    AgentState, Event, RuntimeMode, SubagentId, SubagentState, SubagentView, WorkGrant,
};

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

/// Who a follow-up's new run answers to (ADR-157): the mode it inherits from
/// the calling turn, and the grant whose work it is.
pub(super) struct RunAuthority {
    /// The mode the run takes: the parent's now, never an earlier run's,
    /// held to the limit the child was launched with.
    pub(super) mode: RuntimeMode,
    /// The outside grant the calling turn ran under, when one did.
    pub(super) grant: Option<WorkGrant>,
    /// Whether this run owns `grant`: true only for a family this computer
    /// just vouched for another computer's follow-up of this very child
    /// (ADR-157). A follow-up that merely inherits a family (a peer child
    /// following up its local helper) never adopts it, so the helper's run
    /// ending does not close its parent's grant.
    pub(super) owns_grant: bool,
    /// Whether the computer that owns this peer child started the run, so its
    /// turn replaces the thread's peer binding (ADR-157): with `grant`, or
    /// with none when the run carries none, because that computer checked
    /// the run itself. False for a run this computer starts.
    pub(super) replaces_binding: bool,
}

impl SubagentManager {
    /// Hands a finished subagent a follow-up message: its thread continues,
    /// and the record follows the new turn. `admission` is the calling tool's
    /// turn, whose authority the new turn inherits, as a spawn's does; the
    /// person's request has none. Either way the run takes the parent's
    /// mode as it is now, or the stricter one the child was launched with.
    pub async fn follow_up(
        &self,
        subagent_id: &SubagentId,
        message: &str,
        admission: Option<rein_mcp::provider::ToolAdmission>,
    ) -> Result<SubagentView, SubagentError> {
        let message = follow_up_text(message)?;
        super::moves::work::refuse_carried(subagent_id)?;
        let (remote, parent, origin, launch) = {
            let records = self.inner.records.lock().await;
            let record = records
                .get(subagent_id.as_str())
                .ok_or_else(|| Self::not_found(subagent_id))?;
            (
                record.view.remote.is_some(),
                record.view.parent_thread_id.clone(),
                record.origin.clone(),
                record.view.launch.clone(),
            )
        };
        if let Some(origin) = origin {
            return Err(SubagentError::Conflict(format!(
                "subagent {subagent_id} belongs to a thread on {}; follow it up from there",
                origin.machine_name
            )));
        }
        let parent = self
            .inner
            .threads
            .thread_meta(&parent)
            .await
            .ok_or_else(|| {
                SubagentError::NotFound(format!(
                    "the parent thread {parent} of subagent {subagent_id} no longer exists"
                ))
            })?;
        let grant = admission.and_then(|admission| admission.grant);
        if !self.inner.threads.grant_allows(grant.as_ref()) {
            return Err(SubagentError::Conflict(
                if super::is_peer_grant(grant.as_ref()) {
                    crate::threads::PEER_GRANT_UNCONFIRMED_MESSAGE
                } else {
                    super::REVOKED_GRANT
                }
                .into(),
            ));
        }
        let authority = RunAuthority {
            mode: super::launch::later_mode(
                super::inherited_mode(parent.runtime_mode, grant.as_ref()),
                &launch,
            ),
            grant,
            owns_grant: false,
            replaces_binding: false,
        };
        if remote {
            // No chains (ADR-157): see `NO_CHAINS`.
            if super::is_peer_grant(authority.grant.as_ref()) {
                return Err(SubagentError::Conflict(super::NO_CHAINS.into()));
            }
            return self
                .inner
                .follow_up_remote(subagent_id, message, authority)
                .await;
        }
        // Run apart from the caller, as a spawn is: one that goes away midway
        // must not leave the child reading as at work without its message.
        let (inner, id) = (std::sync::Arc::clone(&self.inner), subagent_id.clone());
        tokio::spawn(async move { inner.follow_up_here(&id, message, authority).await })
            .await
            .unwrap_or_else(|error| Err(SubagentError::Internal(error.to_string())))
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
    /// The run takes `authority`'s mode on every turn: the child thread's
    /// own mode becomes it, and the turn is held to it. A grant another
    /// computer vouched for is held open for this run only.
    pub(super) async fn follow_up_here(
        &self,
        subagent_id: &SubagentId,
        message: String,
        authority: RunAuthority,
    ) -> Result<SubagentView, SubagentError> {
        let limit = self.active_limit().await;
        let (previous, place) = {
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
            // A new run needs a place among the parent's subagents (ADR-273). A
            // peer's child has its place on the computer that asked for it.
            let place = match &record.origin {
                None => Some(self.hold_place(&records, &record.view.parent_thread_id, limit)?),
                Some(_) => None,
            };
            (record.clone(), place)
        };
        let child = previous
            .view
            .child_thread_id
            .clone()
            .expect("checked above");

        // A clean worktree is removed when its child finishes, one with
        // uncommitted work stays (ADR-250); the branch is kept unless the
        // child was stopped before it ever answered. The follow-up runs in the
        // same place.
        let reattached = match (&previous.repo, &previous.worktree) {
            (Some(repo), Some(dest)) => {
                let branch = previous.view.branch.clone().ok_or_else(|| {
                    SubagentError::Conflict("the subagent's worktree has no branch".into())
                })?;
                // Unless something still ran in it then: both were kept.
                if !previous.answered
                    && std::fs::symlink_metadata(dest).is_err()
                    && matches!(
                        previous.view.state,
                        SubagentState::Cancelled | SubagentState::BudgetExceeded
                    )
                {
                    return Err(SubagentError::Conflict(format!(
                        "the subagent was stopped, and its worktree and branch {branch} were \
                         removed with it; spawn a new subagent instead"
                    )));
                }
                // Only the folder rein keeps this child's checkout in, and only
                // when that folder is still the child's checkout (whatever
                // branch the child left it on); anything else there is refused
                // and left alone.
                let expected = worktree::worktree_path(&self.data_dir, subagent_id.as_str())
                    .map_err(SubagentError::Conflict)?;
                let (repo, dest, data_dir) = (repo.clone(), dest.clone(), self.data_dir.clone());
                let foreign = self.threads.holds_foreign_code(&dest).await;
                let outcome = tokio::task::spawn_blocking(move || {
                    if dest != expected {
                        return Err(format!(
                            "the subagent's worktree {} is not where rein keeps it; spawn a new \
                             subagent instead",
                            dest.display()
                        ));
                    }
                    if std::fs::symlink_metadata(&dest).is_err() {
                        return worktree::reattach(&repo, &dest, &branch, foreign).map(|()| true);
                    }
                    worktree::take(&data_dir, &repo, &dest, &branch)
                        .map(|()| false)
                        .map_err(|reason| {
                            format!(
                                "{} is not the subagent's checkout of {} ({reason}), so it was \
                                 left as it is; check out {branch} there if it is, or move it \
                                 away, and follow up again",
                                dest.display(),
                                repo.display()
                            )
                        })
                })
                .await
                .map_err(|error| SubagentError::Internal(error.to_string()))?;
                outcome.map_err(SubagentError::Conflict)?
            }
            _ => false,
        };

        // The child inherits the parent's mode as it is for this turn, not
        // the mode it was spawned with: a supervised turn never resumes a
        // child that once ran with full access at full access.
        let current = self
            .threads
            .thread_meta(&child)
            .await
            .map(|meta| meta.runtime_mode);
        if current.is_some_and(|mode| mode != authority.mode) {
            self.threads
                .set_thread_runtime_mode(&child, authority.mode)
                .await
                .map_err(SubagentError::from)?;
        }
        // Only a family vouched for this run is this record's to close; an
        // inherited one belongs to the run that vouched for it.
        let vouched = authority
            .grant
            .as_ref()
            .filter(|_| authority.owns_grant)
            .map(|grant| grant.family.clone())
            .filter(|family| crate::threads::is_peer_grant_family(family));

        let metered = self.threads.metered_tokens(&child).await.unwrap_or(0);
        // The new run's boundary: its answer and usage are what comes after.
        let run_from = self
            .threads
            .get_thread(&child, previous.run_from.unwrap_or(0))
            .await
            .map(|snapshot| snapshot.next_seq)
            .map_err(SubagentError::from)?;
        let view = {
            let mut records = self.records.lock().await;
            let record = records.get_mut(subagent_id.as_str()).ok_or_else(|| {
                SubagentError::NotFound(format!("subagent {subagent_id} does not exist"))
            })?;
            let now = Utc::now();
            record.token_base = metered.max(previous.token_base + previous.view.progress.tokens);
            record.run_since = Some(now.timestamp_millis());
            record.run_from = Some(run_from);
            record.created = Instant::now();
            record.paused = std::time::Duration::ZERO;
            record.paused_since = None;
            record.turns_started = 0;
            record.turns_completed = 0;
            record.cancel_requested = false;
            record.waiting = false;
            // The earlier run's work is in the same checkout, or on its
            // branch: this run's end never discards it.
            record.answered = true;
            // A new run owes its own news; the last run's is moot.
            record.wake_owed = false;
            // Its end wakes the parent under the calling turn's authority.
            record.wake_grant = authority.grant.clone();
            record.grant_recorded = true;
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
            if let Some(stale) = std::mem::replace(&mut record.run_grant, vouched) {
                self.threads.close_peer_grant(&stale);
            }
            // The record counts again from here on, under the same lock.
            drop(place);
            record.view.clone()
        };
        self.persist_id(subagent_id.as_str()).await;

        let sent = if authority.replaces_binding {
            self.threads
                .send_message_for_peer_run(&child, message, Some(authority.mode), authority.grant)
                .await
        } else {
            self.threads
                .send_message_for_work(
                    &child,
                    message,
                    Vec::new(),
                    Some(authority.mode),
                    authority.grant,
                )
                .await
        };
        if let Err(error) = sent {
            // Nothing reached the child: the record reads as it did.
            self.records
                .lock()
                .await
                .insert(subagent_id.as_str().to_owned(), previous.clone());
            self.persist_id(subagent_id.as_str()).await;
            if reattached
                && let (Some(repo), Some(dest)) = (previous.repo, previous.worktree)
                && let Some(branch) = previous.view.branch
            {
                let data_dir = self.data_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    worktree::abandon(&data_dir, &repo, &dest, &branch, false);
                })
                .await;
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
