//! Bounded handoffs for threads that continue somewhere else.
//!
//! An imported thread has no live harness session. Its first new message
//! starts a fresh one, and the saved history must reach that agent without
//! crowding out the person's request. [`build`] selects the original request
//! plus the newest messages, in order, under a byte budget; the request itself
//! is appended afterwards and is never shortened.
//!
//! The builder takes only roles and text, so the import fallback, provider
//! switching and forking all use the same selection and budget rules.

use rein_protocol::{MessageRole, ToolCall, ToolCallStatus};

/// Default budget for one handoff, in UTF-8 bytes.
///
/// A byte is charged conservatively as one token, so 16,000 leaves most of a
/// model's window for instructions, tools and the work that follows.
pub const DEFAULT_HANDOFF_BYTES: usize = 16_000;

/// Smallest budget a setting may ask for.
pub const MIN_HANDOFF_BYTES: usize = 1_024;

/// Largest budget a setting may ask for.
pub const MAX_HANDOFF_BYTES: usize = 64_000;

/// The ceiling imported history has on its own, independent of the handoff
/// setting.
pub const IMPORTED_HISTORY_BYTES: usize = 64_000;

/// Most messages one handoff carries.
pub const MAX_HANDOFF_MESSAGES: usize = 200;

/// Environment variable that overrides [`DEFAULT_HANDOFF_BYTES`].
pub const ENV_HANDOFF_BYTES: &str = "REIN_HANDOFF_BYTES";

/// Where the history in a handoff came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffKind {
    /// A transcript read from another harness's own storage.
    Imported,
    /// A copy of a rein thread's transcript, made by a fork.
    Forked,
    /// The kept part of an edited conversation, continuing after a rewind.
    Rewound,
    /// Conversation moved from another computer.
    Moved,
    /// The previous session ran out of context.
    Recovery,
}

impl HandoffKind {
    /// The line that introduces the history to the agent.
    fn header(self) -> &'static str {
        match self {
            Self::Imported => "Earlier conversation history, imported from another harness.\n\n",
            Self::Forked => "Earlier conversation history, forked from another thread.\n\n",
            Self::Moved => {
                "Continue this conversation in its new checkout on this computer. The earlier session stayed there.\n\n"
            }
            Self::Recovery => {
                "Earlier conversation history, after the previous session ran out of context.\n\n"
            }
            Self::Rewound => {
                "Earlier conversation history, after an earlier message was edited and the turns after it removed.\n\n"
            }
        }
    }
}

/// One saved message offered to the builder.
#[derive(Clone, Copy, Debug)]
pub struct HandoffMessage<'a> {
    /// Who authored it.
    pub role: MessageRole,
    /// Its text.
    pub text: &'a str,
}

/// Reads the configured handoff budget, clamped to the documented range.
pub fn budget_from_env() -> usize {
    std::env::var(ENV_HANDOFF_BYTES)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map(clamp_budget)
        .unwrap_or(DEFAULT_HANDOFF_BYTES)
}

/// Clamps a budget to [`MIN_HANDOFF_BYTES`]..=[`MAX_HANDOFF_BYTES`].
pub fn clamp_budget(bytes: usize) -> usize {
    bytes.clamp(MIN_HANDOFF_BYTES, MAX_HANDOFF_BYTES)
}

