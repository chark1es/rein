//! `threads_read`: another thread's messages, or its turns with the commands
//! each one ran.

use std::collections::{HashSet, VecDeque};

use chrono::{DateTime, Utc};
use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{
    Event, HarnessKind, Item, MessageRole, SubagentId, ThreadId, ToolCall, TurnId, TurnStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AgentToolsProvider, HistoryRange, structured};
use super::{manager_error, parse_args, parse_thread_id};
use crate::compaction::mask::{mask_all, mask_head, mask_tail};
use crate::mcp_server::Redactor;
use crate::rewind::TurnCuts;

/// The most entries one page of messages holds.
pub(super) const MAX_ENTRIES: usize = 20;
/// Turns one `runs` answer covers, by default and at most.
const DEFAULT_RUNS: usize = 3;
const MAX_RUNS: usize = 5;
/// Events and bytes read from the journal at a time, and the most reads one
/// answer makes. Past that the answer says it is incomplete.
const PAGE: (usize, usize) = (2_000, 1024 * 1024);
const MAX_PAGES: usize = 48;
/// Commands kept per turn while reading; older ones are only counted.
const KEPT_COMMANDS: usize = 200;
/// Bytes of commands one answer carries, newest first. The answer travels as
/// text and as structured content, and both must fit the hub's output cap.
const COMMANDS_BUDGET: usize = 16 * 1024;
const PROMPT_BYTES: usize = 800;
const REPLY_BYTES: usize = 1_200;
const COMMAND_BYTES: usize = 400;
const OUTPUT_BYTES: usize = 500;
/// Turns and subagents listed when a tail reaches further back than asked (a
/// card still waiting is never cut off).
const LISTED_RUNS: usize = 10;
const LISTED_SUBAGENTS: usize = 10;
/// The newest turns looked at before the whole thread is searched for one.
const LOOKUP_RUNS: usize = 5;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    #[default]
    Messages,
    Runs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    thread_id: String,
    #[serde(default)]
    view: View,
    start: Option<usize>,
    count: Option<usize>,
    offset: Option<usize>,
    before_seq: Option<u64>,
}

/// A turn, folded from the thread's events.
struct Run {
    turn_id: TurnId,
    harness: Option<HarnessKind>,
    started_at: Option<DateTime<Utc>>,
    status: Option<TurnStatus>,
    /// The person's messages in the turn: item id and text.
    prompts: Vec<(String, String)>,
    reply: String,
    commands: VecDeque<ToolCall>,
    commands_dropped: usize,
    other_tools: usize,
    last_tool: Option<String>,
    subagents: Vec<(SubagentId, Value)>,
    files_changed: Option<usize>,
    error: Option<String>,
}

/// Folds a thread's events into its turns, oldest first.
#[derive(Default)]
pub(super) struct Runs {
    runs: Vec<Run>,
    /// Older turns the journal still holds end before this sequence.
    earlier: Option<u64>,
    /// Whether every event of these turns was read.
    complete: bool,
    /// Turns a rewind removed. A row that still names one, such as a
    /// delegated run that ended after the edit, never brings it back.
    removed: HashSet<TurnId>,
    /// The person's messages after the last event read into `runs`: item id
    /// and turn. They tell a rewind of a newer turn from one of an older turn.
    later: Vec<(String, TurnId)>,
}

impl Runs {
    fn turn(&mut self, turn_id: &TurnId) -> &mut Run {
        // Newest first: an event nearly always belongs to the last turn.
        let index = match self.runs.iter().rposition(|run| &run.turn_id == turn_id) {
            Some(index) => index,
            None => {
                self.runs.push(Run {
                    turn_id: turn_id.clone(),
                    harness: None,
                    started_at: None,
                    status: None,
                    prompts: Vec::new(),
                    reply: String::new(),
                    commands: VecDeque::new(),
                    commands_dropped: 0,
                    other_tools: 0,
                    last_tool: None,
                    subagents: Vec::new(),
                    files_changed: None,
                    error: None,
                });
                self.runs.len() - 1
            }
        };
        &mut self.runs[index]
    }

