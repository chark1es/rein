//! A conversation folded from its events, as the app shows it.
//!
//! An edited prompt takes its turn and every later one out of the thread, so
//! a page of older turns is folded together with everything after it: a later
//! edit can still remove what the page holds.

use std::collections::HashSet;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use rein_protocol::{
    ClientRequest, Event, HarnessKind, Item, MessageRole, ResponseBody, SeqEvent, ThreadId,
    ThreadSummary, ToolCall, TurnId, TurnStatus, Usage,
};
use serde::Serialize;

use super::client::{Client, unexpected};

/// One thing that happened in the conversation.
#[derive(Clone, Debug, Serialize)]
pub(super) struct Row {
    /// Where it stands in the journal.
    pub(super) seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) turn_id: Option<TurnId>,
    #[serde(skip)]
    id: String,
    #[serde(flatten)]
    pub(super) body: Body,
}

/// What a [`Row`] shows.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Body {
    Message {
        role: MessageRole,
        text: String,
        /// Names of the attached files.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        /// Still being written.
        partial: bool,
    },
    Tool {
        call: Box<ToolCall>,
    },
    Delegated {
        thread_id: Option<ThreadId>,
        task: String,
        harness: HarnessKind,
        model: String,
        state: rein_protocol::SubagentState,
    },
    /// The agent waits for the person.
    Waiting {
        prompt: String,
    },
    SystemNotice {
        message: String,
    },
    Error {
        message: String,
    },
    Switched {
        from: HarnessKind,
        to: HarnessKind,
    },
}

/// One turn's own facts.
#[derive(Clone, Debug)]
pub(super) struct Turn {
    seq: u64,
    pub(super) turn_id: TurnId,
    pub(super) harness: Option<HarnessKind>,
    pub(super) started_at: Option<DateTime<Utc>>,
    pub(super) status: Option<TurnStatus>,
    pub(super) usage: Usage,
}

/// The folded conversation.
#[derive(Debug, Default)]
pub(super) struct Transcript {
    pub(super) rows: Vec<Row>,
    pub(super) turns: Vec<Turn>,
    /// Older events end below this sequence; `None` when none were left out.
    pub(super) earlier: Option<u64>,
    removed: HashSet<TurnId>,
}

/// The turn an event belongs to, for the events folded here.
fn turn_of(event: &Event) -> Option<&TurnId> {
    match event {
        Event::TurnStarted { turn_id, .. }
        | Event::MessageDelta { turn_id, .. }
        | Event::ItemCompleted { turn_id, .. }
        | Event::ToolCall { turn_id, .. }
        | Event::ApprovalRequested { turn_id, .. }
        | Event::TurnCompleted { turn_id, .. } => Some(turn_id),
        _ => None,
    }
}

impl Transcript {
    /// Adds a row, or replaces what the row with this id shows.
    fn put(&mut self, seq: u64, turn_id: Option<TurnId>, id: String, body: Body) {
        // Newest first: a change is nearly always to one of the last rows.
        if let Some(row) = self.rows.iter_mut().rfind(|row| row.id == id) {
            row.body = body;
            return;
        }
        self.rows.push(Row {
            seq,
            turn_id,
            id,
            body,
        });
    }

    fn turn(&mut self, seq: u64, turn_id: &TurnId) -> &mut Turn {
        let at = match self.turns.iter().rposition(|turn| &turn.turn_id == turn_id) {
            Some(at) => at,
            None => {
                self.turns.push(Turn {
                    seq,
                    turn_id: turn_id.clone(),
                    harness: None,
                    started_at: None,
                    status: None,
                    usage: Usage::default(),
                });
                self.turns.len() - 1
            }
        };
        &mut self.turns[at]
    }

