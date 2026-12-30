//! Thread goals on the thread manager (ADR-144). The rules live in
//! [`crate::goals`]; this is where they meet the record, the queue and the
//! running turn.
//!
//! A goal and the prompt that starts it are one write: the prompt goes
//! through the ordinary send path with the goal attached, so a refused send
//! leaves the goal as it was. Every prompt rein writes for a goal carries the
//! goal's identity in its transcript id, so a pause, a clear or a new goal
//! drops the ones still queued and a promotion never delivers an obsolete one.

use super::*;
use crate::goals;
use rein_harness::NativeGoalReport;
use rein_protocol::{GoalCommand, GoalDriver, GoalHalt, GoalStatus, ThreadGoal};

/// What a settled turn did to the thread's goal: the goal now, the prompt
/// for the turn rein starts next, if any, and whether the goal waits with the
/// thread.
pub(super) type GoalStep = goals::AfterTurn;

/// How long a held goal's thread must stay released, with nothing running,
/// before rein starts the goal's next turn itself. A wait that wakes the
/// thread (a watched pull request, a wake-up) starts a turn of its own within
/// moments; that turn drives the goal, and this one is never sent.
pub(super) const GOAL_RESUME_GRACE: chrono::TimeDelta = chrono::TimeDelta::seconds(5);

impl ThreadManager {
    /// Applies a `/goal` command to a thread (ADR-144) and answers with its
    /// goal afterwards.
    ///
    /// `driver` is who would pursue a goal set now on this thread's harness
    /// (the caller asks the harness whether it has `/goal`), or `None` for a
    /// harness without goals. A new goal or a resume stops the running turn
    /// and starts the goal's own prompt ahead of anything queued; a clear or a
    /// pause stops it only while the goal is the work under way, drops the
    /// goal's queued prompts and cancels a usage-limit resume armed for it.
    pub async fn thread_goal(
        &self,
        thread_id: &ThreadId,
        command: GoalCommand,
        driver: Option<GoalDriver>,
    ) -> Result<Option<ThreadGoal>, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let mut record = handle.lock().await;
        if record.closed {
            return Err(ManagerError::NotFound(format!(
                "thread {thread_id} is closed"
            )));
        }
        let current = record.meta.goal.clone();
        if command == GoalCommand::Show {
            return Ok(current);
        }
        record.check_move_open()?;
        if !goals::takes_goals(&record.meta) {
            return Err(refused(
                "Goals are for a thread you work in. Subagents and side chats answer to their thread.",
            ));
        }
        let now = self.now();
        let stop_running = record.active.is_some() && command.stops_running_turn(current.as_ref());
        // What the command makes of the goal, and the prompt it sends with it.
        let (next, prompt) = match command {
            GoalCommand::Show => unreachable!("answered above"),
            GoalCommand::Set { objective } => {
                let driver = driver.ok_or_else(no_goals)?;
                let objective =
                    goals::check_objective(&objective).map_err(ManagerError::InvalidRequest)?;
                let prompt = match driver {
                    GoalDriver::Harness => format!("/goal {objective}"),
                    GoalDriver::Rein => goals::start_prompt(&objective),
                };
                (Some(goals::new_goal(objective, driver, now)), Some(prompt))
            }
            GoalCommand::Clear => {
                let Some(goal) = current.as_ref() else {
                    return Ok(None);
                };
                // Claude's own goal is cleared in Claude too, or its Stop
                // hook would keep checking it. Not one Claude no longer
                // holds (met, or dropped after an error): nothing to send.
                let prompt = goals::harness_holds(goal).then(|| "/goal clear".to_owned());
                (None, prompt)
            }
            GoalCommand::Pause => {
                let goal = current.as_ref().ok_or_else(no_goal)?;
                if !goal.can_pause() {
                    return Err(harness_cannot_pause());
                }
                if goal.status != GoalStatus::Active {
                    return Ok(current);
                }
                (
                    Some(goals::halted(
                        goal,
                        GoalStatus::Paused,
                        GoalHalt::Paused,
                        now,
                    )),
                    None,
                )
            }
            GoalCommand::Resume => {
                let goal = current.as_ref().ok_or_else(no_goal)?;
                // Resumed on this thread's harness, which may not be the one
                // the goal was set on (ADR-144).
                driver.ok_or_else(no_goals)?;
                if !goal.can_pause() {
                    return Err(harness_cannot_pause());
                }
                match goal.status {
                    GoalStatus::Active => return Ok(current),
                    GoalStatus::Met => {
                        return Err(refused(
                            "This goal is met. Set a new one with /goal <what done looks like>.",
                        ));
                    }
                    GoalStatus::Paused | GoalStatus::Stopped => {}
                }
                let resumed = goals::resumed(goal, now);
                let prompt = goals::continue_prompt(&resumed);
                (Some(resumed), Some(prompt))
            }
        };

