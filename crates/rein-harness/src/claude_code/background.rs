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
//! - which `CronCreate` jobs (and `/loop`, built on them) the process keeps
//!   (ADR-228). They live only in the CLI process, so the daemon must not end
//!   an idle session that still holds one. rein drives the bare CLI, which has
//!   no Stop hook to report `session_crons`, so the jobs are read from the
//!   calls themselves: a `CronCreate` result adds one, a `CronDelete` result
//!   removes it, and a one-time job is spent once it is due. A `durable`
//!   job is written to `.claude/scheduled_tasks.json` and outlives the
//!   process, so it is not tracked;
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

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use rein_protocol::{NativeSubagentStatus, WaitTaskKind};
use serde_json::Value;

use super::subagents::terminal_status;
use crate::{HarnessEvent, NativeBackgroundTask, NativeCron, NativeWorkflow};

/// Claude Code's task types for background agents and workflows.
const AGENT_TASK_TYPES: &[&str] = &[
    "local_agent",
    "remote_agent",
    "in_process_teammate",
    WORKFLOW_TASK_TYPE,
];

/// Claude Code's task type for a workflow: the coordinator of its own agents.
const WORKFLOW_TASK_TYPE: &str = "local_workflow";

/// Claude Code's task type for a background shell command or a Monitor.
const COMMAND_TASK_TYPE: &str = "local_bash";

/// The most tasks the tracker keeps; a runaway roster cannot grow without
/// bound.
const MAX_TASKS: usize = 64;

/// How early Claude Code may fire a scheduled prompt: a one-time job (or a
/// wake-up) this close to due is spent when Claude starts a turn by itself.
const EARLY_FIRE: chrono::Duration = chrono::Duration::minutes(2);

/// A `CronCreate` call still waiting for its result.
#[derive(Debug)]
struct CronCall {
    /// When the job fires, for a one-time job whose time could be read.
    fires_at: Option<DateTime<Utc>>,
}

/// What the tracker knows about one session's background work.
#[derive(Debug, Default)]
pub(crate) struct BackgroundTracker {
    tasks: BTreeMap<String, NativeBackgroundTask>,
    /// The workflows this process reported, by task id. Ended ones stay (the
    /// oldest ids go first past [`MAX_TASKS`]), so a stop can be confirmed.
    workflows: BTreeMap<String, NativeWorkflow>,
    /// Tool-use ids of `Monitor` calls, so the task they start is a monitor.
    monitor_calls: HashSet<String>,
    /// Tool-use ids of `ScheduleWakeup` calls still waiting for their result.
    wakeup_calls: HashSet<String>,
    wakeup_at: Option<DateTime<Utc>>,
    /// `CronCreate` calls waiting for their result, by tool-use id.
    cron_calls: HashMap<String, CronCall>,
    /// `CronDelete` calls waiting for their result: tool-use id to job id.
    cron_delete_calls: HashMap<String, String>,
    /// Jobs the process keeps, by job id.
    crons: BTreeMap<String, NativeCron>,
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