    fn apply(&mut self, event: Event) {
        if turn_of(&event).is_some_and(|turn_id| self.removed.contains(turn_id)) {
            return;
        }
        match event {
            Event::TurnStarted {
                turn_id,
                started_at,
                harness,
                ..
            } => {
                let run = self.turn(&turn_id);
                run.started_at.get_or_insert(started_at);
                run.harness = harness.or(run.harness);
                run.status = None;
            }
            Event::ItemCompleted { turn_id, item, .. } => match item {
                Item::Message {
                    item_id,
                    role: MessageRole::User,
                    text,
                    ..
                } => self.turn(&turn_id).prompts.push((item_id, text)),
                Item::Message {
                    role: MessageRole::Assistant,
                    text,
                    ..
                } => self.turn(&turn_id).reply = text,
                Item::Message { .. } => {}
                Item::ToolCall { tool_call, .. } => self.turn(&turn_id).tool(tool_call),
                Item::Delegated {
                    subagent_id,
                    thread_id,
                    task,
                    harness,
                    host,
                    state,
                    ..
                } => {
                    let row = json!({
                        "subagent_id": subagent_id,
                        "thread_id": thread_id,
                        "machine": host,
                        "harness": harness,
                        "state": state,
                        "task": task,
                    });
                    let subagents = &mut self.turn(&turn_id).subagents;
                    match subagents.iter_mut().find(|(id, _)| id == &subagent_id) {
                        Some((_, known)) => *known = row,
                        None => subagents.push((subagent_id, row)),
                    }
                }
            },
            Event::ToolCall {
                turn_id, tool_call, ..
            } => self.turn(&turn_id).tool(tool_call),
            Event::TurnCompleted {
                turn_id,
                status,
                changes,
                ..
            } => {
                let run = self.turn(&turn_id);
                run.status = Some(status);
                run.files_changed = changes.map(|changes| changes.files.len());
            }
            Event::ThreadRewound { before_item_id, .. } => self.rewind(&before_item_id),
            Event::Error { message, .. } => {
                if let Some(run) = self.runs.last_mut() {
                    run.error = Some(message);
                }
            }
            _ => {}
        }
    }

    /// Reads an event after the ones these turns were folded from. It adds
    /// nothing to them; a rewind can still remove them.
    fn apply_later(&mut self, event: Event) {
        match event {
            Event::ItemCompleted {
                turn_id,
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        ..
                    },
                ..
            } => self.later.push((item_id, turn_id)),
            Event::ThreadRewound { before_item_id, .. } => self.rewind(&before_item_id),
            _ => {}
        }
    }

    /// The edited prompt's turn and everything after it left the thread.
    fn rewind(&mut self, before_item_id: &str) {
        let later = self
            .later
            .iter()
            .position(|(item_id, _)| item_id == before_item_id);
        let later_turn = later.map(|index| &self.later[index].1);
        let cut = self.runs.iter().position(|run| {
            Some(&run.turn_id) == later_turn
                || run
                    .prompts
                    .iter()
                    .any(|(item_id, _)| item_id == before_item_id)
        });
        let cut = match (cut, later) {
            (Some(cut), _) => cut,
            // Only turns after these left.
            (None, Some(index)) => {
                self.later.truncate(index);
                return;
            }
            // The prompt is older than every turn read, so they all left.
            (None, None) if self.earlier.is_some() => 0,
            // The thread was read from its start and never held the prompt.
            (None, None) => return,
        };
        self.removed
            .extend(self.runs.drain(cut..).map(|run| run.turn_id));
        let runs = &self.runs;
        self.later
            .retain(|(_, turn_id)| runs.iter().any(|run| &run.turn_id == turn_id));
    }

    /// One turn's outcome and last reply, for a wait that named it.
    pub(super) fn outcome(
        &self,
        turn_id: &TurnId,
        reply_bytes: usize,
        redactor: &Redactor,
    ) -> Option<Value> {
        let run = self.runs.iter().rfind(|run| &run.turn_id == turn_id)?;
        Some(json!({
            "turn_id": run.turn_id,
            "status": run.status,
            "reply": mask_tail(&run.reply, Some(redactor), reply_bytes),
            "error": run.error.as_deref().map(|error| mask_head(error, Some(redactor), 500)),
        }))
    }

    /// The turns, oldest first, with as many of the newest commands as fit.
    fn answer(&self, redactor: &Redactor) -> Value {
        let mut budget = COMMANDS_BUDGET;
        let mut rows: Vec<Value> = self
            .runs
            .iter()
            .rev()
            .take(LISTED_RUNS)
            .map(|run| run.row(&mut budget, redactor))
            .collect();
        rows.reverse();
        let mut answer = json!({"runs": rows, "complete": self.complete});
        let omitted = self.runs.len().saturating_sub(LISTED_RUNS);
        if omitted > 0 {
            answer["runs_omitted"] = json!(omitted);
        }
        if let Some(before) = self.earlier {
            answer["earlier"] = json!({"view": "runs", "before_seq": before});
        }
        answer
    }
}