        // A command for the harness's own goal (a `/goal clear`) never goes
        // through the send path or the queue: it waits in the thread's
        // goal-control slot, journaled with the goal it ends, and the
        // dispatch gate runs it before anything else starts (ADR-144). It
        // keeps the goal's id, so the harness's answer is matched to it.
        let mut prompt = prompt;
        let control = if next.is_none() {
            prompt.take().map(|text| {
                let goal_id = current
                    .as_ref()
                    .and_then(|goal| goal.id.clone())
                    .unwrap_or_else(goals::new_goal_id);
                StoredQueuedMessage {
                    pr_news: Vec::new(),
                    message: QueuedMessage {
                        client_message_id: None,
                        revision: next_queue_row_revision(0, now),
                        message_id: QueuedMessageId::new_uuid_v7(),
                        text,
                        attachments: Vec::new(),
                        queued_at: now,
                        steerable: false,
                        delivery_unknown: false,
                    },
                    ceiling: None,
                    grant: None,
                    item_id: Some(goals::control_item_id(&goal_id)),
                    automatic: false,
                    replaces_binding: false,
                    scheduled: None,
                }
            })
        } else {
            None
        };

        if let Some(prompt) = prompt {
            drop(record);
            // The prompt carries the goal it was written for.
            let goal_id = next
                .as_ref()
                .and_then(|goal| goal.id.clone())
                .unwrap_or_else(goals::new_goal_id);
            let item_id = goals::prompt_item_id(&goal_id);
            // The goal and its prompt are one append: queued ahead of the
            // queue while a turn runs, or started now on an idle thread,
            // behind any command the dispatch gate runs first.
            let accepted = self
                .send_message_with_work(
                    thread_id,
                    prompt,
                    Vec::new(),
                    SendWork {
                        mode: SendMode::Queue,
                        item_id: Some(item_id),
                        goal: Some(GoalDispatch {
                            goal: next.clone(),
                            only_when_idle: false,
                        }),
                        ..SendWork::default()
                    },
                )
                .await?;
            // The prompt waits behind the turn that ran when it was accepted:
            // that turn stops now, so the goal's own prompt starts next.
            if stop_running && accepted.queued_message_id.is_some() {
                self.stop_named_turn(&handle, &accepted.turn_id).await?;
            }
            return Ok(next);
        }

