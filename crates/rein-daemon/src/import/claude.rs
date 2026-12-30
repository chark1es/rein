//! Claude Code transcripts: `~/.claude/projects/<project>/<session>.jsonl`.
//!
//! Each line is one record. User and assistant messages carry a `message`
//! whose content blocks hold the visible text; tool activity, side chains and
//! Claude Code's own UI output are left out. Slash commands and `!` shell
//! commands are kept exactly as the person typed them.
//!
//! Claude Code records its own UI as ordinary user turns: notification and
//! command-output elements, plus `<command-…>` and `<bash-input>` markup. A
//! block is treated as that markup only when the element is complete, so a
//! prompt that merely begins with `<task-notification` stays a prompt.

use std::io::Read;
use std::path::Path;

use chrono::{DateTime, Utc};
use rein_protocol::{ImportSource, MessageRole};
use serde::Deserialize;

use super::record::{Content, RawText, RecordBudget, RecordReader};
use super::{
    Budget, History, KeptMessage, ParsedConversation, Peek, SkipReason, derive_title, parse_time,
};

/// Reads just enough of a transcript to group it by folder.
///
/// Uses the same streaming record reader as the import, so a record with a
/// multi-megabyte attachment beside a short prompt still shows its prompt; a
/// fixed line cap would hide the conversation from discovery altogether.
pub(super) fn peek(path: &Path, head: &Budget) -> Result<Peek, SkipReason> {
    let mut records = RecordReader::new(head.open(path)?.take(u64::MAX));
    let mut budget = RecordBudget::default();
    let mut cwd = super::HeadFolder::default();
    let mut session_id: Option<String> = None;
    let mut has_visible = false;
    let mut commands = false;
    let mut titles = Titles::default();
    let mut preview = None;
    // A copy's filename can be unrelated to its identity. Only use that
    // fallback after a bounded read establishes that no record has an id.
    loop {
        let Some(record) = budget.next_preview::<TranscriptRecord>(
            &mut records,
            head,
            cwd.usable.is_some(),
            has_visible && session_id.is_some(),
        )?
        else {
            break;
        };
        if budget.past_preview() && cwd.usable.is_none() && preview.is_none() {
            preview = Some((
                cwd.missing.len(),
                session_id.is_some(),
                has_visible,
                commands,
                titles.clone(),
            ));
        }
        if let Some(value) = record
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            cwd.observe(value);
        }
        if session_id.is_none() {
            session_id = record
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|session| !session.is_empty())
                .map(str::to_owned);
        }
        titles.observe(&record);
        if (!has_visible || titles.request.is_none())
            && let Some(turn) = record.turn()
        {
            titles.observe_request(&turn);
            match turn {
                Turn::User(user) if !user.is_prompt => commands = true,
                _ => has_visible = true,
            }
        }
    }
    // A partial search must not claim a late id or hide another copy.
    if head.deferred.get()
        && let Some((paths, named, visible, only_commands, saved)) = preview
    {
        cwd.missing.truncate(paths);
        if !named {
            session_id = None;
        }
        has_visible = visible;
        commands = only_commands;
        titles = saved;
    }
    if commands && !has_visible && !cwd.unavailable() {
        return Err(SkipReason::OnlyCommands);
    }
    let (cwd, missing) = cwd.finish()?;
    let named_session = session_id.is_some();
    Ok(Peek {
        cwd,
        missing,
        session_id: session_id.or_else(|| file_session(path)),
        named_session,
        has_visible,
        first_prompt: titles.finish(),
    })
}

/// One JSONL record, with only the fields the import reads.
#[derive(Debug, Default, Deserialize)]
struct TranscriptRecord {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    cwd: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "aiTitle")]
    ai_title: Option<String>,
    #[serde(rename = "customTitle")]
    custom_title: Option<String>,
    #[serde(rename = "isSidechain")]
    is_sidechain: Option<bool>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    #[serde(rename = "isCompactSummary")]
    is_compact_summary: Option<bool>,
    message: Option<TranscriptMessage>,
    attachment: Option<Attachment>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attachment {
    #[serde(rename = "type")]
    kind: Option<String>,
    command_mode: Option<String>,
    is_meta: Option<bool>,
    #[serde(default, deserialize_with = "Content::deserialize")]
    prompt: Option<Content>,
}