/// What a thread's journal holds about one turn.
#[derive(Debug, PartialEq)]
pub(super) enum TurnRecord {
    /// Its outcome so far, as [`Runs::outcome`] gives it.
    Found(Value),
    /// An edit of an earlier message, or of its own, removed it.
    Removed,
    /// The thread never had it.
    Unknown,
}

impl TurnRecord {
    /// Why a wait for the turn has nothing to wait for.
    pub(super) fn missing(&self) -> Option<&'static str> {
        match self {
            Self::Found(_) => None,
            Self::Removed => Some("removed_turn"),
            Self::Unknown => Some("unknown_turn"),
        }
    }
}

/// Looks for one turn among all of a thread's events, read in order.
struct TurnLookup<'a> {
    target: &'a TurnId,
    /// Holds the target only.
    runs: Runs,
    cuts: TurnCuts,
    seen: HashSet<TurnId>,
    /// The turn that appeared last: an error names no turn and is its own.
    newest: Option<TurnId>,
}

impl<'a> TurnLookup<'a> {
    fn new(target: &'a TurnId) -> Self {
        Self {
            target,
            runs: Runs::default(),
            cuts: TurnCuts::default(),
            seen: HashSet::new(),
            newest: None,
        }
    }

    fn note(&mut self, turn_id: &TurnId) {
        if !self.seen.contains(turn_id) {
            self.seen.insert(turn_id.clone());
            self.newest = Some(turn_id.clone());
        }
    }

    fn apply(&mut self, event: Event) {
        self.cuts.apply(&event);
        let ours = match turn_of(&event) {
            Some(turn_id) => {
                self.note(turn_id);
                turn_id == self.target
            }
            None => {
                matches!(event, Event::Error { .. }) && self.newest.as_ref() == Some(self.target)
            }
        };
        if ours {
            self.runs.apply(event);
        }
    }

    /// A single ordered read for an older turn. Other turns need only
    /// their first appearance (for errors) and user item ids (for cuts).
    /// Keep the same fold for the requested turn, errors and rewinds.
    async fn stored(
        mut self,
        reader: &sqlx::SqlitePool,
        id: &ThreadId,
        reply_bytes: usize,
        redactor: &Redactor,
    ) -> Result<TurnRecord, crate::journal::JournalError> {
        use futures::TryStreamExt;
        type Marker = (String, Option<String>, Option<String>, Option<String>);
        let mut rows = sqlx::query_as::<_, Marker>(
            "SELECT json_extract(event_json, '$.type'), json_extract(event_json, '$.turn_id'),
                    CASE WHEN json_extract(event_json, '$.item.kind') = 'message'
                           AND json_extract(event_json, '$.item.role') = 'user'
                         THEN json_extract(event_json, '$.item.item_id') END,
                    CASE WHEN json_extract(event_json, '$.turn_id') = ?
                           OR json_extract(event_json, '$.type') IN ('thread_rewound','error')
                         THEN event_json END
               FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_thread_seq
              WHERE thread_id = ? AND json_extract(event_json, '$.type') IN
                    ('turn_started','turn_completed','item_completed','tool_call','thread_rewound','error')
              ORDER BY seq"
        ).bind(self.target.as_str()).bind(id.as_str()).fetch(reader);
        while let Some((kind, turn, prompt, body)) = rows.try_next().await? {
            if let Some(json) = body {
                self.apply(serde_json::from_str(&json)?);
            } else if let Some(turn) = turn {
                let turn = TurnId::new(turn);
                self.note(&turn);
                if kind == "turn_started" || kind == "item_completed" {
                    self.cuts.turn(&turn);
                    if let Some(item) = prompt {
                        self.cuts.prompt(&item, &turn);
                    }
                }
            }
        }
        Ok(self.finish(reply_bytes, redactor))
    }