    pub(super) fn apply(&mut self, SeqEvent { seq, event }: SeqEvent) {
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
                let turn = self.turn(seq, &turn_id);
                turn.started_at.get_or_insert(started_at);
                turn.harness = harness.or(turn.harness);
            }
            Event::MessageDelta {
                turn_id,
                item_id,
                text,
                ..
            } => {
                if let Some(row) = self.rows.iter_mut().rfind(|row| row.id == item_id) {
                    if let Body::Message {
                        text: written,
                        partial: true,
                        ..
                    } = &mut row.body
                    {
                        written.push_str(&text);
                    }
                    return;
                }
                self.put(
                    seq,
                    Some(turn_id),
                    item_id,
                    Body::Message {
                        role: MessageRole::Assistant,
                        text,
                        files: Vec::new(),
                        partial: true,
                    },
                );
            }
            Event::ItemCompleted { turn_id, item, .. } => {
                let (id, body) = match item {
                    Item::Message {
                        item_id,
                        role,
                        text,
                        attachments,
                    } => (
                        item_id,
                        Body::Message {
                            role,
                            text,
                            files: attachments.into_iter().map(|file| file.name).collect(),
                            partial: false,
                        },
                    ),
                    Item::ToolCall { tool_call, .. } => (
                        tool_call.tool_call_id.clone(),
                        Body::Tool {
                            call: Box::new(tool_call),
                        },
                    ),
                    Item::Delegated {
                        subagent_id,
                        thread_id,
                        task,
                        harness,
                        model,
                        state,
                        ..
                    } => (
                        subagent_id.to_string(),
                        Body::Delegated {
                            thread_id,
                            task,
                            harness,
                            model,
                            state,
                        },
                    ),
                };
                self.put(seq, Some(turn_id), id, body);
            }
            Event::ToolCall {
                turn_id, tool_call, ..
            } => self.put(
                seq,
                Some(turn_id),
                tool_call.tool_call_id.clone(),
                Body::Tool {
                    call: Box::new(tool_call),
                },
            ),
            Event::ApprovalRequested {
                turn_id,
                approval_id,
                prompt,
                ..
            } => self.put(seq, Some(turn_id), approval_id, Body::Waiting { prompt }),
            Event::ApprovalResolved { approval_id, .. } => {
                self.rows.retain(|row| row.id != approval_id);
            }
            Event::TurnCompleted {
                turn_id,
                usage,
                status,
                ..
            } => {
                let turn = self.turn(seq, &turn_id);
                turn.status = Some(status);
                turn.usage = usage;
            }
            Event::SystemNotice { message, .. } => {
                let turn_id = self.rows.last().and_then(|row| row.turn_id.clone());
                self.put(
                    seq,
                    turn_id,
                    format!("seq:{seq}"),
                    Body::SystemNotice { message },
                );
            }
            Event::Error { message, .. } => {
                let turn_id = self.rows.last().and_then(|row| row.turn_id.clone());
                self.put(seq, turn_id, format!("seq:{seq}"), Body::Error { message });
            }
            Event::HarnessSwitched { from, to, .. } => {
                self.put(seq, None, format!("seq:{seq}"), Body::Switched { from, to });
            }
            Event::ThreadRewound { before_item_id, .. } => self.rewind(&before_item_id),
            _ => {}
        }
    }

    /// The edited prompt's turn and everything after it left the thread.
    fn rewind(&mut self, before_item_id: &str) {
        let Some(at) = self.rows.iter().position(|row| row.id == before_item_id) else {
            // A prompt older than everything read: all of it came after.
            if self.earlier.is_some() {
                self.removed
                    .extend(self.rows.drain(..).filter_map(|row| row.turn_id));
                self.removed
                    .extend(self.turns.drain(..).map(|turn| turn.turn_id));
            }
            return;
        };
        let turn_id = self.rows[at].turn_id.clone();
        let first = self
            .rows
            .iter()
            .position(|row| turn_id.is_some() && row.turn_id == turn_id)
            .unwrap_or(at);
        self.removed
            .extend(self.rows.drain(first..).filter_map(|row| row.turn_id));
        if let Some(at) = self
            .turns
            .iter()
            .position(|turn| Some(&turn.turn_id) == turn_id.as_ref())
        {
            self.removed
                .extend(self.turns.drain(at..).map(|turn| turn.turn_id));
        }
    }

    /// Keeps only what began before `seq`.
    fn end_before(&mut self, seq: u64) {
        self.rows.retain(|row| row.seq < seq);
        self.turns.retain(|turn| turn.seq < seq);
    }
}

/// Reads the newest `turns` turns of a thread, or the newest that end before
/// the sequence `before`.
pub(super) async fn load(
    client: &mut Client,
    thread_id: &ThreadId,
    turns: u32,
    before: Option<u64>,
) -> Result<(ThreadSummary, Transcript)> {
    if !client.thread_tail {
        bail!("the running reind is too old for this command. Update rein and try again.");
    }
    let mut transcript = Transcript::default();
    let mut summary = read(client, thread_id, &mut transcript, 0, Some(turns), before).await?;
    if let Some(before) = before {
        summary = read(
            client,
            thread_id,
            &mut transcript,
            before.saturating_sub(1),
            None,
            None,
        )
        .await?;
        transcript.end_before(before);
    }
    Ok((summary, transcript))
}

