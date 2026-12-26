//! Codex's own subagents, read from the app-server stream (ADR-156).
//!
//! Codex runs each subagent as its own thread inside the same app-server
//! process. Probed against Codex 0.177.3:
//!
//! - the parent thread reports a `subAgentActivity` item: `kind: "started"`
//!   with the child's `agentThreadId`, its `agentPath` (`/root/create_sub_txt`),
//!   `model` and `reasoningEffort`; `kind: "completed"` (or `"interrupted"`)
//!   when the child's turn ends; `kind: "interacted"` when the parent writes to
//!   it again;
//! - a `collabAgentToolCall` item for the collaboration tools (`spawnAgent`
//!   on older and v2 builds, with `receiverThreadIds`, `prompt` and `model`;
//!   `wait`, `closeAgent`, ...), whose `agentsStates` names each child's
//!   status;
//! - the child thread's own notifications (`turn/started`, `item/*`, deltas,
//!   `thread/tokenUsage/updated`, `turn/completed`) on the same stdout,
//!   tagged with the child's `threadId`.
//!
//! The child's notifications are not the parent's turn: fed to the parent's
//! parser they would add the child's text to the parent's reply and its
//! `turn/completed` would end the parent's turn. [`CodexSubagentTracker::route`]
//! keeps them apart and turns them into [`HarnessEvent::NativeSubagent`] views.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use rein_protocol::{HarnessKind, NativeSubagent, NativeSubagentStatus};
use serde_json::Value;

use crate::HarnessEvent;

/// The most subagents one session remembers; the oldest finished go first.
const MAX_AGENTS: usize = 256;
/// How much of a prompt, activity or report a view keeps.
const TEXT_CHARS: usize = 2_000;

/// Where one stdout notification belongs.
#[derive(Debug)]
pub(crate) enum Route {
    /// The session's own thread: the parser reads it. Any subagent views it
    /// changed come along.
    Parent(Vec<HarnessEvent>),
    /// A subagent's thread: only these views go out.
    Child(Vec<HarnessEvent>),
}

#[derive(Debug, Default)]
struct Child {
    view: Option<NativeSubagent>,
    /// The child's open turn, which a stop interrupts.
    turn_id: Option<String>,
    /// Its newest reply, the report once it finishes.
    last_reply: Option<String>,
    /// Approvals it asked for that are still open.
    waiting: usize,
    /// What each open `fileChange` item of its turn changes, by item id, for
    /// the approval that names only the item (ADR-252).
    file_changes: HashMap<String, String>,
}

/// Codex's subagents for one session.
#[derive(Debug, Default)]
pub(crate) struct CodexSubagentTracker {
    children: BTreeMap<String, Child>,
    order: Vec<String>,
    /// The session's own thread id, for the views' transcript lookup.
    session_id: Option<String>,
    /// Approval ids by the subagent that asked.
    approvals: HashMap<String, String>,
}

impl CodexSubagentTracker {
    /// Routes one notification. `own` is the session's own thread id.
    pub(crate) fn route(&mut self, own: Option<&str>, value: &Value, now: DateTime<Utc>) -> Route {
        if let Some(own) = own
            && self.session_id.as_deref() != Some(own)
        {
            self.session_id = Some(own.to_owned());
        }
        let method = value["method"].as_str().unwrap_or_default();
        let params = &value["params"];
        // A subagent's thread can announce itself too; it must not become
        // the session's own thread.
        if method == "thread/started"
            && let (Some(own), Some(started)) = (own, params["thread"]["id"].as_str())
            && started != own
        {
            return Route::Child(Vec::new());
        }
        let thread = params["threadId"].as_str();
        let is_child = match (thread, own) {
            (Some(thread), Some(own)) => thread != own,
            // Before the session knows its own id, only a known child is one.
            (Some(thread), None) => self.children.contains_key(thread),
            _ => false,
        };
        if is_child {
            let thread = thread.unwrap_or_default().to_owned();
            return Route::Child(self.on_child(&thread, method, params, now));
        }
        Route::Parent(self.on_parent(method, params, now))
    }

    /// The child thread's open turn, for a stop.
    pub(crate) fn child_turn(&self, task_id: &str) -> Option<&str> {
        self.children.get(task_id)?.turn_id.as_deref()
    }

    /// Whether `thread` is one of this session's subagents.
    pub(crate) fn knows(&self, thread: &str) -> bool {
        self.children
            .get(thread)
            .is_some_and(|child| child.view.is_some())
    }

