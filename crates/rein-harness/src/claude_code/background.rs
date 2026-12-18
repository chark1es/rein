//! Claude Code's own background work, read from its stream (ADR-078).
//!
//! Claude Code keeps work going after a turn ends: a background `Bash`, a
//! `Monitor`, a background agent or workflow, and a `ScheduleWakeup`. When one
//! of them finishes or comes due, the CLI starts a turn by itself. This module
//! keeps two facts the daemon needs for that:
//!
//! - which background tasks are still running (`task_started`,
//!   `task_notification` and `background_tasks_changed` system frames, plus
//!   the launching tool to tell a Monitor from a plain background command),
//!   and when a `ScheduleWakeup` will fire (its tool result's `scheduledFor`);
//! - who owns the open turn. rein runs Claude with `--replay-user-messages`,
//!   so the CLI echoes each prompt of rein's when it starts that prompt's
//!   turn, after the previous turn's `result`. Every turn opens with a
//!   `system init`; one whose root output arrives with no echoed prompt is a
//!   turn Claude started by itself ([`HarnessEvent::ProviderTurnStarted`]),
//!   and its `result` is reported as [`HarnessEvent::ProviderTurnCompleted`]
//!   so it can never settle a prompt of rein's that is still queued in the
//!   CLI behind it.
//!
//! The tracker reads frames the main parser has already decoded only where it
//! must: lines that cannot carry a background fact are skipped by a substring
//! check before any JSON is parsed again.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, TimeZone, Utc};
use rein_protocol::WaitTaskKind;
use serde_json::Value;

use crate::{HarnessEvent, NativeBackgroundTask};

/// Claude Code's task types for background agents and workflows.
const AGENT_TASK_TYPES: &[&str] = &[
    "local_agent",
    "remote_agent",
    "in_process_teammate",
    "local_workflow",
];

/// Claude Code's task type for a background shell command or a Monitor.
const COMMAND_TASK_TYPE: &str = "local_bash";

/// The most tasks the tracker keeps; a runaway roster cannot grow without
/// bound.
const MAX_TASKS: usize = 64;

/// What the tracker knows about one session's background work.
#[derive(Debug, Default)]
pub(crate) struct BackgroundTracker {
    tasks: BTreeMap<String, NativeBackgroundTask>,
    /// Tool-use ids of `Monitor` calls, so the task they start is a monitor.
    monitor_calls: HashSet<String>,
    /// Tool-use ids of `ScheduleWakeup` calls still waiting for their result.
    wakeup_calls: HashSet<String>,
    wakeup_at: Option<DateTime<Utc>>,
    /// Who owns the open turn, until its `result` arrives.
    turn: Option<TurnOwner>,
    /// Whether this CLI echoes rein's prompts. Every rein turn starts with an
    /// echo when it does, so this is known from the first turn on.
    echoes: bool,
    /// Prompts rein wrote whose turn has not started. For a CLI that does not
    /// echo them, root output is taken as the oldest one's turn.
    unstarted_prompts: u32,
    /// Echoes seen: turns of rein's prompts that started.
    prompt_turns: u64,
}

/// Who started a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnOwner {
    /// A prompt rein wrote.
    Rein,
    /// Claude, by itself.
    Provider,
}

impl BackgroundTracker {
    /// Records that rein wrote a prompt.
    pub(crate) fn note_prompt_sent(&mut self) {
        self.unstarted_prompts = self.unstarted_prompts.saturating_add(1);
    }

    /// Records the CLI echoing one of rein's prompts: that prompt's turn starts.
    ///
    /// A prompt is echoed only once Claude takes it up, so an echo while a
    /// turn of Claude's own is open cannot happen; if it ever did, the open
    /// turn keeps its owner rather than being handed to rein mid-turn.
    pub(crate) fn note_prompt_echo(&mut self) {
        self.echoes = true;
        self.unstarted_prompts = self.unstarted_prompts.saturating_sub(1);
        if self.turn == Some(TurnOwner::Provider) {
            // Not seen from the CLI so far (probed: a queued prompt is echoed
            // after the running turn's result). Said out loud, so a change in
            // the CLI's behaviour shows up instead of silently misfiling turns.
            tracing::warn!(
                "claude echoed a prompt while its own turn was open; keeping that turn's owner"
            );
        } else {
            self.turn = Some(TurnOwner::Rein);
            self.prompt_turns = self.prompt_turns.saturating_add(1);
        }
    }