        // No prompt sent now: a pause, or a clear, through the one halt path.
        let running = record
            .active
            .as_ref()
            .map(|active| (active.turn_id.clone(), Arc::clone(&active.dispatch)));
        let has_control = control.is_some();
        self.halt_goal_locked(&mut record, current.as_ref(), next.clone(), control, now)
            .await?;
        drop(record);
        if stop_running && let Some((turn_id, dispatch)) = running {
            // Its settlement's gate starts the command next.
            self.stop_turn(handle, turn_id, dispatch).await?;
        } else if has_control {
            // An idle thread with nothing armed starts the command now. One
            // a turn or a usage-limit resume holds waits for the gate on
            // that path.
            self.start_waiting_goal_control(&handle).await;
        }
        Ok(next)
    }

    /// Halts the thread's goal: the one path for a pause, a clear, and the
    /// person's Stop with no turn running (ADR-144). Under the record lock,
    /// `halting` (the goal the command was decided for) gives way to `next`,
    /// its queued prompts go, `control` (a command for the harness's own
    /// goal) is queued ahead of the queue, and a usage-limit resume armed for
    /// `halting` is cancelled the way the person's own Cancel does: ledger
    /// first, then the record, so a firing either claimed first or finds it
    /// gone. Only that goal's resume: one a later message armed is not the
    /// goal's and stays (see [`ThreadRecord::resume_is_goals`]). A parked
    /// prompt is not released; the caller's stop ends that turn.
    ///
    /// Durable before it answers. A refused write puts the goal and the
    /// queue back; a resume already cancelled stays cancelled, as Cancel's
    /// does.
    async fn halt_goal_locked(
        &self,
        record: &mut ThreadRecord,
        halting: Option<&ThreadGoal>,
        next: Option<ThreadGoal>,
        control: Option<StoredQueuedMessage>,
        now: DateTime<Utc>,
    ) -> Result<(), ManagerError> {
        let goal_resume = halting.is_some_and(|goal| record.resume_is_goals(goal));
        let previous_goal = std::mem::replace(&mut record.meta.goal, next);
        let previous_queue = record.meta.queued.clone();
        let queue_changed = record.drop_goal_prompts();
        let mut domain = Vec::new();
        let previous_controls = record.meta.goal_controls.clone();
        if let Some(row) = control {
            // In the goal-control slot, behind a command still waiting for an
            // earlier goal, in the append that ends this one.
            record.meta.goal_controls.push(row);
            domain.push(ThreadEvent::MessageReceived {
                source: rein_core::MessageSource::User,
                at: now,
            });
        }
        if queue_changed {
            record.note_queue_change();
        }
        let restore = |record: &mut ThreadRecord, goal: Option<ThreadGoal>, queue| {
            record.meta.goal = goal;
            record.meta.goal_controls = previous_controls.clone();
            if queue_changed {
                record.meta.queued = queue;
                record.note_queue_change();
            }
        };
        if goal_resume {
            if let Some(meter) = self.inner.meter.get()
                && let Err(error) = meter.cancel_schedule(&record.meta.thread_id).await
            {
                restore(record, previous_goal, previous_queue);
                return Err(ManagerError::Internal(format!(
                    "the usage-limit resume could not be cancelled, so the goal was not changed: {error}"
                )));
            }
            record.scheduled_limit = None;
            record.resume_at = None;
            if record.state.usage_paused() {
                domain.push(ThreadEvent::LimitAutoResumeSet {
                    auto_resume: false,
                    at: now,
                });
            }
        }
        if let Err(error) = self.inner.emit(record, domain, Vec::new()).await {
            restore(record, previous_goal, previous_queue);
            return Err(error);
        }
        record.end_goal_hold();
        Ok(())
    }

    /// Starts the command waiting in the goal-control slot (ADR-144) on a
    /// thread nothing else would start a turn on: idle, with no usage-limit
    /// resume armed. It is the same gate every other turn start goes
    /// through, run with no work of its own behind it.
    ///
    /// The command is already durable in the slot, so a refused append
    /// leaves it there for the next turn start rather than failing the
    /// command that put it there.
    async fn start_waiting_goal_control(&self, handle: &ThreadHandle) {
        // Starting a turn selects a session, so it waits on the switch gate
        // as every idle start does.
        let switch_lock = handle.lock().await.switch_lock.clone();
        let _switch = switch_lock.lock().await;
        let mut record = handle.lock().await;
        if record.closed
            || record.active.is_some()
            || record.scheduled_limit.is_some()
            || !record.goal_control_waits()
        {
            return;
        }
        let now = self.now();
        let snapshot = record.start_snapshot();
        let Some(control) = record.start_goal_control(now) else {
            record.restore_start(snapshot);
            return;
        };
        let domain = vec![
            ThreadEvent::TurnQueued { at: now },
            ThreadEvent::TurnStarted { at: now },
        ];
        if let Err(error) = self
            .inner
            .emit_sent(&mut record, domain, control.wire, &control.item_id)
            .await
        {
            record.restore_start(snapshot);
            tracing::warn!(
                thread_id = %record.meta.thread_id,
                %error,
                "a goal command waits for the thread's next turn"
            );
            return;
        }
        let stale = record.detach_stale_session();
        let live = record.live_session().cloned();
        let thread_id = record.meta.thread_id.clone();
        drop(record);
        if let Some(stale) = stale {
            tokio::spawn(async move {
                let _ = stale.lock().await.shutdown().await;
            });
        }
        self.inner
            .deliver_or_start(&thread_id, handle.clone(), control.dispatch, live);
    }

    /// Stops `turn_id` when it is still the thread's running turn.
    async fn stop_named_turn(
        &self,
        handle: &ThreadHandle,
        turn_id: &TurnId,
    ) -> Result<(), ManagerError> {
        let dispatch = {
            let record = handle.lock().await;
            record
                .active
                .as_ref()
                .filter(|active| &active.turn_id == turn_id)
                .map(|active| Arc::clone(&active.dispatch))
        };
        match dispatch {
            Some(dispatch) => {
                self.stop_turn(handle.clone(), turn_id.clone(), dispatch)
                    .await
            }
            // It ended meanwhile; the goal's prompt starts after it anyway.
            None => Ok(()),
        }
    }

    /// Starts a held goal's next turn once its thread stopped waiting with
    /// nothing running (ADR-144). A turn that started meanwhile already drives
    /// the goal, so the send is refused then and nothing is sent twice.
    async fn resume_held_goal(&self, thread_id: &ThreadId) {
        let goal = {
            let Ok(handle) = self.inner.handle(thread_id).await else {
                return;
            };
            let record = handle.lock().await;
            match record.meta.goal.clone() {
                Some(goal) if goal.is_active() && goal.driver == GoalDriver::Rein => goal,
                _ => return,
            }
        };
        let goal_id = goal.id.clone().unwrap_or_else(goals::new_goal_id);
        let sent = self
            .send_message_with_work(
                thread_id,
                goals::continue_prompt(&goal),
                Vec::new(),
                SendWork {
                    mode: SendMode::Queue,
                    item_id: Some(goals::prompt_item_id(&goal_id)),
                    automatic: true,
                    goal: Some(GoalDispatch {
                        goal: Some(goal),
                        only_when_idle: true,
                    }),
                    ..SendWork::default()
                },
            )
            .await;
        if let Err(error) = sent {
            if !matches!(error, ManagerError::Conflict(_)) {
                tracing::warn!(%thread_id, %error, "could not start a held goal's next turn");
            }
            // Nothing started: the hold ends, and the next tick publishes
            // the thread as it is. A turn that started meanwhile ended it
            // already.
            if let Ok(handle) = self.inner.handle(thread_id).await {
                handle.lock().await.end_goal_hold();
            }
        }
    }

    /// Pauses the goal rein drives when the person stops a thread with no
    /// turn running (ADR-144): its next turn, or the usage-limit resume armed
    /// for it, would start a paid run they just put a stop to. Durable before
    /// it answers; a refused write puts the goal back. Answers whether the
    /// goal changed.
    pub(super) async fn pause_goal_for_person(
        &self,
        record: &mut ThreadRecord,
        halt: GoalHalt,
    ) -> Result<bool, ManagerError> {
        let now = self.now();
        let Some(paused) = self.inner.goal_paused_by_person(record, halt, now) else {
            return Ok(false);
        };
        // The same halt as `/goal pause`: a usage-limit resume armed for the
        // goal would otherwise start the paid turn the person just stopped.
        let halting = record.meta.goal.clone();
        self.halt_goal_locked(record, halting.as_ref(), Some(paused), None, now)
            .await?;
        Ok(true)
    }
}