    fn finish(self, reply_bytes: usize, redactor: &Redactor) -> TurnRecord {
        if self.cuts.into_removed().contains(self.target) {
            return TurnRecord::Removed;
        }
        self.runs
            .outcome(self.target, reply_bytes, redactor)
            .map_or(TurnRecord::Unknown, TurnRecord::Found)
    }
}

impl Run {
    /// Keeps the latest state of a call: it is journaled as it runs and again
    /// when it ends.
    fn tool(&mut self, call: ToolCall) {
        if !is_command(&call) {
            if self.last_tool.as_deref() != Some(call.tool_call_id.as_str()) {
                self.other_tools += 1;
                self.last_tool = Some(call.tool_call_id);
            }
            return;
        }
        if let Some(known) = self
            .commands
            .iter_mut()
            .rfind(|known| known.tool_call_id == call.tool_call_id)
        {
            *known = call;
            return;
        }
        self.commands.push_back(call);
        if self.commands.len() > KEPT_COMMANDS {
            self.commands.pop_front();
            self.commands_dropped += 1;
        }
    }

    fn row(&self, budget: &mut usize, redactor: &Redactor) -> Value {
        let mut commands = Vec::new();
        for call in self.commands.iter().rev() {
            let row = command_row(call, redactor);
            let size = row.to_string().len();
            if size > *budget {
                *budget = 0;
                break;
            }
            *budget -= size;
            commands.push(row);
        }
        commands.reverse();
        let omitted = self.commands_dropped + self.commands.len() - commands.len();
        let mut row = json!({
            "turn_id": self.turn_id,
            "harness": self.harness,
            "started_at": self.started_at,
            "status": self.status,
            "prompt": self
                .prompts
                .first()
                .map(|(_, text)| mask_head(text, Some(redactor), PROMPT_BYTES)),
            "commands": commands,
            "other_tool_calls": self.other_tools,
            "reply": mask_tail(&self.reply, Some(redactor), REPLY_BYTES),
        });
        if omitted > 0 {
            row["commands_omitted"] = json!(omitted);
        }
        if self.prompts.len() > 1 {
            row["later_messages"] = json!(self.prompts.len() - 1);
        }
        if let Some(files) = self.files_changed {
            row["files_changed"] = json!(files);
        }
        if let Some(error) = &self.error {
            row["error"] = json!(mask_head(error, Some(redactor), 500));
        }
        if !self.subagents.is_empty() {
            let rows: Vec<Value> = self
                .subagents
                .iter()
                .rev()
                .take(LISTED_SUBAGENTS)
                .map(|(_, subagent)| {
                    let mut subagent = subagent.clone();
                    let task = subagent["task"].as_str().unwrap_or_default();
                    subagent["task"] = json!(mask_head(task, Some(redactor), 200));
                    subagent
                })
                .collect();
            row["subagents"] = json!(rows);
        }
        row
    }
}

/// The turn an event folded by [`Runs::apply`] belongs to.
fn turn_of(event: &Event) -> Option<&TurnId> {
    match event {
        Event::TurnStarted { turn_id, .. }
        | Event::ItemCompleted { turn_id, .. }
        | Event::ToolCall { turn_id, .. }
        | Event::TurnCompleted { turn_id, .. } => Some(turn_id),
        _ => None,
    }
}

/// The adapter's own hint, else the standard names (as a handoff tells them).
fn is_command(call: &ToolCall) -> bool {
    call.is_command.unwrap_or_else(|| {
        matches!(
            call.name.to_ascii_lowercase().as_str(),
            "bash" | "command" | "shell" | "exec_command" | "terminal"
        )
    })
}