    /// Records Claude taking up one of rein's steers (ADR-183). A steer read
    /// after the turn's `result` continues that turn for rein; it is none of
    /// the prompts waiting behind the turn, so none of them counts as started.
    pub(crate) fn note_steer_echo(&mut self) {
        self.echoes = true;
        if self.turn.is_none() {
            self.turn = Some(TurnOwner::Rein);
        }
    }

    /// Records a reply the CLI wrote itself to one of rein's prompts without
    /// echoing the prompt: `/goal` and `/goal clear` answer that way
    /// (ADR-144). With no turn open, it is the oldest waiting prompt's turn,
    /// not a turn Claude started by itself; with no prompt waiting it is
    /// ordinary root output.
    pub(crate) fn answered_without_echo(&mut self, now: DateTime<Utc>) -> Vec<HarnessEvent> {
        if self.turn.is_none() && self.unstarted_prompts > 0 {
            self.unstarted_prompts -= 1;
            self.turn = Some(TurnOwner::Rein);
            self.prompt_turns = self.prompt_turns.saturating_add(1);
            return Vec::new();
        }
        self.root_output(now)
    }

    /// Prompts rein wrote that Claude has not taken up yet.
    pub(crate) fn queued_prompts(&self) -> u32 {
        self.unstarted_prompts
    }

    /// Whether a turn (rein's or the provider's own) is open now.
    pub(crate) fn turn_open(&self) -> bool {
        self.turn.is_some()
    }

    /// Turns of rein's prompts that started.
    pub(crate) fn prompt_turns_started(&self) -> u64 {
        self.prompt_turns
    }

    /// The owner of the open turn.
    #[cfg(test)]
    pub(crate) fn turn(&self) -> Option<TurnOwner> {
        self.turn
    }

    /// Called before a root content frame (assistant text, a stream event)
    /// is handled. Returns the events that open a provider-started turn when
    /// no turn is open: the turn start, then the roster when opening it spent
    /// a due wake-up.
    pub(crate) fn root_output(&mut self, now: DateTime<Utc>) -> Vec<HarnessEvent> {
        if self.turn.is_some() {
            return Vec::new();
        }
        if !self.echoes && self.unstarted_prompts > 0 {
            // A CLI that does not echo prompts: the first output after a
            // prompt is that prompt's turn, as before echoes existed.
            self.unstarted_prompts -= 1;
            self.turn = Some(TurnOwner::Rein);
            return Vec::new();
        }
        self.turn = Some(TurnOwner::Provider);
        let mut events = vec![HarnessEvent::ProviderTurnStarted];
        // A wake-up that is due (Claude fires it up to a minute early) is the
        // likely cause of this turn. It is spent either way, and holding the
        // thread for it any longer would outlive it.
        if self
            .wakeup_at
            .is_some_and(|at| now >= at - chrono::Duration::minutes(2))
        {
            self.wakeup_at = None;
            events.push(self.snapshot());
        }
        events
    }

    /// Records that a `result` frame ended the open turn, and says whose it
    /// was. A result with no turn open (a failure before any output) is
    /// rein's, as it always was.
    pub(crate) fn turn_ended(&mut self) -> TurnOwner {
        match self.turn.take() {
            Some(owner) => owner,
            None => {
                if !self.echoes {
                    // A failure before any output still answered the oldest
                    // prompt of a CLI that does not echo it.
                    self.unstarted_prompts = self.unstarted_prompts.saturating_sub(1);
                }
                TurnOwner::Rein
            }
        }
    }

    /// Reads one stdout line for background facts. Returns the new roster
    /// when it changed.
    pub(crate) fn observe_line(&mut self, line: &str) -> Option<HarnessEvent> {
        if !self.may_carry_fact(line) {
            return None;
        }
        let frame: Value = serde_json::from_str(line).ok()?;
        let changed = match frame.get("type").and_then(Value::as_str) {
            Some("system") => self.on_system(&frame),
            Some("assistant") => {
                self.on_assistant(&frame);
                false
            }
            Some("user") => self.on_user(&frame),
            _ => false,
        };
        changed.then(|| self.snapshot())
    }

    /// The current roster as an event.
    fn snapshot(&self) -> HarnessEvent {
        HarnessEvent::BackgroundWork {
            tasks: self.tasks.values().cloned().collect(),
            wakeup_at: self.wakeup_at,
        }
    }

