//! The deterministic checkpoint (ADR-245, DESIGN §5.2).
//!
//! Built from the thread's journal alone (the caller adds git's view of the
//! checkout), with no model: the person's last requests and the rules they
//! stated, the agent's latest plan, the files the conversation touched, the
//! commands still failing, and what waits on the person. Every item cites the
//! history entry it came from, numbered the way `rein__thread_read` numbers
//! them, so an agent can read the original.
//!
//! Every text is masked for credentials whole, before it is cut (path 9,
//! [`super::mask`]): the record is journaled and returned structured by
//! `rein__checkpoint_get`, so nothing a rendered block would hide may sit in
//! it. The renderer masks once more and escapes rein's tags when it puts the
//! checkpoint in front of a model.

use std::collections::{BTreeMap, HashMap, HashSet};

use rein_protocol::{
    ApprovalKind, Checkpoint, CheckpointError, CheckpointFile, CheckpointFileRole,
    CheckpointPending, CheckpointPlan, CheckpointStep, CheckpointText, CompactionCovers,
    DiffBaseline, Event, Item, MessageRole, ToolCall, ToolCallStatus, ToolStats, TurnId,
    compaction::cut_to_bytes,
};
use serde_json::Value;

use super::mask::{mask_all, mask_head, mask_tail};
use crate::journal::WireEvent;
use crate::mcp_server::Redactor;

/// The person's last messages a checkpoint keeps.
pub const MAX_REQUESTS: usize = 5;
/// The longest request kept, in bytes.
pub const REQUEST_BYTES: usize = 500;
/// The most constraints a checkpoint keeps.
pub const MAX_CONSTRAINTS: usize = 10;
/// The longest constraint kept, in bytes.
pub const CONSTRAINT_BYTES: usize = 500;
/// The most files a checkpoint keeps.
pub const MAX_FILES: usize = 30;
/// The most unresolved errors a checkpoint keeps.
pub const MAX_ERRORS: usize = 5;
/// The longest error line kept, in bytes.
pub const ERROR_LINE_BYTES: usize = 300;
/// The output tail an error keeps, in bytes.
pub const ERROR_TAIL_BYTES: usize = 400;
/// The longest approval or question kept, in bytes.
pub const PENDING_BYTES: usize = 300;
/// The longest plan step kept, in bytes.
pub const STEP_BYTES: usize = 300;

/// The words that make a sentence of the person's a rule (DESIGN §5.2).
const CUES: &[&str] = &[
    "never",
    "always",
    "don't",
    "do not",
    "must",
    "only",
    "make sure",
];

/// One entry of the thread's history as `rein__thread_read` numbers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRef {
    /// The message's item id, or a tool call's id.
    pub item_id: String,
    /// The turn it belongs to.
    pub turn_id: TurnId,
    /// Its one-based position.
    pub position: u32,
}

