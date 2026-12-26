//! The finished subagents a thread takes along when it moves to another
//! computer (ADR-279).
//!
//! A moved thread keeps what each child was asked, how it ended, what it
//! reported, and where its branch was. They are read-only records: the child
//! threads stay on the computer they ran on, and nothing here can start,
//! continue or authorize work. Both computers clean and bound every record,
//! so neither trusts the other's sizes or redaction.
//!
//! The receiving computer journals the records in the transaction that
//! commits the thread, as the same events a local child leaves. The thread's
//! journal is their only store, so they live exactly as long as the thread.

use chrono::{DateTime, Utc};
use rein_protocol::{
    AgentState, Event, HostId, Item, NativeSubagent, NativeSubagentStatus, SubagentContext,
    SubagentCredential, SubagentFileChange, SubagentId, SubagentLanding, SubagentLaunch,
    SubagentProgress, SubagentRemote, SubagentResult, SubagentState, SubagentView, ThreadId,
    TurnId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcp_server::Redactor;
use crate::threads::{ManagerError, ThreadManager};

/// The most the records of one move may take as JSON.
pub(crate) const MAX_WORK_BYTES: usize = 256 * 1024;
/// The most children of the thread, and of its harness's own subagents.
pub(crate) const MAX_CHILDREN: usize = 64;
/// The most subagents of each kind listed under one child.
pub(crate) const MAX_NESTED: usize = 32;
const MAX_FILES: usize = 100;
// The longest texts, in characters.
const MAX_TASK: usize = 8_000;
const MAX_REPORT: usize = 16_000;
const MAX_NATIVE_TEXT: usize = 4_000;
const MAX_SUMMARY: usize = 2_000;
const MAX_LINE: usize = 240;
/// The longest note the conversation gets, in bytes.
const MAX_NOTE: usize = 6_000;
const NOTE_REPORT: usize = 300;

/// Ends a report that was cut to fit.
const SHORTENED: &str = "\n\n[rein: shortened when the thread moved.]";
/// Names the source when a record does not.
const SOMEWHERE: &str = "another computer";

const PREFIX: &str = "sa_moved_";

/// The id of a carried record: its place and its thread. It is not a
/// canonical subagent id, so it never names a worktree folder
/// (`subagents::worktree::canonical_id`) and never meets a live record's.
fn carried_id(slot: &str, thread: &ThreadId) -> SubagentId {
    SubagentId::new(format!("{PREFIX}{slot}_{thread}"))
}

/// The thread a carried record's id belongs to. `None` for a live one's.
pub(crate) fn thread_of(id: &SubagentId) -> Option<ThreadId> {
    let (_, thread) = id.as_str().strip_prefix(PREFIX)?.split_once('_')?;
    (!thread.is_empty()).then(|| ThreadId::new(thread))
}

/// What travels beside the conversation, newest first.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Work {
    /// The thread's children, each with a landing.
    pub(crate) children: Vec<SubagentView>,
    /// The harness's own subagents of the thread.
    pub(crate) natives: Vec<NativeSubagent>,
    /// How many were left out.
    pub(crate) omitted: usize,
}

impl Work {
    pub(crate) fn is_empty(&self) -> bool {
        self.children.is_empty() && self.natives.is_empty()
    }

    /// Cleans what this computer is about to send.
    pub(crate) fn collect(
        children: Vec<SubagentView>,
        natives: Vec<NativeSubagent>,
        mut omitted: usize,
        home: &SubagentRemote,
        redactor: &Redactor,
    ) -> Self {
        let clean = Cleaner { redactor, home };
        omitted += children.len().saturating_sub(MAX_CHILDREN)
            + natives.len().saturating_sub(MAX_CHILDREN);
        let children = children
            .into_iter()
            .take(MAX_CHILDREN)
            .filter_map(|view| {
                let child = clean.child(view, &mut omitted);
                omitted += usize::from(child.is_none());
                child
            })
            .collect();
        Self {
            children,
            natives: natives
                .into_iter()
                .take(MAX_CHILDREN)
                .map(|native| clean.native(native))
                .collect(),
            omitted,
        }
    }