    /// A cheap check that skips the second JSON parse for ordinary output.
    fn may_carry_fact(&self, line: &str) -> bool {
        line.contains("\"task_started\"")
            || line.contains("\"task_notification\"")
            || line.contains("\"background_tasks_changed\"")
            || line.contains("\"ScheduleWakeup\"")
            || line.contains("\"Monitor\"")
            || (!self.wakeup_calls.is_empty() && line.contains("\"tool_result\""))
    }

    fn on_system(&mut self, frame: &Value) -> bool {
        match frame.get("subtype").and_then(Value::as_str) {
            Some("task_started") => {
                let Some(task_id) = string_field(frame, "task_id") else {
                    return false;
                };
                if self.tasks.len() >= MAX_TASKS && !self.tasks.contains_key(&task_id) {
                    return false;
                }
                let tool_use_id = string_field(frame, "tool_use_id");
                let kind = task_kind(
                    frame.get("task_type").and_then(Value::as_str),
                    tool_use_id
                        .as_deref()
                        .is_some_and(|id| self.monitor_calls.contains(id)),
                );
                let task = NativeBackgroundTask {
                    task_id: task_id.clone(),
                    kind,
                    label: string_field(frame, "description"),
                };
                self.tasks.insert(task_id, task.clone()) != Some(task)
            }
            Some("task_notification") => string_field(frame, "task_id")
                .is_some_and(|task_id| self.tasks.remove(&task_id).is_some()),
            Some("background_tasks_changed") => {
                // The roster lists the opaque command tasks; agents keep their
                // own task_started/task_notification lifecycle.
                let Some(listed) = frame.get("tasks").and_then(Value::as_array) else {
                    return false;
                };
                let mut commands = BTreeMap::new();
                for entry in listed {
                    let Some(task_id) = string_field(entry, "task_id") else {
                        continue;
                    };
                    if entry.get("task_type").and_then(Value::as_str) != Some(COMMAND_TASK_TYPE) {
                        continue;
                    }
                    let previous = self.tasks.get(&task_id);
                    let kind = previous.map_or(WaitTaskKind::Command, |task| task.kind);
                    let label = string_field(entry, "description")
                        .or_else(|| previous.and_then(|task| task.label.clone()));
                    commands.insert(
                        task_id.clone(),
                        NativeBackgroundTask {
                            task_id,
                            kind,
                            label,
                        },
                    );
                }
                let before = self.tasks.clone();
                self.tasks.retain(|_, task| {
                    !matches!(task.kind, WaitTaskKind::Command | WaitTaskKind::Monitor)
                });
                for (task_id, task) in commands.into_iter().take(MAX_TASKS) {
                    self.tasks.insert(task_id, task);
                }
                before != self.tasks
            }
            _ => false,
        }
    }

    fn on_assistant(&mut self, frame: &Value) {
        if frame
            .get("parent_tool_use_id")
            .is_some_and(|parent| !parent.is_null())
        {
            return;
        }
        let Some(blocks) = frame.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(id) = string_field(block, "id") else {
                continue;
            };
            match block.get("name").and_then(Value::as_str) {
                Some("Monitor") if self.monitor_calls.len() < MAX_TASKS => {
                    self.monitor_calls.insert(id);
                }
                Some("ScheduleWakeup") if self.wakeup_calls.len() < MAX_TASKS => {
                    self.wakeup_calls.insert(id);
                }
                _ => {}
            }
        }
    }

    fn on_user(&mut self, frame: &Value) -> bool {
        if self.wakeup_calls.is_empty() {
            return false;
        }
        let Some(blocks) = frame.pointer("/message/content").and_then(Value::as_array) else {
            return false;
        };
        let returned = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .filter_map(|block| string_field(block, "tool_use_id"))
            .filter(|id| self.wakeup_calls.remove(id))
            .count();
        if returned == 0 {
            return false;
        }
        // `stop: true` reports `scheduledFor: 0`, and a failed call reports
        // nothing: both clear the wake-up. Losing the hold early is
        // recoverable; a hold that outlives its wake-up is not.
        let scheduled_for = (returned == 1)
            .then(|| frame.pointer("/tool_use_result/scheduledFor"))
            .flatten()
            .and_then(Value::as_i64)
            .filter(|millis| *millis > 0)
            .and_then(|millis| Utc.timestamp_millis_opt(millis).single());
        let changed = self.wakeup_at != scheduled_for;
        self.wakeup_at = scheduled_for;
        changed
    }
}