fn command_text(call: &ToolCall) -> String {
    let input = call
        .input
        .as_ref()
        .and_then(|input| input.get("command").or_else(|| input.get("cmd")));
    match input {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(words)) => words
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => call.summary.clone(),
    }
}

fn command_row(call: &ToolCall, redactor: &Redactor) -> Value {
    json!({
        "command": mask_head(&command_text(call), Some(redactor), COMMAND_BYTES),
        "status": call.status,
        "started_at": call.started_at,
        "completed_at": call.completed_at,
        "output_tail": call
            .output
            .as_deref()
            .map(|output| mask_tail(output, Some(redactor), OUTPUT_BYTES)),
    })
}

/// The first entry of the page a call asks for: the newest page when it names
/// no start.
fn first_entry(start: Option<usize>, count: usize, total: usize) -> usize {
    start.unwrap_or_else(|| total.saturating_sub(count) + 1)
}

impl AgentToolsProvider {
    pub(super) async fn threads_read(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: ReadArgs = parse_args(args)?;
        let thread_id = parse_thread_id(&args.thread_id)?;
        // A session may always read its own thread.
        if &thread_id != caller {
            self.authorized_target(scope, &thread_id).await?;
        }
        let mut answer = match args.view {
            View::Messages => {
                if args.before_seq.is_some() {
                    return Err(ToolError::invalid("before_seq is for view runs"));
                }
                self.message_page(&thread_id, &args).await?
            }
            View::Runs => {
                if args.start.is_some() || args.offset.is_some() {
                    return Err(ToolError::invalid("start and offset are for view messages"));
                }
                let count = args.count.unwrap_or(DEFAULT_RUNS);
                if !(1..=MAX_RUNS).contains(&count) {
                    return Err(ToolError::invalid(format!(
                        "count must be 1 to {MAX_RUNS} for view runs"
                    )));
                }
                self.recent_runs(&thread_id, args.before_seq, count)
                    .await?
                    .answer(&self.redactor)
            }
        };
        answer["thread"] = self.brief(&self.summary_of(&thread_id).await?);
        Ok(structured(answer.to_string(), answer))
    }

    async fn message_page(
        &self,
        thread_id: &ThreadId,
        args: &ReadArgs,
    ) -> Result<Value, ToolError> {
        let count = args.count.unwrap_or(10);
        if args.start == Some(0) || !(1..=MAX_ENTRIES).contains(&count) {
            return Err(ToolError::invalid(format!(
                "start is one-based and count must be 1 to {MAX_ENTRIES}"
            )));
        }
        let mut history = self
            .manager
            .readable_history(thread_id)
            .await
            .map_err(manager_error)?;
        let start = first_entry(args.start, count, history.len());
        // Masked whole before the page cuts it, so no part of a credential
        // can straddle an offset.
        for entry in history.iter_mut().skip(start - 1).take(count) {
            entry.text = mask_all(&entry.text, Some(&*self.redactor));
        }
        let range = HistoryRange {
            start: Some(start),
            count: Some(count),
            offset: args.offset,
            entries: None,
        };
        let mut page = range.page(&history, &self.redactor);
        if start > 1 {
            let earlier = start.saturating_sub(count).max(1);
            page["earlier"] = json!({"start": earlier, "count": start - earlier});
        }
        Ok(page)
    }