    /// Reads another computer's records. One this rein cannot read is left
    /// out rather than failing the move.
    pub(crate) fn receive(mut value: Value, redactor: &Redactor) -> Self {
        fn entries<T: serde::de::DeserializeOwned>(value: Value, lost: &mut usize) -> Vec<T> {
            let Value::Array(entries) = value else {
                return Vec::new();
            };
            entries
                .into_iter()
                .filter_map(|entry| {
                    let read = serde_json::from_value(entry).ok();
                    *lost += usize::from(read.is_none());
                    read
                })
                .collect()
        }
        let mut lost = 0;
        let mut list = |name: &str| value.get_mut(name).map(Value::take).unwrap_or_default();
        let (children, natives) = (list("children"), list("natives"));
        let children = entries(children, &mut lost);
        let natives = entries(natives, &mut lost);
        let home = SubagentRemote {
            machine_id: None,
            machine_name: SOMEWHERE.into(),
            reachable: false,
            last_seen: None,
            native_subagents: Vec::new(),
            subagents: Vec::new(),
        };
        let mut work = Self::collect(children, natives, lost, &home, redactor);
        work.fit(MAX_WORK_BYTES);
        if work.omitted > 0 {
            tracing::warn!(
                omitted = work.omitted,
                "left out subagent records of a moved thread"
            );
        }
        work
    }

    /// Brings the records under `budget` bytes of JSON: shorter texts first,
    /// then without the oldest.
    pub(crate) fn fit(&mut self, budget: usize) {
        let over =
            |work: &Self| serde_json::to_vec(work).map_or(usize::MAX, |bytes| bytes.len()) > budget;
        for max in [4_000, 1_000, 300] {
            if !over(self) {
                return;
            }
            self.shorten(max);
        }
        while !self.is_empty() && over(self) {
            if self.natives.pop().is_none() {
                self.children.pop();
            }
            self.omitted += 1;
        }
    }

    fn shorten(&mut self, max: usize) {
        fn native(subagent: &mut NativeSubagent, max: usize) {
            for text in [&mut subagent.prompt, &mut subagent.summary]
                .into_iter()
                .flatten()
            {
                *text = report(text, max);
            }
        }
        fn child(view: &mut SubagentView, max: usize) {
            view.task = cut(&view.task, max);
            if let SubagentContext::Summary { summary }
            | SubagentContext::Files {
                summary: Some(summary),
                ..
            } = &mut view.context
            {
                *summary = cut(summary, max);
            }
            if let Some(result) = &mut view.result {
                result.text = report(&result.text, max);
                result.files_changed.truncate(max / 50);
            }
            if let Some(remote) = &mut view.remote {
                remote
                    .native_subagents
                    .iter_mut()
                    .for_each(|nested| native(nested, max));
                remote
                    .subagents
                    .iter_mut()
                    .for_each(|nested| child(nested, max));
            }
        }
        self.natives.iter_mut().for_each(|n| native(n, max));
        self.children.iter_mut().for_each(|view| child(view, max));
    }