/// Builds the checkpoint of `events` (the thread's journal, in order) over
/// `history` (its readable history), masking every text with `redactor`.
/// Workflow is left for the caller.
pub fn build(
    events: &[WireEvent],
    history: &[HistoryRef],
    workspace: &str,
    redactor: Option<&Redactor>,
) -> (Checkpoint, CompactionCovers) {
    // Keyed by turn and id: some providers reuse a tool call's id across
    // turns, and the history numbers each turn's own.
    let positions: HashMap<(&str, &str), u32> = history
        .iter()
        .map(|entry| {
            (
                (entry.turn_id.as_str(), entry.item_id.as_str()),
                entry.position,
            )
        })
        .collect();
    // The newest entry of each kept turn: what a plan or a turn's change
    // list cites, since neither is an entry of its own.
    let mut turn_last: HashMap<&TurnId, u32> = HashMap::new();
    for entry in history {
        let last = turn_last.entry(&entry.turn_id).or_insert(0);
        *last = (*last).max(entry.position);
    }

    let mut user: Vec<(u32, String)> = Vec::new();
    let mut tools: BTreeMap<(TurnId, String), (u32, ToolCall)> = BTreeMap::new();
    let mut plan: Option<CheckpointPlan> = None;
    let mut turn_changes: Vec<(u32, &rein_protocol::FsTurnFile)> = Vec::new();
    let mut approvals: Vec<(String, TurnId, ApprovalKind, String, Vec<String>)> = Vec::new();
    let mut last_turn: Option<&TurnId> = None;
    let mut to_seq = 0;

    for wire in events {
        to_seq = to_seq.max(wire.seq);
        match &wire.event {
            Event::TurnStarted { turn_id, .. } => last_turn = Some(turn_id),
            Event::ItemCompleted {
                turn_id,
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        text,
                        ..
                    },
                ..
            } => {
                if let Some(position) = positions.get(&(turn_id.as_str(), item_id.as_str())) {
                    user.push((*position, mask_head(text, redactor, usize::MAX)));
                }
            }
            Event::ToolCall {
                turn_id, tool_call, ..
            }
            | Event::ItemCompleted {
                turn_id,
                item: Item::ToolCall { tool_call, .. },
                ..
            } => {
                if let Some(position) =
                    positions.get(&(turn_id.as_str(), tool_call.tool_call_id.as_str()))
                {
                    tools.insert(
                        (turn_id.clone(), tool_call.tool_call_id.clone()),
                        (*position, tool_call.clone()),
                    );
                }
            }
            Event::Plan {
                turn_id, entries, ..
            } => {
                if let Some(src) = turn_last.get(turn_id) {
                    plan = Some(CheckpointPlan {
                        steps: entries
                            .iter()
                            .map(|step| CheckpointStep {
                                text: cut_to_bytes(
                                    mask_all(&step.content, redactor).trim(),
                                    STEP_BYTES,
                                )
                                .to_owned(),
                                status: step.status.clone(),
                            })
                            .collect(),
                        src: *src,
                    });
                }
            }
            Event::TurnCompleted {
                turn_id,
                changes: Some(changes),
                ..
            } => {
                if let Some(src) = turn_last.get(turn_id) {
                    turn_changes.extend(changes.files.iter().map(|file| (*src, file)));
                }
            }
            Event::ApprovalRequested {
                turn_id,
                approval_id,
                kind,
                prompt,
                questions,
                ..
            } => {
                approvals.retain(|(id, ..)| id != approval_id);
                approvals.push((
                    approval_id.clone(),
                    turn_id.clone(),
                    *kind,
                    prompt.clone(),
                    questions
                        .iter()
                        .map(|question| question.question.clone())
                        .collect(),
                ));
            }
            Event::ApprovalResolved { approval_id, .. } => {
                approvals.retain(|(id, ..)| id != approval_id);
            }
            _ => {}
        }
    }
    user.sort_by_key(|(position, _)| *position);
    let mut tools: Vec<(u32, ToolCall)> = tools.into_values().collect();
    tools.sort_by_key(|(position, _)| *position);

    let requests = requests(&user);
    let constraints = constraints(&user);
    let files = files(&tools, &turn_changes, workspace, redactor);
    let errors = errors(&tools, redactor);
    // Only the newest turn's open asks still wait: an older one was dropped
    // by a restart or a session that ended.
    let last_src = history
        .iter()
        .map(|entry| entry.position)
        .max()
        .unwrap_or(0);
    let mut pending = CheckpointPending::default();
    for (_, turn_id, kind, prompt, questions) in approvals {
        if last_turn.is_some_and(|last| *last != turn_id) {
            continue;
        }
        let src = turn_last.get(&turn_id).copied().unwrap_or(last_src);
        if !questions.is_empty() || kind == ApprovalKind::Question {
            let texts = if questions.is_empty() {
                vec![prompt]
            } else {
                questions
            };
            pending
                .questions
                .extend(texts.into_iter().map(|text| CheckpointText {
                    text: cut_to_bytes(mask_all(&text, redactor).trim(), PENDING_BYTES).to_owned(),
                    src,
                }));
        } else {
            let label = match kind {
                ApprovalKind::Command => "Command",
                ApprovalKind::FileChange => "File change",
                ApprovalKind::Permission => "Permission",
                ApprovalKind::Plan => "Plan",
                ApprovalKind::Question => "Question",
            };
            pending.approvals.push(format!(
                "{label}: {}",
                cut_to_bytes(mask_all(&prompt, redactor).trim(), PENDING_BYTES)
            ));
        }
    }

    let checkpoint = Checkpoint {
        requests,
        constraints,
        plan,
        files,
        errors,
        pending,
        ..Checkpoint::default()
    };
    let covers = CompactionCovers {
        from_entry: u32::from(last_src > 0),
        to_entry: last_src,
        to_seq,
    };
    (checkpoint, covers)
}