impl Inner {
    /// What the turn `turn_id` that is settling now does to the thread's goal
    /// (ADR-144), read before the settlement takes the active turn. `None`
    /// when it does nothing.
    ///
    /// The turn a `/goal` command stopped, and a turn a shutdown ends, do
    /// nothing: the first gives way to the goal's own prompt, and the second
    /// is continued after the restart (ADR-117), where it counts once.
    pub(super) fn goal_after_turn(
        &self,
        record: &mut ThreadRecord,
        turn_id: &TurnId,
        domain: &[ThreadEvent],
        now: DateTime<Utc>,
    ) -> Option<GoalStep> {
        if record.closed || record.goal_skip_turn.as_ref() == Some(turn_id) {
            return None;
        }
        // A command to the harness's own goal (a `/goal clear`) neither
        // counts toward the goal set after it nor pauses it (ADR-144).
        if record
            .active
            .as_ref()
            .and_then(|active| active.dispatch.prompt_item_id())
            .is_some_and(|item_id| goals::is_control_item(&item_id))
        {
            return None;
        }
        if !record.meta.goal.as_ref()?.is_active() {
            return None;
        }
        let status = domain.iter().rev().find_map(|event| match event {
            ThreadEvent::TurnCompleted { status, .. } => Some(*status),
            _ => None,
        })?;
        // A failure raised in this commit, or one the harness reported
        // earlier in the turn, in a commit of its own.
        let failure = record.active.as_ref().is_some_and(|active| active.failed)
            || domain
                .iter()
                .any(|event| matches!(event, ThreadEvent::FailureRaised { .. }));
        // The waits read now, from every source, not as the last commit
        // published them: a turn that just watched a pull request waits.
        let held = self.thread_waits_now(record, now);
        let resume_armed = record
            .scheduled_limit
            .as_ref()
            .is_some_and(|scheduled| scheduled.auto_resume);
        let active = record.active.as_ref()?;
        let reply = if active.text.trim().is_empty() {
            active.last_reply.as_str()
        } else {
            active.text.as_str()
        };
        // The reply is redacted before a note is read from it, as the
        // transcript is (ADR-151), so a blocked reason never stores a value
        // the agent got from a secret card.
        let reply = self.redact_for_goal(record, reply);
        let outcome = goals::TurnOutcome {
            status,
            reply: &reply,
            worked: active.saw_work,
            resume_armed,
            held,
            failure,
        };
        goals::after_turn(record.meta.goal.as_ref()?, &outcome, now)
    }

