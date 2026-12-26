//! `threads_send`, `threads_wait` and `threads_interrupt`.

use std::time::Duration;

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{AgentState, ThreadId, ThreadSummary, TurnId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::super::{AgentToolsProvider, structured};
use super::history::TurnRecord;
use super::{manager_error, parse_args, wire_name};
use crate::threads::SendMode;
use crate::threads::agent_delivery::AgentMessage;

const MAX_MESSAGE_CHARS: usize = 100_000;
pub(super) const DEFAULT_WAIT_SECS: u64 = 30;
/// OpenCode gives up on a tool call after 60 seconds, so a wait answers
/// before that and the agent asks again (as `get_subagent_result` does).
pub(super) const MAX_WAIT_SECS: u64 = 45;
const POLL: Duration = Duration::from_millis(250);
/// Looks in a row that must find an idle thread idle: a queued message or a
/// subagent's wake starts its turn a moment after the last one ends.
const CALM_LOOKS: u32 = 3;
const REPLY_BYTES: usize = 6 * 1024;
/// How long an interrupt waits for the harness to take it, and then for the
/// turn to end.
const STOP_WITHIN: Duration = Duration::from_secs(15);
const END_WITHIN: Duration = Duration::from_secs(5);

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    #[default]
    Queue,
    Steer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    thread_id: String,
    message: String,
    #[serde(default)]
    delivery: Delivery,
    turn_id: Option<String>,
    #[serde(default)]
    after_stop: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Until {
    #[default]
    Run,
    Idle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    thread_id: String,
    turn_id: Option<String>,
    #[serde(default)]
    until: Until,
    #[serde(default)]
    include_background: bool,
    timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InterruptArgs {
    thread_id: String,
    turn_id: Option<String>,
    #[serde(default)]
    force: bool,
}

fn turn(raw: Option<String>) -> Option<TurnId> {
    raw.map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .map(TurnId::new)
}

/// What still holds a thread, as one look found it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    turn_running: bool,
    /// A usage limit paused the thread and rein will resume it.
    resume_armed: bool,
    queued: u32,
    waits: usize,
    subagents: usize,
}

impl Look {
    fn is_idle(self, include_background: bool) -> bool {
        !self.turn_running
            && !self.resume_armed
            && self.queued == 0
            && (!include_background || (self.waits == 0 && self.subagents == 0))
    }
}

/// Whether the turn a wait is for is over; `ended` is asked only while no
/// turn runs, when a paused turn can still go on. The thread must be known to
/// have had `target`: an unknown id is never the running one either.
fn run_is_over(target: Option<&TurnId>, active: Option<&TurnId>, ended: bool) -> bool {
    match (target, active) {
        (None, _) => true,
        (Some(target), Some(active)) => target != active,
        (Some(_), None) => ended,
    }
}

impl AgentToolsProvider {
    pub(super) async fn threads_send(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: SendArgs = parse_args(args)?;
        let message = args.message.trim();
        if message.is_empty() || message.chars().count() > MAX_MESSAGE_CHARS {
            return Err(ToolError::invalid(format!(
                "message must be 1 to {MAX_MESSAGE_CHARS} characters"
            )));
        }
        let named = turn(args.turn_id);
        let steer = matches!(args.delivery, Delivery::Steer);
        if named.is_some() && !steer {
            return Err(ToolError::invalid("turn_id is for delivery steer"));
        }
        let thread_id = self.other_thread(scope, caller, &args.thread_id).await?;
        let title = self.redactor.title(&self.summary_of(caller).await?.title);
        let active = self.summary_of(&thread_id).await?.active_turn_id;
        let steered = steer && (named.is_some() || active.is_some());
        let (mode, turn_id) = if steered {
            (SendMode::Steer, named.or(active))
        } else {
            (SendMode::Queue, None)
        };
        let accepted = self
            .manager
            .deliver_agent_message(
                &thread_id,
                AgentMessage {
                    from: caller,
                    title: &title,
                    mark: None,
                    text: message,
                    attachments: Vec::new(),
                    mode,
                    turn_id,
                    message_id: None,
                    after_stop: args.after_stop,
                },
            )
            .await
            .map_err(manager_error)?;
        let (delivered, said) = if accepted.steer_pending {
            ("steering", "The agent is taking it into its running turn.")
        } else if accepted.queued_message_id.is_some() {
            (
                "queued",
                "Queued for its next turn; threads_wait with until idle waits for that.",
            )
        } else if steered {
            ("steered", "It is in the running turn.")
        } else {
            ("started", "It started a turn.")
        };
        Ok(structured(
            format!("Sent to {thread_id}. {said}"),
            json!({
                "thread_id": accepted.thread_id,
                "turn_id": accepted.turn_id,
                "delivery": delivered,
                "queued_message_id": accepted.queued_message_id,
            }),
        ))
    }

    async fn look(&self, summary: &ThreadSummary, include_background: bool) -> Look {
        let subagents = match &self.subagents {
            Some(subagents) if include_background => {
                subagents.list(Some(&summary.thread_id), false).await.len()
            }
            _ => 0,
        };
        Look {
            turn_running: summary.active_turn_id.is_some(),
            resume_armed: summary.resume_at.is_some(),
            queued: summary.queued_count,
            waits: summary.waits.len(),
            subagents,
        }
    }

    pub(super) async fn threads_wait(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: WaitArgs = parse_args(args)?;
        let thread_id = self.other_thread(scope, caller, &args.thread_id).await?;
        let wait = Duration::from_secs(
            args.timeout_secs
                .unwrap_or(DEFAULT_WAIT_SECS)
                .min(MAX_WAIT_SECS),
        );
        let deadline = Instant::now() + wait;
        let idle = args.include_background || args.until == Until::Idle;
        let mut target = turn(args.turn_id);
        let named = target.is_some();
        // A named turn is looked up once, before anything calls it over.
        let mut known = !named;
        let mut check_restored = true;
        let mut calm = 0;
        let (summary, look, mut reason) = loop {
            self.authorized_target(scope, &thread_id).await?;
            let summary = self.summary_of(&thread_id).await?;
            let look = self.look(&summary, args.include_background).await;
            if let Some(target) = target.as_ref().filter(|_| !known) {
                if summary.active_turn_id.as_ref() != Some(target) {
                    let found = self.find_turn(&thread_id, target, REPLY_BYTES).await?;
                    if let Some(reason) = found.missing() {
                        break (summary, look, reason);
                    }
                }
                known = true;
            }
            if target.is_none() {
                target.clone_from(&summary.active_turn_id);
            }
            let over = if idle {
                look.is_idle(args.include_background)
            } else {
                let ended = match (&target, &summary.active_turn_id) {
                    (Some(target), None) => {
                        // The named turn may have ended and *another* turn
                        // paused, all between two polls. The journal is only
                        // needed once after recovery. Every subsequent start
                        // updates the live record.
                        self.manager
                            .turn_is_over(&thread_id, target)
                            .await
                            .unwrap_or(true)
                            || self
                                .manager
                                .newer_turn_started(
                                    &thread_id,
                                    target,
                                    std::mem::take(&mut check_restored),
                                )
                                .await
                    }
                    _ => false,
                };
                run_is_over(target.as_ref(), summary.active_turn_id.as_ref(), ended)
            };
            calm = if over { calm + 1 } else { 0 };
            if over && (!idle || calm >= CALM_LOOKS) {
                let reason = if target.is_some() {
                    "finished"
                } else {
                    "not_running"
                };
                break (summary, look, reason);
            }
            if summary.agent_state == AgentState::AwaitingApproval {
                break (summary, look, "needs_person");
            }
            // The person paused its queue: nothing moves until they return.
            if idle
                && !look.turn_running
                && summary
                    .turn_controls
                    .as_ref()
                    .is_some_and(|controls| controls.queue_held)
            {
                break (summary, look, "queue_paused");
            }
            if Instant::now() >= deadline {
                break (summary, look, "timeout");
            }
            tokio::time::sleep(POLL.min(deadline - Instant::now())).await;
        };
        self.authorized_target(scope, &thread_id).await?;
        let run = match &target {
            Some(target) if !matches!(reason, "unknown_turn" | "removed_turn") => {
                match self.find_turn(&thread_id, target, REPLY_BYTES).await? {
                    TurnRecord::Found(run) => Some(run),
                    // An edit removed the turn while this waited. A wait for
                    // an idle thread that named no turn got what it asked for.
                    gone => {
                        if reason == "finished" && (named || !idle) {
                            reason = gone.missing().unwrap_or(reason);
                        }
                        None
                    }
                }
            }
            _ => None,
        };
        let done = matches!(reason, "finished" | "not_running");
        let mut lines = vec![match reason {
            "finished" => format!("{thread_id} finished."),
            "not_running" => format!("{thread_id} has nothing running."),
            "needs_person" => format!("{thread_id} waits for the person to answer it."),
            "queue_paused" => format!("{thread_id} was stopped; its queued messages wait."),
            "unknown_turn" => format!(
                "{thread_id} has no turn with that turn_id, so there is nothing to wait for. threads_read with view runs lists its turns."
            ),
            "removed_turn" => format!(
                "An edit removed that turn from {thread_id}, so it has no outcome to wait for."
            ),
            _ => format!(
                "{thread_id} is still {}. Call threads_wait again to keep waiting.",
                wire_name(&summary.agent_state)
            ),
        }];
        if let Some(run) = &run {
            if let Some(status) = run["status"].as_str() {
                lines.push(format!("Turn: {status}."));
            }
            if let Some(reply) = run["reply"].as_str().filter(|reply| !reply.is_empty()) {
                lines.push(format!("Last reply:\n{reply}"));
            }
        }
        let mut answer = json!({
            "done": done,
            "reason": reason,
            "run": run,
            "thread": self.brief(&summary),
        });
        if args.include_background {
            answer["background"] = json!({"waits": look.waits, "subagents": look.subagents});
        }
        // Fetching the last outcome can itself span a change in grants.
        self.authorized_target(scope, &thread_id).await?;
        Ok(structured(lines.join("\n"), answer))
    }

    pub(super) async fn threads_interrupt(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: InterruptArgs = parse_args(args)?;
        let thread_id = self.other_thread(scope, caller, &args.thread_id).await?;
        let named = turn(args.turn_id);
        let active = self.summary_of(&thread_id).await?.active_turn_id;
        let turn_ended = || {
            structured(
                format!("That turn of {thread_id} already ended; nothing was stopped."),
                json!({"thread_id": thread_id, "stopped": false, "reason": "turn_ended"}),
            )
        };
        if named.is_some() && named != active {
            return Ok(turn_ended());
        }
        if args.force {
            match &named {
                // Checked again as the stop starts: the turn may end after the
                // look above, and the next one is not what the call named.
                Some(turn_id) => {
                    if !self
                        .manager
                        .force_stop_turn(&thread_id, turn_id)
                        .await
                        .map_err(manager_error)?
                    {
                        return Ok(turn_ended());
                    }
                }
                None => self
                    .manager
                    .force_stop_agent(&thread_id, None)
                    .await
                    .map_err(manager_error)?,
            }
        } else {
            let Some(turn_id) = &active else {
                return Ok(structured(
                    format!(
                        "{thread_id} has no turn running; nothing was stopped. force: true ends its agent and any background work."
                    ),
                    json!({"thread_id": thread_id, "stopped": false, "reason": "not_running"}),
                ));
            };
            // The turn itself is named, so one that starts meanwhile is safe.
            // An agent that does not take the stop in time is reported below
            // as still running.
            if let Ok(outcome) = tokio::time::timeout(
                STOP_WITHIN,
                self.manager.interrupt_turn(&thread_id, turn_id),
            )
            .await
                && !outcome.map_err(manager_error)?
            {
                return Ok(turn_ended());
            }
        }
        let deadline = Instant::now() + END_WITHIN;
        let summary = loop {
            let summary = self.summary_of(&thread_id).await?;
            let ended = active.is_none() || summary.active_turn_id != active;
            if ended || Instant::now() >= deadline {
                break summary;
            }
            tokio::time::sleep(POLL).await;
        };
        let stopped = active.is_none() || summary.active_turn_id != active;
        let mut text = if stopped {
            format!("Stopped {thread_id}.")
        } else {
            format!(
                "Asked {thread_id} to stop, but its turn has not ended yet; force: true ends its agent."
            )
        };
        if stopped && summary.queued_count > 0 {
            text.push_str(" Messages queued there run next.");
        }
        Ok(structured(
            text,
            json!({
                "thread_id": thread_id,
                "stopped": stopped,
                "forced": args.force,
                "turn_id": active,
                "thread": self.brief(&summary),
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_ends_with_its_own_turn_not_with_the_next_one() {
        let first = TurnId::new("t1");
        let second = TurnId::new("t2");
        assert!(!run_is_over(Some(&first), Some(&first), true));
        assert!(run_is_over(Some(&first), Some(&second), false));
        assert!(run_is_over(Some(&first), None, true));
        // Paused by a usage limit: no turn runs, and this one goes on later.
        assert!(!run_is_over(Some(&first), None, false));
        assert!(run_is_over(None, None, false));
    }

    #[test]
    fn idle_counts_background_work_only_when_asked() {
        assert!(Look::default().is_idle(true));
        let waiting = Look {
            waits: 1,
            subagents: 1,
            ..Look::default()
        };
        assert!(waiting.is_idle(false));
        assert!(!waiting.is_idle(true));
        for busy in [
            Look {
                turn_running: true,
                ..Look::default()
            },
            Look {
                resume_armed: true,
                ..Look::default()
            },
            Look {
                queued: 1,
                ..Look::default()
            },
        ] {
            assert!(!busy.is_idle(false), "{busy:?}");
        }
    }

    #[test]
    fn a_blank_turn_id_names_no_turn() {
        assert_eq!(turn(Some("  ".into())), None);
        assert_eq!(turn(Some(" t1 ".into())), Some(TurnId::new("t1")));
    }
}
