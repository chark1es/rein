//! Claude Code's own subagents, read from its stream (ADR-155).
//!
//! Claude's `Agent` tool runs a subagent inside the same CLI process. The
//! stream reports its life in `system` frames (probed against Claude Code
//! 2.1.346):
//!
//! - `task_started` — `task_id` (the agent id), the launching `tool_use_id`,
//!   `description`, `subagent_type`, `is_backgrounded`, `spawn_depth`,
//!   `task_type: "local_agent"` and the `prompt`;
//! - `task_progress` — what it is doing now (`description`), and its
//!   `usage.total_tokens` / `usage.tool_uses`;
//! - `task_updated` — a `patch.status` of `completed`, `failed` or `killed`;
//! - `task_notification` — the final `status` (`completed`, `failed`,
//!   `stopped`), its `summary` and usage.
//!
//! The subagent's own assistant frames carry its `agent_id`, which is where
//! its model and any nested `Agent` launch come from. This tracker turns those
//! into [`HarnessEvent::NativeSubagent`] views. It also knows which of them
//! are blocked on a permission the person has not answered, so the Subagents
//! tab can say the subagent is waiting on them.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, TimeZone, Utc};
use rein_protocol::{NativeSubagent, NativeSubagentStatus};
use serde_json::Value;

use crate::HarnessEvent;

/// Claude Code's task types for an agent (not a shell command or workflow).
const AGENT_TASK_TYPES: &[&str] = &["local_agent", "remote_agent", "in_process_teammate"];

/// The tool names that launch a subagent.
const LAUNCH_TOOLS: &[&str] = &["Agent", "Task"];

/// The most subagents one session remembers; the oldest finished ones go first.
const MAX_AGENTS: usize = 256;

/// The most launches waiting for their `task_started`.
const MAX_LAUNCHES: usize = 64;

/// How much of a prompt or a final report a view keeps.
const TEXT_CHARS: usize = 2_000;

/// What a launching tool call said about the subagent it starts.
#[derive(Clone, Debug, Default)]
struct Launch {
    /// The subagent whose frame made the call, when it was not the root agent.
    owner: Option<String>,
    /// The model the call asked for (`opus`, a full id), when it named one.
    model: Option<String>,
}

/// Claude's subagents for one session.
#[derive(Debug, Default)]
pub(crate) struct NativeSubagentTracker {
    agents: BTreeMap<String, NativeSubagent>,
    /// Start order, oldest first, for pruning.
    order: Vec<String>,
    launches: HashMap<String, Launch>,
    /// Permissions each subagent asked for that are still unanswered.
    waiting: HashMap<String, usize>,
    /// The CLI session the subagents run in: their transcripts live under it.
    session_id: Option<String>,
}

impl NativeSubagentTracker {
    /// Reads one stdout line and returns the views that changed.
    pub(crate) fn observe_line(&mut self, line: &str, now: DateTime<Utc>) -> Vec<HarnessEvent> {
        if !may_carry_fact(line) {
            return Vec::new();
        }
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let changed = match frame.get("type").and_then(Value::as_str) {
            Some("assistant") => self.on_assistant(&frame),
            Some("system") => self.on_system(&frame, now),
            _ => None,
        };
        changed
            .into_iter()
            .filter_map(|id| self.event(&id))
            .collect()
    }

    /// Names the CLI session, once the init frame reported it.
    pub(crate) fn set_session(&mut self, session_id: &str) {
        if self.session_id.as_deref() != Some(session_id) {
            self.session_id = Some(session_id.to_owned());
        }
    }

    /// Whether `task_id` is a subagent this session reported.
    pub(crate) fn knows(&self, task_id: &str) -> bool {
        self.agents.contains_key(task_id)
    }

    /// Records that the subagent asked for a permission (`delta = 1`) or that
    /// one of its requests was answered or withdrawn (`delta = -1`).
    pub(crate) fn note_waiting(&mut self, task_id: &str, asked: bool) -> Option<HarnessEvent> {
        let count = self.waiting.entry(task_id.to_owned()).or_default();
        if asked {
            *count += 1;
        } else {
            *count = count.saturating_sub(1);
        }
        if *count == 0 {
            self.waiting.remove(task_id);
        }
        let status = self.live_status(task_id);
        let agent = self.agents.get_mut(task_id)?;
        if agent.status.is_terminal() || agent.status == status {
            return None;
        }
        agent.status = status;
        self.event(task_id)
    }

    fn live_status(&self, task_id: &str) -> NativeSubagentStatus {
        if self.waiting.get(task_id).copied().unwrap_or(0) > 0 {
            NativeSubagentStatus::AwaitingApproval
        } else {
            NativeSubagentStatus::Running
        }
    }