    /// The files an open `fileChange` item of `thread` changes.
    pub(crate) fn open_file_changes(&self, thread: &str, item_id: &str) -> Option<String> {
        self.children
            .get(thread)?
            .file_changes
            .get(item_id)
            .cloned()
    }

    /// Records that a subagent asked for an approval; the view now reads as
    /// waiting on the person.
    pub(crate) fn note_asked(&mut self, thread: &str, approval_id: &str) -> Option<HarnessEvent> {
        let child = self.children.get_mut(thread)?;
        child.waiting += 1;
        self.approvals
            .insert(approval_id.to_owned(), thread.to_owned());
        self.restate(thread)
    }

    /// Records that an approval was answered or dropped.
    pub(crate) fn note_answered(&mut self, approval_id: &str) -> Option<HarnessEvent> {
        let thread = self.approvals.remove(approval_id)?;
        let child = self.children.get_mut(&thread)?;
        child.waiting = child.waiting.saturating_sub(1);
        self.restate(&thread)
    }

    fn restate(&mut self, thread: &str) -> Option<HarnessEvent> {
        let child = self.children.get_mut(thread)?;
        let view = child.view.as_mut()?;
        if view.status.is_terminal() {
            return None;
        }
        let status = if child.waiting > 0 {
            NativeSubagentStatus::AwaitingApproval
        } else {
            NativeSubagentStatus::Running
        };
        if view.status == status {
            return None;
        }
        view.status = status;
        Some(event(view))
    }

    fn on_parent(&mut self, method: &str, params: &Value, now: DateTime<Utc>) -> Vec<HarnessEvent> {
        if !matches!(method, "item/started" | "item/completed") {
            return Vec::new();
        }
        self.on_item(None, &params["item"], now)
    }

    /// A collaboration item, from the parent or from a child that runs its
    /// own subagents (`owner`).
    fn on_item(
        &mut self,
        owner: Option<&str>,
        item: &Value,
        now: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        match item["type"].as_str().unwrap_or_default() {
            "subAgentActivity" => {
                let Some(thread) = item["agentThreadId"].as_str().filter(|id| !id.is_empty())
                else {
                    return Vec::new();
                };
                match item["kind"].as_str().unwrap_or_default() {
                    "started" | "interacted" => {
                        let started = item["startedAtMs"]
                            .as_i64()
                            .and_then(DateTime::<Utc>::from_timestamp_millis)
                            .unwrap_or(now);
                        self.start(
                            thread,
                            Start {
                                owner,
                                tool_call_id: item["id"].as_str(),
                                title: title_from_path(item["agentPath"].as_str()),
                                prompt: None,
                                model: item["model"].as_str(),
                                at: started,
                            },
                        )
                    }
                    "completed" => self.finish(thread, NativeSubagentStatus::Completed, now),
                    "interrupted" => self.finish(thread, NativeSubagentStatus::Stopped, now),
                    _ => Vec::new(),
                }
            }
            "collabAgentToolCall" => {
                let mut events = Vec::new();
                if item["tool"].as_str() == Some("spawnAgent") {
                    for thread in item["receiverThreadIds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        let prompt = item["prompt"].as_str();
                        events.extend(self.start(
                            thread,
                            Start {
                                owner,
                                tool_call_id: item["id"].as_str(),
                                title: prompt.map(first_line).unwrap_or_default(),
                                prompt,
                                model: item["model"].as_str(),
                                at: now,
                            },
                        ));
                    }
                }
                if let Some(states) = item["agentsStates"].as_object() {
                    for (thread, state) in states {
                        let status = match state["status"].as_str().unwrap_or_default() {
                            "completed" => NativeSubagentStatus::Completed,
                            "errored" | "notFound" => NativeSubagentStatus::Failed,
                            "interrupted" | "shutdown" => NativeSubagentStatus::Stopped,
                            _ => continue,
                        };
                        if let Some(message) = state["message"].as_str()
                            && let Some(child) = self.children.get_mut(thread)
                            && !message.trim().is_empty()
                        {
                            child.last_reply = Some(message.to_owned());
                        }
                        events.extend(self.finish(thread, status, now));
                    }
                }
                events
            }
            _ => Vec::new(),
        }
    }