    /// Stores a settled turn's goal step and queues the goal's next prompt
    /// when the queue has nothing of the person's to run first. Answers
    /// whether the goal goes on.
    ///
    /// Called after the settlement's snapshot, so a refused append puts the
    /// goal and the queue back as they were.
    pub(super) fn apply_goal_step(
        &self,
        record: &mut ThreadRecord,
        step: GoalStep,
        now: DateTime<Utc>,
    ) -> bool {
        let goes_on = step.goal.is_active();
        let goal_id = step.goal.id.clone().unwrap_or_else(goals::new_goal_id);
        record.meta.goal = Some(step.goal);
        let Some(prompt) = step.next_prompt else {
            return goes_on;
        };
        // A message the person queued runs first; its turn counts toward the
        // goal, and the next prompt follows it.
        let waiting = record
            .meta
            .queued
            .iter()
            .any(|entry| !entry.message.delivery_unknown);
        if !waiting {
            record.meta.queued.push(StoredQueuedMessage {
                pr_news: Vec::new(),
                message: QueuedMessage {
                    client_message_id: None,
                    revision: next_queue_row_revision(0, now),
                    message_id: QueuedMessageId::new_uuid_v7(),
                    text: prompt,
                    attachments: Vec::new(),
                    queued_at: now,
                    steerable: false,
                    delivery_unknown: false,
                },
                ceiling: None,
                grant: None,
                item_id: Some(goals::prompt_item_id(&goal_id)),
                automatic: true,
                replaces_binding: false,
                scheduled: None,
            });
            record.note_queue_change();
        }
        goes_on
    }

