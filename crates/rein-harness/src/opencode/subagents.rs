//! OpenCode's own subagents, read from the server's event stream (ADR-156).
//!
//! OpenCode runs a subagent as a child session on the same server. Probed
//! against OpenCode 2.5.1:
//!
//! - the parent calls its `subagent` tool (`task` on older builds) with
//!   `{agent, description, prompt}`; the call's `session.tool.progress`
//!   names the child in `metadata.sessionID`;
//! - `session.created` announces the child with `parentID`;
//! - `experimental.job.updated` reports `{kind: "subagent", childSessionID,
//!   sessionID (the parent), status, title, agent, time}` as it starts and
//!   ends;
//! - the child's own events (`session.step.*`, `session.tool.*`,
//!   `session.text.*`, `session.usage.updated`, `session.execution.*`,
//!   `permission.asked`) arrive on the same stream with the child's
//!   `sessionID`. A question's `form.created` names it inside the form
//!   (`data.form.sessionID`).
//!
//! The child's events are not the parent's turn: the parent's parser would
//! add the child's reply to the parent's and end the parent's turn on the
//! child's `session.execution.succeeded`. [`OpenCodeSubagentTracker::route`]
//! keeps them apart and turns them into [`HarnessEvent::NativeSubagent`] views.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use rein_protocol::{HarnessKind, NativeSubagent, NativeSubagentStatus};
use serde_json::Value;

use super::forms::GLOBAL_OWNER;
use crate::HarnessEvent;

const MAX_AGENTS: usize = 256;
const TEXT_CHARS: usize = 2_000;
/// The tool names that launch a subagent.
const LAUNCH_TOOLS: &[&str] = &["subagent", "task"];

/// Where one event belongs.
#[derive(Debug)]
pub(crate) enum Route {
    /// The session's own: the parser reads it. Views it changed come along.
    Parent(Vec<HarnessEvent>),
    /// A child session's; `asks` is set for a permission or a question the
    /// child asks, which the parser still turns into the card.
    Child {
        events: Vec<HarnessEvent>,
        asks: bool,
    },
}

#[derive(Debug, Default)]
struct Launch {
    prompt: Option<String>,
    title: Option<String>,
    agent: Option<String>,
}

#[derive(Debug, Default)]
struct Child {
    view: Option<NativeSubagent>,
    last_reply: Option<String>,
    waiting: usize,
}

/// The session an event belongs to.
pub(crate) fn event_session(value: &Value) -> Option<&str> {
    let data = &value["data"];
    if value["type"] == "form.created" {
        data["form"]["sessionID"].as_str()
    } else {
        data["sessionID"].as_str()
    }
}

/// OpenCode's subagents for one session.
#[derive(Debug, Default)]
pub(crate) struct OpenCodeSubagentTracker {
    children: BTreeMap<String, Child>,
    order: Vec<String>,
    /// The parent's subagent tool calls, by call id.
    launches: HashMap<String, Launch>,
    session_id: Option<String>,
    /// Open approvals by the child session that asked.
    approvals: HashMap<String, String>,
    /// Open approvals this session has replied to, until OpenCode confirms.
    replied: HashSet<String>,
    /// Approvals whose reply this session is sending right now.
    answering: HashSet<String>,
    /// Of those, the ones OpenCode confirmed while the reply was on its way.
    confirmed: HashSet<String>,
    /// What the permission rules have to follow (`permissions`).
    rules: RulesNews,
}

/// What happened that the sessions' permission rules depend on.
#[derive(Debug, Default)]
pub(crate) struct RulesNews {
    /// OpenCode's agents, and so their rules, changed.
    pub(crate) agents_changed: bool,
    /// Subagents that started or were given another agent.
    pub(crate) adopt: Vec<String>,
}