/// Whether a message is the person's to read as a request: a `/` command is
/// the harness's.
fn is_request(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && !text.starts_with('/')
}

fn requests(user: &[(u32, String)]) -> Vec<CheckpointText> {
    let mut out: Vec<CheckpointText> = user
        .iter()
        .rev()
        .filter(|(_, text)| is_request(text))
        .take(MAX_REQUESTS)
        .map(|(src, text)| CheckpointText {
            text: cut_to_bytes(text.trim(), REQUEST_BYTES).to_owned(),
            src: *src,
        })
        .collect();
    out.reverse();
    out
}

/// Splits text into sentences: at a line end, and after `.`, `!` or `?`
/// followed by a space or the end.
pub fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let end = index + ch.len_utf8();
        let boundary = ch == '\n'
            || (matches!(ch, '.' | '!' | '?')
                && chars.peek().is_none_or(|(_, next)| next.is_whitespace()));
        if boundary {
            let sentence = text[start..end].trim();
            if !sentence.is_empty() {
                out.push(sentence);
            }
            start = end;
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// Whether a sentence states a rule: it holds one of [`CUES`] as whole
/// words, in any case, with either apostrophe.
pub fn is_constraint(sentence: &str) -> bool {
    let normalized = sentence.replace('\u{2019}', "'").to_lowercase();
    let words: Vec<&str> = normalized
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '\''))
        .filter(|word| !word.is_empty())
        .collect();
    CUES.iter().any(|cue| {
        let cue: Vec<&str> = cue.split(' ').collect();
        words
            .windows(cue.len())
            .any(|window| window == cue.as_slice())
    })
}

fn constraints(user: &[(u32, String)]) -> Vec<CheckpointText> {
    let mut seen = HashSet::new();
    let mut found: Vec<CheckpointText> = Vec::new();
    // Newest first, so the ten kept are the latest; a rule said twice is
    // kept where it was said last.
    for (src, text) in user.iter().rev().filter(|(_, text)| is_request(text)) {
        for sentence in sentences(text).into_iter().rev() {
            if !is_constraint(sentence) {
                continue;
            }
            let kept = cut_to_bytes(sentence, CONSTRAINT_BYTES).to_owned();
            if seen.insert(kept.to_lowercase()) {
                found.push(CheckpointText {
                    text: kept,
                    src: *src,
                });
            }
            if found.len() == MAX_CONSTRAINTS {
                break;
            }
        }
        if found.len() == MAX_CONSTRAINTS {
            break;
        }
    }
    found.reverse();
    found
}

/// The workspace-relative form of a path a tool named.
fn relative(path: &str, workspace: &str) -> String {
    let workspace = workspace.trim_end_matches('/');
    path.strip_prefix(workspace)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|_| !workspace.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// The paths a tool call names, with what it did to each.
fn tool_paths(call: &ToolCall) -> Vec<(String, CheckpointFileRole)> {
    let name = call.name.to_ascii_lowercase();
    let edits = matches!(call.stats, Some(ToolStats::Diff { .. }))
        || matches!(
            name.as_str(),
            "edit"
                | "multiedit"
                | "write"
                | "apply_patch"
                | "notebookedit"
                | "str_replace_editor"
                | "edit_file"
                | "write_file"
        );
    let reads = matches!(
        name.as_str(),
        "read" | "view" | "read_file" | "notebookread"
    );
    let Some(input) = call.input.as_ref() else {
        return Vec::new();
    };
    // Codex's file change names every file it changed.
    if let Some(changes) = input.get("changes").and_then(Value::as_array) {
        return changes
            .iter()
            .filter_map(|change| {
                let path = change.get("path").and_then(Value::as_str)?;
                let added = change
                    .get("kind")
                    .and_then(|kind| kind.get("type").or(Some(kind)))
                    .and_then(Value::as_str)
                    == Some("add");
                Some((
                    path.to_owned(),
                    if added {
                        CheckpointFileRole::Created
                    } else {
                        CheckpointFileRole::Edited
                    },
                ))
            })
            .collect();
    }
    if !edits && !reads {
        return Vec::new();
    }
    let role = if edits {
        CheckpointFileRole::Edited
    } else {
        CheckpointFileRole::Read
    };
    ["file_path", "path", "filePath", "notebook_path", "filename"]
        .iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str))
        .filter(|path| !path.trim().is_empty())
        .map(|path| vec![(path.to_owned(), role)])
        .unwrap_or_default()
}