fn task_kind(task_type: Option<&str>, started_by_monitor: bool) -> WaitTaskKind {
    match task_type {
        Some(COMMAND_TASK_TYPE) if started_by_monitor => WaitTaskKind::Monitor,
        Some(COMMAND_TASK_TYPE) => WaitTaskKind::Command,
        Some(kind) if AGENT_TASK_TYPES.contains(&kind) => WaitTaskKind::Agent,
        // An unknown task type is most likely another kind of agent work.
        _ => WaitTaskKind::Agent,
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_code::protocol::ClaudeStreamParser;

    fn background(
        events: &[HarnessEvent],
    ) -> Option<(Vec<NativeBackgroundTask>, Option<DateTime<Utc>>)> {
        events.iter().rev().find_map(|event| match event {
            HarnessEvent::BackgroundWork { tasks, wakeup_at } => Some((tasks.clone(), *wakeup_at)),
            _ => None,
        })
    }

    fn assistant_text(text: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": text}]},
            "parent_tool_use_id": null
        })
        .to_string()
    }

    fn tool_use(id: &str, name: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": {}}]},
            "parent_tool_use_id": null
        })
        .to_string()
    }

    fn system(subtype: &str, extra: serde_json::Value) -> String {
        let mut frame = serde_json::json!({"type": "system", "subtype": subtype});
        if let (Some(frame), Some(extra)) = (frame.as_object_mut(), extra.as_object()) {
            frame.extend(extra.clone());
        }
        frame.to_string()
    }

    const RESULT: &str =
        r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1}"#;

    const INIT: &str = r#"{"type":"system","subtype":"init","session_id":"s1"}"#;

    /// The CLI's echo of a prompt rein wrote (`--replay-user-messages`).
    fn echo(text: &str) -> String {
        serde_json::json!({
            "type": "user",
            "isReplay": true,
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
            "parent_tool_use_id": null
        })
        .to_string()
    }

    fn completions(events: &[HarnessEvent]) -> (usize, usize) {
        let rein = events
            .iter()
            .filter(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
            .count();
        let provider = events
            .iter()
            .filter(|event| matches!(event, HarnessEvent::ProviderTurnCompleted { .. }))
            .count();
        (rein, provider)
    }

    #[test]
    fn a_prompt_written_during_a_provider_turn_is_not_settled_by_its_result() {
        // The order the CLI really produces (probed against Claude Code): a
        // prompt rein writes while Claude runs its own turn is echoed only
        // after that turn's result.
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(INIT);
        parser.push_line(&echo("start the build"));
        parser.push_line(&assistant_text("started"));
        assert_eq!(completions(&parser.push_line(RESULT)), (1, 0));

        // Claude wakes by itself, and rein writes the person's prompt meanwhile.
        parser.push_line(INIT);
        let events = parser.push_line(&assistant_text("the build finished"));
        assert!(matches!(
            events.first(),
            Some(HarnessEvent::ProviderTurnStarted)
        ));
        parser.note_prompt_sent();
        assert_eq!(
            completions(&parser.push_line(RESULT)),
            (0, 1),
            "the wake's result is the provider's own"
        );

        // Then the prompt is echoed and answered: that result is rein's.
        parser.push_line(INIT);
        parser.push_line(&echo("what now?"));
        let events = parser.push_line(&assistant_text("ship it"));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ProviderTurnStarted))
        );
        assert_eq!(completions(&parser.push_line(RESULT)), (1, 0));
    }

    #[test]
    fn with_echoes_a_turn_with_no_echo_is_the_providers_even_after_a_prompt() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&echo("first"));
        parser.push_line(&assistant_text("one"));
        parser.push_line(RESULT);
        // A prompt is written but Claude starts its own turn before it.
        parser.note_prompt_sent();
        let events = parser.push_line(&assistant_text("woke"));
        assert!(matches!(
            events.first(),
            Some(HarnessEvent::ProviderTurnStarted)
        ));
    }

    #[test]
    fn a_local_command_echo_does_not_start_a_turn_of_reins() {
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(&echo("first"));
        parser.push_line(&assistant_text("one"));
        parser.push_line(RESULT);
        let local = serde_json::json!({
            "type": "user",
            "isReplay": true,
            "message": {"role": "user", "content": "<local-command-stdout>Set model</local-command-stdout>"}
        })
        .to_string();
        parser.push_line(&local);
        let events = parser.push_line(&assistant_text("woke"));
        assert!(matches!(
            events.first(),
            Some(HarnessEvent::ProviderTurnStarted)
        ));
        assert_eq!(completions(&parser.push_line(RESULT)), (0, 1));
    }

    #[test]
    fn output_after_a_prompt_is_that_prompts_turn() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        let events = parser.push_line(&assistant_text("hello"));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ProviderTurnStarted)),
            "{events:?}"
        );
    }

    #[test]
    fn output_after_a_result_with_no_prompt_is_a_provider_turn() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&assistant_text("first"));
        parser.push_line(RESULT);
        let events = parser.push_line(&assistant_text("the build finished"));
        assert!(
            matches!(events.first(), Some(HarnessEvent::ProviderTurnStarted)),
            "the turn opens before its output: {events:?}"
        );
        // A second frame of the same turn does not open another.
        let events = parser.push_line(&assistant_text("more"));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ProviderTurnStarted))
        );
    }

    #[test]
    fn a_subagents_output_never_opens_a_turn() {
        let mut parser = ClaudeStreamParser::new();
        let line = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "child"}]},
            "parent_tool_use_id": "toolu_parent"
        })
        .to_string();
        assert!(parser.push_line(&line).is_empty());
    }

    #[test]
    fn background_tasks_are_tracked_from_start_to_notification() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&tool_use("toolu_mon", "Monitor"));
        let events = parser.push_line(&system(
            "task_started",
            serde_json::json!({"task_id": "m1", "task_type": "local_bash", "tool_use_id": "toolu_mon", "description": "tail log"}),
        ));
        let (tasks, _) = background(&events).expect("roster");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].kind, WaitTaskKind::Monitor);
        assert_eq!(tasks[0].label.as_deref(), Some("tail log"));

        let events = parser.push_line(&system(
            "task_started",
            serde_json::json!({"task_id": "a1", "task_type": "local_agent", "description": "review"}),
        ));
        assert_eq!(background(&events).expect("roster").0.len(), 2);

        let events = parser.push_line(&system(
            "task_notification",
            serde_json::json!({"task_id": "m1", "status": "completed"}),
        ));
        let (tasks, _) = background(&events).expect("roster");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].kind, WaitTaskKind::Agent);
    }

    #[test]
    fn the_command_roster_replaces_commands_and_keeps_agents() {
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(&system(
            "task_started",
            serde_json::json!({"task_id": "a1", "task_type": "local_agent"}),
        ));
        parser.push_line(&system(
            "task_started",
            serde_json::json!({"task_id": "b1", "task_type": "local_bash"}),
        ));
        let events = parser.push_line(&system(
            "background_tasks_changed",
            serde_json::json!({"tasks": [{"task_id": "b2", "task_type": "local_bash", "description": "npm test"}]}),
        ));
        let (tasks, _) = background(&events).expect("roster");
        let ids: Vec<&str> = tasks.iter().map(|task| task.task_id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "b2"]);
        // An unchanged roster reports nothing new.
        let events = parser.push_line(&system(
            "background_tasks_changed",
            serde_json::json!({"tasks": [{"task_id": "b2", "task_type": "local_bash", "description": "npm test"}]}),
        ));
        assert!(background(&events).is_none());
    }

    #[test]
    fn a_schedule_wakeup_is_held_until_its_turn_starts() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&tool_use("toolu_wake", "ScheduleWakeup"));
        // Due now, so the next provider turn is the wake-up.
        let due = Utc::now().timestamp_millis();
        let result = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_wake", "content": "scheduled"}]},
            "tool_use_result": {"scheduledFor": due},
            "parent_tool_use_id": null
        })
        .to_string();
        let events = parser.push_line(&result);
        let (_, wakeup) = background(&events).expect("roster");
        assert!(wakeup.is_some());
        parser.push_line(RESULT);
        let events = parser.push_line(&assistant_text("woke up"));
        assert!(matches!(
            events.first(),
            Some(HarnessEvent::ProviderTurnStarted)
        ));
        let (_, wakeup) = background(&events).expect("the wake-up is spent");
        assert!(wakeup.is_none());
    }

    #[test]
    fn a_stopped_wakeup_clears() {
        let mut tracker = BackgroundTracker::default();
        tracker.note_prompt_echo();
        assert_eq!(tracker.turn(), Some(TurnOwner::Rein));
        tracker.observe_line(&tool_use("toolu_wake", "ScheduleWakeup"));
        let stop = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_wake"}]},
            "tool_use_result": {"scheduledFor": 0}
        })
        .to_string();
        // Nothing was scheduled, so nothing changed.
        assert!(tracker.observe_line(&stop).is_none());
        assert_eq!(tracker.wakeup_at, None);
    }
}
