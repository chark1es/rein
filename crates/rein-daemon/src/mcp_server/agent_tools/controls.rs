//! Tools that manage threads from an agent: rename, sidebar placement, thread
//! groups, the message queue, open questions and model settings.
//!
//! Each tool acts on the calling thread, or on another thread once
//! [`AgentToolsProvider::authorized_target`] allowed it. The work itself is
//! [`ThreadManager`]'s, so an agent meets the same refusals a person does.
//!
//! Approvals stay with the person. No tool here can answer one, and none can
//! change a permission mode. A question is answerable only when the harness
//! sent it as structured questions ([`answerable`]).
//!
//! What an agent writes into a queued message, or answers in its own words,
//! says so in the text itself. A steer and an answer keep to the person's Stop.

use rein_protocol::{
    ApprovalKind, ApprovalQuestion, QueueAction, QueueDirection, QueuedMessage, QueuedMessageId,
    ThreadFilter, ThreadGroup, ThreadGroupRef, ThreadSummary, TurnId,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::*;
use crate::provider_switch::SwitchRequest;
use crate::threads::RemoteApprovalCue;
use crate::threads::agent_delivery::{Written, attribution, without_attribution};

#[cfg(test)]
mod tests;

/// The tools this module answers.
pub(super) const NAMES: &[&str] = &[
    "thread_rename",
    "thread_organize",
    "thread_groups",
    "thread_group_update",
    "thread_queue",
    "thread_queue_update",
    "thread_questions",
    "thread_question_answer",
    "thread_settings",
    "thread_configure",
];

/// The most threads one group change names.
const MAX_GROUP_THREADS: usize = 50;
/// The most queued messages one `thread_queue` call lists.
const QUEUE_ROWS: usize = 20;
/// The characters of each message in a queue listing.
const QUEUE_PREVIEW_CHARS: usize = 1_000;
/// The characters of one message read by its id, and the longest edit.
const QUEUE_TEXT_CHARS: usize = 20_000;
/// Room in a read for the line that says which agent wrote the message.
const ATTRIBUTION_CHARS: usize = 500;
/// The longest answer to one question.
const ANSWER_CHARS: usize = 4_000;
/// The longest snooze `minutes` may ask for: one year.
const MAX_SNOOZE_MINUTES: i64 = 365 * 24 * 60;
/// What the redactor leaves where a secret was.
const MASK: &str = "[redacted]";

pub(super) fn definitions() -> Vec<ToolDefinition> {
    let thread_id = json!({
        "type": "string",
        "minLength": 1,
        "description": "Defaults to this thread."
    });
    vec![
        write_tool(
            "thread_rename",
            "Rename a thread, or have the title model write a new title from its first message. Pass either `title` or `regenerate: true`.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread_id,
                    "title": {"type": "string", "minLength": 1, "maxLength": 200},
                    "regenerate": {"type": "boolean"}
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "thread_organize",
            "Move a thread in the sidebar. `settle` puts a finished thread away in Settled and `reopen` brings it back. `archive` takes it out of the sidebar and keeps its whole history; `unarchive` restores it, and so does a new message. `snooze` hides it until `until` or for `minutes`, and `wake` ends the snooze. `mark_unread` shows its last finished turn as not seen yet. A thread that is running or waiting for the person cannot be settled or archived.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread_id,
                    "action": {"type": "string", "enum": ["pin", "unpin", "snooze", "wake", "settle", "reopen", "archive", "unarchive", "mark_unread"]},
                    "until": {"type": "string", "description": "RFC 3339 time, for snooze."},
                    "minutes": {"type": "integer", "minimum": 1, "maximum": MAX_SNOOZE_MINUTES, "description": "For snooze, instead of `until`."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        read_tool(
            "thread_groups",
            "List this computer's thread groups and the threads in each.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ),
        write_tool(
            "thread_group_update",
            "Change thread groups. `create` makes a group called `name` with `thread_ids`. `add` puts `thread_ids` in `group_id`, moving them out of any other group. `remove` takes `thread_ids` out of their group. `rename` gives `group_id` a new `name`. `ungroup` empties `group_id`; its threads stay. Only this computer's threads change.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["create", "add", "remove", "rename", "ungroup"]},
                    "group_id": {"type": "string", "minLength": 1},
                    "name": {"type": "string", "minLength": 1, "maxLength": rein_protocol::THREAD_GROUP_NAME_MAX},
                    "thread_ids": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1},
                        "minItems": 1,
                        "maxItems": MAX_GROUP_THREADS
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        read_tool(
            "thread_queue",
            "List the messages waiting for a thread's next turn, in order. Long ones are cut; pass `message_id` to read one. Pass the returned `next_offset` for more.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread_id,
                    "offset": {"type": "integer", "minimum": 0},
                    "message_id": {"type": "string", "minLength": 1}
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "thread_queue_update",
            "Change one queued message. `edit` replaces its text, keeps its attachments and marks it as edited by you, not the person. `move_up` and `move_down` swap it with its neighbour. `cancel` deletes it. `steer` sends it into the turn running now; pass `turn_id` from thread_queue so it cannot land in a later turn. A thread the person stopped refuses `steer` until they write to it again.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread_id,
                    "message_id": {"type": "string", "minLength": 1},
                    "action": {"type": "string", "enum": ["edit", "move_up", "move_down", "cancel", "steer"]},
                    "text": {"type": "string", "minLength": 1, "maxLength": QUEUE_TEXT_CHARS, "description": "For edit."},
                    "turn_id": {"type": "string", "minLength": 1, "description": "For steer. Defaults to the running turn."}
                },
                "required": ["message_id", "action"],
                "additionalProperties": false
            }),
        ),
        read_tool(
            "thread_questions",
            "List questions agents are waiting on, in one thread or in every thread you can reach. Approvals are only counted: the person answers those in rein.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": {"type": "string", "minLength": 1, "description": "Omit for every thread."}
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "thread_question_answer",
            "Answer another thread's open question when you know the answer from the person or your task. Answer only what thread_questions lists as `answerable`. Every question in the card needs an answer: an option id, your own words, or a list for a multiple choice. Your own words are marked as yours, not the person's. This cannot answer an approval.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": {"type": "string", "minLength": 1},
                    "request_id": {"type": "string", "minLength": 1},
                    "answers": {
                        "type": "object",
                        "description": "Each question's id mapped to its answer.",
                        "minProperties": 1,
                        "additionalProperties": {
                            "anyOf": [
                                {"type": "string", "minLength": 1, "maxLength": ANSWER_CHARS},
                                {"type": "array", "minItems": 1, "items": {"type": "string", "minLength": 1, "maxLength": ANSWER_CHARS}}
                            ]
                        }
                    }
                },
                "required": ["thread_id", "request_id", "answers"],
                "additionalProperties": false
            }),
        ),
        read_tool(
            "thread_settings",
            "Read a thread's harness, model, reasoning effort and fast setting, with the values its last session offered.",
            json!({
                "type": "object",
                "properties": {"thread_id": thread_id},
                "additionalProperties": false
            }),
        ),
        write_tool(
            "thread_configure",
            "Change a thread's harness, model, reasoning effort or fast setting. A new `harness` needs a `model`, and works only while the thread is idle with nothing queued. The permission mode cannot be changed here.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread_id,
                    "harness": {"type": "string", "enum": ["claude_code", "codex", "opencode", "antigravity", "acp"]},
                    "agent_id": {"type": "string", "minLength": 1, "description": "The configured agent, for harness acp."},
                    "model": {"type": "string", "minLength": 1},
                    "reasoning_effort": {"type": "string", "minLength": 1, "description": "`default` for the harness's own."},
                    "fast": {"type": "boolean"}
                },
                "additionalProperties": false
            }),
        ),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetArgs {
    thread_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameArgs {
    thread_id: Option<String>,
    title: Option<String>,
    #[serde(default)]
    regenerate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Placement {
    Pin,
    Unpin,
    Snooze,
    Wake,
    Settle,
    Reopen,
    Archive,
    Unarchive,
    MarkUnread,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrganizeArgs {
    thread_id: Option<String>,
    action: Placement,
    until: Option<String>,
    minutes: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GroupAction {
    Create,
    Add,
    Remove,
    Rename,
    Ungroup,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupArgs {
    action: GroupAction,
    group_id: Option<String>,
    name: Option<String>,
    thread_ids: Option<Vec<String>>,
}

/// A checked group change.
#[derive(Debug, PartialEq)]
enum GroupChange {
    Create {
        name: String,
        threads: Vec<ThreadId>,
    },
    Add {
        group_id: String,
        threads: Vec<ThreadId>,
    },
    Remove {
        threads: Vec<ThreadId>,
    },
    Rename {
        group_id: String,
        name: String,
    },
    Ungroup {
        group_id: String,
    },
}

impl GroupArgs {
    fn check(self) -> Result<GroupChange, ToolError> {
        let action = self.action;
        let wrong = |needs: &str| ToolError::invalid(format!("this action takes only {needs}"));
        match (action, self.group_id, self.name, self.thread_ids) {
            (GroupAction::Create, None, Some(name), Some(ids)) => Ok(GroupChange::Create {
                name: group_name(&name)?,
                threads: thread_list(ids)?,
            }),
            (GroupAction::Create, ..) => Err(wrong("`name` and `thread_ids`")),
            (GroupAction::Add, Some(group_id), None, Some(ids)) => Ok(GroupChange::Add {
                group_id,
                threads: thread_list(ids)?,
            }),
            (GroupAction::Add, ..) => Err(wrong("`group_id` and `thread_ids`")),
            (GroupAction::Remove, None, None, Some(ids)) => Ok(GroupChange::Remove {
                threads: thread_list(ids)?,
            }),
            (GroupAction::Remove, ..) => Err(wrong("`thread_ids`")),
            (GroupAction::Rename, Some(group_id), Some(name), None) => Ok(GroupChange::Rename {
                group_id,
                name: group_name(&name)?,
            }),
            (GroupAction::Rename, ..) => Err(wrong("`group_id` and `name`")),
            (GroupAction::Ungroup, Some(group_id), None, None) => {
                Ok(GroupChange::Ungroup { group_id })
            }
            (GroupAction::Ungroup, ..) => Err(wrong("`group_id`")),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueArgs {
    thread_id: Option<String>,
    offset: Option<u32>,
    message_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum QueueChange {
    Edit,
    MoveUp,
    MoveDown,
    Cancel,
    Steer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueUpdateArgs {
    thread_id: Option<String>,
    message_id: String,
    action: QueueChange,
    text: Option<String>,
    turn_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerArgs {
    thread_id: String,
    request_id: String,
    answers: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigureArgs {
    thread_id: Option<String>,
    harness: Option<HarnessKind>,
    agent_id: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    fast: Option<bool>,
}

fn parse<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    let args = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(args)
        .map_err(|error| ToolError::invalid(format!("invalid arguments: {error}")))
}

fn thread_list(ids: Vec<String>) -> Result<Vec<ThreadId>, ToolError> {
    let mut threads: Vec<ThreadId> = Vec::with_capacity(ids.len());
    for id in ids {
        let id = ThreadId::from(id.trim());
        if id.as_str().is_empty() {
            return Err(ToolError::invalid("`thread_ids` holds an empty id"));
        }
        if !threads.contains(&id) {
            threads.push(id);
        }
    }
    if threads.is_empty() || threads.len() > MAX_GROUP_THREADS {
        return Err(ToolError::invalid(format!(
            "`thread_ids` holds 1 to {MAX_GROUP_THREADS} threads"
        )));
    }
    Ok(threads)
}

fn group_name(name: &str) -> Result<String, ToolError> {
    let name = name.trim().to_owned();
    ThreadGroup {
        id: "check".into(),
        name: name.clone(),
        named_at: Utc::now(),
    }
    .check()
    .map_err(ToolError::invalid)?;
    Ok(name)
}

/// When a snooze ends; `None` for every other action, which takes no time.
fn snooze_until(
    args: &OrganizeArgs,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, ToolError> {
    if args.action != Placement::Snooze {
        if args.until.is_some() || args.minutes.is_some() {
            return Err(ToolError::invalid(
                "`until` and `minutes` only go with snooze",
            ));
        }
        return Ok(None);
    }
    let until = match (args.until.as_deref(), args.minutes) {
        (Some(until), None) => DateTime::parse_from_rfc3339(until.trim())
            .map(|until| until.with_timezone(&Utc))
            .map_err(|_| ToolError::invalid("`until` must be an RFC 3339 time"))?,
        (None, Some(minutes)) if (1..=MAX_SNOOZE_MINUTES).contains(&minutes) => {
            now + Duration::minutes(minutes)
        }
        (None, Some(_)) => {
            return Err(ToolError::invalid(format!(
                "`minutes` is 1 to {MAX_SNOOZE_MINUTES}"
            )));
        }
        _ => {
            return Err(ToolError::invalid(
                "snooze takes either `until` or `minutes`",
            ));
        }
    };
    if until <= now {
        return Err(ToolError::invalid("a snooze must end in the future"));
    }
    Ok(Some(until))
}

/// Whether an agent may answer `cue`.
///
/// `ApprovalKind::Question` alone is not enough. The ACP adapter gives that
/// kind to a permission request whose tool name contains `ask_question`, and
/// Codex's `requestUserInput` arrives without the ids that would tell a tool
/// approval from a question. Only Claude Code's `AskUserQuestion` carries
/// structured questions, and answering those permits no action. Anything else
/// is the person's to answer.
fn answerable(cue: &RemoteApprovalCue) -> bool {
    cue.kind == ApprovalKind::Question
        && !cue.questions.is_empty()
        && cue.options.iter().all(|option| option.decision.is_none())
}

/// The option of `question` that `answer` names, by its id or by the one
/// label that reads the same, as the card sends it.
fn picked_option(question: &ApprovalQuestion, answer: &str) -> Option<String> {
    let options = &question.options;
    if options
        .iter()
        .any(|option| option.id.as_deref() == Some(answer))
    {
        return Some(answer.to_owned());
    }
    // Two labels can read the same once their secrets are masked.
    let mut labelled = options.iter().filter(|option| option.label == answer);
    match (labelled.next(), labelled.next()) {
        (Some(option), None) => Some(option.id.clone().unwrap_or_else(|| answer.to_owned())),
        _ => None,
    }
}

/// The answer as the card sends it (ADR-156): a JSON object from each
/// question's id to its answer. Every question must have one.
///
/// A picked option goes as its id, which the harness turns into the option:
/// nothing may be added to it. An answer in the agent's own words starts with
/// `by`, which says that an agent wrote it.
fn encode_answers(
    questions: &[ApprovalQuestion],
    answers: &serde_json::Map<String, Value>,
    by: &str,
) -> Result<String, ToolError> {
    if let Some(unknown) = answers
        .keys()
        .find(|key| !questions.iter().any(|question| &question.id == *key))
    {
        return Err(ToolError::invalid(format!(
            "this card has no question `{unknown}`"
        )));
    }
    let text = |id: &str, value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.chars().count() <= ANSWER_CHARS)
            .map(str::to_owned)
            .ok_or_else(|| {
                ToolError::invalid(format!(
                    "the answer to `{id}` must be text of 1 to {ANSWER_CHARS} characters"
                ))
            })
    };
    let mut encoded = serde_json::Map::new();
    for question in questions {
        let id = question.id.as_str();
        let written = |value: &Value| {
            text(id, value).map(|text| {
                Value::String(
                    picked_option(question, &text).unwrap_or_else(|| format!("{by} {text}")),
                )
            })
        };
        let answer = match answers.get(id) {
            None => {
                return Err(ToolError::invalid(format!(
                    "question `{id}` has no answer; answer every question in the card"
                )));
            }
            Some(Value::Array(_)) if !question.multi_select => {
                return Err(ToolError::invalid(format!(
                    "question `{id}` takes one answer"
                )));
            }
            Some(Value::Array(picks)) if picks.is_empty() => {
                return Err(ToolError::invalid(format!("question `{id}` has no answer")));
            }
            Some(Value::Array(picks)) => {
                Value::Array(picks.iter().map(written).collect::<Result<_, _>>()?)
            }
            Some(value) => written(value)?,
        };
        encoded.insert(id.to_owned(), answer);
    }
    Ok(Value::Object(encoded).to_string())
}

/// The manager's operations as tool results, with every text masked. Nothing
/// here checks which threads the caller may reach.
struct Controls<'a> {
    manager: &'a ThreadManager,
    redactor: &'a Redactor,
}

impl Controls<'_> {
    fn error(&self, error: ManagerError) -> ToolError {
        let text = match error {
            ManagerError::Refused {
                message,
                hint: Some(hint),
            } => format!("{message} ({hint})"),
            other => other.to_string(),
        };
        ToolError::tool(self.redactor.redact(&text))
    }

    async fn summary(&self, thread_id: &ThreadId) -> Result<ThreadSummary, ToolError> {
        self.manager.thread_summary(thread_id).await.ok_or_else(|| {
            ToolError::tool(format!("thread {thread_id} was not found on this daemon"))
        })
    }

    /// The line that says the agent of `caller` wrote what follows.
    async fn written_by(&self, caller: &ThreadId, what: Written) -> Result<String, ToolError> {
        let title = self.redactor.title(&self.summary(caller).await?.title);
        Ok(attribution(what, caller, &title))
    }

    fn thread_json(&self, summary: &ThreadSummary) -> Value {
        json!({
            "thread_id": summary.thread_id,
            "title": self.redactor.title(&summary.title),
            "section": summary.lifecycle.section,
            "pinned": summary.pinned,
            "snoozed_until": summary.snoozed_until,
            "settled_at": summary.lifecycle.settled_at,
            "archived_at": summary.lifecycle.archived_at,
            "unread": summary.unread,
        })
    }

    /// One changed thread, as text and as data.
    fn changed(&self, what: &str, summary: &ThreadSummary) -> CallToolResult {
        structured(
            format!("{what} \"{}\".", self.redactor.title(&summary.title)),
            json!({"thread": self.thread_json(summary)}),
        )
    }

    async fn rename(
        &self,
        thread_id: &ThreadId,
        title: Option<&str>,
        regenerate: bool,
    ) -> Result<CallToolResult, ToolError> {
        let summary = match (title, regenerate) {
            (Some(title), false) => self.manager.rename_thread(thread_id, title).await,
            (None, true) => self.manager.regenerate_thread_title(thread_id).await,
            _ => {
                return Err(ToolError::invalid(
                    "pass either `title` or `regenerate: true`",
                ));
            }
        }
        .map_err(|error| self.error(error))?;
        Ok(self.changed("Renamed the thread to", &summary))
    }

    async fn organize(
        &self,
        thread_id: &ThreadId,
        action: Placement,
        until: Option<DateTime<Utc>>,
    ) -> Result<CallToolResult, ToolError> {
        let (what, result) = match action {
            Placement::Pin => ("Pinned", self.manager.pin_thread(thread_id, None).await),
            Placement::Unpin => ("Unpinned", self.manager.unpin_thread(thread_id).await),
            Placement::Snooze => {
                let until =
                    until.ok_or_else(|| ToolError::invalid("a snooze needs an end time"))?;
                ("Snoozed", self.manager.snooze(thread_id, Some(until)).await)
            }
            Placement::Wake => ("Woke", self.manager.snooze(thread_id, None).await),
            Placement::Settle => ("Settled", self.manager.settle_thread(thread_id).await),
            Placement::Reopen => {
                // Reopening an open thread would store an override that stops
                // it from ever settling on its own.
                let summary = self.summary(thread_id).await?;
                if summary.lifecycle.settled_override
                    != Some(rein_protocol::SettledOverride::Settled)
                {
                    return Ok(self.changed("Already open:", &summary));
                }
                (
                    "Reopened",
                    self.manager.unsettle_thread(thread_id, false, None).await,
                )
            }
            Placement::Archive => ("Archived", self.manager.archive_thread(thread_id).await),
            Placement::Unarchive => (
                "Out of the archive:",
                self.manager.unarchive_thread(thread_id).await,
            ),
            Placement::MarkUnread => (
                "Marked unread:",
                self.manager.mark_thread_unread(thread_id).await,
            ),
        };
        let summary = result.map_err(|error| self.error(error))?;
        Ok(self.changed(what, &summary))
    }

    /// Every top-level thread on this computer, snoozed ones too.
    async fn threads(&self) -> Vec<ThreadSummary> {
        self.manager
            .list_threads(&ThreadFilter {
                include_snoozed: true,
                ..ThreadFilter::default()
            })
            .await
    }

    async fn groups(&self, threads: &[ThreadSummary]) -> CallToolResult {
        let mut groups: std::collections::BTreeMap<
            &str,
            (&ThreadGroupRef, Vec<(DateTime<Utc>, Value)>),
        > = std::collections::BTreeMap::new();
        for summary in threads {
            let Some(group) = summary.group.as_deref() else {
                continue;
            };
            let entry = groups
                .entry(group.id.as_str())
                .or_insert_with(|| (group, Vec::new()));
            if group.group().named_after(&entry.0.group()) {
                entry.0 = group;
            }
            entry.1.push((group.joined_at, self.thread_json(summary)));
        }
        let groups: Vec<Value> = groups
            .into_iter()
            .map(|(id, (group, mut members))| {
                members.sort_by_key(|(joined_at, _)| *joined_at);
                let members: Vec<Value> = members.into_iter().map(|(_, thread)| thread).collect();
                json!({
                    "group_id": id,
                    "name": self.redactor.redact(&group.name),
                    "threads": members,
                })
            })
            .collect();
        let enabled = self.manager.thread_groups_enabled().await;
        let value = json!({"enabled": enabled, "groups": groups});
        structured(value.to_string(), value)
    }

    /// Puts each thread in `group`, or takes it out of its group. Threads are
    /// changed one by one, so the answer names the ones that failed.
    async fn set_group(
        &self,
        threads: &[ThreadId],
        group: Option<ThreadGroup>,
    ) -> Result<CallToolResult, ToolError> {
        let mut changed = Vec::new();
        let mut failed = Vec::new();
        for thread_id in threads {
            match self
                .manager
                .set_thread_group(thread_id, group.clone())
                .await
            {
                Ok(_) => changed.push(thread_id),
                Err(error) => failed.push((thread_id, self.error(error).message)),
            }
        }
        if changed.is_empty()
            && let Some((_, message)) = failed.first()
        {
            return Err(ToolError::tool(message.clone()));
        }
        let mut text = match &group {
            Some(group) => format!(
                "{} in group \"{}\".",
                count(changed.len()),
                self.redactor.redact(&group.name)
            ),
            None => format!("{} in no group.", count(changed.len())),
        };
        for (thread_id, message) in &failed {
            text.push_str(&format!(" {thread_id} failed: {message}."));
        }
        let failed: Vec<Value> = failed
            .into_iter()
            .map(|(thread_id, error)| json!({"thread_id": thread_id, "error": error}))
            .collect();
        Ok(structured(
            text,
            json!({
                "group_id": group.as_ref().map(|group| group.id.as_str()),
                "changed": changed,
                "failed": failed,
            }),
        ))
    }

    async fn rename_group(
        &self,
        members: &[(ThreadId, ThreadGroupRef)],
        name: String,
        now: DateTime<Utc>,
    ) -> Result<CallToolResult, ToolError> {
        let Some((_, group)) = members.first() else {
            return Err(no_group());
        };
        // Only a newer name is taken (ADR-145), and another computer's clock
        // may have stamped the current one ahead of this one's.
        let named_at = members
            .iter()
            .map(|(_, group)| group.named_at + Duration::milliseconds(1))
            .fold(now, |latest, at| latest.max(at));
        let group = ThreadGroup {
            id: group.id.clone(),
            name,
            named_at,
        };
        let changed = self
            .manager
            .rename_thread_group(group.clone())
            .await
            .map_err(|error| self.error(error))?;
        Ok(structured(
            format!(
                "Renamed the group to \"{}\".",
                self.redactor.redact(&group.name)
            ),
            json!({"group_id": group.id, "changed_threads": changed}),
        ))
    }

    async fn ungroup(
        &self,
        members: &[(ThreadId, ThreadGroupRef)],
    ) -> Result<CallToolResult, ToolError> {
        // A thread that joins after the members were checked stays.
        let Some((group_id, joined_before)) = members
            .iter()
            .max_by_key(|(_, group)| group.joined_at)
            .map(|(_, group)| (group.id.as_str(), group.joined_at))
        else {
            return Err(no_group());
        };
        let changed = self
            .manager
            .ungroup_threads(group_id, Some(joined_before))
            .await
            .map_err(|error| self.error(error))?;
        Ok(structured(
            format!("Ungrouped {}.", count(changed as usize)),
            json!({"group_id": group_id, "changed_threads": changed}),
        ))
    }

    fn queued_json(&self, message: &QueuedMessage, max_chars: usize) -> Value {
        let clean = self.redactor.redact(&message.text);
        let truncated = clean.chars().count() > max_chars;
        let text: String = clean.chars().take(max_chars).collect();
        json!({
            "message_id": message.message_id,
            "text": text,
            "truncated": truncated,
            "attachments": message
                .attachments
                .iter()
                .map(|attachment| self.redactor.redact(&attachment.name))
                .collect::<Vec<_>>(),
            "queued_at": message.queued_at,
            "steerable": message.steerable,
            "delivery_unknown": message.delivery_unknown,
        })
    }

    async fn queued(
        &self,
        thread_id: &ThreadId,
        message_id: &QueuedMessageId,
    ) -> Result<QueuedMessage, ToolError> {
        let mut offset = 0;
        loop {
            let page = self
                .manager
                .thread_queue(thread_id, offset)
                .await
                .map_err(|error| self.error(error))?;
            offset += page.queued.len() as u32;
            let last = page.queued.is_empty() || offset >= page.total;
            if let Some(message) = page
                .queued
                .into_iter()
                .find(|message| &message.message_id == message_id)
            {
                return Ok(message);
            }
            if last {
                return Err(ToolError::tool(format!(
                    "message {message_id} is not in the queue; it may have started already"
                )));
            }
        }
    }

    async fn queue(
        &self,
        thread_id: &ThreadId,
        offset: Option<u32>,
        message_id: Option<&str>,
    ) -> Result<CallToolResult, ToolError> {
        if let Some(message_id) = message_id {
            if offset.is_some() {
                return Err(ToolError::invalid(
                    "pass either `message_id` or `offset`, not both",
                ));
            }
            let message = self
                .queued(thread_id, &QueuedMessageId::from(message_id.trim()))
                .await?;
            let value = json!({
                "thread_id": thread_id,
                "message": self.queued_json(&message, QUEUE_TEXT_CHARS + ATTRIBUTION_CHARS),
            });
            return Ok(structured(value.to_string(), value));
        }
        let turn_id = self.summary(thread_id).await?.active_turn_id;
        let offset = offset.unwrap_or(0);
        let page = self
            .manager
            .thread_queue(thread_id, offset)
            .await
            .map_err(|error| self.error(error))?;
        let messages: Vec<Value> = page
            .queued
            .iter()
            .take(QUEUE_ROWS)
            .map(|message| self.queued_json(message, QUEUE_PREVIEW_CHARS))
            .collect();
        let next = offset.saturating_add(messages.len() as u32);
        let value = json!({
            "thread_id": thread_id,
            "turn_id": turn_id,
            "messages": messages,
            "total": page.total,
            "next_offset": (!messages.is_empty() && next < page.total).then_some(next),
        });
        Ok(structured(value.to_string(), value))
    }

    async fn update_queue(
        &self,
        caller: &ThreadId,
        thread_id: &ThreadId,
        args: QueueUpdateArgs,
    ) -> Result<CallToolResult, ToolError> {
        if args.text.is_some() && args.action != QueueChange::Edit {
            return Err(ToolError::invalid("`text` only goes with edit"));
        }
        if args.turn_id.is_some() && args.action != QueueChange::Steer {
            return Err(ToolError::invalid("`turn_id` only goes with steer"));
        }
        let message_id = QueuedMessageId::from(args.message_id.trim());
        let (what, action) = match args.action {
            QueueChange::Edit => {
                // An agent that read the message sends back the line rein put
                // above it; it gets its own.
                let text = args
                    .text
                    .as_deref()
                    .map(without_attribution)
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| ToolError::invalid("edit needs `text`"))?;
                if text.chars().count() > QUEUE_TEXT_CHARS {
                    return Err(ToolError::invalid(format!(
                        "`text` is at most {QUEUE_TEXT_CHARS} characters"
                    )));
                }
                let current = self.queued(thread_id, &message_id).await?;
                // The agent only saw the masked text; writing it back would
                // replace the person's secret with the mask.
                if text.contains(MASK) && self.redactor.redact(&current.text) != current.text {
                    return Err(ToolError::tool(
                        "this message holds a secret you cannot see, and your text would replace it; ask the person to edit it",
                    ));
                }
                let by = self.written_by(caller, Written::QueueEdit).await?;
                (
                    "Edited the queued message",
                    QueueAction::Edit {
                        text: format!("{by}\n\n{text}"),
                        attachments: current
                            .attachments
                            .into_iter()
                            .map(|attachment| attachment.id)
                            .collect(),
                    },
                )
            }
            QueueChange::MoveUp => (
                "Moved the message up",
                QueueAction::Move {
                    direction: QueueDirection::Up,
                },
            ),
            QueueChange::MoveDown => (
                "Moved the message down",
                QueueAction::Move {
                    direction: QueueDirection::Down,
                },
            ),
            QueueChange::Cancel => ("Cancelled the queued message", QueueAction::Remove),
            QueueChange::Steer => {
                let turn_id = match args.turn_id {
                    Some(turn_id) => TurnId::from(turn_id.trim()),
                    None => self
                        .summary(thread_id)
                        .await?
                        .active_turn_id
                        .ok_or_else(|| {
                            ToolError::tool(
                                "no turn is running, so there is nothing to steer; the message waits for the next turn",
                            )
                        })?,
                };
                (
                    "Steering the message into the running turn",
                    QueueAction::Steer {
                        turn_id: Some(turn_id),
                    },
                )
            }
        };
        let update = self
            .manager
            .queue_message_by_agent(thread_id, &message_id, action)
            .await
            .map_err(|error| self.error(error))?;
        let what = if update.steer_declined {
            "The agent did not take the message now, so it is first in the queue"
        } else {
            what
        };
        Ok(structured(
            format!("{what}. {} waiting.", update.total),
            json!({
                "thread_id": thread_id,
                "message_id": message_id,
                "steer_declined": update.steer_declined,
                "order": update
                    .queued
                    .iter()
                    .map(|message| &message.message_id)
                    .collect::<Vec<_>>(),
                "total": update.total,
            }),
        ))
    }

    fn question_json(&self, cue: &RemoteApprovalCue, own: bool) -> Value {
        let clean = |text: &str| self.redactor.redact(text);
        let questions: Vec<Value> = cue
            .questions
            .iter()
            .map(|question| {
                let options: Vec<Value> = question
                    .options
                    .iter()
                    .map(|option| {
                        json!({
                            "id": option.id,
                            "label": clean(&option.label),
                            "description": option.description.as_deref().map(clean),
                        })
                    })
                    .collect();
                json!({
                    "id": question.id,
                    "header": question.header.as_deref().map(clean),
                    "question": clean(&question.question),
                    "options": options,
                    "multi_select": question.multi_select,
                })
            })
            .collect();
        json!({
            "request_id": cue.approval_id,
            "prompt": clean(&cue.prompt),
            "questions": questions,
            "from_subagent": cue.subagent_id.is_some() || cue.native_subagent.is_some(),
            "answerable": !own && answerable(cue),
        })
    }

    /// What `thread_id` waits on: its questions, and how many approvals.
    async fn waiting(
        &self,
        thread_id: &ThreadId,
        own: bool,
    ) -> Result<(Vec<Value>, usize), ToolError> {
        let cues = self
            .manager
            .pending_approval_cues(thread_id)
            .await
            .map_err(|error| self.error(error))?;
        let mut questions = Vec::new();
        for cue in cues.iter().filter(|cue| cue.kind == ApprovalKind::Question) {
            let person_only = own
                || !self
                    .manager
                    .local_question(thread_id, &cue.approval_id)
                    .await;
            questions.push(self.question_json(cue, person_only));
        }
        let approvals = cues.len() - questions.len();
        Ok((questions, approvals))
    }

    async fn answer(
        &self,
        caller: &ThreadId,
        thread_id: &ThreadId,
        request_id: &str,
        answers: &serde_json::Map<String, Value>,
    ) -> Result<CallToolResult, ToolError> {
        let cue = self
            .manager
            .pending_approval_cues(thread_id)
            .await
            .map_err(|error| self.error(error))?
            .into_iter()
            .find(|cue| cue.approval_id == request_id)
            .ok_or_else(|| ToolError::tool("that question is not waiting any more"))?;
        if !answerable(&cue) {
            return Err(ToolError::tool(
                "only the person can answer this in rein: it is an approval, or a request rein cannot tell from one",
            ));
        }
        let by = self.written_by(caller, Written::Answer).await?;
        let encoded = encode_answers(&cue.questions, answers, &by)?;
        // The id is minted for this one card, so it still names the question
        // checked above.
        self.manager
            .answer_question_by_agent(thread_id, &cue.approval_id, encoded)
            .await
            .map_err(|error| self.error(error))?;
        Ok(structured(
            "Answered the question.",
            json!({"thread_id": thread_id, "request_id": request_id, "answered": true}),
        ))
    }

    fn settings_json(&self, summary: &ThreadSummary) -> Value {
        let clean = |text: &String| self.redactor.redact(text);
        json!({
            "thread_id": summary.thread_id,
            "title": self.redactor.title(&summary.title),
            "harness": summary.harness,
            "agent_id": summary.agent_id,
            "model": clean(&summary.model),
            "reported_model": summary.reported_model.as_ref().map(clean),
            "models": summary.models.iter().map(clean).collect::<Vec<_>>(),
            "reasoning_effort": summary.reasoning_effort,
            "reasoning_efforts": summary.reasoning_efforts,
            "fast": summary.fast,
            "fast_available": summary.fast_available,
            "runtime_mode": summary.runtime_mode,
            "turn_running": summary.active_turn_id.is_some(),
        })
    }

    async fn settings(&self, thread_id: &ThreadId) -> Result<CallToolResult, ToolError> {
        let value = self.settings_json(&self.summary(thread_id).await?);
        Ok(structured(value.to_string(), value))
    }

    /// Applies each setting in the order they depend on each other. One that
    /// fails leaves the earlier ones changed, and the error says which.
    async fn configure(
        &self,
        thread_id: &ThreadId,
        args: ConfigureArgs,
    ) -> Result<CallToolResult, ToolError> {
        let ConfigureArgs {
            thread_id: _,
            harness,
            agent_id,
            mut model,
            reasoning_effort,
            fast,
        } = args;
        if harness.is_none() && model.is_none() && reasoning_effort.is_none() && fast.is_none() {
            return Err(ToolError::invalid(
                "pass `harness`, `model`, `reasoning_effort` or `fast`",
            ));
        }
        if (harness == Some(HarnessKind::Acp)) != agent_id.is_some() {
            return Err(ToolError::invalid(
                "`agent_id` names the agent for harness acp, and only goes with it",
            ));
        }
        let before = self.summary(thread_id).await?;
        let mut done: Vec<&str> = Vec::new();
        let mut dropped = Vec::new();
        let failed = |done: &[&str], what: &str, error: ManagerError| {
            let mut error = self.error(error);
            if !done.is_empty() {
                error.message = format!(
                    "Changed {}, but not {what}: {}",
                    done.join(", "),
                    error.message
                );
            }
            error
        };
        if let Some(harness) = harness
            && (harness != before.harness || agent_id != before.agent_id)
        {
            let model = model.take().ok_or_else(|| {
                ToolError::invalid("a new `harness` needs a `model` that it offers")
            })?;
            let outcome = self
                .manager
                .switch_thread_harness(
                    thread_id,
                    SwitchRequest {
                        harness,
                        agent_id,
                        model,
                    },
                )
                .await
                .map_err(|error| failed(&done, "the harness", error))?;
            dropped = outcome.dropped;
            done.push("harness and model");
        }
        // A model with no fast tier is refused while fast is on, so turning
        // it off comes first.
        if fast == Some(false) {
            self.manager
                .set_thread_fast(thread_id, false)
                .await
                .map_err(|error| failed(&done, "fast", error))?;
            done.push("fast");
        }
        if let Some(model) = model {
            self.manager
                .set_thread_model(thread_id, model)
                .await
                .map_err(|error| failed(&done, "the model", error))?;
            done.push("model");
        }
        if let Some(effort) = reasoning_effort {
            let effort = Some(effort).filter(|effort| effort.trim() != "default");
            self.manager
                .set_thread_reasoning_effort(thread_id, effort)
                .await
                .map_err(|error| failed(&done, "the reasoning effort", error))?;
            done.push("reasoning effort");
        }
        if fast == Some(true) {
            self.manager
                .set_thread_fast(thread_id, true)
                .await
                .map_err(|error| failed(&done, "fast", error))?;
            done.push("fast");
        }
        let summary = self.summary(thread_id).await?;
        let mut text = if done.is_empty() {
            "The thread already runs on that harness.".to_owned()
        } else {
            format!("Changed {}.", done.join(", "))
        };
        if !dropped.is_empty() {
            text.push_str(" The new harness does not offer some old settings; see `dropped`.");
        }
        Ok(structured(
            text,
            json!({"settings": self.settings_json(&summary), "dropped": dropped}),
        ))
    }
}

fn count(threads: usize) -> String {
    match threads {
        1 => "1 thread".into(),
        threads => format!("{threads} threads"),
    }
}

fn no_group() -> ToolError {
    ToolError::tool("no thread on this computer is in that group; thread_groups lists them")
}

impl AgentToolsProvider {
    /// Answers one of [`NAMES`]. The caller has already checked that this
    /// session may use them at all; this checks each other thread it names.
    pub(super) async fn call_controls(
        &self,
        scope: &McpScope,
        name: &str,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        if scope.machine != self.host {
            return Err(ToolError::tool(
                "only this computer's own sessions can manage its threads",
            ));
        }
        let caller = Self::calling_thread(scope)?;
        let controls = Controls {
            manager: &self.manager,
            redactor: &self.redactor,
        };
        match name {
            "thread_rename" => {
                let args: RenameArgs = parse(args)?;
                let target = self.control_target(scope, &caller, args.thread_id).await?;
                controls
                    .rename(&target, args.title.as_deref(), args.regenerate)
                    .await
            }
            "thread_organize" => {
                let mut args: OrganizeArgs = parse(args)?;
                let until = snooze_until(&args, Utc::now())?;
                let target = self
                    .control_target(scope, &caller, args.thread_id.take())
                    .await?;
                controls.organize(&target, args.action, until).await
            }
            "thread_groups" => {
                let NoArgs {} = parse(args)?;
                let threads = self
                    .reachable(scope, &caller, controls.threads().await)
                    .await;
                Ok(controls.groups(&threads).await)
            }
            "thread_group_update" => {
                let change = parse::<GroupArgs>(args)?.check()?;
                self.update_group(scope, &caller, &controls, change).await
            }
            "thread_queue" => {
                let args: QueueArgs = parse(args)?;
                let target = self.control_target(scope, &caller, args.thread_id).await?;
                controls
                    .queue(&target, args.offset, args.message_id.as_deref())
                    .await
            }
            "thread_queue_update" => {
                let mut args: QueueUpdateArgs = parse(args)?;
                let target = self
                    .control_target(scope, &caller, args.thread_id.take())
                    .await?;
                controls.update_queue(&caller, &target, args).await
            }
            "thread_questions" => {
                let args: TargetArgs = parse(args)?;
                let one = args.thread_id.is_some();
                let targets: Vec<ThreadId> = if one {
                    vec![self.control_target(scope, &caller, args.thread_id).await?]
                } else {
                    self.reachable(scope, &caller, controls.threads().await)
                        .await
                        .into_iter()
                        .map(|summary| summary.thread_id)
                        .collect()
                };
                let mut threads = Vec::new();
                for target in targets {
                    let (questions, approvals) =
                        match controls.waiting(&target, target == caller).await {
                            Ok(waiting) => waiting,
                            Err(error) if one => return Err(error),
                            // It closed while the others were read.
                            Err(_) => continue,
                        };
                    if !questions.is_empty() || approvals > 0 {
                        threads.push(json!({
                            "thread_id": target,
                            "questions": questions,
                            "approvals_waiting_for_person": approvals,
                        }));
                    }
                }
                let value = json!({"threads": threads});
                Ok(structured(value.to_string(), value))
            }
            "thread_question_answer" => {
                let args: AnswerArgs = parse(args)?;
                let target = self
                    .control_target(scope, &caller, Some(args.thread_id))
                    .await?;
                // What this thread asks is meant for the person.
                if target == caller {
                    return Err(ToolError::tool(
                        "this thread's own questions are for the person to answer",
                    ));
                }
                controls
                    .answer(&caller, &target, args.request_id.trim(), &args.answers)
                    .await
            }
            "thread_settings" => {
                let args: TargetArgs = parse(args)?;
                let target = self.control_target(scope, &caller, args.thread_id).await?;
                controls.settings(&target).await
            }
            "thread_configure" => {
                let mut args: ConfigureArgs = parse(args)?;
                let target = self
                    .control_target(scope, &caller, args.thread_id.take())
                    .await?;
                controls.configure(&target, args).await
            }
            other => Err(ToolError::protocol(
                rein_mcp::jsonrpc::INVALID_PARAMS,
                format!("rein has no tool named `{other}`"),
            )),
        }
    }

    /// The thread a call acts on: the named one once it is allowed, or the
    /// caller's own.
    async fn control_target(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        named: Option<String>,
    ) -> Result<ThreadId, ToolError> {
        let Some(named) = named else {
            return Ok(caller.clone());
        };
        let target = ThreadId::from(named.trim());
        if target.as_str().is_empty() {
            return Err(ToolError::invalid("`thread_id` must not be empty"));
        }
        self.authorize(scope, caller, &target).await?;
        Ok(target)
    }

    async fn authorize(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        target: &ThreadId,
    ) -> Result<(), ToolError> {
        if target == caller {
            return Ok(());
        }
        self.authorized_target(scope, target).await
    }

    /// The threads of `threads` this session may act on.
    async fn reachable(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        threads: Vec<ThreadSummary>,
    ) -> Vec<ThreadSummary> {
        let mut allowed = Vec::with_capacity(threads.len());
        for summary in threads {
            if self
                .authorize(scope, caller, &summary.thread_id)
                .await
                .is_ok()
            {
                allowed.push(summary);
            }
        }
        allowed
    }

    /// Runs a group change once every thread it would touch is allowed.
    async fn update_group(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        controls: &Controls<'_>,
        change: GroupChange,
    ) -> Result<CallToolResult, ToolError> {
        match change {
            GroupChange::Create { name, threads } => {
                for thread_id in &threads {
                    self.authorize(scope, caller, thread_id).await?;
                }
                let group = ThreadGroup {
                    id: format!("grp_{}", uuid::Uuid::now_v7().simple()),
                    name,
                    named_at: Utc::now(),
                };
                controls.set_group(&threads, Some(group)).await
            }
            GroupChange::Add { group_id, threads } => {
                for thread_id in &threads {
                    self.authorize(scope, caller, thread_id).await?;
                }
                let reachable = self
                    .reachable(scope, caller, controls.threads().await)
                    .await;
                let (_, group) = members(&reachable, &group_id)
                    .into_iter()
                    .next()
                    .ok_or_else(no_group)?;
                controls.set_group(&threads, Some(group.group())).await
            }
            GroupChange::Remove { threads } => {
                for thread_id in &threads {
                    self.authorize(scope, caller, thread_id).await?;
                }
                controls.set_group(&threads, None).await
            }
            GroupChange::Rename { group_id, name } => {
                let members = members(&controls.threads().await, &group_id);
                for (thread_id, _) in &members {
                    self.authorize(scope, caller, thread_id).await?;
                }
                controls.rename_group(&members, name, Utc::now()).await
            }
            GroupChange::Ungroup { group_id } => {
                let members = members(&controls.threads().await, &group_id);
                for (thread_id, _) in &members {
                    self.authorize(scope, caller, thread_id).await?;
                }
                controls.ungroup(&members).await
            }
        }
    }
}

fn members(threads: &[ThreadSummary], group_id: &str) -> Vec<(ThreadId, ThreadGroupRef)> {
    threads
        .iter()
        .filter_map(|summary| {
            let group = summary.group.as_deref()?;
            (group.id == group_id.trim()).then(|| (summary.thread_id.clone(), group.clone()))
        })
        .collect()
}