#[derive(Debug, Default, Deserialize)]
struct TranscriptMessage {
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "Content::deserialize")]
    content: Option<Content>,
}

impl TranscriptRecord {
    fn is_hidden(&self) -> bool {
        self.is_sidechain == Some(true)
            || self.is_meta == Some(true)
            || self.is_compact_summary == Some(true)
    }

    /// Both discovery and import see a queued prompt where Claude wrote it,
    /// even if it never appears as an ordinary user message.
    fn turn(&self) -> Option<Turn<'_>> {
        if self.is_hidden() {
            return None;
        }
        let content = match self.kind.as_deref()? {
            "user" => self.message.as_ref()?.content.as_ref()?,
            "attachment" => {
                let attachment = self.attachment.as_ref()?;
                if attachment.kind.as_deref() != Some("queued_command")
                    || attachment.command_mode.as_deref() != Some("prompt")
                    || attachment.is_meta == Some(true)
                {
                    return None;
                }
                attachment.prompt.as_ref()?
            }
            "assistant" => {
                let message = self.message.as_ref()?;
                let model = message
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty());
                // Only an explicit marker identifies a CLI diagnostic.
                // Older transcripts omit the model even on real replies.
                if model == Some(SYNTHETIC_MODEL) {
                    return None;
                }
                let text = message.content.as_ref()?.visible_text();
                return (!text.is_empty()).then_some(Turn::Reply { text, model });
            }
            _ => return None,
        };
        claude_user_text(content)
            .filter(|turn| !turn.text.trim().is_empty())
            .map(Turn::User)
    }
}

enum Turn<'a> {
    User(UserTurn),
    Reply {
        text: String,
        model: Option<&'a str>,
    },
}

#[derive(Clone, Default)]
struct Titles {
    custom: Option<String>,
    ai: Option<String>,
    request: Option<String>,
}

impl Titles {
    fn observe(&mut self, record: &TranscriptRecord) {
        if let Some(value) = record.ai_title.as_deref().map(str::trim)
            && !value.is_empty()
        {
            self.ai = saved_title(value);
        }
        // Claude can flush an AI title after a rename. Only an empty rename
        // clears a saved custom title.
        if let Some(value) = record.custom_title.as_deref().map(str::trim) {
            self.custom = saved_title(value);
        }
    }

    fn observe_request(&mut self, turn: &Turn<'_>) {
        if self.request.is_none()
            && let Turn::User(user) = turn
            && user.is_prompt
        {
            let title = derive_title(without_context(&user.text));
            self.request = (!title.is_empty()).then_some(title);
        }
    }

    fn finish(self) -> Option<String> {
        self.custom.or(self.ai).or(self.request)
    }
}

/// Identify the request for naming and retention. The message itself
/// keeps every byte of context.
fn without_context(mut text: &str) -> &str {
    const BLOCKS: &[(&str, &str)] = &[
        ("<system-reminder>", "</system-reminder>"),
        ("<ide_opened_file>", "</ide_opened_file>"),
        ("<ide_selection>", "</ide_selection>"),
    ];
    while let Some(rest) = BLOCKS.iter().find_map(|(open, close)| {
        let body = text.trim_start().strip_prefix(open)?;
        let (_, rest) = body.split_once(close)?;
        Some(rest)
    }) {
        text = rest;
    }
    text.trim_start()
}

/// Parses one conversation, streaming its records one at a time.
#[cfg(test)]
fn parse(path: &Path) -> Result<ParsedConversation, SkipReason> {
    parse_with_budget(
        path,
        &Budget::new(super::MAX_FILE_BYTES),
        path.parent().unwrap(),
    )
}