    /// What the conversation says about these records. It travels as an
    /// ordinary message, so the agent reads it in its handoff and an older
    /// rein, which ignores the records, still shows it.
    pub(crate) fn note(&self, computer: &str) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        for view in &self.children {
            lines.push(child_line(view));
            if let Some(remote) = &view.remote {
                lines.extend(
                    remote
                        .subagents
                        .iter()
                        .map(|nested| format!("  {}", child_line(nested))),
                );
            }
        }
        for native in &self.natives {
            let mut line = format!(
                "- {} [{}]",
                cut(&one_line(&native.title), 120),
                wire_name(&native.status)
            );
            push_report(&mut line, native.summary.as_deref());
            lines.push(line);
        }
        let mut note = format!(
            "Subagents of this thread that finished before it moved from {computer}, newest \
             first. Their own threads stayed where they ran, so they can't be followed up here.\n"
        );
        let total = lines.len();
        let mut shown = 0;
        for line in lines {
            // Room for the closing line.
            if note.len() + line.len() + 80 > MAX_NOTE {
                break;
            }
            note.push('\n');
            note.push_str(&line);
            shown += 1;
        }
        let hidden = total - shown + self.omitted;
        if hidden > 0 {
            note.push_str(&format!("\n- {hidden} more not listed here."));
        }
        Some(note)
    }

    /// The events that put the records on the moved thread, oldest first,
    /// under the turn that holds the note.
    pub(crate) fn into_events(self, thread: &ThreadId, turn: &TurnId) -> Vec<Event> {
        let mut events = Vec::new();
        for (slot, mut view) in self.children.into_iter().rev().enumerate() {
            view.subagent_id = carried_id(&slot.to_string(), thread);
            view.parent_thread_id = thread.clone();
            if let Some(remote) = &mut view.remote {
                for (nested, child) in remote.subagents.iter_mut().enumerate() {
                    child.subagent_id = carried_id(&format!("{slot}.{nested}"), thread);
                }
            }
            events.push(Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                item: Item::Delegated {
                    item_id: format!("item_{}", view.subagent_id),
                    subagent_id: view.subagent_id.clone(),
                    thread_id: view.child_thread_id.clone(),
                    task: view.task.clone(),
                    harness: view.harness,
                    host: view.host.clone(),
                    model: view.model.clone(),
                    state: view.state,
                    agent_state: view.agent_state,
                },
                at: Some(view.finished_at.unwrap_or(view.created_at)),
            });
            events.push(Event::SubagentFinished {
                parent_thread_id: thread.clone(),
                subagent: view,
            });
        }
        events.extend(self.natives.into_iter().rev().map(|subagent| {
            Event::NativeSubagentUpdated {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                subagent,
            }
        }));
        events
    }
}

impl ThreadManager {
    /// The records `thread` brought from another computer. `None` when it
    /// never moved here, which costs no read of its journal.
    pub(crate) async fn carried_subagents(
        &self,
        thread: &ThreadId,
    ) -> Result<Option<Vec<SubagentView>>, ManagerError> {
        let Ok(handle) = self.inner.handle(thread).await else {
            return Ok(None);
        };
        if handle.lock().await.meta.moves.project.is_none() {
            return Ok(None);
        }
        let events = self
            .inner
            .journal
            .read_wire_since(thread, 0)
            .await
            .map_err(|error| ManagerError::Internal(error.to_string()))?;
        Ok(Some(
            events
                .into_iter()
                .filter_map(|wire| match wire.event {
                    Event::SubagentFinished { subagent, .. }
                        if thread_of(&subagent.subagent_id).as_ref() == Some(thread) =>
                    {
                        Some(subagent)
                    }
                    _ => None,
                })
                .collect(),
        ))
    }
}

/// Redacts and bounds one computer's records.
struct Cleaner<'a> {
    redactor: &'a Redactor,
    /// The computer a record belongs to when it names none.
    home: &'a SubagentRemote,
}