fn files(
    tools: &[(u32, ToolCall)],
    turn_changes: &[(u32, &rein_protocol::FsTurnFile)],
    workspace: &str,
    redactor: Option<&Redactor>,
) -> Vec<CheckpointFile> {
    let mut by_path: HashMap<String, CheckpointFile> = HashMap::new();
    let mut touch = |path: String, role: CheckpointFileRole, src: u32, adds: u32, dels: u32| {
        let path = mask_all(&path, redactor);
        let file = by_path
            .entry(path.clone())
            .or_insert_with(|| CheckpointFile {
                path,
                roles: Vec::new(),
                adds: 0,
                dels: 0,
                last_src: src,
            });
        if !file.roles.contains(&role) {
            file.roles.push(role);
            file.roles.sort();
        }
        file.adds = file.adds.saturating_add(adds);
        file.dels = file.dels.saturating_add(dels);
        file.last_src = file.last_src.max(src);
    };
    for (src, call) in tools {
        if !matches!(call.status, ToolCallStatus::Completed) {
            continue;
        }
        for (path, role) in tool_paths(call) {
            touch(relative(&path, workspace), role, *src, 0, 0);
        }
    }
    for (src, file) in turn_changes {
        let role = if file.baseline == Some(DiffBaseline::Absent) {
            CheckpointFileRole::Created
        } else {
            CheckpointFileRole::Edited
        };
        touch(
            relative(&file.path, workspace),
            role,
            *src,
            file.added,
            file.removed,
        );
    }
    let mut files: Vec<CheckpointFile> = by_path.into_values().collect();
    files.sort_by(|a, b| b.last_src.cmp(&a.last_src).then(a.path.cmp(&b.path)));
    files.truncate(MAX_FILES);
    files
}

/// Whether a tool call ran a shell command (the handoff's own rule).
pub(crate) fn is_command(call: &ToolCall) -> bool {
    call.is_command.unwrap_or_else(|| {
        matches!(
            call.name.to_ascii_lowercase().as_str(),
            "bash" | "command" | "shell" | "exec_command" | "terminal"
        )
    })
}

/// The command a call ran, from its input or, failing that, its summary.
fn command_text(call: &ToolCall) -> Option<String> {
    let from_input = call.input.as_ref().and_then(|input| {
        let command = input.get("command").or_else(|| input.get("cmd"))?;
        match command {
            Value::String(text) => Some(text.clone()),
            Value::Array(parts) => Some(
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        }
    });
    from_input
        .or_else(|| (!call.summary.trim().is_empty()).then(|| call.summary.clone()))
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty())
}

/// What makes two runs "the same command" (DESIGN §5.2): the command up to
/// its first pipe, redirect or chain, without leading `VAR=value`
/// assignments or a leading `cd <dir> &&`, cut to its first four words. A
/// failing `cargo test -p x 2>&1 | tail` and a passing `cargo test -p x`
/// share one head.
pub fn command_head(command: &str) -> String {
    let mut segments: Vec<&str> = command.split("&&").map(str::trim).collect();
    // A leading `cd somewhere &&` is where it ran, not what ran.
    if segments.len() > 1 && segments[0].starts_with("cd ") {
        segments.remove(0);
    }
    let first = segments.first().copied().unwrap_or_default();
    first
        .split_whitespace()
        .skip_while(|word| is_assignment(word))
        .take_while(|word| !word.contains(['|', ';', '>', '<']))
        .take(4)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a word is a leading `NAME=value` environment assignment.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

/// The line of `output` that says what failed: the last one naming an
/// error, a failure or a panic, else the last non-empty line.
pub fn error_line(output: &str) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let named = lines.iter().rev().find(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("error") || lower.contains("failed") || lower.contains("panicked")
    });
    let line = named.or(lines.last()).copied().unwrap_or_default();
    cut_to_bytes(line.trim(), ERROR_LINE_BYTES).to_owned()
}