impl OpenCodeSubagentTracker {
    /// Routes one event value (`{type, data}`). `own` is the session's id.
    pub(crate) fn route(&mut self, own: Option<&str>, value: &Value, now: DateTime<Utc>) -> Route {
        if let Some(own) = own
            && self.session_id.as_deref() != Some(own)
        {
            self.session_id = Some(own.to_owned());
        }
        let kind = value["type"].as_str().unwrap_or_default();
        let data = &value["data"];
        let at = value["created"]
            .as_f64()
            .and_then(|ms| DateTime::<Utc>::from_timestamp_millis(ms as i64))
            .unwrap_or(now);
        let session = event_session(value);
        // A child's announcement names its parent: it is how a subagent is
        // first seen.
        if kind == "session.created" && data["parentID"].is_string() {
            return Route::Parent(self.on_parent(kind, data, at));
        }
        let is_child = match (session, own) {
            // Filed under no session: the thread's own (see `forms`).
            (Some(GLOBAL_OWNER), _) => false,
            (Some(session), Some(own)) => session != own,
            (Some(session), None) => self.children.contains_key(session),
            _ => false,
        };
        if is_child {
            let session = session.unwrap_or_default().to_owned();
            let asks = matches!(kind, "permission.asked" | "form.created");
            return Route::Child {
                events: self.on_child(&session, kind, data, at),
                asks,
            };
        }
        Route::Parent(self.on_parent(kind, data, at))
    }

    /// Whether `session` is one of this session's subagents.
    pub(crate) fn knows(&self, session: &str) -> bool {
        self.children
            .get(session)
            .is_some_and(|child| child.view.is_some())
    }

    /// The subagent sessions still running or waiting.
    pub(crate) fn live_children(&self) -> Vec<String> {
        self.children
            .iter()
            .filter(|(_, child)| {
                child
                    .view
                    .as_ref()
                    .is_some_and(|view| !view.status.is_terminal())
            })
            .map(|(session, _)| session.clone())
            .collect()
    }

    /// Every subagent session, and whether it is still running or waiting.
    /// A finished one can be written to again.
    pub(crate) fn children(&self) -> Vec<(String, bool)> {
        self.children
            .iter()
            .filter_map(|(session, child)| {
                let view = child.view.as_ref()?;
                Some((session.clone(), !view.status.is_terminal()))
            })
            .collect()
    }

    /// What the permission rules have to follow since the last call.
    pub(crate) fn take_rules_news(&mut self) -> RulesNews {
        std::mem::take(&mut self.rules)
    }

    /// The subagents' open approvals, as `(approval, session)`.
    pub(crate) fn open_approvals(&self) -> Vec<(String, String)> {
        self.approvals
            .iter()
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect()
    }

    /// The child session an approval belongs to, while it is open.
    pub(crate) fn approval_session(&self, approval_id: &str) -> Option<&str> {
        self.approvals.get(approval_id).map(String::as_str)
    }

    /// Records that a child asked for an approval.
    pub(crate) fn note_asked(&mut self, session: &str, approval_id: &str) -> Option<HarnessEvent> {
        let child = self.children.get_mut(session)?;
        child.waiting += 1;
        self.approvals
            .insert(approval_id.to_owned(), session.to_owned());
        self.restate(session)
    }

    /// Records that this session's reply to an approval went through; the
    /// approval stays open until OpenCode confirms it (`permission.replied`).
    pub(crate) fn note_replied(&mut self, approval_id: &str) {
        if self.approvals.contains_key(approval_id) {
            self.replied.insert(approval_id.to_owned());
        }
    }

    /// Records that this session is sending its reply to an approval: a
    /// `permission.replied` meanwhile confirms it instead of withdrawing it.
    pub(crate) fn note_answering(&mut self, approval_id: &str) {
        self.confirmed.remove(approval_id);
        self.answering.insert(approval_id.to_owned());
    }

    /// The reply came back (or gave up). Returns whether OpenCode confirmed
    /// it on its event stream in the meantime.
    pub(crate) fn finish_answering(&mut self, approval_id: &str) -> bool {
        self.answering.remove(approval_id);
        self.confirmed.remove(approval_id)
    }