    fn on_child(
        &mut self,
        thread: &str,
        method: &str,
        params: &Value,
        now: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        match method {
            "turn/started" => {
                let child = self.children.entry(thread.to_owned()).or_default();
                child.turn_id = params["turn"]["id"].as_str().map(str::to_owned);
                if let Some(view) = child.view.as_mut()
                    && view.status.is_terminal()
                {
                    // Written to again: it works once more.
                    view.status = NativeSubagentStatus::Running;
                    view.finished_at = None;
                    events.push(event(view));
                }
            }
            "turn/completed" => {
                if let Some(child) = self.children.get_mut(thread) {
                    child.turn_id = None;
                }
                let status = match params["turn"]["status"].as_str().unwrap_or_default() {
                    "failed" => NativeSubagentStatus::Failed,
                    "interrupted" => NativeSubagentStatus::Stopped,
                    _ => NativeSubagentStatus::Completed,
                };
                events.extend(self.finish(thread, status, now));
            }
            "thread/tokenUsage/updated" => {
                let total = params["tokenUsage"]["total"]["totalTokens"].as_u64();
                if let Some(view) = self.view_mut(thread)
                    && let Some(total) = total
                    && view.tokens != total
                {
                    view.tokens = total;
                    events.push(event(view));
                }
            }
            "item/started" | "item/completed" => {
                let item = &params["item"];
                let completed = method == "item/completed";
                // A child's own subagents nest under it.
                events.extend(self.on_item(Some(thread), item, now));
                let kind = item["type"].as_str().unwrap_or_default();
                if kind == "agentMessage" && completed {
                    let text = item["text"].as_str().unwrap_or_default().trim().to_owned();
                    if let Some(child) = self.children.get_mut(thread)
                        && !text.is_empty()
                    {
                        child.last_reply = Some(text);
                    }
                    return events;
                }
                if kind == "fileChange"
                    && let Some(child) = self.children.get_mut(thread)
                    && let Some(id) = item["id"].as_str()
                {
                    if completed {
                        child.file_changes.remove(id);
                    } else if let Some(files) =
                        super::protocol::describe_file_changes(&item["changes"])
                    {
                        child.file_changes.insert(id.to_owned(), files);
                    }
                }
                let activity = match kind {
                    "commandExecution" => item["command"].as_str().map(first_line),
                    "fileChange" => Some("Editing files".to_owned()),
                    "mcpToolCall" => item["tool"].as_str().map(str::to_owned),
                    "webSearch" => item["query"].as_str().map(first_line),
                    "dynamicToolCall" => item["tool"].as_str().map(str::to_owned),
                    "imageGeneration" => Some("Generating an image".to_owned()),
                    _ => None,
                };
                if let Some(view) = self.view_mut(thread)
                    && !view.status.is_terminal()
                {
                    let before = view.clone();
                    if let Some(activity) = activity.filter(|text| !text.is_empty()) {
                        if !completed {
                            view.activity = Some(shorten(&activity));
                        } else if matches!(
                            kind,
                            "commandExecution"
                                | "fileChange"
                                | "mcpToolCall"
                                | "webSearch"
                                | "dynamicToolCall"
                                | "imageGeneration"
                        ) {
                            view.tool_uses = view.tool_uses.saturating_add(1);
                        }
                    }
                    if *view != before {
                        events.push(event(view));
                    }
                }
            }
            _ => {}
        }
        events
    }

    fn view_mut(&mut self, thread: &str) -> Option<&mut NativeSubagent> {
        self.children.get_mut(thread)?.view.as_mut()
    }

    fn start(&mut self, thread: &str, start: Start<'_>) -> Vec<HarnessEvent> {
        let parent_depth = start
            .owner
            .and_then(|owner| self.children.get(owner))
            .and_then(|owner| owner.view.as_ref())
            .map(|view| view.depth);
        let session_id = self.session_id.clone();
        let known = self.children.contains_key(thread);
        let child = self.children.entry(thread.to_owned()).or_default();
        let fresh = child.view.is_none();
        let view = child.view.get_or_insert_with(|| NativeSubagent {
            task_id: thread.to_owned(),
            tool_call_id: start.tool_call_id.map(str::to_owned),
            title: String::new(),
            prompt: None,
            agent_type: None,
            model: None,
            status: NativeSubagentStatus::Running,
            background: true,
            depth: parent_depth.map_or(1, |depth| depth.saturating_add(1)),
            parent_task_id: start.owner.map(str::to_owned),
            started_at: start.at,
            finished_at: None,
            activity: None,
            tool_uses: 0,
            tokens: 0,
            summary: None,
            harness: Some(HarnessKind::Codex),
            session_id,
        });
        let before = view.clone();
        if view.title.is_empty() && !start.title.is_empty() {
            view.title = start.title;
        }
        if view.prompt.is_none() {
            view.prompt = start.prompt.map(shorten);
        }
        if let Some(model) = start.model.filter(|model| !model.is_empty()) {
            view.model = Some(model.to_owned());
        }
        if view.status.is_terminal() {
            view.status = NativeSubagentStatus::Running;
            view.finished_at = None;
        }
        if view.title.is_empty() {
            view.title = "Subagent".to_owned();
        }
        let changed = fresh || *view != before;
        let out = changed.then(|| event(view));
        if !known {
            self.order.push(thread.to_owned());
            self.prune();
        }
        out.into_iter().collect()
    }