    fn event(&self, task_id: &str) -> Option<HarnessEvent> {
        self.agents
            .get(task_id)
            .map(|subagent| HarnessEvent::NativeSubagent {
                subagent: Box::new(subagent.clone()),
            })
    }

    /// Remembers launches and learns a subagent's model from its own frames.
    fn on_assistant(&mut self, frame: &Value) -> Option<String> {
        let owner = string_field(frame, "agent_id");
        let message = frame.get("message")?;
        if let Some(blocks) = message.get("content").and_then(Value::as_array) {
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                if !LAUNCH_TOOLS.contains(&name) {
                    continue;
                }
                let Some(id) = block.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if self.launches.len() >= MAX_LAUNCHES {
                    // A launch whose task never started is the only kind left
                    // here; dropping one loses its model and nesting, nothing
                    // else.
                    if let Some(stale) = self.launches.keys().next().cloned() {
                        self.launches.remove(&stale);
                    }
                }
                let model = block
                    .get("input")
                    .and_then(|input| input.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|model| !model.is_empty())
                    .map(str::to_owned);
                self.launches.insert(
                    id.to_owned(),
                    Launch {
                        owner: owner.clone(),
                        model,
                    },
                );
            }
        }
        // The subagent's own reply names the model it really runs on.
        let owner = owner?;
        let model = message
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty() && *model != "<synthetic>")?;
        let agent = self.agents.get_mut(&owner)?;
        if agent.model.as_deref() == Some(model) {
            return None;
        }
        agent.model = Some(model.to_owned());
        Some(owner)
    }

    fn on_system(&mut self, frame: &Value, now: DateTime<Utc>) -> Option<String> {
        let task_id = string_field(frame, "task_id")?;
        match frame.get("subtype").and_then(Value::as_str)? {
            "task_started" => {
                let task_type = frame.get("task_type").and_then(Value::as_str);
                if !task_type.is_some_and(|kind| AGENT_TASK_TYPES.contains(&kind)) {
                    return None;
                }
                self.start(&task_id, frame, now);
                Some(task_id)
            }
            "task_progress" => {
                let status = self.live_status(&task_id);
                let agent = self.agents.get_mut(&task_id)?;
                if agent.status.is_terminal() {
                    return None;
                }
                let before = agent.clone();
                if let Some(activity) = string_field(frame, "description") {
                    agent.activity = Some(activity);
                }
                read_usage(agent, frame.get("usage"));
                agent.status = status;
                (*agent != before).then_some(task_id)
            }
            "task_updated" => {
                let patch = frame.get("patch")?;
                let status = terminal_status(patch.get("status").and_then(Value::as_str)?)?;
                let finished_at = patch
                    .get("end_time")
                    .and_then(Value::as_i64)
                    .and_then(|ms| Utc.timestamp_millis_opt(ms).single())
                    .unwrap_or(now);
                self.finish(&task_id, status, finished_at, None)
            }
            "task_notification" => {
                let status = terminal_status(frame.get("status").and_then(Value::as_str)?)?;
                let summary = string_field(frame, "summary")
                    .map(|summary| shorten(&summary))
                    .filter(|summary| !summary.is_empty());
                let changed = self.finish(&task_id, status, now, summary);
                let agent = self.agents.get_mut(&task_id)?;
                let before = agent.clone();
                read_usage(agent, frame.get("usage"));
                if changed.is_some() || *agent != before {
                    Some(task_id)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn start(&mut self, task_id: &str, frame: &Value, now: DateTime<Utc>) {
        let launch = string_field(frame, "tool_use_id")
            .and_then(|id| self.launches.remove(&id))
            .unwrap_or_default();
        let title = string_field(frame, "description")
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "Subagent".to_owned());
        let parent_task_id = launch.owner.filter(|owner| owner != task_id);
        let depth = frame
            .get("spawn_depth")
            .and_then(Value::as_u64)
            .and_then(|depth| u32::try_from(depth).ok())
            .filter(|depth| *depth > 0)
            .or_else(|| {
                parent_task_id
                    .as_deref()
                    .and_then(|parent| self.agents.get(parent))
                    .map(|parent| parent.depth.saturating_add(1))
            })
            .unwrap_or(1);
        let existing = self.agents.get(task_id);
        let subagent = NativeSubagent {
            task_id: task_id.to_owned(),
            tool_call_id: string_field(frame, "tool_use_id"),
            title: one_line(&title),
            prompt: string_field(frame, "prompt")
                .map(|prompt| shorten(&prompt))
                .filter(|prompt| !prompt.is_empty()),
            agent_type: string_field(frame, "subagent_type"),
            model: launch
                .model
                .or_else(|| existing.and_then(|agent| agent.model.clone())),
            status: self.live_status(task_id),
            background: frame
                .get("is_backgrounded")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            depth,
            parent_task_id,
            started_at: existing.map_or(now, |agent| agent.started_at),
            finished_at: None,
            activity: None,
            tool_uses: 0,
            tokens: 0,
            summary: None,
            harness: Some(rein_protocol::HarnessKind::ClaudeCode),
            session_id: self.session_id.clone(),
        };
        if existing.is_none() {
            self.order.push(task_id.to_owned());
        }
        self.agents.insert(task_id.to_owned(), subagent);
        self.prune();
    }

    fn finish(
        &mut self,
        task_id: &str,
        status: NativeSubagentStatus,
        at: DateTime<Utc>,
        summary: Option<String>,
    ) -> Option<String> {
        self.waiting.remove(task_id);
        let agent = self.agents.get_mut(task_id)?;
        let before = agent.clone();
        // The notification's status is the final word; an update before it
        // may have said `completed` for a run the notification calls failed.
        agent.status = status;
        if agent.finished_at.is_none() {
            agent.finished_at = Some(at);
        }
        if summary.is_some() {
            agent.summary = summary;
        }
        (*agent != before).then(|| task_id.to_owned())
    }

    /// Keeps at most [`MAX_AGENTS`], dropping the oldest finished ones.
    fn prune(&mut self) {
        while self.agents.len() > MAX_AGENTS {
            let Some(index) = self.order.iter().position(|id| {
                self.agents
                    .get(id)
                    .is_none_or(|agent| agent.status.is_terminal())
            }) else {
                return;
            };
            let id = self.order.remove(index);
            self.agents.remove(&id);
        }
    }
}

/// A cheap check that skips the second JSON parse for ordinary output.
fn may_carry_fact(line: &str) -> bool {
    line.contains("\"task_")
        || line.contains("\"agent_id\"")
        || line.contains("\"Agent\"")
        || line.contains("\"Task\"")
}

/// The final status a task frame names, `None` while the task still works.
pub(super) fn terminal_status(status: &str) -> Option<NativeSubagentStatus> {
    match status {
        "completed" => Some(NativeSubagentStatus::Completed),
        "failed" => Some(NativeSubagentStatus::Failed),
        "killed" | "stopped" | "cancelled" => Some(NativeSubagentStatus::Stopped),
        _ => None,
    }
}

fn read_usage(agent: &mut NativeSubagent, usage: Option<&Value>) {
    let Some(usage) = usage else {
        return;
    };
    if let Some(tokens) = usage.get("total_tokens").and_then(Value::as_u64) {
        agent.tokens = tokens;
    }
    if let Some(uses) = usage
        .get("tool_uses")
        .and_then(Value::as_u64)
        .and_then(|uses| u32::try_from(uses).ok())
    {
        agent.tool_uses = uses;
    }
}

fn string_field(frame: &Value, key: &str) -> Option<String> {
    frame
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shorten(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= TEXT_CHARS {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(TEXT_CHARS - 1).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> DateTime<Utc> {
        Utc.timestamp_opt(1_797_207_124, 0).unwrap()
    }

    fn views(events: Vec<HarnessEvent>) -> Vec<NativeSubagent> {
        events
            .into_iter()
            .map(|event| match event {
                HarnessEvent::NativeSubagent { subagent } => *subagent,
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    // Frames copied from a Claude Code 2.1.346 probe, trimmed.
    const LAUNCH: &str = r#"{"type":"assistant","message":{"model":"claude-haiku-5-5","content":[{"type":"tool_use","id":"toolu_A","name":"Agent","input":{"description":"Build landing page","model":"opus","subagent_type":"general-purpose","run_in_background":false,"prompt":"Build it"}}]},"parent_tool_use_id":null}"#;
    const STARTED: &str = r#"{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"toolu_A","description":"Build landing page","subagent_type":"general-purpose","is_backgrounded":false,"spawn_depth":1,"task_type":"local_agent","prompt":"Build it"}"#;
    const SUB_REPLY: &str = r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"toolu_W","name":"Write","input":{"file_path":"/w/index.html"}}]},"parent_tool_use_id":"toolu_A","agent_id":"a1"}"#;
    const PROGRESS: &str = r#"{"type":"system","subtype":"task_progress","task_id":"a1","tool_use_id":"toolu_A","description":"Writing index.html","usage":{"total_tokens":11739,"tool_uses":1,"duration_ms":1056},"last_tool_name":"Write"}"#;
    const NOTIFIED: &str = r#"{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_A","status":"completed","summary":"Wrote index.html.","usage":{"total_tokens":13947,"tool_uses":2}}"#;

    #[test]
    fn a_subagent_is_reported_from_launch_to_its_final_report() {
        let mut tracker = NativeSubagentTracker::default();
        assert!(tracker.observe_line(LAUNCH, at()).is_empty());

        let started = views(tracker.observe_line(STARTED, at()));
        assert_eq!(started.len(), 1);
        let view = &started[0];
        assert_eq!(view.task_id, "a1");
        assert_eq!(view.tool_call_id.as_deref(), Some("toolu_A"));
        assert_eq!(view.title, "Build landing page");
        assert_eq!(view.prompt.as_deref(), Some("Build it"));
        assert_eq!(view.agent_type.as_deref(), Some("general-purpose"));
        assert_eq!(view.model.as_deref(), Some("opus"), "the launch's model");
        assert_eq!(view.status, NativeSubagentStatus::Running);
        assert_eq!(view.depth, 1);
        assert!(!view.background);

        let reply = views(tracker.observe_line(SUB_REPLY, at()));
        assert_eq!(reply[0].model.as_deref(), Some("claude-opus-5-5"));
        assert!(
            tracker.observe_line(SUB_REPLY, at()).is_empty(),
            "an unchanged model is not reported again"
        );

        let progress = views(tracker.observe_line(PROGRESS, at()));
        assert_eq!(progress[0].activity.as_deref(), Some("Writing index.html"));
        assert_eq!(progress[0].tokens, 11_739);
        assert_eq!(progress[0].tool_uses, 1);

        let done = views(tracker.observe_line(NOTIFIED, at()));
        assert_eq!(done[0].status, NativeSubagentStatus::Completed);
        assert_eq!(done[0].summary.as_deref(), Some("Wrote index.html."));
        assert_eq!(done[0].tokens, 13_947);
        assert!(done[0].finished_at.is_some());
        assert!(
            tracker.observe_line(PROGRESS, at()).is_empty(),
            "a finished subagent does not move again"
        );
    }

    #[test]
    fn a_permission_marks_the_subagent_waiting_until_it_is_answered() {
        let mut tracker = NativeSubagentTracker::default();
        tracker.observe_line(STARTED, at());
        let waiting = views(tracker.note_waiting("a1", true).into_iter().collect());
        assert_eq!(waiting[0].status, NativeSubagentStatus::AwaitingApproval);
        assert!(
            views(tracker.observe_line(PROGRESS, at()))
                .iter()
                .all(|view| view.status == NativeSubagentStatus::AwaitingApproval),
            "progress does not hide an open request"
        );
        let running = views(tracker.note_waiting("a1", false).into_iter().collect());
        assert_eq!(running[0].status, NativeSubagentStatus::Running);
        assert!(tracker.note_waiting("unknown", true).is_none());
    }

    #[test]
    fn a_killed_subagent_reads_as_stopped() {
        let mut tracker = NativeSubagentTracker::default();
        tracker.observe_line(STARTED, at());
        let stopped = views(tracker.observe_line(
            r#"{"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"killed","end_time":1797207533326}}"#,
            at(),
        ));
        assert_eq!(stopped[0].status, NativeSubagentStatus::Stopped);
        assert_eq!(
            stopped[0].finished_at,
            Utc.timestamp_millis_opt(1_797_207_533_326).single()
        );
    }

    #[test]
    fn a_nested_subagent_names_the_one_that_launched_it() {
        let mut tracker = NativeSubagentTracker::default();
        tracker.observe_line(STARTED, at());
        tracker.observe_line(
            r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"toolu_N","name":"Agent","input":{"description":"Check styles"}}]},"parent_tool_use_id":"toolu_A","agent_id":"a1"}"#,
            at(),
        );
        let nested = views(tracker.observe_line(
            r#"{"type":"system","subtype":"task_started","task_id":"a2","tool_use_id":"toolu_N","description":"Check styles","task_type":"local_agent","is_backgrounded":true}"#,
            at(),
        ));
        let nested = nested.last().unwrap();
        assert_eq!(nested.parent_task_id.as_deref(), Some("a1"));
        assert_eq!(nested.depth, 2, "one deeper than its parent");
        assert!(nested.background);
    }

    #[test]
    fn shell_tasks_are_not_subagents() {
        let mut tracker = NativeSubagentTracker::default();
        assert!(
            tracker
                .observe_line(
                    r#"{"type":"system","subtype":"task_started","task_id":"b1","description":"npm test","task_type":"local_bash"}"#,
                    at(),
                )
                .is_empty()
        );
        assert!(!tracker.knows("b1"));
    }
}