pub(super) fn parse_with_budget(
    path: &Path,
    bytes: &Budget,
    home: &Path,
) -> Result<ParsedConversation, SkipReason> {
    let reader = bytes.open(path)?;
    let fallback = file_time(path);
    let mut records = RecordReader::new(reader);
    let mut budget = RecordBudget::default();
    let mut cwd = super::WorkingFolder::new(home);
    // The transcript's own records name the conversation; the file name is only
    // a fallback for one that records no id.
    let mut session_id: Option<String> = None;
    let mut model: Option<String> = None;
    let mut titles = Titles::default();
    let mut last_seen: Option<DateTime<Utc>> = None;
    let mut history = History::new();
    let mut has_model_reply = false;
    let mut has_real_prompt = false;

    while let Some(record) = budget.next::<TranscriptRecord>(&mut records)? {
        if let Some(value) = record
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            cwd.observe(value)?;
        }
        // The first id names the conversation. A transcript concatenated from
        // two sessions keeps the first, exactly as `peek` and the discovery
        // scan read it.
        if session_id.is_none()
            && let Some(value) = record
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        {
            session_id = Some(value.to_owned());
        }
        titles.observe(&record);
        if let Some(at) = parse_time(record.timestamp.as_deref()) {
            last_seen = Some(last_seen.map_or(at, |seen| seen.max(at)));
        }
        let Some(turn) = record.turn() else {
            continue;
        };
        budget.message()?;
        titles.observe_request(&turn);
        let at = parse_time(record.timestamp.as_deref()).unwrap_or(fallback);
        let (role, text, request) = match turn {
            Turn::User(user) => {
                has_real_prompt |= user.is_prompt;
                let request = user.is_prompt && !without_context(&user.text).is_empty();
                (MessageRole::User, user.text, request)
            }
            Turn::Reply {
                text,
                model: recorded,
            } => {
                if let Some(recorded) = recorded {
                    model = Some(recorded.to_owned());
                }
                has_model_reply = true;
                (MessageRole::Assistant, text, false)
            }
        };
        history.push_message(KeptMessage { role, text, at }, request);
    }

    let Some(folder) = cwd.current else {
        return Err(SkipReason::NoWorkingDirectory);
    };
    // A transcript with no model reply is still a conversation when the person
    // asked something; only commands with no reply (a bare `/clear`) are not.
    if !has_model_reply && !has_real_prompt {
        return Err(SkipReason::OnlyCommands);
    }
    let first_message_at = history.first_at();
    let title = titles
        .finish()
        .unwrap_or_else(|| "Imported thread".to_owned());
    let gaps = history.gaps();
    let messages = history.finish()?;
    if messages.is_empty() {
        return Err(SkipReason::Empty);
    }
    let created_at = first_message_at.unwrap_or(fallback);
    let last_active = messages
        .last()
        .map(|message| message.at)
        .or(last_seen)
        .unwrap_or(fallback);
    Ok(ParsedConversation {
        source: ImportSource::ClaudeCode,
        path: path.to_path_buf(),
        cwd: folder,
        skipped_folder: cwd.skipped,
        session_id: session_id.or_else(|| file_session(path)),
        title,
        model,
        created_at,
        last_active,
        gaps,
        messages,
    })
}

const SYNTHETIC_MODEL: &str = "<synthetic>";

/// What one Claude user turn shows, and whether the person wrote a real prompt.
struct UserTurn {
    text: String,
    /// False for a slash command or a `!` shell command.
    is_prompt: bool,
}

/// Claude Code's own UI element names.
const WRAPPER_TAGS: &[&str] = &[
    "task-notification",
    "local-command-stdout",
    "local-command-stderr",
    "local-command-caveat",
    "bash-stdout",
    "bash-stderr",
    "bash-input",
    "command-name",
    "command-message",
    "command-args",
];

/// One complete `<tag>…</tag>` element of a block.
struct WrapperElement<'a> {
    tag: &'a str,
    body: &'a str,
}

/// Every element a block is made of, or `None` when it is not markup.
///
/// The whole block must be covered by complete, known elements: a prompt that
/// only looks like one of them is ordinary text and stays.
fn parse_wrappers(text: &str) -> Option<Vec<WrapperElement<'_>>> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut elements = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let after_open = rest.strip_prefix('<')?;
        let name_end =
            after_open.find(|character: char| character.is_whitespace() || character == '>')?;
        let tag = &after_open[..name_end];
        if !WRAPPER_TAGS.contains(&tag) {
            return None;
        }
        let open_end = after_open.find('>')?;
        let body_and_rest = &after_open[open_end + 1..];
        let close = format!("</{tag}>");
        let body_end = body_and_rest.find(&close)?;
        elements.push(WrapperElement {
            tag,
            body: &body_and_rest[..body_end],
        });
        rest = &body_and_rest[body_end + close.len()..];
    }
    (!elements.is_empty()).then_some(elements)
}