    fn finish(
        &mut self,
        thread: &str,
        status: NativeSubagentStatus,
        now: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        let Some(child) = self.children.get_mut(thread) else {
            return Vec::new();
        };
        child.waiting = 0;
        child.file_changes.clear();
        // Whatever it was still asking is withdrawn with it; its siblings'
        // questions stay.
        let mut withdrawn: Vec<String> = self
            .approvals
            .iter()
            .filter(|(_, asker)| asker.as_str() == thread)
            .map(|(approval_id, _)| approval_id.clone())
            .collect();
        withdrawn.sort();
        for approval_id in &withdrawn {
            self.approvals.remove(approval_id);
        }
        let mut out: Vec<HarnessEvent> = withdrawn
            .into_iter()
            .map(|approval_id| HarnessEvent::ApprovalWithdrawn { approval_id })
            .collect();
        let report = child.last_reply.as_deref().map(shorten);
        let Some(view) = child.view.as_mut() else {
            return out;
        };
        let before = view.clone();
        // A stop or a failure is the final word over a completion.
        if !(view.status.is_terminal() && status == NativeSubagentStatus::Completed) {
            view.status = status;
        }
        if view.finished_at.is_none() {
            view.finished_at = Some(now);
        }
        if report.is_some() {
            view.summary = report;
        }
        view.activity = None;
        if *view != before {
            out.push(event(view));
        }
        out
    }

    fn prune(&mut self) {
        while self.children.len() > MAX_AGENTS {
            let Some(index) = self.order.iter().position(|id| {
                self.children
                    .get(id)
                    .and_then(|child| child.view.as_ref())
                    .is_none_or(|view| view.status.is_terminal())
            }) else {
                return;
            };
            let id = self.order.remove(index);
            self.children.remove(&id);
        }
    }
}

struct Start<'a> {
    owner: Option<&'a str>,
    tool_call_id: Option<&'a str>,
    title: String,
    prompt: Option<&'a str>,
    model: Option<&'a str>,
    at: DateTime<Utc>,
}

fn event(view: &NativeSubagent) -> HarnessEvent {
    HarnessEvent::NativeSubagent {
        subagent: Box::new(view.clone()),
    }
}

/// `/root/create_sub_txt` reads as "create sub txt".
fn title_from_path(path: Option<&str>) -> String {
    path.and_then(|path| path.rsplit('/').find(|part| !part.is_empty()))
        .map(|name| name.replace(['_', '-'], " "))
        .unwrap_or_default()
}