    /// Records that an approval was answered.
    pub(crate) fn note_answered(&mut self, approval_id: &str) -> Option<HarnessEvent> {
        self.replied.remove(approval_id);
        let session = self.approvals.remove(approval_id)?;
        let child = self.children.get_mut(&session)?;
        child.waiting = child.waiting.saturating_sub(1);
        self.restate(&session)
    }

    fn restate(&mut self, session: &str) -> Option<HarnessEvent> {
        let child = self.children.get_mut(session)?;
        let view = child.view.as_mut()?;
        if view.status.is_terminal() {
            return None;
        }
        let status = if child.waiting > 0 {
            NativeSubagentStatus::AwaitingApproval
        } else {
            NativeSubagentStatus::Running
        };
        (view.status != status).then(|| {
            view.status = status;
            event(view)
        })
    }

    fn on_parent(&mut self, kind: &str, data: &Value, at: DateTime<Utc>) -> Vec<HarnessEvent> {
        match kind {
            "session.tool.called" => {
                self.remember_launch(data);
                Vec::new()
            }
            "session.tool.progress" => self.link_launch(None, data, at),
            "session.created" => {
                // A child announces itself with its parent.
                let (Some(child), Some(parent)) =
                    (data["sessionID"].as_str(), data["parentID"].as_str())
                else {
                    return Vec::new();
                };
                if Some(parent) == self.session_id.as_deref() || self.knows(parent) {
                    let owner = (Some(parent) != self.session_id.as_deref()).then_some(parent);
                    return self.start(child, owner, None, at);
                }
                Vec::new()
            }
            "experimental.job.updated" => self.on_job(&data["info"], at),
            "agent.updated" => {
                self.rules.agents_changed = true;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn remember_launch(&mut self, data: &Value) {
        let input = &data["input"];
        let is_launch = input["prompt"].is_string()
            && (input["agent"].is_string() || input["subagent_type"].is_string());
        let named = data["name"]
            .as_str()
            .is_some_and(|name| LAUNCH_TOOLS.contains(&name));
        if !(is_launch || named) {
            return;
        }
        let Some(id) = data["id"].as_str() else {
            return;
        };
        self.launches.insert(
            id.to_owned(),
            Launch {
                prompt: input["prompt"].as_str().map(shorten),
                title: input["description"].as_str().map(one_line),
                agent: input["agent"]
                    .as_str()
                    .or_else(|| input["subagent_type"].as_str())
                    .map(str::to_owned),
            },
        );
    }

    /// The launch's progress names the child session it started.
    fn link_launch(
        &mut self,
        owner: Option<&str>,
        data: &Value,
        at: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        let (Some(call), Some(child)) =
            (data["id"].as_str(), data["metadata"]["sessionID"].as_str())
        else {
            return Vec::new();
        };
        if !self.launches.contains_key(call) {
            return Vec::new();
        }
        let mut events = self.start(child, owner, Some(call), at);
        if let Some(launch) = self.launches.remove(call)
            && let Some(view) = self.children.get_mut(child).and_then(|c| c.view.as_mut())
        {
            let before = view.clone();
            if view.prompt.is_none() {
                view.prompt = launch.prompt;
            }
            if let Some(title) = launch.title.filter(|title| !title.is_empty()) {
                view.title = title;
            }
            if view.agent_type.is_none() {
                view.agent_type = launch.agent;
            }
            if *view != before {
                events.push(event(view));
            }
        }
        events
    }

    fn on_job(&mut self, info: &Value, at: DateTime<Utc>) -> Vec<HarnessEvent> {
        if info["kind"].as_str() != Some("subagent") {
            return Vec::new();
        }
        let Some(child) = info["childSessionID"]
            .as_str()
            .or_else(|| info["id"].as_str())
        else {
            return Vec::new();
        };
        let parent = info["sessionID"].as_str();
        let owner = parent.filter(|parent| Some(*parent) != self.session_id.as_deref());
        if owner.is_some_and(|owner| !self.knows(owner)) {
            // Another session's subagent on the same server.
            return Vec::new();
        }
        let started = info["time"]["started"]
            .as_f64()
            .and_then(|ms| DateTime::<Utc>::from_timestamp_millis(ms as i64))
            .unwrap_or(at);
        let mut events = self.start(child, owner, None, started);
        if let Some(view) = self.children.get_mut(child).and_then(|c| c.view.as_mut()) {
            let before = view.clone();
            if let Some(title) = info["title"]
                .as_str()
                .or_else(|| info["description"].as_str())
                .map(one_line)
                .filter(|title| !title.is_empty())
            {
                view.title = title;
            }
            if view.agent_type.is_none() {
                view.agent_type = info["agent"].as_str().map(str::to_owned);
            }
            if *view != before {
                events.push(event(view));
            }
        }
        let finished = info["time"]["completed"]
            .as_f64()
            .and_then(|ms| DateTime::<Utc>::from_timestamp_millis(ms as i64))
            .unwrap_or(at);
        let status = match info["status"].as_str().unwrap_or_default() {
            "completed" => Some(NativeSubagentStatus::Completed),
            "failed" | "error" => Some(NativeSubagentStatus::Failed),
            "cancelled" | "interrupted" | "stopped" => Some(NativeSubagentStatus::Stopped),
            _ => None,
        };
        if let Some(status) = status {
            events.extend(self.finish(child, status, finished));
        }
        events
    }

    fn on_child(
        &mut self,
        session: &str,
        kind: &str,
        data: &Value,
        at: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        match kind {
            // Continued as another agent, whose rules are not the same.
            "session.agent.selected" if self.knows(session) => {
                self.rules.adopt.push(session.to_owned());
            }
            // A child's own subagents nest under it.
            "session.tool.called" => {
                self.remember_launch(data);
                if let Some(view) = self.view_mut(session) {
                    let name = data["name"].as_str().unwrap_or("tool");
                    let summary = crate::tool_summary::input_summary(&data["input"]);
                    let activity = if summary.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{name} {summary}")
                    };
                    view.activity = Some(shorten(&activity));
                    events.push(event(view));
                }
            }
            "session.tool.progress" => events.extend(self.link_launch(Some(session), data, at)),
            "session.tool.success" | "session.tool.failed" => {
                if let Some(view) = self.view_mut(session) {
                    view.tool_uses = view.tool_uses.saturating_add(1);
                    events.push(event(view));
                }
            }
            "session.step.started" => {
                let model =
                    data["model"]["id"].as_str().map(|id| {
                        match data["model"]["providerID"].as_str() {
                            Some(provider) => format!("{provider}/{id}"),
                            None => id.to_owned(),
                        }
                    });
                if let Some(view) = self.view_mut(session)
                    && model.is_some()
                    && view.model != model
                {
                    view.model = model;
                    events.push(event(view));
                }
            }
            "session.usage.updated" => {
                let tokens = &data["tokens"];
                let total = ["input", "output", "reasoning"]
                    .iter()
                    .filter_map(|key| tokens[*key].as_u64())
                    .sum::<u64>();
                if let Some(view) = self.view_mut(session)
                    && total > 0
                    && view.tokens != total
                {
                    view.tokens = total;
                    events.push(event(view));
                }
            }
            "session.text.ended" => {
                let text = data["text"].as_str().unwrap_or_default().trim().to_owned();
                if let Some(child) = self.children.get_mut(session)
                    && !text.is_empty()
                {
                    child.last_reply = Some(text);
                }
            }
            "session.execution.started" => {
                if let Some(view) = self.view_mut(session)
                    && view.status.is_terminal()
                {
                    view.status = NativeSubagentStatus::Running;
                    view.finished_at = None;
                    events.push(event(view));
                }
            }
            "permission.replied" | "form.replied" | "form.cancelled" => {
                // Only the request that was answered: the child may have
                // others still open. OpenCode names it (`requestID`, a form's
                // `id`); without
                // that, the ones this session replied to.
                let named = ["requestID", "permissionID", "id"]
                    .iter()
                    .find_map(|key| data[*key].as_str());
                let mut answered: Vec<String> = match named {
                    Some(id) => self
                        .approvals
                        .get(id)
                        .filter(|owner| owner.as_str() == session)
                        .map(|_| vec![id.to_owned()])
                        .unwrap_or_default(),
                    None => self
                        .approvals
                        .iter()
                        .filter(|(id, owner)| {
                            owner.as_str() == session && self.replied.contains(*id)
                        })
                        .map(|(id, _)| id.clone())
                        .collect(),
                };
                answered.sort();
                for id in answered {
                    if self.answering.contains(&id) {
                        // The reply this session is sending landed.
                        self.confirmed.insert(id.clone());
                    } else if !self.replied.contains(&id) {
                        // Settled without a reply this session saw go
                        // through (one that timed out but landed, or an
                        // answer given elsewhere): the card comes down.
                        events.push(HarnessEvent::ApprovalWithdrawn {
                            approval_id: id.clone(),
                        });
                    }
                    events.extend(self.note_answered(&id));
                }
            }
            "session.execution.succeeded" => {
                events.extend(self.finish(session, NativeSubagentStatus::Completed, at));
            }
            "session.execution.failed" => {
                events.extend(self.finish(session, NativeSubagentStatus::Failed, at));
            }
            "session.execution.interrupted" => {
                events.extend(self.finish(session, NativeSubagentStatus::Stopped, at));
            }
            _ => {}
        }
        events
    }

    fn view_mut(&mut self, session: &str) -> Option<&mut NativeSubagent> {
        self.children.get_mut(session)?.view.as_mut()
    }

    fn start(
        &mut self,
        session: &str,
        owner: Option<&str>,
        call: Option<&str>,
        at: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        let parent_depth = owner
            .and_then(|owner| self.children.get(owner))
            .and_then(|owner| owner.view.as_ref())
            .map(|view| view.depth);
        let session_id = self.session_id.clone();
        let known = self.children.contains_key(session);
        let child = self.children.entry(session.to_owned()).or_default();
        if let Some(view) = child.view.as_mut() {
            if view.tool_call_id.is_none() && call.is_some() {
                view.tool_call_id = call.map(str::to_owned);
                return vec![event(view)];
            }
            return Vec::new();
        }
        let view = child.view.insert(NativeSubagent {
            task_id: session.to_owned(),
            tool_call_id: call.map(str::to_owned),
            title: "Subagent".to_owned(),
            prompt: None,
            agent_type: None,
            model: None,
            status: NativeSubagentStatus::Running,
            background: true,
            depth: parent_depth.map_or(1, |depth| depth.saturating_add(1)),
            parent_task_id: owner.map(str::to_owned),
            started_at: at,
            finished_at: None,
            activity: None,
            tool_uses: 0,
            tokens: 0,
            summary: None,
            harness: Some(HarnessKind::Opencode),
            session_id,
        });
        let out = vec![event(view)];
        self.rules.adopt.push(session.to_owned());
        if !known {
            self.order.push(session.to_owned());
            self.prune();
        }
        out
    }

    fn finish(
        &mut self,
        session: &str,
        status: NativeSubagentStatus,
        at: DateTime<Utc>,
    ) -> Vec<HarnessEvent> {
        let Some(child) = self.children.get_mut(session) else {
            return Vec::new();
        };
        child.waiting = 0;
        // Whatever it was still asking is withdrawn with it; its siblings'
        // questions stay.
        let mut withdrawn: Vec<String> = self
            .approvals
            .iter()
            .filter(|(_, asker)| asker.as_str() == session)
            .map(|(approval_id, _)| approval_id.clone())
            .collect();
        withdrawn.sort();
        for approval_id in &withdrawn {
            self.approvals.remove(approval_id);
            self.replied.remove(approval_id);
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
        if !(view.status.is_terminal() && status == NativeSubagentStatus::Completed) {
            view.status = status;
        }
        if view.finished_at.is_none() {
            view.finished_at = Some(at);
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

fn event(view: &NativeSubagent) -> HarnessEvent {
    HarnessEvent::NativeSubagent {
        subagent: Box::new(view.clone()),
    }
}

fn one_line(text: &str) -> String {
    shorten(text.lines().next().unwrap_or_default())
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

    const OWN: &str = "ses_parent";
    const CHILD: &str = "ses_child";

    fn at() -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_797_225_831, 0).unwrap()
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

    fn parent(route: Route) -> Vec<NativeSubagent> {
        match route {
            Route::Parent(events) => views(events),
            Route::Child { .. } => panic!("a child route"),
        }
    }

    fn child(route: Route) -> (Vec<NativeSubagent>, bool) {
        match route {
            Route::Child { events, asks } => (views(events), asks),
            Route::Parent(_) => panic!("a parent route"),
        }
    }

    // Events copied from an OpenCode 2.5.1 probe, trimmed.
    #[test]
    fn a_subagent_session_is_reported_and_kept_out_of_the_parents_turn() {
        let mut tracker = OpenCodeSubagentTracker::default();
        let called = json!({"type":"session.tool.called","data":{"sessionID":OWN,"id":"call_1","input":{"agent":"general","description":"Create sub.txt with hi","prompt":"Create the file sub.txt"}}});
        assert!(parent(tracker.route(Some(OWN), &called, at())).is_empty());
        let created = json!({"type":"session.created","data":{"sessionID":CHILD,"parentID":OWN}});
        let started = parent(tracker.route(Some(OWN), &created, at()));
        assert_eq!(started[0].task_id, CHILD);
        assert_eq!(started[0].harness, Some(HarnessKind::Opencode));
        let progress = json!({"type":"session.tool.progress","data":{"sessionID":OWN,"id":"call_1","metadata":{"sessionID":CHILD,"status":"running"}}});
        let linked = parent(tracker.route(Some(OWN), &progress, at()));
        let view = linked.last().unwrap();
        assert_eq!(view.tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(view.title, "Create sub.txt with hi");
        assert_eq!(view.prompt.as_deref(), Some("Create the file sub.txt"));
        assert_eq!(view.agent_type.as_deref(), Some("general"));

        let step = json!({"type":"session.step.started","data":{"sessionID":CHILD,"model":{"id":"deepseek-v4.1-flash-free","providerID":"opencode"}}});
        let (model, _) = child(tracker.route(Some(OWN), &step, at()));
        assert_eq!(
            model[0].model.as_deref(),
            Some("opencode/deepseek-v4.1-flash-free")
        );
        let tool = json!({"type":"session.tool.called","data":{"sessionID":CHILD,"id":"c2","name":"write","input":{"path":"sub.txt"}}});
        let (activity, _) = child(tracker.route(Some(OWN), &tool, at()));
        assert!(
            activity[0]
                .activity
                .as_deref()
                .unwrap()
                .starts_with("write")
        );
        let done = json!({"type":"session.tool.success","data":{"sessionID":CHILD,"id":"c2"}});
        let (uses, _) = child(tracker.route(Some(OWN), &done, at()));
        assert_eq!(uses[0].tool_uses, 1);
        let text = json!({"type":"session.text.ended","data":{"sessionID":CHILD,"text":"File written successfully."}});
        assert!(child(tracker.route(Some(OWN), &text, at())).0.is_empty());
        let succeeded = json!({"type":"session.execution.succeeded","data":{"sessionID":CHILD}});
        let (finished, _) = child(tracker.route(Some(OWN), &succeeded, at()));
        assert_eq!(finished[0].status, NativeSubagentStatus::Completed);
        assert_eq!(
            finished[0].summary.as_deref(),
            Some("File written successfully.")
        );

        // The parent's own end is still the parent's.
        let own = json!({"type":"session.execution.succeeded","data":{"sessionID":OWN}});
        assert!(parent(tracker.route(Some(OWN), &own, at())).is_empty());
    }

    #[test]
    fn a_job_update_starts_and_ends_a_subagent() {
        let mut tracker = OpenCodeSubagentTracker::default();
        let running = json!({"type":"experimental.job.updated","data":{"info":{"kind":"subagent","id":CHILD,"sessionID":OWN,"status":"running","title":"Create sub.txt with hi","time":{"started":1797225831949_i64},"childSessionID":CHILD,"agent":"General"}}});
        let started = parent(tracker.route(Some(OWN), &running, at()));
        assert_eq!(started.last().unwrap().title, "Create sub.txt with hi");
        assert_eq!(
            started.last().unwrap().agent_type.as_deref(),
            Some("General")
        );
        let completed = json!({"type":"experimental.job.updated","data":{"info":{"kind":"subagent","id":CHILD,"sessionID":OWN,"status":"completed","title":"Create sub.txt with hi","time":{"started":1797225831949_i64,"completed":1797225840142_i64},"childSessionID":CHILD}}});
        let ended = parent(tracker.route(Some(OWN), &completed, at()));
        assert_eq!(
            ended.last().unwrap().status,
            NativeSubagentStatus::Completed
        );
        let shell = json!({"type":"experimental.job.updated","data":{"info":{"kind":"shell","id":"sh_1","sessionID":OWN,"status":"running"}}});
        assert!(parent(tracker.route(Some(OWN), &shell, at())).is_empty());
    }

    /// A child stopped while it asks takes its questions with it; a
    /// sibling's stay open.
    #[test]
    fn a_stopped_subagent_withdraws_only_its_own_approvals() {
        const SIBLING: &str = "ses_sibling";
        let mut tracker = OpenCodeSubagentTracker::default();
        for session in [CHILD, SIBLING] {
            tracker.route(
                Some(OWN),
                &json!({"type":"session.created","data":{"sessionID":session,"parentID":OWN}}),
                at(),
            );
        }
        tracker.note_asked(CHILD, "per_1");
        tracker.note_asked(SIBLING, "per_2");
        let stopped = json!({"type":"session.execution.interrupted","data":{"sessionID":CHILD}});
        let Route::Child { events, .. } = tracker.route(Some(OWN), &stopped, at()) else {
            panic!("the child's event");
        };
        let withdrawn: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, ["per_1"]);
        assert_eq!(tracker.approval_session("per_1"), None);
        assert_eq!(tracker.approval_session("per_2"), Some(SIBLING));
    }

    /// A child's request OpenCode settles without a reply rein saw go
    /// through (one that timed out but landed) is withdrawn, so its card
    /// comes down. One confirmed while rein's reply is still out is that
    /// reply's, and is not withdrawn.
    #[test]
    fn a_childs_request_settled_without_rein_s_reply_is_withdrawn() {
        let withdrawn = |events: &[HarnessEvent]| -> Vec<String> {
            events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.clone()),
                    _ => None,
                })
                .collect()
        };
        let mut tracker = OpenCodeSubagentTracker::default();
        tracker.route(
            Some(OWN),
            &json!({"type":"session.created","data":{"sessionID":CHILD,"parentID":OWN}}),
            at(),
        );
        tracker.note_asked(CHILD, "per_1");
        tracker.note_asked(CHILD, "per_2");

        tracker.note_answering("per_1");
        let replied = json!({"type":"permission.replied","data":{"sessionID":CHILD,"requestID":"per_1","reply":"once"}});
        let Route::Child { events, .. } = tracker.route(Some(OWN), &replied, at()) else {
            panic!("the child's event");
        };
        assert!(withdrawn(&events).is_empty(), "rein's own reply landed");
        assert!(
            tracker.finish_answering("per_1"),
            "the confirmation is the reply's"
        );
        assert_eq!(tracker.approval_session("per_1"), None);

        let late = json!({"type":"permission.replied","data":{"sessionID":CHILD,"requestID":"per_2","reply":"once"}});
        let Route::Child { events, .. } = tracker.route(Some(OWN), &late, at()) else {
            panic!("the child's event");
        };
        assert_eq!(withdrawn(&events), ["per_2"]);
        assert_eq!(tracker.approval_session("per_2"), None);
    }

    /// Answering one of two requests from one child retires only that one:
    /// the other keeps its child, is answered on the child's session, and is
    /// withdrawn when the child stops.
    #[test]
    fn answering_one_of_a_childs_two_requests_keeps_the_other() {
        for named in [true, false] {
            let mut tracker = OpenCodeSubagentTracker::default();
            tracker.route(
                Some(OWN),
                &json!({"type":"session.created","data":{"sessionID":CHILD,"parentID":OWN}}),
                at(),
            );
            tracker.note_asked(CHILD, "per_1");
            tracker.note_asked(CHILD, "per_2");
            tracker.note_replied("per_1");
            let replied = if named {
                json!({"type":"permission.replied","data":{"sessionID":CHILD,"requestID":"per_1","reply":"once"}})
            } else {
                json!({"type":"permission.replied","data":{"sessionID":CHILD,"reply":"once"}})
            };
            let (still, _) = child(tracker.route(Some(OWN), &replied, at()));
            // One request is still open: the child still waits.
            assert!(
                still
                    .iter()
                    .all(|view| view.status == NativeSubagentStatus::AwaitingApproval),
                "{named}"
            );
            assert_eq!(tracker.approval_session("per_1"), None, "{named}");
            assert_eq!(tracker.approval_session("per_2"), Some(CHILD), "{named}");
            let stopped =
                json!({"type":"session.execution.interrupted","data":{"sessionID":CHILD}});
            let Route::Child { events, .. } = tracker.route(Some(OWN), &stopped, at()) else {
                panic!("the child's event");
            };
            let withdrawn: Vec<&str> = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(withdrawn, ["per_2"], "{named}");
        }
    }

    /// A question names its session inside the form; one filed under no
    /// session (an MCP server's) is the thread's own.
    #[test]
    fn a_childs_question_names_it() {
        let mut tracker = OpenCodeSubagentTracker::default();
        tracker.route(
            Some(OWN),
            &json!({"type":"session.created","data":{"sessionID":CHILD,"parentID":OWN}}),
            at(),
        );
        let form = |session: &str| json!({"type":"form.created","data":{"form":{"id":"frm_1","sessionID":session,"title":"t","fields":[]}}});
        let (_, asks) = child(tracker.route(Some(OWN), &form(CHILD), at()));
        assert!(asks);
        assert!(parent(tracker.route(Some(OWN), &form(OWN), at())).is_empty());
        assert!(parent(tracker.route(Some(OWN), &form("global"), at())).is_empty());

        // Settled in OpenCode itself: the card comes down.
        tracker.note_asked(CHILD, "frm_1");
        let cancelled = json!({"type":"form.cancelled","data":{"sessionID":CHILD,"id":"frm_1"}});
        let Route::Child { events, .. } = tracker.route(Some(OWN), &cancelled, at()) else {
            panic!("the child's event");
        };
        assert!(events.iter().any(|event| matches!(
            event,
            HarnessEvent::ApprovalWithdrawn { approval_id } if approval_id == "frm_1"
        )));
    }

    #[test]
    fn a_childs_permission_names_it() {
        let mut tracker = OpenCodeSubagentTracker::default();
        tracker.route(
            Some(OWN),
            &json!({"type":"session.created","data":{"sessionID":CHILD,"parentID":OWN}}),
            at(),
        );
        let asked = json!({"type":"permission.asked","data":{"sessionID":CHILD,"id":"per_1","action":"edit"}});
        let (_, asks) = child(tracker.route(Some(OWN), &asked, at()));
        assert!(asks);
        assert!(tracker.knows(CHILD));
        let waiting = views(tracker.note_asked(CHILD, "per_1").into_iter().collect());
        assert_eq!(waiting[0].status, NativeSubagentStatus::AwaitingApproval);
        assert_eq!(tracker.approval_session("per_1"), Some(CHILD));
        let running = views(tracker.note_answered("per_1").into_iter().collect());
        assert_eq!(running[0].status, NativeSubagentStatus::Running);
        assert_eq!(tracker.approval_session("per_1"), None);
    }
}