    /// The newest `count` turns of a thread before `before`, without those an
    /// edit has removed since. A cursor from before the edit can land among
    /// removed turns: the answer then holds fewer turns, or none, and its
    /// `earlier` still leads to the ones that stand.
    pub(super) async fn recent_runs(
        &self,
        thread_id: &ThreadId,
        before: Option<u64>,
        count: usize,
    ) -> Result<Runs, ToolError> {
        let mut runs = Runs::default();
        let mut since = 0;
        // Only the first read finds where the tail starts; the rest follow it.
        let mut tail = Some(u32::try_from(count).unwrap_or(u32::MAX));
        for _ in 0..MAX_PAGES {
            let first = tail.is_some();
            let page = self
                .manager
                .get_thread_window(thread_id, since, before, tail.take(), Some(PAGE), true)
                .await
                .map_err(manager_error)?;
            if first {
                runs.earlier = page.earlier;
            }
            for event in page.events {
                runs.apply(event.event);
            }
            let advanced = page.next_seq > since;
            since = since.max(page.next_seq);
            if !page.more {
                runs.complete = true;
                break;
            }
            if !advanced {
                break;
            }
        }
        // A read that stopped short of the journal's end has not seen the
        // rewinds after it, and one of them may have removed these turns.
        if before.is_some() || !runs.complete {
            self.apply_later_rewinds(thread_id, since, &mut runs)
                .await?;
        }
        if runs.earlier.is_some() || runs.runs.iter().any(|run| run.started_at.is_none()) {
            let removed = self
                .manager
                .removed_agent_turns(thread_id)
                .await
                .map_err(manager_error)?;
            runs.runs.retain(|run| !removed.contains(&run.turn_id));
            runs.removed.extend(removed);
        }
        Ok(runs)
    }

    /// What the thread holds about `turn_id`, however old the turn is.
    ///
    /// The newest turns answer most calls. Any other id is looked for from the
    /// thread's start to its end, and this fails rather than call a turn
    /// unknown that it could not look for.
    pub(super) async fn find_turn(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        reply_bytes: usize,
    ) -> Result<TurnRecord, ToolError> {
        let recent = self.recent_runs(thread_id, None, LOOKUP_RUNS).await?;
        // Without its start, all that was read may be a late row of a turn
        // that an edit below these turns removed.
        let whole = recent.complete
            && recent
                .runs
                .iter()
                .any(|run| &run.turn_id == turn_id && run.started_at.is_some());
        if whole && let Some(run) = recent.outcome(turn_id, reply_bytes, &self.redactor) {
            return Ok(TurnRecord::Found(run));
        }
        let journal = self
            .manager
            .turn_journal(thread_id)
            .await
            .map_err(manager_error)?;
        if let Some(reader) = journal.recovery_reader() {
            match TurnLookup::new(turn_id)
                .stored(reader, thread_id, reply_bytes, &self.redactor)
                .await
            {
                Ok(result) => return Ok(result),
                Err(error) if error.is_damaged_row() => {}
                Err(error) => {
                    return Err(ToolError::tool(format!("Could not read the turn: {error}")));
                }
            }
        }
        let mut lookup = TurnLookup::new(turn_id);
        let mut since = 0;
        loop {
            let page = self
                .manager
                .get_thread_window(thread_id, since, None, None, Some(PAGE), true)
                .await
                .map_err(manager_error)?;
            for event in page.events {
                lookup.apply(event.event);
            }
            if !page.more {
                return Ok(lookup.finish(reply_bytes, &self.redactor));
            }
            if page.next_seq <= since {
                return Err(ToolError::tool("Could not search the thread for that turn"));
            }
            since = page.next_seq;
        }
    }

    /// Removes from `runs` the turns a rewind after `since` cut. This reads to
    /// the journal's end however long that is, and fails rather than answer
    /// with turns it could not check.
    async fn apply_later_rewinds(
        &self,
        thread_id: &ThreadId,
        mut since: u64,
        runs: &mut Runs,
    ) -> Result<(), ToolError> {
        // With no turn left there is nothing more to remove.
        while !runs.runs.is_empty() {
            let page = self
                .manager
                .get_thread_window(thread_id, since, None, None, Some(PAGE), true)
                .await
                .map_err(manager_error)?;
            for event in page.events {
                runs.apply_later(event.event);
            }
            if !page.more {
                break;
            }
            if page.next_seq <= since {
                return Err(ToolError::tool(
                    "Could not check these turns against later edits",
                ));
            }
            since = page.next_seq;
        }
        Ok(())
    }
}

#[cfg(test)]
mod rewind_tests;

#[cfg(test)]
mod tests {
    use rein_protocol::{ToolCallStatus, Usage};

    use super::*;

    fn thread() -> ThreadId {
        ThreadId::new("th_other")
    }

    fn started(turn: &str) -> Event {
        Event::TurnStarted {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            started_at: Utc::now(),
            harness: Some(HarnessKind::Codex),
        }
    }