    /// Follows what the harness's own goal feature reported (ADR-144).
    /// Answers whether the goal changed.
    pub(super) fn apply_goal_report(
        &self,
        record: &mut ThreadRecord,
        report: NativeGoalReport,
    ) -> bool {
        if !record.report_is_for_goal() {
            return false;
        }
        // Redacted whole, before anything is clipped or stored (ADR-151).
        let report = match report {
            NativeGoalReport::Set { objective } => NativeGoalReport::Set {
                objective: self.redact_for_goal(record, &objective),
            },
            NativeGoalReport::Active { objective } => NativeGoalReport::Active {
                objective: self.redact_for_goal(record, &objective),
            },
            NativeGoalReport::NotMet { objective, reason } => NativeGoalReport::NotMet {
                objective: self.redact_for_goal(record, &objective),
                reason: reason.map(|reason| self.redact_for_goal(record, &reason)),
            },
            NativeGoalReport::Paused { reason } => NativeGoalReport::Paused {
                reason: reason.map(|reason| self.redact_for_goal(record, &reason)),
            },
            NativeGoalReport::Dropped { message } => NativeGoalReport::Dropped {
                message: self.redact_for_goal(record, &message),
            },
            NativeGoalReport::Cleared => NativeGoalReport::Cleared,
        };
        let Some(next) = goals::after_report(record.meta.goal.as_ref(), report, self.now()) else {
            return false;
        };
        record.meta.goal = next;
        true
    }

    /// `text` with every value this thread's family got from a secret card,
    /// and every 1Password value a running process holds, removed: what the
    /// transcript shows (ADR-151).
    fn redact_for_goal(&self, record: &ThreadRecord, text: &str) -> String {
        match self.redactor.get() {
            Some(redactor) => {
                let scope = self.family_root(
                    &record.meta.thread_id,
                    record.meta.parent_thread_id.as_ref(),
                );
                redactor.redact_transcript_text(&scope, text)
            }
            None => text.to_owned(),
        }
    }

    /// Whether the tick should start a held goal's next turn now: the thread
    /// stopped waiting at least [`GOAL_RESUME_GRACE`] ago with nothing
    /// running or queued. Called under the record lock after the waits were
    /// worked out.
    ///
    /// The hold itself stays until the goal's turn starts (or the send is
    /// refused), so the thread reads as working through the gap and no
    /// "finished" is announced between the wait and the goal's next turn.
    pub(super) fn held_goal_due(&self, record: &mut ThreadRecord, now: DateTime<Utc>) -> bool {
        if !record.goal_held || record.goal_resuming {
            return false;
        }
        if !record.goal_pursued() || record.closed || record.state.is_settled() {
            record.end_goal_hold();
            return false;
        }
        let idle = record.active.is_none()
            && record.meta.queued.is_empty()
            && record.meta.goal_controls.is_empty()
            && !record.state.usage_paused()
            && record.scheduled_limit.is_none();
        if !idle || self.thread_waits_now(record, now) {
            record.goal_released_at = None;
            return false;
        }
        let released_at = *record.goal_released_at.get_or_insert(now);
        if now - released_at < GOAL_RESUME_GRACE {
            return false;
        }
        record.goal_resuming = true;
        record.goal_released_at = None;
        true
    }

    /// The goal a person's Stop or Settle leaves: an active goal rein drives
    /// is paused, so nothing starts its next turn. `None` when nothing
    /// changes.
    pub(super) fn goal_paused_by_person(
        &self,
        record: &ThreadRecord,
        halt: GoalHalt,
        now: DateTime<Utc>,
    ) -> Option<ThreadGoal> {
        let goal = record.meta.goal.as_ref()?;
        (goal.is_active() && goal.driver == GoalDriver::Rein && record.active.is_none())
            .then(|| goals::halted(goal, GoalStatus::Paused, halt, now))
    }

    /// Starts each held goal's next turn on its own task.
    pub(super) fn spawn_held_goal_resumes(self: &Arc<Self>, threads: Vec<ThreadId>) {
        for thread_id in threads {
            let manager = ThreadManager {
                inner: Arc::clone(self),
            };
            tokio::spawn(async move {
                manager.resume_held_goal(&thread_id).await;
            });
        }
    }