impl Cleaner<'_> {
    fn child(&self, view: SubagentView, omitted: &mut usize) -> Option<SubagentView> {
        self.view(view, true, omitted)
    }

    /// One record, or `None` while its work goes on. Every field is named, so
    /// a new one does not compile until it is decided here whether it travels.
    fn view(&self, view: SubagentView, top: bool, omitted: &mut usize) -> Option<SubagentView> {
        let SubagentView {
            subagent_id,
            parent_thread_id,
            child_thread_id,
            task,
            harness,
            host,
            model,
            isolation,
            // A path on the other computer means nothing here.
            workspace_path: _,
            branch,
            depth,
            state,
            agent_state: _,
            progress,
            budget,
            context,
            // Which account or key ran it stays there.
            credential: _,
            created_at,
            started_at,
            finished_at,
            result,
            remote,
            nested,
            launch,
        } = view;
        if !state.is_terminal() {
            return None;
        }
        let mut lists = nested.unwrap_or_default();
        let machine = match remote {
            Some(remote) => {
                lists.native_subagents.extend(remote.native_subagents);
                lists.subagents.extend(remote.subagents);
                Some((remote.machine_id, remote.machine_name))
            }
            // A nested child without a computer of its own ran on its
            // parent's.
            None => top.then(|| (self.home.machine_id.clone(), self.home.machine_name.clone())),
        };
        if !top {
            lists = Default::default();
        }
        *omitted += lists.native_subagents.len().saturating_sub(MAX_NESTED)
            + lists.subagents.len().saturating_sub(MAX_NESTED);
        let native_subagents = lists
            .native_subagents
            .into_iter()
            .take(MAX_NESTED)
            .map(|native| self.native(native))
            .collect();
        let mut subagents = Vec::new();
        for child in lists.subagents.into_iter().take(MAX_NESTED) {
            match self.view(child, false, omitted) {
                Some(child) => subagents.push(child),
                None => *omitted += 1,
            }
        }
        let computer = machine
            .as_ref()
            .map_or(self.home.machine_name.as_str(), |(_, name)| name.as_str());
        let result = self.result(result.unwrap_or_default(), computer);
        Some(SubagentView {
            subagent_id: SubagentId::new(self.line(subagent_id.as_str())),
            parent_thread_id: ThreadId::new(self.line(parent_thread_id.as_str())),
            child_thread_id: child_thread_id.map(|id| ThreadId::new(self.line(id.as_str()))),
            task: self.body(&task, MAX_TASK),
            harness,
            host: HostId::new(self.line(host.as_str())),
            model: self.line(&model),
            isolation,
            workspace_path: String::new(),
            branch: branch.map(|branch| self.line(&branch)),
            depth: depth.clamp(1, 16),
            state,
            agent_state: match state {
                SubagentState::Completed => AgentState::Done,
                SubagentState::Cancelled => AgentState::Idle,
                _ => AgentState::Error,
            },
            progress: SubagentProgress {
                current: None,
                elapsed_ms: elapsed(created_at, finished_at),
                ..progress
            },
            budget,
            context: self.context(context),
            credential: SubagentCredential {
                label: String::new(),
                shared_with_parent: false,
            },
            created_at,
            started_at,
            finished_at,
            result: Some(result),
            remote: machine.map(|(machine_id, machine_name)| SubagentRemote {
                machine_id: machine_id.map(|id| self.line(&id)),
                machine_name: self.line(&machine_name),
                reachable: false,
                last_seen: None,
                native_subagents,
                subagents,
            }),
            nested: None,
            // The name and role say what it was for. Its mode, its agent and
            // its request id would only matter to a run, and there is none.
            launch: SubagentLaunch {
                title: launch.title.map(|title| self.line(&title)),
                role: launch.role.map(|role| self.line(&role)),
                ..SubagentLaunch::default()
            },
        })
    }

    fn result(&self, result: SubagentResult, computer: &str) -> SubagentResult {
        let SubagentResult {
            text,
            usage,
            files_changed,
            error,
            landing,
        } = result;
        let landing = landing.unwrap_or_else(|| SubagentLanding {
            computer: computer.to_owned(),
            ..SubagentLanding::default()
        });
        SubagentResult {
            text: report(&self.body(&text, usize::MAX), MAX_REPORT),
            usage,
            files_changed: files_changed
                .into_iter()
                .take(MAX_FILES)
                .map(|change| SubagentFileChange {
                    path: self.line(&change.path),
                    status: cut(&one_line(&change.status), 8),
                })
                .collect(),
            error: error.map(|error| self.body(&error, MAX_SUMMARY)),
            landing: Some(SubagentLanding {
                state: landing.state,
                commit: landing.commit.filter(|commit| is_commit(commit)),
                remote_ref: landing.remote_ref.map(|name| self.line(&name)),
                computer: self.line(&landing.computer),
            }),
        }
    }

    fn context(&self, context: SubagentContext) -> SubagentContext {
        match context {
            SubagentContext::None => SubagentContext::None,
            SubagentContext::Summary { summary } => SubagentContext::Summary {
                summary: self.body(&summary, MAX_SUMMARY),
            },
            SubagentContext::Files { paths, summary } => SubagentContext::Files {
                paths: paths
                    .iter()
                    .take(MAX_FILES)
                    .map(|path| self.line(path))
                    .collect(),
                summary: summary.map(|summary| self.body(&summary, MAX_SUMMARY)),
            },
        }
    }

    /// One of the harness's own subagents. Its session, its tool call and
    /// what it was doing stay on the other computer.
    fn native(&self, subagent: NativeSubagent) -> NativeSubagent {
        let NativeSubagent {
            task_id,
            tool_call_id: _,
            title,
            prompt,
            agent_type,
            model,
            status,
            background: _,
            depth,
            parent_task_id,
            started_at,
            finished_at,
            activity: _,
            tool_uses,
            tokens,
            summary,
            harness,
            session_id: _,
        } = subagent;
        NativeSubagent {
            task_id: self.line(&task_id),
            tool_call_id: None,
            title: self.line(&title),
            prompt: prompt.map(|text| report(&self.body(&text, usize::MAX), MAX_NATIVE_TEXT)),
            agent_type: agent_type.map(|text| self.line(&text)),
            model: model.map(|text| self.line(&text)),
            // The session that ran it ended with the move.
            status: if status.is_terminal() {
                status
            } else {
                NativeSubagentStatus::Stopped
            },
            background: false,
            depth: depth.clamp(1, 16),
            parent_task_id: parent_task_id.map(|id| self.line(&id)),
            started_at,
            finished_at: finished_at.or(Some(started_at)),
            activity: None,
            tool_uses,
            tokens,
            summary: summary.map(|text| report(&self.body(&text, usize::MAX), MAX_NATIVE_TEXT)),
            harness,
            session_id: None,
        }
    }

    fn line(&self, value: &str) -> String {
        cut(&one_line(&self.redactor.redact(value)), MAX_LINE)
    }

    /// `value` redacted before it is cut, so a cut never hides half a secret
    /// from the redactor.
    fn body(&self, value: &str, max: usize) -> String {
        let clean: String = self
            .redactor
            .redact(value)
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        cut(&clean, max)
    }
}