    /// Records that Claude marked one of rein's prompts done without running
    /// it (ADR-214). Claude Code 2.1.353 echoes such a prompt first, which
    /// opened rein's turn; that turn closes. A turn Claude started by itself
    /// keeps going. A prompt Claude never echoed was still counted as waiting:
    /// it waits no more, or a later Stop would be carried past Claude's own
    /// turn onto the person's next prompt.
    pub(crate) fn prompt_not_run(&mut self, echoed: bool) {
        match self.turn {
            Some(TurnOwner::Rein) => self.turn = None,
            None | Some(TurnOwner::Provider) if !echoed => {
                self.unstarted_prompts = self.unstarted_prompts.saturating_sub(1);
            }
            // The echo already counted the prompt as started.
            None | Some(TurnOwner::Provider) => {}
        }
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
        let mut spent = false;
        if self.wakeup_at.is_some_and(|at| now >= at - EARLY_FIRE) {
            self.wakeup_at = None;
            spent = true;
        }
        // A one-time job that is due is the other likely cause, and Claude
        // deletes it once it fires.
        let jobs = self.crons.len();
        self.crons.retain(|_, cron| {
            cron.fires_at
                .is_none_or(|fires_at| now < fires_at - EARLY_FIRE)
        });
        spent |= self.crons.len() != jobs;
        if spent {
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
    pub(crate) fn observe_line(
        &mut self,
        line: &str,
        owns_command: impl Fn(Option<&str>, &str) -> bool,
    ) -> Option<HarnessEvent> {
        if !self.may_carry_fact(line) {
            return None;
        }
        let frame: Value = serde_json::from_str(line).ok()?;
        let changed = match frame.get("type").and_then(Value::as_str) {
            Some("system") => {
                self.on_system(&frame, |id| owns_command(frame["session_id"].as_str(), id))
            }
            Some("assistant") => {
                self.on_assistant(&frame);
                false
            }
            Some("user") => self.on_user(&frame),
            _ => false,
        };
        changed.then(|| self.snapshot())
    }

    pub(super) fn task_ids(&self) -> impl Iterator<Item = &String> {
        self.tasks.keys()
    }

    pub(super) fn knows_task(&self, id: &str) -> bool {
        self.tasks.contains_key(id) || self.workflows.contains_key(id)
    }

    /// The workflows this process reported, ended ones included.
    pub(crate) fn workflows(&self) -> &BTreeMap<String, NativeWorkflow> {
        &self.workflows
    }

    /// Records a workflow Claude started.
    fn workflow_started(&mut self, workflow: NativeWorkflow) {
        if self.workflows.len() >= MAX_TASKS && !self.workflows.contains_key(&workflow.task_id) {
            let ended = self
                .workflows
                .values()
                .find(|known| known.status.is_terminal())
                .map(|known| known.task_id.clone());
            let Some(ended) = ended else {
                return;
            };
            self.workflows.remove(&ended);
        }
        self.workflows.insert(workflow.task_id.clone(), workflow);
    }

    /// Records how a workflow ended. The first final status stands.
    fn workflow_ended(&mut self, task_id: &str, status: NativeSubagentStatus) {
        if let Some(workflow) = self.workflows.get_mut(task_id)
            && !workflow.status.is_terminal()
        {
            workflow.status = status;
        }
    }

    /// The current roster as an event.
    fn snapshot(&self) -> HarnessEvent {
        HarnessEvent::BackgroundWork {
            tasks: self.tasks.values().cloned().collect(),
            wakeup_at: self.wakeup_at,
            crons: self.crons.values().cloned().collect(),
        }
    }

    /// A cheap check that skips the second JSON parse for ordinary output.
    fn may_carry_fact(&self, line: &str) -> bool {
        line.contains("\"task_started\"")
            || line.contains("\"task_notification\"")
            || (!self.workflows.is_empty() && line.contains("\"task_updated\""))
            || line.contains("\"background_tasks_changed\"")
            || line.contains("\"ScheduleWakeup\"")
            || line.contains("\"Monitor\"")
            || line.contains("\"CronCreate\"")
            || line.contains("\"CronDelete\"")
            || (self.awaits_results() && line.contains("\"tool_result\""))
    }

    /// Whether a call whose result the tracker reads is still open.
    fn awaits_results(&self) -> bool {
        !self.wakeup_calls.is_empty()
            || !self.cron_calls.is_empty()
            || !self.cron_delete_calls.is_empty()
    }

    fn on_system(&mut self, frame: &Value, owns: impl Fn(&str) -> bool) -> bool {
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
                let label = string_field(frame, "description");
                if frame.get("task_type").and_then(Value::as_str) == Some(WORKFLOW_TASK_TYPE) {
                    self.workflow_started(NativeWorkflow {
                        task_id: task_id.clone(),
                        tool_call_id: tool_use_id,
                        label: label.clone(),
                        status: NativeSubagentStatus::Running,
                    });
                }
                let task = NativeBackgroundTask {
                    task_id: task_id.clone(),
                    kind,
                    label,
                };
                self.tasks.insert(task_id, task.clone()) != Some(task)
            }
            Some("task_updated") => {
                let Some(task_id) = string_field(frame, "task_id") else {
                    return false;
                };
                let status = frame
                    .pointer("/patch/status")
                    .and_then(Value::as_str)
                    .and_then(terminal_status);
                let (Some(status), true) = (status, self.workflows.contains_key(&task_id)) else {
                    return false;
                };
                self.workflow_ended(&task_id, status);
                // A stopped workflow brings no result, so nothing is left to
                // wait for. One that finished holds the thread until its
                // notification, which starts the turn that reads the result.
                status == NativeSubagentStatus::Stopped && self.tasks.remove(&task_id).is_some()
            }
            Some("task_notification") => {
                let Some(task_id) = string_field(frame, "task_id") else {
                    return false;
                };
                // The notification is the task's last word; a status rein
                // does not know still means it no longer runs.
                let status = frame
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(terminal_status)
                    .unwrap_or(NativeSubagentStatus::Stopped);
                self.workflow_ended(&task_id, status);
                self.tasks.remove(&task_id).is_some()
            }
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
                    if !owns(&task_id)
                        || entry.get("task_type").and_then(Value::as_str) != Some(COMMAND_TASK_TYPE)
                    {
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
                self.tasks.retain(|id, task| {
                    !owns(id) || !matches!(task.kind, WaitTaskKind::Command | WaitTaskKind::Monitor)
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
                Some("CronCreate") if self.cron_calls.len() < MAX_TASKS => {
                    let input = block.get("input");
                    // A durable job is persisted to `.claude/scheduled_tasks.json`
                    // and does not die with the process: it needs no hold, and
                    // a session that ends does not stop it.
                    if input
                        .and_then(|input| input.get("durable"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    // `recurring` defaults to true in Claude Code.
                    let recurring = input
                        .and_then(|input| input.get("recurring"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let fires_at = (!recurring)
                        .then(|| {
                            input
                                .and_then(|input| input.get("cron"))
                                .and_then(Value::as_str)
                                .and_then(|cron| one_time_fire(cron, Local::now()))
                        })
                        .flatten();
                    self.cron_calls.insert(id, CronCall { fires_at });
                }
                Some("CronDelete") if self.cron_delete_calls.len() < MAX_TASKS => {
                    if let Some(job_id) = block
                        .get("input")
                        .and_then(|input| string_field(input, "id"))
                    {
                        self.cron_delete_calls.insert(id, job_id);
                    }
                }
                _ => {}
            }
        }
    }

    fn on_user(&mut self, frame: &Value) -> bool {
        if !self.awaits_results() {
            return false;
        }
        let Some(blocks) = frame.pointer("/message/content").and_then(Value::as_array) else {
            return false;
        };
        let crons_changed = self.on_cron_results(frame, blocks);
        if self.wakeup_calls.is_empty() {
            return crons_changed;
        }
        let returned = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .filter_map(|block| string_field(block, "tool_use_id"))
            .filter(|id| self.wakeup_calls.remove(id))
            .count();
        if returned == 0 {
            return crons_changed;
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
        changed || crons_changed
    }

    /// Applies the results of `CronCreate` and `CronDelete` calls. Returns
    /// whether the jobs changed.
    ///
    /// A refused call (`is_error`) changes nothing. A created job is keyed by
    /// the id Claude returns (`tool_use_result.id`, else the first id-shaped
    /// word of the text), or by the call's own id when there is none; a
    /// deletion removes the job it names.
    fn on_cron_results(&mut self, frame: &Value, blocks: &[Value]) -> bool {
        let mut changed = false;
        let results: Vec<&Value> = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .collect();
        // A structured result describes the frame's only tool result.
        let structured = (results.len() == 1)
            .then(|| frame.get("tool_use_result"))
            .flatten();
        for block in results {
            let Some(call_id) = string_field(block, "tool_use_id") else {
                continue;
            };
            let refused = block.get("is_error").and_then(Value::as_bool) == Some(true);
            if let Some(call) = self.cron_calls.remove(&call_id) {
                if refused || self.crons.len() >= MAX_TASKS {
                    continue;
                }
                let job_id = structured
                    .and_then(|result| string_field(result, "id"))
                    .or_else(|| job_id_in_text(block))
                    .unwrap_or(call_id);
                self.crons.insert(
                    job_id.clone(),
                    NativeCron {
                        job_id,
                        fires_at: call.fires_at,
                    },
                );
                changed = true;
            } else if let Some(job_id) = self.cron_delete_calls.remove(&call_id)
                && !refused
            {
                changed |= self.crons.remove(&job_id).is_some();
            }
        }
        changed
    }
}

/// The job id in a `CronCreate` result's text ("Scheduled recurring job
/// 3f9a2c1d (every 15 minutes)…"): the word after "job" or "task".
fn job_id_in_text(block: &Value) -> Option<String> {
    let text = match block.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        if !matches!(word, "job" | "task") {
            continue;
        }
        let id = words
            .next()?
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        if !id.is_empty() && id.chars().any(|c| c.is_ascii_digit()) {
            return Some(id.to_owned());
        }
    }
    None
}

/// When a one-time cron (`M H DoM Mon *`, the CLI's local time) next fires
/// after `now`. `None` when the expression is not one fixed time.
fn one_time_fire(cron: &str, now: DateTime<Local>) -> Option<DateTime<Utc>> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hour, day, month, _] = fields.as_slice() else {
        return None;
    };
    let minute: u32 = minute.parse().ok()?;
    let hour: u32 = hour.parse().ok()?;
    let day: u32 = day.parse().ok()?;
    let month: u32 = month.parse().ok()?;
    [now.year(), now.year() + 1].into_iter().find_map(|year| {
        let at = Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .earliest()?;
        (at > now).then(|| at.with_timezone(&Utc))
    })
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
    use chrono::Timelike;

    fn background(
        events: &[HarnessEvent],
    ) -> Option<(Vec<NativeBackgroundTask>, Option<DateTime<Utc>>)> {
        events.iter().rev().find_map(|event| match event {
            HarnessEvent::BackgroundWork {
                tasks, wakeup_at, ..
            } => Some((tasks.clone(), *wakeup_at)),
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

    fn crons(events: &[HarnessEvent]) -> Option<Vec<NativeCron>> {
        events.iter().rev().find_map(|event| match event {
            HarnessEvent::BackgroundWork { crons, .. } => Some(crons.clone()),
            _ => None,
        })
    }

    fn tool_call(id: &str, name: &str, input: serde_json::Value) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": input}]},
            "parent_tool_use_id": null
        })
        .to_string()
    }

    fn tool_result(id: &str, text: &str, is_error: bool, structured: serde_json::Value) -> String {
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": text, "is_error": is_error}
            ]},
            "parent_tool_use_id": null,
            "tool_use_result": structured
        })
        .to_string()
    }