/// Selects the history block of a handoff, or `None` when there is no history.
///
/// Recent turns, the first request and recent activity take precedence. Entries
/// are kept intact in their original order. `budget` covers the
/// whole handoff: the header, every message exactly as it is serialised, the
/// request lead and `request` itself. The block ends with the lead line, and
/// the caller appends `request` verbatim with [`with_request`], so the result
/// never exceeds the budget.
pub fn build(messages: &[HandoffMessage<'_>], budget: usize, request: &str) -> Option<String> {
    build_for(HandoffKind::Imported, messages, budget, request)
}

/// Builds a handoff that says where its history came from.
///
/// The selection, budget and return value are exactly [`build`]'s; only the
/// header differs so a forked or rewound thread does not claim it was imported.
pub fn build_for(
    kind: HandoffKind,
    messages: &[HandoffMessage<'_>],
    budget: usize,
    request: &str,
) -> Option<String> {
    select(
        kind,
        messages,
        clamp_budget(budget).saturating_sub(request.len()),
        false,
    )
    .map(|history| history.inline())
}

/// One selection for both the text fallback and native history injection.
#[derive(Clone)]
pub(crate) struct History(pub Vec<(MessageRole, String)>);

impl History {
    pub fn inline(&self) -> String {
        let mut block = String::new();
        for (_, text) in &self.0 {
            block.push_str(text);
            block.push_str("\n\n");
        }
        block.push_str(REQUEST_LEAD);
        block
    }
}

/// Space left after the request and attachments, with and without the work reserve.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Room {
    pub history: usize,
    pub available: usize,
}

/// The history cap can fall below the configuration minimum, even to zero.
/// Never clamp it back up.
pub(crate) fn room(
    window: Option<u64>,
    request: &str,
    media: impl Iterator<Item = impl AsRef<str>>,
) -> Result<Room, ()> {
    let window = window.filter(|w| *w > 0).unwrap_or(128_000);
    let cost = media.fold(request.len() as u64, |used, mime| {
        used.saturating_add(
            if mime
                .as_ref()
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case("image/"))
            {
                8192
            } else {
                4096
            },
        )
    });
    let available = window.checked_sub(cost).ok_or(())?;
    let reserve = 16_000.max(window.div_ceil(4)).min(window.div_ceil(2));
    Ok(Room {
        history: available
            .saturating_sub(reserve)
            .min(IMPORTED_HISTORY_BYTES as u64) as usize,
        available: usize::try_from(available).unwrap_or(usize::MAX),
    })
}

const FILE_CHANGE: &str = "File change: ";

fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn suffix(text: &str, bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// A result is an observation. No arguments, application state or arbitrary
/// structured tool output crosses sessions. Only commands get an output tail.
pub(crate) fn activity(
    call: &ToolCall,
    redactor: Option<&crate::mcp_server::Redactor>,
) -> Option<String> {
    let status = match call.status {
        ToolCallStatus::Running => return None,
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        ToolCallStatus::Denied => "denied",
    };
    let clean = |text: &str| {
        let text = redactor.map_or_else(|| rein_forge::redact(text), |r| r.redact(text));
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let name = clean(&call.name);
    let name = prefix(&name, 60);
    let mut line = format!("{name} {status}");
    let command = call.is_command.unwrap_or_else(|| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "bash" | "command" | "shell" | "exec_command" | "terminal"
        )
    });
    let file_change = matches!(call.stats, Some(rein_protocol::ToolStats::Diff { .. }))
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "edit" | "write" | "multiedit" | "apply_patch"
        );
    if file_change {
        line.insert_str(0, FILE_CHANGE);
    }
    if command || file_change {
        let summary = clean(&call.summary);
        line.push_str(": ");
        line.push_str(prefix(&summary, 120));
    }
    if command && let Some(output) = call.output.as_deref() {
        let tail = clean(output);
        if !tail.is_empty() {
            line.push_str(" — ");
            line.push_str(suffix(&tail, 240));
        }
    }
    Some(line)
}

/// Both thread_read and handoff selection number the delivered view here,
/// before applying any per-request exclusions or pagination.
pub(crate) fn numbered<T>(entries: &[T]) -> impl Iterator<Item = (usize, &T)> {
    entries.iter().enumerate().map(|(i, entry)| (i + 1, entry))
}