/// The last `max` bytes of `text`, starting at a character boundary.
fn tail(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn errors(tools: &[(u32, ToolCall)], redactor: Option<&Redactor>) -> Vec<CheckpointError> {
    struct Run<'a> {
        /// The latest failing run: its call, command and where it was.
        failing: Option<(&'a ToolCall, String, u32)>,
        first_src: u32,
    }
    let mut heads: HashMap<String, Run<'_>> = HashMap::new();
    for (src, call) in tools {
        if !is_command(call) {
            continue;
        }
        let Some(command) = command_text(call) else {
            continue;
        };
        let head = command_head(&command);
        if head.is_empty() {
            continue;
        }
        let run = heads.entry(head).or_insert(Run {
            failing: None,
            first_src: *src,
        });
        match call.status {
            ToolCallStatus::Completed => run.failing = None,
            ToolCallStatus::Failed => {
                if run.failing.is_none() {
                    run.first_src = *src;
                }
                run.failing = Some((call, command, *src));
            }
            // A refused or still-running call says nothing about the command.
            ToolCallStatus::Denied | ToolCallStatus::Running => {}
        }
    }
    let mut failing: Vec<(&ToolCall, String, u32, u32)> = heads
        .into_values()
        .filter_map(|run| {
            run.failing
                .map(|(call, command, last)| (call, command, run.first_src, last))
        })
        .collect();
    failing.sort_by_key(|(_, _, _, last)| std::cmp::Reverse(*last));
    failing.truncate(MAX_ERRORS);
    // Only the kept ones are masked, each whole before it is cut.
    failing
        .into_iter()
        .map(|(call, command, first_src, last_src)| {
            let output = mask_tail(
                call.output.as_deref().unwrap_or_default(),
                redactor,
                usize::MAX,
            );
            CheckpointError {
                command: cut_to_bytes(&mask_all(&command, redactor), ERROR_LINE_BYTES).to_owned(),
                line: error_line(&output),
                tail: tail(&output, ERROR_TAIL_BYTES).to_owned(),
                status: "unresolved".into(),
                first_src,
                last_src,
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::Utc;
    use rein_protocol::{FsTurnChanges, FsTurnFile, PlanStep, ThreadId, Usage};
    use serde_json::json;

    use super::*;

    /// A scripted journal: each push numbers the event and, for messages and
    /// finished tool calls, its history entry.
    #[derive(Default)]
    pub(crate) struct Script {
        pub events: Vec<WireEvent>,
        pub history: Vec<HistoryRef>,
        turn: u32,
    }

    impl Script {
        fn thread() -> ThreadId {
            ThreadId::new("th_1")
        }

        fn turn_id(&self) -> TurnId {
            TurnId::new(format!("turn_{}", self.turn))
        }

        fn push(&mut self, event: Event) {
            let seq = self.events.len() as u64 + 1;
            self.events.push(WireEvent {
                seq,
                thread_id: Self::thread(),
                event,
            });
        }

        fn entry(&mut self, item_id: &str) {
            let position = self.history.len() as u32 + 1;
            self.history.push(HistoryRef {
                item_id: item_id.into(),
                turn_id: self.turn_id(),
                position,
            });
        }

        pub fn user(&mut self, text: &str) -> &mut Self {
            self.turn += 1;
            self.push(Event::TurnStarted {
                thread_id: Self::thread(),
                turn_id: self.turn_id(),
                started_at: Utc::now(),
                harness: None,
            });
            let item_id = format!("msg_{}", self.turn);
            self.push(Event::ItemCompleted {
                thread_id: Self::thread(),
                turn_id: self.turn_id(),
                item: Item::Message {
                    item_id: item_id.clone(),
                    role: MessageRole::User,
                    text: text.into(),
                    attachments: Vec::new(),
                },
                at: None,
            });
            self.entry(&item_id);
            self
        }

        pub fn tool(
            &mut self,
            id: &str,
            name: &str,
            input: Value,
            status: ToolCallStatus,
            output: Option<&str>,
        ) -> &mut Self {
            let call = ToolCall {
                tool_call_id: id.into(),
                name: name.into(),
                status,
                summary: String::new(),
                input: Some(input),
                is_command: None,
                output: output.map(str::to_owned),
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                stats: None,
                mcp_app: None,
            };
            self.push(Event::ToolCall {
                thread_id: Self::thread(),
                turn_id: self.turn_id(),
                tool_call: call,
            });
            self.entry(id);
            self
        }

        pub fn bash(&mut self, id: &str, command: &str, ok: bool, output: &str) -> &mut Self {
            self.tool(
                id,
                "Bash",
                json!({ "command": command }),
                if ok {
                    ToolCallStatus::Completed
                } else {
                    ToolCallStatus::Failed
                },
                Some(output),
            )
        }

        pub fn plan(&mut self, steps: &[(&str, &str)]) -> &mut Self {
            self.push(Event::Plan {
                thread_id: Self::thread(),
                turn_id: self.turn_id(),
                entries: steps
                    .iter()
                    .map(|(content, status)| PlanStep {
                        content: (*content).into(),
                        status: (*status).into(),
                        priority: String::new(),
                    })
                    .collect(),
            });
            self
        }

        pub fn changes(&mut self, files: &[(&str, u32, u32)]) -> &mut Self {
            self.push(Event::TurnCompleted {
                thread_id: Self::thread(),
                turn_id: self.turn_id(),
                usage: Usage::default(),
                status: rein_protocol::TurnStatus::Completed,
                changes: Some(FsTurnChanges {
                    thread_id: Self::thread(),
                    turn_id: self.turn_id(),
                    files: files
                        .iter()
                        .map(|(path, added, removed)| FsTurnFile {
                            path: (*path).into(),
                            added: *added,
                            removed: *removed,
                            before_etag: None,
                            after_etag: None,
                            baseline: Some(DiffBaseline::Present),
                        })
                        .collect(),
                    complete: false,
                    note: None,
                }),
                goal_continues: false,
            });
            self
        }

        pub fn build(&self) -> (Checkpoint, CompactionCovers) {
            build(&self.events, &self.history, "/work/repo", None)
        }
    }

    pub(crate) fn scripted() -> Script {
        let mut script = Script::default();
        script.user("Set up the parser. Never push to main. Thanks!");
        script.tool(
            "t_read",
            "Read",
            json!({ "file_path": "/work/repo/src/lib.rs" }),
            ToolCallStatus::Completed,
            Some("fn main() {}"),
        );
        script.bash(
            "t_test1",
            "cargo test -p parser",
            false,
            "running 3 tests\nerror[E0425]: cannot find value `x` in this scope\nerror: could not compile `parser`",
        );
        script.user("Try again, and make sure clippy is clean.");
        script.bash(
            "t_test2",
            "cargo test -p parser 2>&1 | tail -n 20",
            true,
            "test result: ok",
        );
        script.bash(
            "t_lint",
            "cargo clippy --all-targets",
            false,
            "warning: unused\nerror: this could be a `const fn`\nerror: could not compile",
        );
        script.tool(
            "t_edit",
            "Edit",
            json!({ "file_path": "/work/repo/src/parse.rs", "old_string": "a", "new_string": "b" }),
            ToolCallStatus::Completed,
            None,
        );
        script.plan(&[
            ("Write the parser", "completed"),
            ("Fix clippy", "in_progress"),
        ]);
        script.changes(&[("src/parse.rs", 12, 3)]);
        script
    }

    #[test]
    fn a_constraint_is_quoted_verbatim_with_its_entry() {
        let (checkpoint, covers) = scripted().build();
        let texts: Vec<_> = checkpoint
            .constraints
            .iter()
            .map(|c| (c.text.as_str(), c.src))
            .collect();
        assert_eq!(
            texts,
            vec![
                ("Never push to main.", 1),
                ("Try again, and make sure clippy is clean.", 4)
            ]
        );
        assert_eq!(covers.from_entry, 1);
        assert_eq!(covers.to_entry, 7);
        assert!(covers.to_seq > 0);
    }

    #[test]
    fn a_failing_command_with_a_later_success_is_not_an_error_and_one_without_is() {
        let (checkpoint, _) = scripted().build();
        assert_eq!(checkpoint.errors.len(), 1, "{:?}", checkpoint.errors);
        let error = &checkpoint.errors[0];
        assert_eq!(error.command, "cargo clippy --all-targets");
        assert_eq!(error.line, "error: could not compile");
        assert_eq!(error.status, "unresolved");
        assert_eq!((error.first_src, error.last_src), (6, 6));
        assert!(error.tail.ends_with("could not compile"));
    }

    #[test]
    fn the_error_line_is_the_exact_line_and_a_streak_keeps_its_first_entry() {
        let mut script = Script::default();
        script.user("go");
        script.bash(
            "a",
            "make check",
            false,
            "ok one\nFAILED: tests/x.rs line 3\nok two",
        );
        script.bash("b", "make check", false, "build ok\nboom");
        let (checkpoint, _) = script.build();
        let error = &checkpoint.errors[0];
        assert_eq!(error.line, "boom");
        assert_eq!((error.first_src, error.last_src), (2, 3));
        assert_eq!(
            error_line("ok one\nFAILED: tests/x.rs line 3\nok two"),
            "FAILED: tests/x.rs line 3"
        );
    }

    #[test]
    fn files_come_from_tool_arguments_and_turn_changes_newest_first() {
        let (checkpoint, _) = scripted().build();
        let files: Vec<_> = checkpoint
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.roles.clone(), f.adds, f.dels))
            .collect();
        assert_eq!(
            files,
            vec![
                ("src/parse.rs", vec![CheckpointFileRole::Edited], 12, 3),
                ("src/lib.rs", vec![CheckpointFileRole::Read], 0, 0),
            ]
        );
    }

    #[test]
    fn the_latest_plan_and_the_last_requests_are_kept() {
        let mut script = scripted();
        script.plan(&[("Only this step", "pending")]);
        let (checkpoint, _) = script.build();
        let plan = checkpoint.plan.unwrap();
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].text, "Only this step");
        assert_eq!(plan.src, 7);
        let requests: Vec<_> = checkpoint.requests.iter().map(|r| r.src).collect();
        assert_eq!(requests, vec![1, 4]);
    }

    #[test]
    fn at_most_five_requests_and_ten_constraints_and_slash_commands_are_not_requests() {
        let mut script = Script::default();
        for index in 0..12 {
            script.user(&format!("Step {index}. Always run step {index} first."));
        }
        script.user("/compact keep the parser");
        let (checkpoint, _) = script.build();
        assert_eq!(checkpoint.requests.len(), MAX_REQUESTS);
        assert_eq!(checkpoint.requests.last().unwrap().src, 12);
        assert_eq!(checkpoint.constraints.len(), MAX_CONSTRAINTS);
        assert_eq!(
            checkpoint.constraints.last().unwrap().text,
            "Always run step 11 first."
        );
    }

    #[test]
    fn cues_match_whole_words_only() {
        assert!(is_constraint("Don’t touch the lockfile"));
        assert!(is_constraint("do not rename it"));
        assert!(is_constraint("You MUST keep it"));
        assert!(!is_constraint("The mustard is yellow"));
        assert!(!is_constraint("Nevertheless, go on"));
        assert_eq!(
            sentences("One. Two!\nThree? v1.2 stays"),
            ["One.", "Two!", "Three?", "v1.2 stays"]
        );
    }

    #[test]
    fn command_heads_ignore_pipes_env_and_cd() {
        assert_eq!(
            command_head("cargo test -p x 2>&1 | tail"),
            "cargo test -p x"
        );
        assert_eq!(
            command_head("RUST_LOG=debug cargo test -p x --lib"),
            "cargo test -p x"
        );
        assert_eq!(command_head("cd crates/a && cargo test"), "cargo test");
    }

    #[test]
    fn codex_file_changes_name_each_file() {
        let mut script = Script::default();
        script.user("go");
        script.tool(
            "fc",
            "apply_patch",
            json!({ "changes": [{ "path": "/work/repo/new.rs", "kind": { "type": "add" } }, { "path": "old.rs", "kind": { "type": "update" } }] }),
            ToolCallStatus::Completed,
            None,
        );
        let (checkpoint, _) = script.build();
        let mut files: Vec<_> = checkpoint
            .files
            .iter()
            .map(|f| (f.path.clone(), f.roles.clone()))
            .collect();
        files.sort();
        assert_eq!(
            files,
            vec![
                ("new.rs".into(), vec![CheckpointFileRole::Created]),
                ("old.rs".into(), vec![CheckpointFileRole::Edited]),
            ]
        );
    }

    #[test]
    fn an_unanswered_question_of_the_last_turn_is_pending() {
        let mut script = Script::default();
        script.user("go");
        script.push(Event::ApprovalRequested {
            thread_id: Script::thread(),
            turn_id: script.turn_id(),
            approval_id: "a1".into(),
            subagent_id: None,
            native_subagent: None,
            kind: ApprovalKind::Command,
            prompt: "rm -rf target".into(),
            options: Vec::new(),
            questions: Vec::new(),
        });
        script.push(Event::ApprovalRequested {
            thread_id: Script::thread(),
            turn_id: script.turn_id(),
            approval_id: "a2".into(),
            subagent_id: None,
            native_subagent: None,
            kind: ApprovalKind::Command,
            prompt: "ls".into(),
            options: Vec::new(),
            questions: Vec::new(),
        });
        script.push(Event::ApprovalResolved {
            thread_id: Script::thread(),
            approval_id: "a2".into(),
            option_id: None,
            public_answer: None,
            by_device: None,
        });
        let (checkpoint, _) = script.build();
        assert_eq!(checkpoint.pending.approvals, vec!["Command: rm -rf target"]);
        assert!(checkpoint.pending.questions.is_empty());
    }

    #[test]
    fn rewound_entries_are_left_out() {
        let mut script = scripted();
        // The history a rewind left: only the first turn's entries.
        script.history.retain(|entry| entry.position <= 3);
        let (checkpoint, _) = script.build();
        assert_eq!(checkpoint.requests.len(), 1);
        assert!(checkpoint.plan.is_none());
        assert_eq!(checkpoint.errors.len(), 1);
        assert_eq!(checkpoint.errors[0].command, "cargo test -p parser");
    }

    /// A value only `detect` knows (no forge shape, no secret card) never
    /// reaches the record: the error's command, line and tail, and the
    /// person's request, are masked whole before they are cut.
    #[test]
    fn detect_only_values_never_reach_the_record() {
        use crate::compaction::mask::tests::{fake_key, fake_password};
        let password = fake_password();
        let key = fake_key("AKIA");
        let mut script = Script::default();
        script.user(&format!("Deploy with password = \"{password}\" please."));
        script.bash(
            "a",
            &format!("AWS_KEY={key} ./deploy.sh"),
            false,
            &format!("connecting\npassword: {password}\nerror: access denied for {key}"),
        );
        let (checkpoint, _) = script.build();
        let shown = serde_json::to_string(&checkpoint).unwrap();
        assert!(!shown.contains(&password), "{shown}");
        assert!(!shown.contains(&key), "{shown}");
        let error = &checkpoint.errors[0];
        assert!(error.tail.contains("connecting"), "{:?}", error);
        assert!(
            error.line.starts_with("error: access denied"),
            "{:?}",
            error
        );
    }

    /// A provider that reuses a tool call's id in a later turn keeps both
    /// calls apart, each cited at its own entry.
    #[test]
    fn a_tool_id_reused_across_turns_keeps_both_calls() {
        let mut script = Script::default();
        script.user("first");
        script.bash("call_1", "make lint", false, "error: lint failed");
        script.user("second");
        script.bash("call_1", "make test", false, "error: test failed");
        let (checkpoint, _) = script.build();
        let mut errors: Vec<_> = checkpoint
            .errors
            .iter()
            .map(|error| (error.command.as_str(), error.last_src))
            .collect();
        errors.sort();
        assert_eq!(errors, vec![("make lint", 2), ("make test", 4)]);
    }
}
