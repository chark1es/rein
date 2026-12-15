//! Thread goals on the thread manager (ADR-144). The rules live in
//! [`crate::goals`]; this is where they meet the record, the queue and the
//! running turn.

use super::*;
use crate::goals;
use rein_harness::NativeGoalReport;
use rein_protocol::{GoalCommand, GoalDriver, GoalHalt, GoalStatus, ThreadGoal};

/// What a settled turn did to the thread's goal: the goal now, and the
/// prompt for the turn rein starts next, if any.
pub(super) type GoalStep = goals::AfterTurn;

/// A prompt a `/goal` command delivers once the record lock is released.
enum Delivery {
    /// Nothing to send.
    None,
    /// Queue this text as the person's message.
    Send(String),
}

impl ThreadManager {
    /// Applies a `/goal` command to a thread (ADR-144) and answers with its
    /// goal afterwards.
    ///
    /// `driver` is who would pursue a goal set now on this thread's harness
    /// (the caller asks the harness whether it has `/goal`), or `None` for a
    /// harness without goals. A new goal or a resume stops the running turn
    /// first and starts the goal's own; a clear or a pause stops it only while
    /// the goal is the work under way.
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
        if record.meta.parent_thread_id.is_some()
            || record.meta.subagent_id.is_some()
            || record.meta.side_chat_of.is_some()
        {
            return Err(refused(
                "Goals are for a thread you work in. Subagents and side chats answer to their thread.",
            ));
        }
        let now = self.now();
        let running = record
            .active
            .as_ref()
            .map(|active| (active.turn_id.clone(), Arc::clone(&active.dispatch)));
        let stop_running = running.is_some() && command.stops_running_turn(current.as_ref());
        let (next, delivery) = match command {
            GoalCommand::Show => unreachable!("answered above"),
            GoalCommand::Set { objective } => {
                let driver = driver.ok_or_else(no_goals)?;
                let objective =
                    goals::check_objective(&objective).map_err(ManagerError::InvalidRequest)?;
                let prompt = match driver {
                    GoalDriver::Harness => format!("/goal {objective}"),
                    GoalDriver::Rein => goals::start_prompt(&objective),
                };
                (
                    Some(goals::new_goal(objective, driver, now)),
                    Delivery::Send(prompt),
                )
            }
            GoalCommand::Clear => {
                let Some(goal) = current.as_ref() else {
                    return Ok(None);
                };
                // Claude's own goal is cleared in Claude too, or its Stop
                // hook would keep checking it.
                let delivery =
                    if goal.driver == GoalDriver::Harness && goal.status != GoalStatus::Met {
                        Delivery::Send("/goal clear".into())
                    } else {
                        Delivery::None
                    };
                (None, delivery)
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
                    Delivery::None,
                )
            }
            GoalCommand::Resume => {
                let goal = current.as_ref().ok_or_else(no_goal)?;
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
                (Some(resumed), Delivery::Send(prompt))
            }
        };
        // The turn this command stops neither counts toward the new goal nor
        // pauses it.
        let skip = if stop_running {
            running.as_ref().map(|(turn_id, _)| turn_id.clone())
        } else {
            None
        };
        let previous_goal = std::mem::replace(&mut record.meta.goal, next.clone());
        let previous_skip = record.goal_skip_turn.clone();
        if skip.is_some() {
            record.goal_skip_turn = skip;
        }
        if let Err(error) = self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
            record.meta.goal = previous_goal;
            record.goal_skip_turn = previous_skip;
            return Err(error);
        }
        drop(record);
        if let Delivery::Send(text) = delivery {
            // Queued behind the running turn, which is stopped next, so the
            // goal's own turn starts as soon as it ends.
            self.send_message(thread_id, text, Vec::new()).await?;
        }
        if stop_running && let Some((turn_id, dispatch)) = running {
            self.stop_turn(handle, turn_id, dispatch).await?;
        }
        Ok(next)
    }
}

impl Inner {
    /// What the turn `turn_id` that is settling now does to the thread's goal
    /// (ADR-144), read before the settlement takes the active turn. `None`
    /// when it does nothing.
    pub(super) fn goal_after_turn(
        &self,
        record: &mut ThreadRecord,
        turn_id: &TurnId,
        domain: &[ThreadEvent],
        now: DateTime<Utc>,
    ) -> Option<GoalStep> {
        if record.goal_skip_turn.as_ref() == Some(turn_id) {
            record.goal_skip_turn = None;
            return None;
        }
        let goal = record.meta.goal.as_ref()?;
        let status = domain.iter().rev().find_map(|event| match event {
            ThreadEvent::TurnCompleted { status, .. } => Some(*status),
            _ => None,
        })?;
        let active = record.active.as_ref()?;
        let reply = if active.text.trim().is_empty() {
            active.last_reply.as_str()
        } else {
            active.text.as_str()
        };
        let outcome = goals::TurnOutcome {
            status,
            reply,
            worked: active.saw_work,
            resume_armed: record
                .scheduled_limit
                .as_ref()
                .is_some_and(|scheduled| scheduled.auto_resume),
        };
        goals::after_turn(goal, &outcome, now)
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
                message: QueuedMessage {
                    message_id: QueuedMessageId::new_uuid_v7(),
                    text: prompt,
                    attachments: Vec::new(),
                    queued_at: now,
                    steerable: false,
                    delivery_unknown: false,
                },
                ceiling: None,
                grant: None,
                item_id: None,
                automatic: true,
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
        let Some(next) = goals::after_report(record.meta.goal.as_ref(), report, self.now()) else {
            return false;
        };
        record.meta.goal = next;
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