    /// After a restart, an active goal rein drives with nothing left to
    /// continue it (no turn the restart cut short, nothing queued or running,
    /// no usage-limit pause) either waits with its thread or is paused.
    ///
    /// Read on the first tick after the restart, once the pull request
    /// watches and wake-ups a restart keeps are attached: a goal whose thread
    /// still waits on one is held, as it was before the restart, and goes on
    /// once the wait ends. Otherwise it is paused with a halt that says rein
    /// restarted, so the chip never reads active over an idle thread;
    /// resuming it keeps its turn count. Answers whether the goal changed.
    pub(super) fn settle_goal_after_restart(
        &self,
        record: &mut ThreadRecord,
        now: DateTime<Utc>,
    ) -> bool {
        let continues = record.meta.restart.interrupted.is_some()
            || record.active.is_some()
            || !record.meta.queued.is_empty()
            || record.meta.parked.is_some()
            || record.state.usage_paused();
        if !record.goal_pursued() || continues {
            return false;
        }
        if !record.state.is_settled() && self.thread_waits_now(record, now) {
            record.goal_held = true;
            record.goal_released_at = None;
            return false;
        }
        let Some(goal) = record.meta.goal.as_ref() else {
            return false;
        };
        record.meta.goal = Some(goals::halted(
            goal,
            GoalStatus::Paused,
            GoalHalt::Restarted,
            now,
        ));
        true
    }

    /// When the person cancels a usage-limit resume while a goal rein drives
    /// waits for it, nothing would go on with the goal: it is paused with the
    /// limit as its reason instead of reading active over an idle thread.
    /// Answers whether the goal changed.
    pub(super) fn pause_goal_for_cancelled_resume(
        &self,
        record: &mut ThreadRecord,
        now: DateTime<Utc>,
    ) -> bool {
        let Some(goal) = record.meta.goal.as_ref() else {
            return false;
        };
        if !goal.is_active() || goal.driver != GoalDriver::Rein || record.active.is_some() {
            return false;
        }
        record.meta.goal = Some(goals::halted(
            goal,
            GoalStatus::Paused,
            GoalHalt::UsageLimit,
            now,
        ));
        true
    }
}

impl ThreadRecord {
    /// Whether the usage-limit resume armed on this thread is `goal`'s:
    /// `goal` is still the thread's goal, by identity, and active. Every turn
    /// counts toward an active goal, so the resume its last turn armed is the
    /// goal's; a met, paused or stopped goal has no claim on a resume a later
    /// message armed (ADR-144).
    pub(super) fn resume_is_goals(&self, goal: &ThreadGoal) -> bool {
        self.scheduled_limit.is_some()
            && goal.is_active()
            && self
                .meta
                .goal
                .as_ref()
                .is_some_and(|current| current.is_active() && current.id == goal.id)
    }

    /// Whether a report from the harness's own goal feature, arriving in the
    /// running turn, is about the thread's goal now (ADR-144). A report
    /// answers the prompt of the turn it arrives in. When rein wrote that
    /// prompt for a goal, the report is that goal's: a command for Claude's
    /// goal (`/goal clear`) answers for its goal, or for none once it is
    /// cleared, and a goal's own prompt answers only while that goal is the
    /// thread's. A "Goal cleared" for a goal a newer one replaced never
    /// erases the newer one. Any other turn's report is about the goal now.
    fn report_is_for_goal(&self) -> bool {
        let Some(item_id) = self
            .active
            .as_ref()
            .and_then(|active| active.dispatch.prompt_item_id())
        else {
            return true;
        };
        let current = self.meta.goal.as_ref().map(|goal| goal.id.as_deref());
        if let Some(goal_id) = goals::goal_of_control_item(&item_id) {
            return current.is_none_or(|id| id == Some(goal_id));
        }
        if let Some(goal_id) = goals::goal_of_item(&item_id) {
            return current == Some(Some(goal_id));
        }
        true
    }
}

fn refused(message: &str) -> ManagerError {
    ManagerError::Refused {
        message: message.into(),
        hint: None,
    }
}

fn no_goals() -> ManagerError {
    refused("This thread's harness has no goals. /goal works with Claude Code, Codex and OpenCode.")
}

fn no_goal() -> ManagerError {
    refused("This thread has no goal. Set one with /goal <what done looks like>.")
}

fn harness_cannot_pause() -> ManagerError {
    ManagerError::Refused {
        message: "Claude Code's own /goal cannot be paused or resumed.".into(),
        hint: Some("Send /goal clear to remove it, or send a message to go on with it.".into()),
    }
}