/// What a user turn shows, or `None` for Claude Code's own UI output.
///
/// Slash commands and `!` shell commands are kept as the person typed them; the
/// command's output, background task notifications and interruption markers are
/// left out. Ordinary text keeps its exact bytes, so a prompt is never trimmed.
fn claude_user_text(content: &Content) -> Option<UserTurn> {
    let mut ordinary: Vec<String> = Vec::new();
    let mut name: Option<String> = None;
    let mut args: Option<String> = None;
    let mut shell: Option<String> = None;
    for RawText { kind, text } in content.raw_texts() {
        if !is_visible_block(&kind) {
            continue;
        }
        let trimmed = text.trim();
        if trimmed == "[Request interrupted by user]"
            || trimmed == "[Request interrupted by user for tool use]"
        {
            continue;
        }
        let Some(elements) = parse_wrappers(trimmed) else {
            ordinary.push(text);
            continue;
        };
        for element in elements {
            match element.tag {
                "command-name" => name = Some(element.body.trim().to_owned()),
                "command-message" if name.is_none() => {
                    name = Some(format!("/{}", element.body.trim()));
                }
                "command-args" => args = Some(element.body.to_owned()),
                "bash-input" => shell = Some(format!("!{}", element.body)),
                // Output and notifications are Claude Code's, not the person's.
                _ => {}
            }
        }
    }
    if let Some(name) = name.filter(|name| !name.is_empty()) {
        let text = match args {
            Some(args) if !args.trim().is_empty() => format!("{name} {args}"),
            _ => name,
        };
        return Some(UserTurn {
            text,
            is_prompt: false,
        });
    }
    if let Some(shell) = shell {
        return Some(UserTurn {
            text: shell,
            is_prompt: false,
        });
    }
    if ordinary.is_empty() {
        return None;
    }
    Some(UserTurn {
        text: ordinary.join("\n"),
        is_prompt: true,
    })
}

fn is_visible_block(kind: &str) -> bool {
    matches!(kind, "" | "text" | "input_text" | "output_text")
}

/// Apply the thread rename limit before a saved title can be held in a
/// session list. Never use a command or interruption marker as a name.
fn saved_title(value: &str) -> Option<String> {
    if value.is_empty()
        || value == "[Request interrupted by user]"
        || value == "[Request interrupted by user for tool use]"
        || parse_wrappers(value).is_some()
    {
        return None;
    }
    let mut chars = value.chars();
    let mut title: String = chars.by_ref().take(200).collect();
    if chars.next().is_some() {
        title.pop();
        title.push('…');
    }
    Some(title)
}

fn file_session(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_string_lossy();
    let stem = stem.trim();
    (!stem.is_empty()).then(|| stem.to_owned())
}