    #[test]
    fn a_cron_job_is_held_from_its_result_until_it_is_deleted() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&echo("/loop 15m check the deploy"));
        parser.push_line(&tool_call(
            "toolu_c1",
            "CronCreate",
            serde_json::json!({"cron": "*/15 * * * *", "prompt": "check the deploy", "recurring": true}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_c1",
            "Scheduled recurring job 3f9a2c1d (every 15 minutes).",
            false,
            serde_json::json!({"id": "3f9a2c1d", "humanSchedule": "every 15 minutes", "recurring": true}),
        ));
        let jobs = crons(&events).expect("the job is reported");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_id, "3f9a2c1d");
        assert_eq!(jobs[0].fires_at, None, "a recurring job has no last fire");
        // The turn's result does not end the job: it lives in the process.
        parser.push_line(RESULT);

        parser.note_prompt_sent();
        parser.push_line(&echo("stop the loop"));
        parser.push_line(&tool_call(
            "toolu_d1",
            "CronDelete",
            serde_json::json!({"id": "3f9a2c1d"}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_d1",
            "Cancelled job 3f9a2c1d.",
            false,
            serde_json::json!({"id": "3f9a2c1d"}),
        ));
        assert_eq!(crons(&events), Some(Vec::new()), "the deletion releases it");
    }

    #[test]
    fn a_durable_cron_job_is_not_held() {
        // `durable: true` persists the job to `.claude/scheduled_tasks.json`:
        // it outlives the process, so it neither holds the session nor is
        // reported as stopped when the session ends.
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&echo("remind me every morning"));
        parser.push_line(&tool_call(
            "toolu_c1",
            "CronCreate",
            serde_json::json!({"cron": "0 9 * * *", "prompt": "standup", "durable": true}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_c1",
            "Scheduled recurring job 7a7a7a7a (every day at 9am). Persisted to .claude/scheduled_tasks.json.",
            false,
            serde_json::json!({"id": "7a7a7a7a", "recurring": true, "durable": true}),
        ));
        assert!(crons(&events).unwrap_or_default().is_empty());

        parser.push_line(&tool_call(
            "toolu_c2",
            "CronCreate",
            serde_json::json!({"cron": "*/5 * * * *", "prompt": "check", "durable": false}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_c2",
            "Scheduled recurring job 5b5b5b5b (every 5 minutes).",
            false,
            serde_json::json!({"id": "5b5b5b5b", "recurring": true}),
        ));
        let jobs = crons(&events).expect("the session-only job is reported");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_id, "5b5b5b5b");
    }

    #[test]
    fn a_refused_cron_call_holds_nothing_and_a_text_result_still_names_the_job() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&echo("schedule it"));
        parser.push_line(&tool_call(
            "toolu_bad",
            "CronCreate",
            serde_json::json!({"cron": "61 * * * *", "prompt": "x"}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_bad",
            "Invalid cron expression '61 * * * *'.",
            true,
            serde_json::Value::Null,
        ));
        assert_eq!(crons(&events), None, "nothing changed");

        // A CLI that returns only text: the id is read from it.
        parser.push_line(&tool_call(
            "toolu_c2",
            "CronCreate",
            serde_json::json!({"cron": "0 9 * * 1-5", "prompt": "standup"}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_c2",
            "Scheduled recurring job a1b2c3d4 (weekdays at 9:00).",
            false,
            serde_json::Value::Null,
        ));
        assert_eq!(crons(&events).expect("held")[0].job_id, "a1b2c3d4");
        parser.push_line(&tool_call(
            "toolu_d2",
            "CronDelete",
            serde_json::json!({"id": "a1b2c3d4"}),
        ));
        // A refused deletion keeps the job.
        let events = parser.push_line(&tool_result(
            "toolu_d2",
            "No scheduled job with id a1b2c3d4",
            true,
            serde_json::Value::Null,
        ));
        assert_eq!(crons(&events), None);
    }

    #[test]
    fn a_one_time_job_is_spent_when_claude_starts_its_turn() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(&echo("remind me in a minute"));
        // A one-time job a minute from now, in the CLI's local time.
        let at = Local::now() + chrono::Duration::minutes(1);
        let cron = format!(
            "{} {} {} {} *",
            at.minute(),
            at.hour(),
            at.day(),
            at.month()
        );
        parser.push_line(&tool_call(
            "toolu_o1",
            "CronCreate",
            serde_json::json!({"cron": cron, "prompt": "remind", "recurring": false}),
        ));
        let events = parser.push_line(&tool_result(
            "toolu_o1",
            "Scheduled one-shot task 77aa11bb.",
            false,
            serde_json::json!({"id": "77aa11bb", "recurring": false}),
        ));
        let jobs = crons(&events).expect("held");
        assert!(
            jobs[0].fires_at.is_some(),
            "its fire time is known: {jobs:?}"
        );
        parser.push_line(RESULT);

        // Claude fires it by itself: the job deletes itself, and the hold ends.
        let events = parser.push_line(&assistant_text("here is your reminder"));
        assert!(matches!(
            events.first(),
            Some(HarnessEvent::ProviderTurnStarted)
        ));
        assert_eq!(crons(&events), Some(Vec::new()));
    }

    #[test]
    fn a_one_time_cron_reads_its_next_fire_time() {
        let now = Local.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap();
        let later = one_time_fire("30 14 19 12 *", now).expect("today");
        assert_eq!(
            later,
            Local
                .with_ymd_and_hms(2026, 12, 19, 14, 30, 0)
                .unwrap()
                .with_timezone(&Utc)
        );
        // A time already past this year is next year's.
        let next_year = one_time_fire("0 9 1 1 *", now).expect("next year");
        assert_eq!(next_year.with_timezone(&Local).year(), 2027);
        // Anything that is not one fixed time is not a one-time fire.
        assert_eq!(one_time_fire("*/5 * * * *", now), None);
        assert_eq!(one_time_fire("0 9 * * 1-5", now), None);
        assert_eq!(one_time_fire("garbage", now), None);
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

    /// A workflow is known by its own task type, and its end is remembered so
    /// a stop can be confirmed.
    #[test]
    fn workflows_are_told_apart_from_agents_and_remember_how_they_ended() {
        let mut parser = ClaudeStreamParser::new();
        for (id, kind) in [
            ("a1", "local_agent"),
            ("w1", "local_workflow"),
            ("w2", "local_workflow"),
        ] {
            parser.push_line(&system(
                "task_started",
                serde_json::json!({"task_id": id, "task_type": kind, "tool_use_id": format!("toolu_{id}"), "description": id}),
            ));
        }
        let ids: Vec<&str> = parser.workflows().keys().map(String::as_str).collect();
        assert_eq!(ids, vec!["w1", "w2"]);
        assert_eq!(
            parser.workflows()["w1"].tool_call_id.as_deref(),
            Some("toolu_w1")
        );

        // Killed: it stops holding the thread at once.
        let events = parser.push_line(&system(
            "task_updated",
            serde_json::json!({"task_id": "w1", "patch": {"status": "killed"}}),
        ));
        let (tasks, _) = background(&events).expect("roster");
        assert!(tasks.iter().all(|task| task.task_id != "w1"));
        assert_eq!(
            parser.workflows()["w1"].status,
            NativeSubagentStatus::Stopped
        );

        // Completed: it holds the thread until its notification.
        let events = parser.push_line(&system(
            "task_updated",
            serde_json::json!({"task_id": "w2", "patch": {"status": "completed"}}),
        ));
        assert!(background(&events).is_none());
        assert_eq!(
            parser.workflows()["w2"].status,
            NativeSubagentStatus::Completed
        );
        let events = parser.push_line(&system(
            "task_notification",
            serde_json::json!({"task_id": "w2", "status": "completed"}),
        ));
        let (tasks, _) = background(&events).expect("roster");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task_id, "a1");
    }

    #[test]
    fn remembered_workflows_are_bounded_and_ended_ones_go_first() {
        let mut tracker = BackgroundTracker::default();
        let workflow = |id: usize| NativeWorkflow {
            task_id: format!("w{id:03}"),
            tool_call_id: None,
            label: None,
            status: NativeSubagentStatus::Running,
        };
        for id in 0..MAX_TASKS {
            tracker.workflow_started(workflow(id));
        }
        tracker.workflow_started(workflow(MAX_TASKS));
        assert!(!tracker.workflows().contains_key("w064"), "none has ended");
        tracker.workflow_ended("w005", NativeSubagentStatus::Completed);
        tracker.workflow_started(workflow(MAX_TASKS));
        assert_eq!(tracker.workflows().len(), MAX_TASKS);
        assert!(!tracker.workflows().contains_key("w005"));
        assert!(tracker.workflows().contains_key("w064"));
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
        tracker.observe_line(&tool_use("toolu_wake", "ScheduleWakeup"), |_, _| true);
        let stop = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_wake"}]},
            "tool_use_result": {"scheduledFor": 0}
        })
        .to_string();
        // Nothing was scheduled, so nothing changed.
        assert!(tracker.observe_line(&stop, |_, _| true).is_none());
        assert_eq!(tracker.wakeup_at, None);
    }
}