/// Folds one range of a thread's events, in as many pages as it takes.
async fn read(
    client: &mut Client,
    thread_id: &ThreadId,
    transcript: &mut Transcript,
    mut since_seq: u64,
    mut tail_turns: Option<u32>,
    before_seq: Option<u64>,
) -> Result<ThreadSummary> {
    loop {
        let answer = client
            .request(ClientRequest::GetThread {
                thread_id: thread_id.clone(),
                since_seq,
                skip_summaries: true,
                tail_turns,
                before_seq,
            })
            .await?;
        let ResponseBody::Thread {
            summary,
            events,
            next_seq,
            more,
            earlier,
        } = answer
        else {
            return Err(unexpected());
        };
        if tail_turns.take().is_some() {
            transcript.earlier = earlier;
        }
        for event in events {
            transcript.apply(event);
        }
        if !more || next_seq <= since_seq {
            return Ok(summary);
        }
        since_seq = next_seq;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use rein_protocol::ToolCallStatus;

    use super::*;

    fn thread() -> ThreadId {
        ThreadId::new("thr_1")
    }

    fn said(turn: &str, item: &str, role: MessageRole, text: &str) -> Event {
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

    fn delta(turn: &str, item: &str, text: &str) -> Event {
        Event::MessageDelta {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            item_id: item.into(),
            text: text.into(),
        }
    }

    /// A tool call of `ms` milliseconds.
    pub(in crate::cli) fn tool(
        turn: &str,
        id: &str,
        name: &str,
        status: ToolCallStatus,
        ms: i64,
    ) -> Event {
        let started_at: DateTime<Utc> = "2026-12-01T10:00:00Z".parse().unwrap();
        Event::ToolCall {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            tool_call: ToolCall {
                tool_call_id: id.into(),
                name: name.into(),
                status,
                summary: "cat ~/private.txt".into(),
                input: Some(serde_json::json!({"command": "cat ~/private.txt"})),
                is_command: None,
                output: Some("private".into()),
                started_at,
                completed_at: (status != ToolCallStatus::Running)
                    .then(|| started_at + chrono::Duration::milliseconds(ms)),
                stats: None,
                mcp_app: None,
            },
        }
    }

    pub(in crate::cli) fn started(turn: &str) -> Event {
        Event::TurnStarted {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            started_at: "2026-12-01T10:00:00Z".parse().unwrap(),
            harness: Some(HarnessKind::Codex),
        }
    }

    pub(in crate::cli) fn completed(turn: &str, status: TurnStatus, duration_ms: u64) -> Event {
        Event::TurnCompleted {
            thread_id: thread(),
            turn_id: TurnId::new(turn),
            usage: Usage {
                input_tokens: 100,
                output_tokens: 10,
                cost_micros: 5_000,
                duration_ms,
                ..Usage::default()
            },
            status,
            changes: None,
            goal_continues: false,
        }
    }

    pub(in crate::cli) fn fold(earlier: Option<u64>, events: Vec<Event>) -> Transcript {
        let mut transcript = Transcript {
            earlier,
            ..Transcript::default()
        };
        for (at, event) in events.into_iter().enumerate() {
            transcript.apply(SeqEvent {
                seq: at as u64 + 1,
                event,
            });
        }
        transcript
    }

    fn texts(transcript: &Transcript) -> Vec<&str> {
        transcript
            .rows
            .iter()
            .filter_map(|row| match &row.body {
                Body::Message { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn rewound(item: &str) -> Event {
        Event::ThreadRewound {
            thread_id: thread(),
            before_item_id: item.into(),
            files_restored: false,
            restore_id: None,
            at: "2026-12-01T10:00:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn streamed_text_is_replaced_by_the_finished_message() {
        let mut transcript = fold(
            None,
            vec![
                said("t1", "u1", MessageRole::User, "hi"),
                started("t1"),
                delta("t1", "a1", "hel"),
                delta("t1", "a1", "lo"),
            ],
        );
        assert_eq!(texts(&transcript), ["hi", "hello"]);
        transcript.apply(SeqEvent {
            seq: 9,
            event: said("t1", "a1", MessageRole::Assistant, "hello there"),
        });
        assert_eq!(texts(&transcript), ["hi", "hello there"]);
    }

    #[test]
    fn a_tool_call_keeps_one_row_with_its_last_state() {
        let transcript = fold(
            None,
            vec![
                tool("t1", "c1", "Bash", ToolCallStatus::Running, 0),
                tool("t1", "c1", "Bash", ToolCallStatus::Failed, 20),
            ],
        );
        assert_eq!(transcript.rows.len(), 1);
        assert!(matches!(
            &transcript.rows[0].body,
            Body::Tool { call } if call.status == ToolCallStatus::Failed
        ));
    }

    #[test]
    fn an_edited_prompt_takes_its_turn_and_later_ones_away() {
        let events = vec![
            said("t1", "u1", MessageRole::User, "one"),
            started("t1"),
            said("t2", "u2", MessageRole::User, "two"),
            started("t2"),
            said("t2", "a2", MessageRole::Assistant, "answer"),
            rewound("u2"),
            // A late row of the removed turn never brings it back.
            completed("t2", TurnStatus::Completed, 1),
            said("t3", "u3", MessageRole::User, "three"),
        ];
        let transcript = fold(None, events.clone());
        assert_eq!(texts(&transcript), ["one", "three"]);
        assert_eq!(transcript.turns.len(), 1);
        // On an older page, the later edit counts and later rows do not show.
        let mut page = fold(None, events);
        page.end_before(5);
        assert_eq!(texts(&page), ["one"]);
    }

    #[test]
    fn an_edit_of_a_prompt_before_the_page_empties_it() {
        let events = || {
            vec![
                said("t2", "u2", MessageRole::User, "two"),
                rewound("u1"),
                said("t3", "u3", MessageRole::User, "three"),
            ]
        };
        assert_eq!(texts(&fold(Some(1), events())), ["three"]);
        assert_eq!(texts(&fold(None, events())), ["two", "three"]);
    }
}