fn elapsed(created: DateTime<Utc>, finished: Option<DateTime<Utc>>) -> u64 {
    finished
        .and_then(|finished| u64::try_from((finished - created).num_milliseconds()).ok())
        .unwrap_or_default()
}

fn is_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn one_line(value: &str) -> String {
    value
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn cut(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut short: String = value.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// `text` within `max` characters, saying so when it was cut. Cutting a
/// report again to the same length leaves it as it is.
fn report(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let text = text.strip_suffix(SHORTENED).unwrap_or(text);
    let room = max.saturating_sub(SHORTENED.len());
    format!("{}{SHORTENED}", cut(text, room))
}

/// How `value` is written on the wire (`budget_exceeded`).
fn wire_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn push_report(line: &mut String, text: Option<&str>) {
    let text = one_line(text.unwrap_or_default());
    if !text.is_empty() {
        line.push_str(" Report: ");
        line.push_str(&cut(&text, NOTE_REPORT));
    }
}

fn child_line(view: &SubagentView) -> String {
    use rein_protocol::SubagentLandingState as State;
    let name = view.launch.title.as_deref().unwrap_or(&view.task);
    let mut line = format!(
        "- {} [{}]",
        cut(&one_line(name), 120),
        wire_name(&view.state)
    );
    let result = view.result.as_ref();
    let landing = result.and_then(|result| result.landing.as_ref());
    if let (Some(branch), Some(landing)) = (&view.branch, landing) {
        let commit = landing
            .commit
            .as_deref()
            .and_then(|commit| commit.get(..12))
            .map(|commit| format!(" at {commit}"))
            .unwrap_or_default();
        let place = match landing.state {
            State::InThread => "its commits are in this thread's branch".to_owned(),
            State::Pushed => match &landing.remote_ref {
                Some(remote) => format!("not in this thread's branch; pushed to {remote}"),
                None => "not in this thread's branch; pushed".to_owned(),
            },
            State::LeftBehind => {
                format!("not in this thread's branch; only on {}", landing.computer)
            }
            State::Missing => "the branch no longer exists".to_owned(),
            State::Unknown => format!("not checked; it ran on {}", landing.computer),
        };
        line.push_str(&format!(" Branch {branch}{commit}: {place}."));
    }
    push_report(
        &mut line,
        result.and_then(|result| match result.error.as_deref() {
            Some(error) => Some(error),
            None => Some(result.text.as_str()),
        }),
    );
    line
}

#[cfg(test)]
pub(crate) mod tests;