fn file_time(path: &Path) -> DateTime<Utc> {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(|_| Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn write_transcript(lines: &[serde_json::Value]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("projects").join("-home-user-code-api");
        std::fs::create_dir_all(&path).expect("project dir");
        let path = path.join("session-1.jsonl");
        let mut body = String::new();
        for line in lines {
            body.push_str(&line.to_string());
            body.push('\n');
        }
        std::fs::write(&path, body).expect("transcript");
        (dir, path)
    }

    fn record(kind: &str, text: &str, model: Option<&str>) -> serde_json::Value {
        let mut value = json!({
            "type": kind,
            "sessionId": "session-1",
            "cwd": "/home/user/code/api",
            "timestamp": "2026-11-20T10:00:00Z",
            "message": {
                "role": kind,
                "content": [{"type": "text", "text": text}],
            },
        });
        if let Some(model) = model {
            value["message"]["model"] = json!(model);
        }
        value
    }

    #[test]
    fn queued_prompts_keep_their_place_and_can_start_a_conversation() {
        let queued = |prompt: serde_json::Value| {
            json!({
                "type": "attachment", "cwd": "/home/user/code/api",
                "timestamp": "2026-11-20T10:00:02Z",
                "attachment": {"type":"queued_command", "commandMode":"prompt", "prompt": prompt}
            })
        };
        let follow = queued(json!("  and the docs\n"));
        let (_dir, path) = write_transcript(std::slice::from_ref(&follow));
        let head = peek(&path, &Budget::new(super::super::MAX_FILE_BYTES)).unwrap();
        assert!(head.has_visible);
        assert_eq!(head.first_prompt.as_deref(), Some("and the docs"));
        let parsed = parse(&path).unwrap();
        assert_eq!(parsed.title, "and the docs");
        assert_eq!(
            parsed.messages[0].at,
            parse_time(Some("2026-11-20T10:00:02Z")).unwrap()
        );

        let mut lines = vec![
            record("user", "Start", None),
            follow,
            queued(json!([{"type":"image"}, {"type":"text","text":"Then finish"}])),
            queued(json!("<task-notification>done</task-notification>")),
        ];
        for flag in ["isSidechain", "isMeta", "isCompactSummary"] {
            let mut hidden = queued(json!("hidden"));
            hidden[flag] = json!(true);
            lines.push(hidden);
        }
        for (key, value) in [
            ("isMeta", json!(true)),
            ("commandMode", json!("bash")),
            ("type", json!("notification")),
        ] {
            let mut hidden = queued(json!("hidden"));
            hidden["attachment"][key] = value;
            lines.push(hidden);
        }
        lines.push(record("assistant", "done", None));
        let (_dir, path) = write_transcript(&lines);
        let parsed = parse(&path).unwrap();
        let texts: Vec<_> = parsed.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["Start", "  and the docs\n", "Then finish", "done"]);
    }

    #[test]
    fn only_the_title_skips_leading_context_and_commands() {
        let request =
            " <ide_selection>code</ide_selection>\n<ide_opened_file>lib</ide_opened_file> Fix it\n";
        let mut lines = vec![
            record("user", "<command-name>/clear</command-name>", None),
            record("user", "<system-reminder>info</system-reminder>", None),
            record("user", request, None),
        ];
        for expected in ["Fix it", "Saved", "Automatic"] {
            let (_dir, path) = write_transcript(&lines);
            let parsed = parse(&path).unwrap();
            assert_eq!(parsed.title, expected);
            assert_eq!(
                peek(&path, &Budget::new(super::super::MAX_FILE_BYTES))
                    .unwrap()
                    .first_prompt
                    .as_deref(),
                Some(expected)
            );
            assert_eq!(parsed.messages[2].text, request);
            if expected == "Fix it" {
                lines.push(json!({"customTitle":"Saved"}));
                lines.push(json!({"aiTitle":"Automatic"}));
            } else {
                lines.push(json!({"customTitle":""}));
            }
        }
        for literal in [
            "<system-reminder>unfinished",
            "`<ide_selection>code</ide_selection>`",
        ] {
            assert_eq!(without_context(literal), literal);
        }
    }

    #[test]
    fn commands_and_context_do_not_displace_the_first_request_in_a_long_thread() {
        let request = "<ide_selection>code</ide_selection>\n  Keep this request\n";
        let mut lines = vec![
            record("user", "<command-name>/clear</command-name>", None),
            record("user", "<system-reminder>context</system-reminder>", None),
            record("user", request, None),
        ];
        for n in 1..=202 {
            lines.push(record("assistant", &format!("answer {n}"), None));
        }
        let (_dir, path) = write_transcript(&lines);
        let parsed = parse(&path).unwrap();
        assert_eq!(parsed.title, "Keep this request");
        assert_eq!(parsed.messages.len(), 200);
        assert_eq!(parsed.messages[0].text, request);
        assert_eq!(parsed.messages[1].text, "answer 4");
        assert_eq!(parsed.messages[199].text, "answer 202");
        let gaps: Vec<_> = parsed
            .gaps
            .iter()
            .map(|g| (g.before, g.start, g.end))
            .collect();
        assert_eq!(gaps, [(0, 1, 2), (1, 4, 6)]);
    }

    #[test]
    fn long_saved_names_are_bounded_in_both_the_picker_and_the_thread() {
        let request = record("user", "Keep the request", None);
        let name = "界".repeat(200);
        assert_eq!(saved_title(&name).as_deref(), Some(name.as_str()));
        let expected = format!("{}…", "界".repeat(199));
        for key in ["customTitle", "aiTitle"] {
            let mut title = json!({});
            title[key] = json!(name.repeat(20));
            let (_dir, path) = write_transcript(&[request.clone(), title]);
            let head = peek(&path, &Budget::new(super::super::MAX_FILE_BYTES)).unwrap();
            assert_eq!(head.first_prompt.as_deref(), Some(expected.as_str()));
            let parsed = parse(&path).unwrap();
            assert_eq!(parsed.title, expected);
            assert_eq!(parsed.messages[0].text, "Keep the request");
        }
    }

    #[test]
    fn a_local_error_is_left_out_but_the_prompt_and_retry_survive() {
        let mut lines = vec![
            record("user", "Help", None),
            record("assistant", "Invalid API key", Some("<synthetic>")),
        ];
        let (_dir, path) = write_transcript(&lines);
        let parsed = parse(&path).unwrap();
        assert_eq!(parsed.messages[0].text, "Help");
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.model, None);
        lines.push(record("assistant", "No model field", None));
        lines.push(record("assistant", "done", Some("sonnet")));
        let (_dir, path) = write_transcript(&lines);
        let parsed = parse(&path).unwrap();
        assert_eq!(parsed.messages.len(), 3);
        assert_eq!(parsed.messages[1].text, "No model field");
        assert_eq!(parsed.messages[1].role, MessageRole::Assistant);
        assert_eq!(parsed.messages[2].text, "done");
        assert_eq!(parsed.messages[2].role, MessageRole::Assistant);
        assert_eq!(parsed.model.as_deref(), Some("sonnet"));
    }

    #[test]
    fn slash_and_shell_commands_are_kept_as_typed_and_their_output_is_not() {
        let (_dir, path) = write_transcript(&[
            record(
                "user",
                "<command-name>/review</command-name><command-message>review</command-message><command-args>src/</command-args>",
                None,
            ),
            record("assistant", "reviewed", Some("claude-sonnet-5")),
            record(
                "user",
                "<local-command-stdout>lots of output</local-command-stdout>",
                None,
            ),
            record("user", "[Request interrupted by user]", None),
            record("user", "<bash-input> ls -la</bash-input>", None),
            record("assistant", "listed", Some("claude-sonnet-5")),
        ]);
        let parsed = parse(&path).expect("parse");
        let texts: Vec<&str> = parsed
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["/review src/", "reviewed", "! ls -la", "listed"]);
        assert_eq!(parsed.model.as_deref(), Some("claude-sonnet-5"));
        assert_eq!(parsed.session_id.as_deref(), Some("session-1"));
    }

    #[test]
    fn a_literal_prompt_that_starts_like_a_notification_stays() {
        let literal = "<task-notification is not what I meant; please explain it>";
        let (_dir, path) = write_transcript(&[
            record("user", literal, None),
            record("assistant", "explained", Some("claude-sonnet-5")),
        ]);
        let parsed = parse(&path).expect("parse");
        assert_eq!(parsed.messages[0].text, literal);
    }

    #[test]
    fn a_complete_notification_block_is_not_a_prompt() {
        let (_dir, path) = write_transcript(&[
            record(
                "user",
                "<task-notification>\n<task-id>abc</task-id>\n</task-notification>",
                None,
            ),
            record("user", "real request", None),
            record("assistant", "done", Some("claude-sonnet-5")),
        ]);
        let parsed = parse(&path).expect("parse");
        let texts: Vec<&str> = parsed
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["real request", "done"]);
    }

    #[test]
    fn a_prompt_without_a_reply_is_imported_and_a_clear_only_transcript_is_not() {
        let (_dir, path) = write_transcript(&[record("user", "start on the parser", None)]);
        let parsed = parse(&path).expect("prompt without a reply");
        assert_eq!(parsed.messages[0].text, "start on the parser");

        let (_dir, path) = write_transcript(&[
            record("user", "<command-name>/clear</command-name>", None),
            record("assistant", "Invalid API key", Some("<synthetic>")),
        ]);
        assert_eq!(parse(&path).err(), Some(SkipReason::OnlyCommands));
    }

    #[test]
    fn malformed_lines_are_ignored_and_side_chains_are_hidden() {
        let dir = tempfile::tempdir().expect("temp dir");
        let directory = dir.path().join("projects/p");
        std::fs::create_dir_all(&directory).expect("dir");
        let path = directory.join("s.jsonl");
        let mut side = record("assistant", "hidden side chain", Some("claude-sonnet-5"));
        side["isSidechain"] = json!(true);
        let body = format!(
            "{}\n{}\nnot json at all\n{}\n",
            record("user", "real request", None),
            side,
            record("assistant", "real reply", Some("claude-sonnet-5"))
        );
        std::fs::write(&path, body).expect("write");
        let parsed = parse(&path).expect("parse");
        let texts: Vec<&str> = parsed
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["real request", "real reply"]);
    }

    #[test]
    fn an_ai_title_wins_and_a_command_only_title_falls_back_to_the_request() {
        let (_dir, path) = write_transcript(&[
            record("user", "Add a health check", None),
            record("assistant", "done", Some("claude-sonnet-5")),
        ]);
        let parsed = parse(&path).expect("parse");
        assert_eq!(parsed.title, "Add a health check");
    }

    #[test]
    fn a_five_megabyte_prompt_is_kept_whole() {
        let prompt = "x".repeat(5 * 1024 * 1024);
        let (_dir, path) = write_transcript(&[
            record("user", &prompt, None),
            record("assistant", "ok", Some("claude-sonnet-5")),
        ]);
        let parsed = parse(&path).expect("parse");
        assert_eq!(parsed.messages[0].text.len(), prompt.len());
    }

    #[test]
    fn a_short_prompt_beside_a_large_attachment_is_kept() {
        let (_dir, path) = write_transcript(&[
            json!({
                "type": "user",
                "sessionId": "session-1",
                "cwd": "/home/user/code/api",
                "timestamp": "2026-11-20T10:00:00Z",
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "what is in this screenshot?"},
                        {"type": "image", "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": "A".repeat(6 * 1024 * 1024),
                        }},
                    ],
                },
            }),
            record("assistant", "a chart", Some("claude-sonnet-5")),
        ]);
        let parsed = parse(&path).expect("parse");
        assert_eq!(parsed.messages[0].text, "what is in this screenshot?");
    }

    #[test]
    fn the_record_session_id_wins_over_the_file_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir
            .path()
            .join("projects/p")
            .join("renamed-from-elsewhere.jsonl");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("project dir");
        let mut user = record("user", "Resume this conversation", None);
        user["sessionId"] = json!("session-from-the-record");
        let mut reply = record("assistant", "done", Some("claude-sonnet-5"));
        reply["sessionId"] = json!("session-from-the-record");
        std::fs::write(&path, format!("{user}\n{reply}\n")).expect("transcript");
        let parsed = parse(&path).expect("parse");
        assert_eq!(
            parsed.session_id.as_deref(),
            Some("session-from-the-record"),
            "the record's own id names the session, not the file"
        );
    }

    #[test]
    fn a_record_over_the_line_limit_skips_the_conversation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("projects/p").join("huge.jsonl");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("project dir");
        let text = "x".repeat(49 * 1024 * 1024);
        let body = format!(
            "{{\"type\":\"user\",\"sessionId\":\"session-1\",\"cwd\":\"/home/user/code/api\",\
             \"timestamp\":\"2026-11-20T10:00:00Z\",\"message\":{{\"role\":\"user\",\
             \"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n"
        );
        std::fs::write(&path, body).expect("transcript");
        assert_eq!(parse(&path).err(), Some(SkipReason::TooMuchText));
    }

    #[test]
    fn progress_does_not_spend_the_message_allowance() {
        let (_dir, path) = write_transcript(&[]);
        let prompt = record("user", "Help", None);
        let progress = "{\"type\":\"progress\"}\n".repeat(super::super::MAX_RECORDS + 1);
        let reply = record("assistant", "OK", None);
        std::fs::write(&path, format!("{progress}{prompt}\n{reply}\n")).unwrap();
        assert!(
            peek(&path, &Budget::new(super::super::MAX_FILE_BYTES))
                .unwrap()
                .has_visible
        );
        assert_eq!(parse(&path).unwrap().messages.len(), 2);

        let extra = "{\"type\":\"user\",\"message\":{\"content\":\"go\"}}\n"
            .repeat(super::super::MAX_RECORDS);
        std::fs::write(&path, format!("{prompt}\n{extra}")).unwrap();
        assert_eq!(parse(&path).unwrap_err(), SkipReason::TooManyRecords);
    }

    #[test]
    fn the_record_limit_is_a_skip_reason() {
        assert!(crate::import::record_limit(crate::import::MAX_RECORDS).is_ok());
        assert_eq!(
            crate::import::record_limit(crate::import::MAX_RECORDS + 1),
            Err(SkipReason::TooManyRecords)
        );
    }
}