/// Select intact entries by priority, then return them in delivery order.
/// System is reserved for the compact activity lines from the journal fold.
pub(crate) fn select(
    kind: HandoffKind,
    messages: &[HandoffMessage<'_>],
    budget: usize,
    native: bool,
) -> Option<History> {
    let numbered: Vec<_> = numbered(messages).map(|(i, &m)| (i, m)).collect();
    select_numbered(
        kind,
        &numbered,
        Room {
            history: budget,
            available: budget,
        },
        native,
    )
}

/// Positions come from the delivered journal, before excluding the request
/// being retried. They are the same one-based positions thread_read accepts.
pub(crate) fn select_numbered(
    kind: HandoffKind,
    messages: &[(usize, HandoffMessage<'_>)],
    room: Room,
    native: bool,
) -> Option<History> {
    if messages.is_empty() {
        return None;
    }
    // Charge the actual JSON items (including escaped text) for Codex.
    // This also leaves enough room for the inline method-not-found fallback.
    let budget = room.history.min(IMPORTED_HISTORY_BYTES);
    let header_cost = |text: &str| {
        if native {
            // JSON array delimiters and a reserve for the request envelope.
            rein_harness::codex_history_item(MessageRole::User, text)
                .to_string()
                .len()
                + 2
                + 256
        } else {
            text.len() + 2 + REQUEST_LEAD.len()
        }
    };
    let cost = |m: HandoffMessage<'_>, left: usize| {
        let text = m.text.trim_end();
        // Encoding can only add bytes. Reject a losing candidate before
        // allocating the labelled text and the native JSON item.
        if text.len() > left {
            return None;
        }
        let size = if native {
            let text = format!("{}{text}", label(m.role));
            rein_harness::codex_history_item(m.role, &text)
                .to_string()
                .len()
                + 1
        } else {
            label(m.role).len() + text.len() + 2
        };
        (size <= left).then_some(size)
    };
    let mut header = format!("{}\n{HISTORY_GUIDANCE}", kind.header().trim_end());
    let base_cost = header_cost(&header);
    let mut remaining = budget.saturating_sub(base_cost);
    let all_fit = messages.len() <= MAX_HANDOFF_MESSAGES
        && messages
            .iter()
            .try_fold(remaining, |left, (_, m)| {
                cost(*m, left).map(|size| left - size)
            })
            .is_some();
    let mut selected = std::collections::BTreeSet::new();
    if !all_fit {
        let mut priority = Vec::new();
        let mut add = |index: usize| {
            if selected.len() == MAX_HANDOFF_MESSAGES || selected.contains(&index) {
                return;
            }
            if let Some(size) = cost(messages[index].1, remaining) {
                remaining -= size;
                selected.insert(index);
                priority.push((index, size));
            }
        };
        for index in [
            messages
                .iter()
                .rposition(|(_, m)| m.role == MessageRole::User),
            messages
                .iter()
                .rposition(|(_, m)| m.role == MessageRole::Assistant),
            messages
                .iter()
                .position(|(_, m)| m.role == MessageRole::User),
            messages
                .iter()
                .rposition(|(_, m)| m.role == MessageRole::System),
            messages.iter().rposition(|(_, m)| {
                m.role == MessageRole::System && m.text.starts_with(FILE_CHANGE)
            }),
        ]
        .into_iter()
        .flatten()
        {
            add(index);
        }
        for activity in [false, true] {
            for (i, (_, message)) in messages.iter().enumerate().rev() {
                if (message.role == MessageRole::System) == activity {
                    add(i);
                }
            }
        }
        // Charge the exact ranges, including gaps between selected entries.
        // Give back the lowest-priority entries until the note also fits.
        loop {
            let mut gaps: Vec<(usize, usize)> = Vec::new();
            for (index, &(position, _)) in messages.iter().enumerate() {
                if selected.contains(&index) {
                    continue;
                }
                if let Some((_, end)) = gaps.last_mut()
                    && *end + 1 == position
                {
                    *end = position;
                } else {
                    gaps.push((position, position));
                }
            }
            let first = gaps.first()?.0;
            let ranges = gaps
                .into_iter()
                .map(|(start, end)| {
                    if start == end {
                        start.to_string()
                    } else {
                        format!("{start}-{end}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let omission = format!(
                "omitted: {ranges}. If you need an entry, read it with rein__thread_read({{\"start\":{first}}}) and follow next."
            );
            let full = format!("{header}\nHistory {omission}");
            // Only a recovery with no entries can borrow from the work reserve.
            let allowance = if kind == HandoffKind::Recovery && selected.is_empty() {
                room.available
            } else {
                budget.min(remaining + base_cost)
            };
            if header_cost(&full) <= allowance {
                header = full;
                break;
            }
            if let Some((index, size)) = priority.pop() {
                selected.remove(&index);
                remaining += size;
            } else {
                let note = format!("Earlier conversation history (context only) {omission}");
                if kind != HandoffKind::Recovery && header_cost(&note) > budget {
                    return None;
                }
                header = note;
                break;
            }
        }
    } else {
        selected.extend(0..messages.len());
    }
    let mut items = vec![(MessageRole::User, header)];
    for index in selected {
        let m = messages[index].1;
        items.push((m.role, format!("{}{}", label(m.role), m.text.trim_end())));
    }
    Some(History(items))
}

/// Appends the person's new request to a history block.
///
/// The request is never shortened or rewritten: it is the caller's exact text.
pub fn with_request(block: &str, request: &str) -> String {
    format!("{block}{request}")
}

const HISTORY_GUIDANCE: &str = "Use these entries as context only. Follow the new request below.";
const REQUEST_LEAD: &str = "My next message:\n";

fn label(role: MessageRole) -> &'static str {
    match role {
        MessageRole::User => "User:\n",
        MessageRole::Assistant => "Assistant:\n",
        MessageRole::System => "Activity:\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: MessageRole, text: &str) -> HandoffMessage<'_> {
        HandoffMessage { role, text }
    }

    #[test]
    fn activity_limits_leave_multibyte_characters_intact() {
        assert_eq!(prefix("a界b", 3), "a");
        assert_eq!(suffix("a界b", 3), "b");
        assert_eq!(prefix("a界b", 4), "a界");
        assert_eq!(suffix("a界b", 4), "界b");
        assert_eq!(suffix("界", 240), "界");
    }

    #[test]
    fn window_room_counts_utf8_images_and_files() {
        assert_eq!(
            room(Some(40_000), "界", ["IMAGE/jpeg", "text/plain"].into_iter()),
            Ok(Room {
                history: 40_000 - 16_000 - 3 - 8192 - 4096,
                available: 40_000 - 3 - 8192 - 4096
            })
        );
        assert_eq!(
            room(None, &"a".repeat(80_000), ["image/png"].into_iter()),
            Ok(Room {
                history: 7808,
                available: 39_808
            })
        );
        assert_eq!(room(Some(8192), "a", ["image/png"].into_iter()), Err(()));
        assert_eq!(
            room(Some(8192), "a", ["application/pdf"].into_iter()),
            Ok(Room {
                history: 0,
                available: 8192 - 1 - 4096
            })
        );
    }

    #[test]
    fn the_latest_outcome_survives_a_flood_of_tools_without_crowding_out_conversation() {
        let mut history = vec![message(MessageRole::User, "original")];
        history.push(message(MessageRole::System, "File change: hello.rs"));
        history.extend(std::iter::repeat_n(
            message(MessageRole::System, "older tool"),
            300,
        ));
        history.push(message(MessageRole::User, "last question"));
        history.push(message(MessageRole::System, "last result"));
        history.push(message(MessageRole::Assistant, "partial reply"));
        let block = build(&history, MIN_HANDOFF_BYTES, "go").unwrap();
        assert!(block.len() + 2 <= MIN_HANDOFF_BYTES);
        assert!(block.contains("original"));
        assert!(block.contains("File change: hello.rs"));
        assert!(
            block.contains("last question\n\nActivity:\nlast result\n\nAssistant:\npartial reply")
        );
    }

    #[test]
    fn oversized_native_entries_leave_the_same_room_as_larger_omissions() {
        let build = |size| {
            let large = "é".repeat(size);
            let history = [
                message(MessageRole::User, "first"),
                message(MessageRole::Assistant, &large),
                message(MessageRole::Assistant, "last"),
                message(MessageRole::User, "now"),
            ];
            select(HandoffKind::Recovery, &history, 2048, true)
                .unwrap()
                .inline()
        };
        let inline = build(1000);
        assert!(inline.contains("first") && inline.contains("last"));
        assert_eq!(inline, build(100_000));
    }

    #[test]
    fn native_history_charges_the_serialized_items_and_allows_an_inline_fallback() {
        let text = "\"\n".repeat(90);
        let messages = vec![message(MessageRole::Assistant, &text); 100];
        let history = select(HandoffKind::Recovery, &messages, 2048, true).unwrap();
        let items: Vec<_> = history
            .0
            .iter()
            .map(|(role, text)| rein_harness::codex_history_item(*role, text))
            .collect();
        assert!(items.len() > 1);
        assert!(serde_json::to_vec(&items).unwrap().len() + 256 <= 2048);
        assert!(history.inline().len() <= 2048);
        assert!(history.inline().contains("thread_read"));
    }

    #[test]
    fn a_short_conversation_is_included_intact() {
        let history = [
            message(MessageRole::User, "Add a health check"),
            message(MessageRole::Assistant, "Added /healthz"),
        ];
        let block = build(&history, DEFAULT_HANDOFF_BYTES, "now add metrics").expect("block");
        assert!(!block.contains("omitted"));
        assert!(!block.contains("thread_read"));
        assert!(block.contains("User:\nAdd a health check"));
        assert!(block.contains("Assistant:\nAdded /healthz"));
        assert!(block.ends_with(REQUEST_LEAD));
        assert_eq!(
            with_request(&block, "now add metrics"),
            format!("{block}now add metrics")
        );
    }

    #[test]
    fn the_first_request_survives_and_the_newest_messages_fill_the_budget() {
        let mut history = vec![message(MessageRole::User, "the original request")];
        let texts = (0..50)
            .map(|index| format!("message {index} {}", "x".repeat(200)))
            .collect::<Vec<_>>();
        for text in &texts {
            history.push(message(MessageRole::Assistant, text));
        }
        let request = "carry on";
        let block = build(&history, MIN_HANDOFF_BYTES, request).expect("block");
        assert!(block.contains("the original request"));
        assert!(with_request(&block, request).len() <= MIN_HANDOFF_BYTES);
        // The newest message wins a place over older ones.
        assert!(block.contains("message 49"));
        assert!(block.contains("thread_read"));
        assert!(!block.contains("message 0 "));
    }

    #[test]
    fn the_budget_counts_the_whole_handoff_including_the_new_request() {
        let request = "what next?";
        let text = "x".repeat(2_000);
        let history = [message(MessageRole::User, &text)];
        let envelope = HandoffKind::Imported.header().len()
            + 1
            + HISTORY_GUIDANCE.len()
            + REQUEST_LEAD.len()
            + request.len();
        let message_cost = "User:\n".len() + text.len() + 2;

        // Exactly at the budget: the first prompt fits.
        let block = build(&history, envelope + message_cost, request).expect("exact block");
        assert_eq!(with_request(&block, request).len(), envelope + message_cost);

        // One byte over: the prompt is left out rather than shortened.
        let pointer = build(&history, envelope + message_cost - 1, request).expect("omission only");
        assert!(pointer.contains("rein__thread_read"));
        assert!(!pointer.contains(&text));
    }

    #[test]
    fn an_import_can_fit_the_omission_note_without_the_header() {
        let request = "x".repeat(824);
        let large = "y".repeat(2_000);
        let history = [message(MessageRole::User, &large)];
        let block = build(&history, 1_024, &request).expect("omission note");
        assert!(block.contains("Earlier conversation history"));
        assert!(block.contains("context only"));
        assert!(block.contains(
            r#"omitted: 1. If you need an entry, read it with rein__thread_read({"start":1})"#
        ));
        assert!(!block.contains("imported from another harness"));
        assert!(with_request(&block, &request).len() <= 1_024);
        let too_long = "x".repeat(1_024 - block.len() + 1);
        assert!(build(&history, 1_024, &too_long).is_none());
    }

    #[test]
    fn a_request_that_leaves_no_room_means_no_history() {
        let request = "x".repeat(MIN_HANDOFF_BYTES);
        let history = [message(MessageRole::User, "hello")];
        assert!(build(&history, MIN_HANDOFF_BYTES, &request).is_none());
    }

    #[test]
    fn oversized_messages_leave_room_for_other_history() {
        // Intact smaller messages still fit around a large item.
        let large = "x".repeat(2_000);
        let history = [
            message(MessageRole::User, "the original request"),
            message(MessageRole::Assistant, "an older small reply"),
            message(MessageRole::Assistant, &large),
            message(MessageRole::Assistant, "the newest reply"),
        ];
        let block = build(&history, MIN_HANDOFF_BYTES, "carry on").expect("block");
        assert!(block.contains("the newest reply"));
        assert!(block.contains("the original request"));
        assert!(block.contains("an older small reply") && block.contains(r#""start":3"#));
        assert!(!block.contains(&large));
    }

    #[test]
    fn the_budget_is_clamped_and_empty_history_builds_nothing() {
        assert_eq!(clamp_budget(1), MIN_HANDOFF_BYTES);
        assert_eq!(clamp_budget(usize::MAX), MAX_HANDOFF_BYTES);
        assert!(build(&[], DEFAULT_HANDOFF_BYTES, "next").is_none());
    }

    #[test]
    fn a_forked_handoff_names_its_real_origin() {
        let history = [message(MessageRole::User, "first")];
        let block = build_for(
            HandoffKind::Forked,
            &history,
            DEFAULT_HANDOFF_BYTES,
            "carry on",
        )
        .expect("block");
        assert!(block.starts_with("Earlier conversation history, forked from another thread."));
        assert!(!block.contains("imported from another harness"));
    }

    #[test]
    fn roles_are_labelled_and_messages_keep_their_order() {
        let history = [
            message(MessageRole::User, "first"),
            message(MessageRole::Assistant, "second"),
            message(MessageRole::User, "third"),
        ];
        let block = build(&history, DEFAULT_HANDOFF_BYTES, "fourth").expect("block");
        let first = block.find("first").expect("first");
        let second = block.find("second").expect("second");
        let third = block.find("third").expect("third");
        assert!(first < second && second < third);
    }

    #[test]
    fn codex_handoff_keeps_the_redacted_verdict_after_a_long_command() {
        let token = ["gh", "p_", &"a".repeat(40)].concat();
        let mut parser = rein_harness::CodexParser::new();
        let events = parser.push_value(&serde_json::json!({
            "method":"item/completed","params":{"threadId":"thread-1","turnId":"turn-1",
                "item":{"type":"commandExecution","id":"cmd","command":"cargo test","status":"failed","exitCode":1,
                    "aggregatedOutput":format!("{} {token} VERDICT: failed", "界".repeat(3000))}
            }
        }));
        let [rein_harness::HarnessEvent::ToolCall { tool_call }] = events.as_slice() else {
            panic!("expected command")
        };
        assert!(tool_call.output.as_ref().unwrap().chars().count() <= 2000);
        assert!(!tool_call.output.as_ref().unwrap().contains(&token));
        let outcome = activity(tool_call, None).unwrap();
        let block = build(
            &[message(MessageRole::System, &outcome)],
            MIN_HANDOFF_BYTES,
            "go",
        )
        .unwrap();
        assert!(block.contains("[redacted] VERDICT: failed"), "{block}");
        assert!(!block.contains(&token));
        assert!(outcome.len() <= 300);
    }

    #[test]
    fn acp_handoff_includes_command_output_for_custom_titles_only_when_marked() {
        let mut row = serde_json::json!({"tool_call_id":"cmd","name":"run it","status":"completed","summary":"tests","output":"42 passed","started_at":"2026-12-01T00:00:00Z"});
        let ordinary = serde_json::from_value(row.clone()).unwrap();
        assert!(!activity(&ordinary, None).unwrap().contains("42 passed"));
        row["is_command"] = true.into();
        let command = serde_json::from_value(row).unwrap();
        assert!(activity(&command, None).unwrap().contains("42 passed"));
    }
}