fn first_line(text: &str) -> String {
    shorten(text.lines().next().unwrap_or_default().trim())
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
    use serde_json::json;

    const OWN: &str = "parent-thread";
    const CHILD: &str = "child-thread";

    fn at() -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_797_219_913, 0).unwrap()
    }

    fn views(route: Route) -> (bool, Vec<NativeSubagent>) {
        let (child, events) = match route {
            Route::Parent(events) => (false, events),
            Route::Child(events) => (true, events),
        };
        let views = events
            .into_iter()
            .map(|event| match event {
                HarnessEvent::NativeSubagent { subagent } => *subagent,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        (child, views)
    }

    // Notifications copied from a Codex 0.177.3 probe, trimmed.
    fn started() -> Value {
        json!({"method":"item/completed","params":{"threadId":OWN,"item":{"type":"subAgentActivity","model":"gpt-6-luna","reasoningEffort":"medium","id":"call_1","kind":"started","agentThreadId":CHILD,"agentPath":"/root/create_sub_txt","startedAtMs":1797219913715_i64}}})
    }

    #[test]
    fn a_spawned_subagent_is_reported_and_its_thread_kept_apart() {
        let mut tracker = CodexSubagentTracker::default();
        let (child, started) = views(tracker.route(Some(OWN), &started(), at()));
        assert!(!child, "the activity item is the parent's");
        let view = &started[0];
        assert_eq!(view.task_id, CHILD);
        assert_eq!(view.title, "create sub txt");
        assert_eq!(view.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(view.tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(view.harness, Some(HarnessKind::Codex));
        assert_eq!(view.session_id.as_deref(), Some(OWN));
        assert_eq!(view.status, NativeSubagentStatus::Running);

        // The child's own stream never reaches the parent's parser.
        let turn =
            json!({"method":"turn/started","params":{"threadId":CHILD,"turn":{"id":"turn-c"}}});
        assert!(matches!(
            tracker.route(Some(OWN), &turn, at()),
            Route::Child(_)
        ));
        assert_eq!(tracker.child_turn(CHILD), Some("turn-c"));
        let delta = json!({"method":"item/agentMessage/delta","params":{"threadId":CHILD,"delta":"Created"}});
        assert!(
            matches!(tracker.route(Some(OWN), &delta, at()), Route::Child(events) if events.is_empty())
        );

        let command = json!({"method":"item/started","params":{"threadId":CHILD,"item":{"type":"commandExecution","id":"exec-1","command":"/bin/bash -lc 'printf hi > sub.txt'"}}});
        let (_, working) = views(tracker.route(Some(OWN), &command, at()));
        assert_eq!(
            working[0].activity.as_deref(),
            Some("/bin/bash -lc 'printf hi > sub.txt'")
        );
        let done_command = json!({"method":"item/completed","params":{"threadId":CHILD,"item":{"type":"commandExecution","id":"exec-1","command":"x","status":"completed"}}});
        let (_, counted) = views(tracker.route(Some(OWN), &done_command, at()));
        assert_eq!(counted[0].tool_uses, 1);

        let usage = json!({"method":"thread/tokenUsage/updated","params":{"threadId":CHILD,"tokenUsage":{"total":{"totalTokens":41141}}}});
        let (_, tokens) = views(tracker.route(Some(OWN), &usage, at()));
        assert_eq!(tokens[0].tokens, 41_141);

        let reply = json!({"method":"item/completed","params":{"threadId":CHILD,"item":{"type":"agentMessage","id":"m","text":"Created `sub.txt` containing `hi`."}}});
        tracker.route(Some(OWN), &reply, at());
        let end = json!({"method":"turn/completed","params":{"threadId":CHILD,"turn":{"id":"turn-c","status":"completed"}}});
        let (child, done) = views(tracker.route(Some(OWN), &end, at()));
        assert!(child);
        assert_eq!(done[0].status, NativeSubagentStatus::Completed);
        assert_eq!(
            done[0].summary.as_deref(),
            Some("Created `sub.txt` containing `hi`.")
        );
        assert!(done[0].finished_at.is_some());
        assert_eq!(tracker.child_turn(CHILD), None);

        // The parent's own frames still go to its parser.
        let own = json!({"method":"turn/completed","params":{"threadId":OWN,"turn":{"id":"t","status":"completed"}}});
        assert!(
            matches!(tracker.route(Some(OWN), &own, at()), Route::Parent(events) if events.is_empty())
        );
    }

    #[test]
    fn an_interrupted_or_errored_subagent_ends_that_way() {
        let mut tracker = CodexSubagentTracker::default();
        tracker.route(Some(OWN), &started(), at());
        let interrupted = json!({"method":"item/completed","params":{"threadId":OWN,"item":{"type":"subAgentActivity","id":"x","kind":"interrupted","agentThreadId":CHILD,"agentPath":"/root/a"}}});
        let (_, stopped) = views(tracker.route(Some(OWN), &interrupted, at()));
        assert_eq!(stopped[0].status, NativeSubagentStatus::Stopped);

        let mut tracker = CodexSubagentTracker::default();
        tracker.route(Some(OWN), &started(), at());
        let wait = json!({"method":"item/completed","params":{"threadId":OWN,"item":{"type":"collabAgentToolCall","id":"w","tool":"wait","status":"completed","senderThreadId":OWN,"receiverThreadIds":[],"agentsStates":{CHILD:{"status":"errored","message":"boom"}}}}});
        let (_, failed) = views(tracker.route(Some(OWN), &wait, at()));
        assert_eq!(failed[0].status, NativeSubagentStatus::Failed);
        assert_eq!(failed[0].summary.as_deref(), Some("boom"));
    }

    #[test]
    fn a_spawn_agent_call_names_its_prompt_and_nests_grandchildren() {
        let mut tracker = CodexSubagentTracker::default();
        let spawn = json!({"method":"item/started","params":{"threadId":OWN,"item":{"type":"collabAgentToolCall","id":"s","tool":"spawnAgent","status":"inProgress","senderThreadId":OWN,"receiverThreadIds":[CHILD],"prompt":"Check the styles\nthen report","model":"gpt-6-luna","agentsStates":{}}}});
        let (_, spawned) = views(tracker.route(Some(OWN), &spawn, at()));
        assert_eq!(spawned[0].title, "Check the styles");
        assert_eq!(
            spawned[0].prompt.as_deref(),
            Some("Check the styles\nthen report")
        );

        let nested = json!({"method":"item/completed","params":{"threadId":CHILD,"item":{"type":"subAgentActivity","id":"n","kind":"started","agentThreadId":"grandchild","agentPath":"/root/a/b"}}});
        let (_, grand) = views(tracker.route(Some(OWN), &nested, at()));
        assert_eq!(grand[0].parent_task_id.as_deref(), Some(CHILD));
        assert_eq!(grand[0].depth, 2);
    }

    /// The approval names only the item, so the item's files are kept while
    /// it is open.
    #[test]
    fn a_subagents_open_file_change_names_its_files() {
        let mut tracker = CodexSubagentTracker::default();
        tracker.route(Some(OWN), &started(), at());
        let item = |method: &str, id: &str| json!({"method":method,"params":{"threadId":CHILD,"item":{"type":"fileChange","id":id,"changes":[{"path":"src/a.rs","kind":{"type":"add"}}]}}});
        tracker.route(Some(OWN), &item("item/started", "p1"), at());
        tracker.route(Some(OWN), &item("item/started", "p2"), at());
        let files = Some("Create src/a.rs".to_owned());
        assert_eq!(tracker.open_file_changes(CHILD, "p1"), files);
        assert_eq!(tracker.open_file_changes(OWN, "p1"), None);
        tracker.route(Some(OWN), &item("item/completed", "p1"), at());
        assert_eq!(tracker.open_file_changes(CHILD, "p1"), None);
        assert_eq!(tracker.open_file_changes(CHILD, "p2"), files);
        let end = json!({"method":"turn/completed","params":{"threadId":CHILD,"turn":{"id":"turn-c","status":"completed"}}});
        tracker.route(Some(OWN), &end, at());
        assert_eq!(tracker.open_file_changes(CHILD, "p2"), None);
    }

    #[test]
    fn a_subagent_waits_while_its_approval_is_open() {
        let mut tracker = CodexSubagentTracker::default();
        tracker.route(Some(OWN), &started(), at());
        assert!(tracker.knows(CHILD));
        let waiting = tracker.note_asked(CHILD, "appr-1").unwrap();
        assert!(
            matches!(waiting, HarnessEvent::NativeSubagent { subagent } if subagent.status == NativeSubagentStatus::AwaitingApproval)
        );
        let running = tracker.note_answered("appr-1").unwrap();
        assert!(
            matches!(running, HarnessEvent::NativeSubagent { subagent } if subagent.status == NativeSubagentStatus::Running)
        );
        assert!(tracker.note_answered("appr-1").is_none());
    }

    /// A child stopped while it asks takes its questions with it; a
    /// sibling's stay open.
    #[test]
    fn a_stopped_subagent_withdraws_only_its_own_approvals() {
        const SIBLING: &str = "sibling-thread";
        let mut tracker = CodexSubagentTracker::default();
        tracker.route(Some(OWN), &started(), at());
        let sibling = json!({"method":"item/completed","params":{"threadId":OWN,"item":{"type":"subAgentActivity","id":"call_2","kind":"started","agentThreadId":SIBLING,"agentPath":"/root/other"}}});
        tracker.route(Some(OWN), &sibling, at());
        tracker.note_asked(CHILD, "appr-1");
        tracker.note_asked(SIBLING, "appr-2");
        let stop = json!({"method":"turn/completed","params":{"threadId":CHILD,"turn":{"id":"turn-c","status":"interrupted"}}});
        let Route::Child(events) = tracker.route(Some(OWN), &stop, at()) else {
            panic!("the child's frame");
        };
        let withdrawn: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, ["appr-1"]);
        assert!(tracker.note_answered("appr-1").is_none());
        assert!(
            tracker.note_answered("appr-2").is_some(),
            "the sibling still asks"
        );
    }
}
