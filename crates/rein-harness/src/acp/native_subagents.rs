//! The subagents an ACP agent runs inside a turn, as the Subagents tab lists
//! them (ADR-155). ACP has no frame for one, so [`super::kiro`] and
//! [`super::fx`] read each agent's own and report here.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use rein_protocol::{HarnessKind, NativeSubagent, NativeSubagentStatus, TurnStatus};

use crate::HarnessEvent;

const MAX_TEXT: usize = 2_000;
const MAX_REPLY: usize = 16 * 1024;

/// What one frame said about a subagent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubagentReport {
    /// The agent's id for it.
    pub(crate) task_id: String,
    /// The call that launched it.
    pub(crate) tool_call_id: String,
    pub(crate) title: String,
    pub(crate) prompt: Option<String>,
    pub(crate) agent_type: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) status: NativeSubagentStatus,
    pub(crate) summary: Option<String>,
}

#[derive(Debug)]
struct Tracked {
    view: NativeSubagent,
    tools: HashSet<String>,
    reply: String,
}

/// The running turn's subagents.
#[derive(Debug, Default)]
pub(crate) struct NativeSubagents {
    tracked: Vec<Tracked>,
}

impl NativeSubagents {
    /// Whether this call launched a subagent.
    pub(crate) fn launched_by(&self, tool_call_id: &str) -> bool {
        self.tracked
            .iter()
            .any(|child| child.view.tool_call_id.as_deref() == Some(tool_call_id))
    }

    /// The subagent that made this call.
    pub(crate) fn owner_of(&self, tool_call_id: &str) -> Option<String> {
        self.tracked
            .iter()
            .find(|child| child.tools.contains(tool_call_id))
            .map(|child| child.view.task_id.clone())
    }

    pub(crate) fn apply(
        &mut self,
        report: SubagentReport,
        now: DateTime<Utc>,
    ) -> Option<HarnessEvent> {
        let known = self.position(&report.task_id);
        let index = known.unwrap_or_else(|| {
            self.tracked.push(Tracked {
                view: NativeSubagent {
                    task_id: report.task_id.clone(),
                    tool_call_id: Some(report.tool_call_id.clone()),
                    title: String::new(),
                    prompt: None,
                    agent_type: None,
                    model: None,
                    status: NativeSubagentStatus::Running,
                    background: false,
                    depth: 1,
                    parent_task_id: None,
                    started_at: now,
                    finished_at: None,
                    activity: None,
                    tool_uses: 0,
                    tokens: 0,
                    summary: None,
                    harness: Some(HarnessKind::Acp),
                    session_id: None,
                },
                tools: HashSet::new(),
                reply: String::new(),
            });
            self.tracked.len() - 1
        });
        let child = &mut self.tracked[index];
        let before = child.view.clone();
        let view = &mut child.view;
        if !report.title.is_empty() {
            view.title = shorten(&report.title);
        }
        if let Some(prompt) = &report.prompt {
            view.prompt = Some(shorten(prompt));
        }
        view.agent_type = report.agent_type.or(view.agent_type.take());
        view.model = report.model.or(view.model.take());
        if !view.status.is_terminal() {
            view.status = report.status;
        }
        if view.status.is_terminal() {
            view.finished_at.get_or_insert(now);
            view.activity = None;
            view.summary = report
                .summary
                .as_deref()
                .or_else(|| Some(child.reply.trim()).filter(|text| !text.is_empty()))
                .map(shorten)
                .or(view.summary.take());
        }
        (known.is_none() || *view != before).then(|| event(view))
    }

    /// Text the subagent wrote. It is its own reply, not the thread's.
    pub(crate) fn note_text(&mut self, task_id: &str, text: &str) {
        if let Some(index) = self.position(task_id) {
            let reply = &mut self.tracked[index].reply;
            if reply.len() + text.len() > MAX_REPLY {
                reply.clear();
            }
            reply.push_str(text);
        }
    }

    /// A tool call the subagent made.
    pub(crate) fn note_tool(
        &mut self,
        task_id: &str,
        tool_call_id: &str,
        title: &str,
    ) -> Option<HarnessEvent> {
        let index = self.position(task_id)?;
        let child = &mut self.tracked[index];
        if !child.tools.insert(tool_call_id.to_owned()) {
            return None;
        }
        // Only the text after its last tool call is its answer.
        child.reply.clear();
        child.view.tool_uses = child.view.tool_uses.saturating_add(1);
        if !title.is_empty() {
            child.view.activity = Some(shorten(title));
        }
        Some(event(&child.view))
    }

    /// The turn ended, and every subagent it ran with it.
    pub(crate) fn settle(&mut self, turn: TurnStatus, now: DateTime<Utc>) -> Vec<HarnessEvent> {
        std::mem::take(&mut self.tracked)
            .into_iter()
            .filter(|child| !child.view.status.is_terminal())
            .map(|mut child| {
                child.view.status = if turn == TurnStatus::Completed {
                    NativeSubagentStatus::Completed
                } else {
                    NativeSubagentStatus::Stopped
                };
                child.view.finished_at = Some(now);
                child.view.activity = None;
                event(&child.view)
            })
            .collect()
    }

    fn position(&self, task_id: &str) -> Option<usize> {
        self.tracked
            .iter()
            .position(|child| child.view.task_id == task_id)
    }
}

fn event(view: &NativeSubagent) -> HarnessEvent {
    HarnessEvent::NativeSubagent {
        subagent: Box::new(view.clone()),
    }
}

fn shorten(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(status: NativeSubagentStatus) -> SubagentReport {
        SubagentReport {
            task_id: "child".into(),
            tool_call_id: "call".into(),
            title: "Read a file".into(),
            prompt: Some("Read README.md".into()),
            agent_type: None,
            model: None,
            status,
            summary: None,
        }
    }

    fn view(event: Option<HarnessEvent>) -> NativeSubagent {
        match event {
            Some(HarnessEvent::NativeSubagent { subagent }) => *subagent,
            other => panic!("expected a subagent, got {other:?}"),
        }
    }

    #[test]
    fn a_subagents_last_words_are_its_summary() {
        let mut subagents = NativeSubagents::default();
        let now = Utc::now();
        view(subagents.apply(report(NativeSubagentStatus::Running), now));
        assert_eq!(
            subagents.apply(report(NativeSubagentStatus::Running), now),
            None
        );
        subagents.note_text("child", "I'll read it.");
        let running = view(subagents.note_tool("child", "tool", "Read File"));
        assert_eq!(running.tool_uses, 1);
        assert_eq!(running.activity.as_deref(), Some("Read File"));
        assert_eq!(subagents.note_tool("child", "tool", "Read File"), None);
        assert_eq!(subagents.owner_of("tool").as_deref(), Some("child"));
        subagents.note_text("child", "It is empty.");
        let done = view(subagents.apply(report(NativeSubagentStatus::Completed), now));
        assert_eq!(done.summary.as_deref(), Some("It is empty."));
        assert_eq!(done.finished_at, Some(now));
        assert!(subagents.settle(TurnStatus::Completed, now).is_empty());
        assert!(subagents.tracked.is_empty());
    }

    #[test]
    fn a_stop_ends_a_subagent_that_never_reported_back() {
        let mut subagents = NativeSubagents::default();
        let now = Utc::now();
        subagents.apply(report(NativeSubagentStatus::Running), now);
        let ended = view(subagents.settle(TurnStatus::Interrupted, now).pop());
        assert_eq!(ended.status, NativeSubagentStatus::Stopped);
    }
}