    fn message(turn: &str, item: &str, role: MessageRole, text: &str) -> Event {
        Event::ItemCompleted {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            item: Item::Message {
                item_id: item.into(),
                role,
                text: text.into(),
                attachments: Vec::new(),
            },
            at: None,
        }
    }

    fn command(turn: &str, id: &str, status: ToolCallStatus, output: Option<&str>) -> Event {
        Event::ToolCall {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            tool_call: ToolCall {
                tool_call_id: id.into(),
                name: "Bash".into(),
                status,
                summary: "run the tests".into(),
                input: Some(json!({"command": "cargo test"})),
                is_command: Some(true),
                output: output.map(str::to_owned),
                started_at: Utc::now(),
                completed_at: None,
                stats: None,
                mcp_app: None,
            },
        }
    }

    fn completed(turn: &str, status: TurnStatus) -> Event {
        Event::TurnCompleted {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            usage: Usage::default(),
            status,
            changes: None,
            goal_continues: false,
        }
    }

    fn fold(events: Vec<Event>) -> Runs {
        let mut runs = Runs::default();
        for event in events {
            runs.apply(event);
        }
        runs
    }

    #[test]
    fn a_turn_carries_its_prompt_commands_outcome_and_last_reply() {
        let runs = fold(vec![
            message("t1", "u1", MessageRole::User, "fix the build"),
            started("t1"),
            message("t1", "a1", MessageRole::Assistant, "looking"),
            command("t1", "c1", ToolCallStatus::Running, None),
            command("t1", "c1", ToolCallStatus::Failed, Some("1 test failed")),
            message("t1", "a2", MessageRole::Assistant, "done"),
            completed("t1", TurnStatus::Completed),
        ]);
        let answer = runs.answer(&Redactor::new());
        let run = &answer["runs"][0];
        assert_eq!(answer["runs"].as_array().unwrap().len(), 1);
        assert_eq!(run["prompt"], "fix the build");
        assert_eq!(run["reply"], "done");
        assert_eq!(run["status"], "completed");
        // The running row became the finished one.
        assert_eq!(run["commands"].as_array().unwrap().len(), 1);
        assert_eq!(run["commands"][0]["command"], "cargo test");
        assert_eq!(run["commands"][0]["status"], "failed");
        assert_eq!(run["commands"][0]["output_tail"], "1 test failed");
    }

    #[test]
    fn a_rewound_turn_is_not_history() {
        let runs = fold(vec![
            message("t1", "u1", MessageRole::User, "first"),
            completed("t1", TurnStatus::Completed),
            message("t2", "u2", MessageRole::User, "second"),
            completed("t2", TurnStatus::Completed),
            Event::ThreadRewound {
                thread_id: thread(),
                before_item_id: "u2".into(),
                files_restored: false,
                restore_id: None,
                at: Utc::now(),
            },
            message("t3", "u3", MessageRole::User, "second, edited"),
        ]);
        let turns: Vec<&str> = runs.runs.iter().map(|run| run.turn_id.as_str()).collect();
        assert_eq!(turns, ["t1", "t3"]);
    }

    #[test]
    fn credentials_in_a_command_or_its_output_are_removed() {
        let token = format!("ghp_{}", "a".repeat(40));
        let runs = fold(vec![command(
            "t1",
            "c1",
            ToolCallStatus::Completed,
            Some(&format!("token {token}")),
        )]);
        assert!(!runs.answer(&Redactor::new()).to_string().contains("aaaa"));
    }

    #[test]
    fn a_long_turn_stays_inside_the_answers_budget_and_says_what_it_left_out() {
        let mut events = vec![started("t1")];
        for index in 0..300 {
            events.push(command(
                "t1",
                &format!("c{index}"),
                ToolCallStatus::Completed,
                Some(&"line of output\n".repeat(200)),
            ));
        }
        let answer = fold(events).answer(&Redactor::new());
        let run = &answer["runs"][0];
        let shown = run["commands"].as_array().unwrap().len();
        assert!(shown > 0);
        assert_eq!(run["commands_omitted"], 300 - shown);
        assert!(answer.to_string().len() < COMMANDS_BUDGET + 4 * 1024);
    }

    #[test]
    fn an_outcome_names_only_the_turn_asked_for() {
        let runs = fold(vec![
            message("t1", "a1", MessageRole::Assistant, "one"),
            completed("t1", TurnStatus::Interrupted),
            message("t2", "a2", MessageRole::Assistant, "two"),
        ]);
        let outcome = runs
            .outcome(&TurnId::new("t1"), 100, &Redactor::new())
            .unwrap();
        assert_eq!(outcome["status"], "interrupted");
        assert_eq!(outcome["reply"], "one");
        assert!(
            runs.outcome(&TurnId::new("t9"), 100, &Redactor::new())
                .is_none()
        );
    }

    fn look_up(target: &str, events: Vec<Event>) -> TurnRecord {
        let target = TurnId::new(target);
        let mut lookup = TurnLookup::new(&target);
        for event in events {
            lookup.apply(event);
        }
        lookup.finish(100, &Redactor::new())
    }

    #[tokio::test]
    async fn selected_turns_and_full_lookups_agree_after_a_cut_and_a_late_reply() {
        use crate::journal::{Journal, SqliteJournal};
        let journal = SqliteJournal::in_memory().await.unwrap();
        let events = vec![
            started("first"),
            message("first", "one", MessageRole::User, "first"),
            Event::Error {
                thread_id: Some(thread()),
                message: "failure".into(),
                hint: None,
                retryable: false,
            },
            completed("first", TurnStatus::Failed),
            started("next"),
            message("next", "two", MessageRole::User, "second"),
            command(
                "next",
                "run",
                ToolCallStatus::Failed,
                Some(&"x".repeat(65536)),
            ),
            started("child"),
            message("child", "three", MessageRole::User, "third"),
            Event::ThreadRewound {
                thread_id: thread(),
                before_item_id: "two".into(),
                files_restored: false,
                restore_id: None,
                at: Utc::now(),
            },
            message("child", "answer", MessageRole::Assistant, "late"),
            completed("child", TurnStatus::Completed),
        ];
        journal.append_wire(&thread(), &events).await.unwrap();
        for name in ["first", "next", "child", "unknown"] {
            let result = TurnLookup::new(&TurnId::new(name))
                .stored(
                    journal.recovery_reader().unwrap(),
                    &thread(),
                    100,
                    &Redactor::new(),
                )
                .await
                .unwrap();
            assert_eq!(result, look_up(name, events.clone()));
        }
    }

    #[test]
    fn a_lookup_tells_a_known_a_removed_and_an_unknown_turn_apart() {
        let error = |text: &str| Event::Error {
            thread_id: Some(thread()),
            message: text.into(),
            hint: None,
            retryable: false,
        };
        let events = || {
            vec![
                started("t1"),
                message("t1", "u1", MessageRole::User, "first"),
                message("t1", "a1", MessageRole::Assistant, "one"),
                error("of the first"),
                completed("t1", TurnStatus::Failed),
                started("t2"),
                message("t2", "u2", MessageRole::User, "second"),
                error("of the second"),
                Event::ThreadRewound {
                    thread_id: thread(),
                    before_item_id: "u2".into(),
                    files_restored: false,
                    restore_id: None,
                    at: Utc::now(),
                },
                // A late row does not bring the removed turn back.
                message("t2", "a2", MessageRole::Assistant, "two"),
                completed("t2", TurnStatus::Completed),
            ]
        };
        let TurnRecord::Found(run) = look_up("t1", events()) else {
            panic!("the first turn is known");
        };
        assert_eq!(run["status"], "failed");
        assert_eq!(run["reply"], "one");
        assert_eq!(run["error"], "of the first");
        assert_eq!(look_up("t2", events()), TurnRecord::Removed);
        assert_eq!(look_up("t9", events()), TurnRecord::Unknown);
    }

    #[test]
    fn a_page_without_a_start_is_the_newest_one() {
        assert_eq!(first_entry(None, 10, 25), 16);
        assert_eq!(first_entry(None, 10, 4), 1);
        assert_eq!(first_entry(None, 10, 0), 1);
        assert_eq!(first_entry(Some(3), 10, 25), 3);
    }
}
