//! What a harness's own subagent did, read from the harness's own record of it
//! (ADR-156).
//!
//! Both harnesses write every subagent's work to disk as it happens, and keep
//! it after the session ends, so this is the one source that is live while
//! the subagent runs, still there after a reload or a daemon restart, and
//! needs nothing extra from the stream:
//!
//! - **Claude Code** writes `<config>/projects/<project>/<session>/subagents/
//!   agent-<agent id>.jsonl` (probed against 2.1.346; T3 Code reads the same
//!   file through the Agent SDK's `getSubagentMessages`). Its lines have the
//!   stream's `assistant` / `user` shape, so they go through the stream parser
//!   and come out as the same messages and tool rows a thread shows.
//! - **Codex** gives each subagent its own thread and rollout,
//!   `<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`
//!   (probed against 0.177.3). Its `item_completed` events for that thread
//!   are the subagent's messages and commands; the rest of the file is the
//!   parent context the subagent was forked with.
//!
//! Only ids made of letters, digits, `-` and `_` are looked up, so a request
//! can never name a path outside the harness's own folders.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use rein_protocol::{
    HarnessKind, Item, MessageRole, NativeSubagentTranscript, NativeTranscriptEntry, ToolCall,
    ToolCallStatus,
};
use serde_json::Value;

use crate::{ClaudeStreamParser, HarnessEvent};

/// The most of a transcript file read; a longer one keeps its newest part.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// The most entries one answer carries; older ones are left out.
const MAX_ENTRIES: usize = 600;
/// The most characters one message keeps.
const MESSAGE_CHARS: usize = 20_000;
/// How many project folders are searched for a Claude session.
const MAX_PROJECTS: usize = 4_000;

/// Where to look for one subagent's record.
#[derive(Clone, Debug)]
pub struct TranscriptLookup<'a> {
    /// The harness that ran it.
    pub harness: HarnessKind,
    /// The harness's id for the subagent.
    pub task_id: &'a str,
    /// The harness session it ran in, when known.
    pub session_id: Option<&'a str>,
    /// The thread's working folder: Claude names its project folder after it.
    pub workspace: Option<&'a Path>,
    /// When it started: Codex files its rollouts by day.
    pub started_at: Option<DateTime<Utc>>,
}

/// Reads one subagent's transcript. `config_home` is the harness's own folder
/// ([`crate::harness_home`]). A harness with no such record answers
/// `found: false`.
pub fn read_native_transcript(
    config_home: &Path,
    lookup: &TranscriptLookup<'_>,
) -> std::io::Result<NativeSubagentTranscript> {
    let empty = NativeSubagentTranscript {
        task_id: lookup.task_id.to_owned(),
        entries: Vec::new(),
        found: false,
        truncated: false,
    };
    if !safe_id(lookup.task_id) || lookup.session_id.is_some_and(|id| !safe_id(id)) {
        return Ok(empty);
    }
    let path = match lookup.harness {
        HarnessKind::ClaudeCode => claude_transcript_path(config_home, lookup),
        HarnessKind::Codex => codex_rollout_path(config_home, lookup),
        _ => None,
    };
    let Some(path) = path else {
        return Ok(empty);
    };
    let reader = tail_reader(&path)?;
    let (entries, truncated) = match lookup.harness {
        HarnessKind::Codex => codex_entries(reader, lookup.task_id),
        _ => claude_entries(reader),
    };
    Ok(NativeSubagentTranscript {
        task_id: lookup.task_id.to_owned(),
        entries,
        found: true,
        truncated,
    })
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Opens `path` at most [`MAX_BYTES`] from its end, past the first partial
/// line when it had to skip.
fn tail_reader(path: &Path) -> std::io::Result<Box<dyn BufRead>> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len <= MAX_BYTES {
        return Ok(Box::new(BufReader::new(file)));
    }
    file.seek(SeekFrom::Start(len - MAX_BYTES))?;
    let mut reader = BufReader::new(file.take(MAX_BYTES));
    let mut partial = Vec::new();
    reader.read_until(b'\n', &mut partial)?;
    Ok(Box::new(reader))
}

/// Claude's project folder name for a working folder: every character that
/// is not a letter or digit becomes `-`.
fn claude_project_name(workspace: &Path) -> String {
    workspace
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn claude_transcript_path(config_home: &Path, lookup: &TranscriptLookup<'_>) -> Option<PathBuf> {
    let projects = config_home.join("projects");
    let file = format!("agent-{}.jsonl", lookup.task_id);
    let in_session =
        |project: &Path, session: &str| project.join(session).join("subagents").join(&file);
    // The working folder's own project first: the common case is one stat.
    let own = lookup
        .workspace
        .map(|workspace| projects.join(claude_project_name(workspace)));
    if let (Some(own), Some(session)) = (&own, lookup.session_id) {
        let path = in_session(own, session);
        if path.is_file() {
            return Some(path);
        }
    }
    // Any session of the working folder's project.
    if let Some(own) = &own
        && let Ok(sessions) = std::fs::read_dir(own)
    {
        for session in sessions.flatten() {
            let path = session.path().join("subagents").join(&file);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    // The session in any project: a long folder name is shortened by Claude.
    let session = lookup.session_id?;
    std::fs::read_dir(&projects)
        .ok()?
        .flatten()
        .take(MAX_PROJECTS)
        .map(|project| in_session(&project.path(), session))
        .find(|path| path.is_file())
}

fn codex_rollout_path(config_home: &Path, lookup: &TranscriptLookup<'_>) -> Option<PathBuf> {
    let sessions = config_home.join("sessions");
    let suffix = format!("-{}.jsonl", lookup.task_id);
    let in_day = |day: &Path| -> Option<PathBuf> {
        std::fs::read_dir(day).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with("rollout-") && name.ends_with(&suffix)).then(|| entry.path())
        })
    };
    // Rollouts are filed by the computer's local date; a day either side of
    // the start covers every time zone.
    let started = lookup.started_at?;
    [Duration::zero(), Duration::days(-1), Duration::days(1)]
        .into_iter()
        .map(|offset| started + offset)
        .find_map(|day| in_day(&sessions.join(day.format("%Y/%m/%d").to_string())))
}

fn at_of(frame: &Value) -> Option<DateTime<Utc>> {
    frame
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc))
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max - 1).collect();
    short.push('…');
    short
}

/// Keeps the newest [`MAX_ENTRIES`].
fn bounded(mut entries: Vec<NativeTranscriptEntry>) -> (Vec<NativeTranscriptEntry>, bool) {
    if entries.len() <= MAX_ENTRIES {
        return (entries, false);
    }
    let cut = entries.len() - MAX_ENTRIES;
    entries.drain(..cut);
    (entries, true)
}

/// Builds the entries from Claude's subagent transcript, through the same
/// parser the live stream uses.
fn claude_entries(reader: Box<dyn BufRead>) -> (Vec<NativeTranscriptEntry>, bool) {
    let mut parser = ClaudeStreamParser::new();
    let mut entries: Vec<NativeTranscriptEntry> = Vec::new();
    let mut text_open = false;
    let mut messages = 0usize;
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = frame.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("assistant" | "user")) {
            continue;
        }
        let at = at_of(&frame);
        // The task prompt: the subagent's first user line is plain text.
        if kind == Some("user")
            && let Some(prompt) = frame
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(Value::as_str)
        {
            text_open = false;
            messages += 1;
            entries.push(NativeTranscriptEntry {
                item: Item::Message {
                    item_id: format!("native-msg-{messages}"),
                    role: MessageRole::User,
                    text: shorten(prompt.trim(), MESSAGE_CHARS),
                    attachments: Vec::new(),
                },
                at,
            });
            continue;
        }
        for event in parser.push_line(&line) {
            match event {
                HarnessEvent::TextDelta { text } => {
                    if text_open
                        && let Some(NativeTranscriptEntry {
                            item:
                                Item::Message {
                                    text: existing,
                                    role: MessageRole::Assistant,
                                    ..
                                },
                            ..
                        }) = entries.last_mut()
                    {
                        if existing.chars().count() < MESSAGE_CHARS {
                            existing.push_str(&text);
                        }
                        continue;
                    }
                    text_open = true;
                    messages += 1;
                    entries.push(NativeTranscriptEntry {
                        item: Item::Message {
                            item_id: format!("native-msg-{messages}"),
                            role: MessageRole::Assistant,
                            text: shorten(&text, MESSAGE_CHARS),
                            attachments: Vec::new(),
                        },
                        at,
                    });
                }
                HarnessEvent::ToolCall { tool_call } => {
                    text_open = false;
                    upsert_tool(&mut entries, tool_call, at);
                }
                _ => {}
            }
        }
        // Each assistant frame is one block; the next text starts a new
        // paragraph only after a tool call, as the thread shows it.
    }
    bounded(entries)
}

fn upsert_tool(
    entries: &mut Vec<NativeTranscriptEntry>,
    tool_call: ToolCall,
    at: Option<DateTime<Utc>>,
) {
    let existing = entries.iter_mut().rev().find(|entry| {
        matches!(&entry.item, Item::ToolCall { tool_call: known, .. } if known.tool_call_id == tool_call.tool_call_id)
    });
    match existing {
        Some(entry) => {
            entry.item = Item::ToolCall {
                item_id: tool_call.tool_call_id.clone(),
                tool_call,
            };
        }
        None => entries.push(NativeTranscriptEntry {
            item: Item::ToolCall {
                item_id: tool_call.tool_call_id.clone(),
                tool_call,
            },
            at,
        }),
    }
}

/// Builds the entries from a Codex rollout: the `item_completed` events of
/// the subagent's own thread.
fn codex_entries(reader: Box<dyn BufRead>, thread_id: &str) -> (Vec<NativeTranscriptEntry>, bool) {
    let mut entries = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if !line.contains("\"item_completed\"") {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let payload = &frame["payload"];
        if payload["type"].as_str() != Some("item_completed")
            || payload["thread_id"].as_str() != Some(thread_id)
        {
            continue;
        }
        let at = at_of(&frame);
        let started = payload["started_at_ms"]
            .as_i64()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .or(at)
            .unwrap_or_else(Utc::now);
        let completed = payload["completed_at_ms"]
            .as_i64()
            .and_then(DateTime::<Utc>::from_timestamp_millis);
        if let Some(item) = codex_item(&payload["item"], started, completed) {
            entries.push(NativeTranscriptEntry { item, at });
        }
    }
    bounded(entries)
}

fn codex_item(
    item: &Value,
    started_at: DateTime<Utc>,
    completed_at: Option<DateTime<Utc>>,
) -> Option<Item> {
    let id = item["id"].as_str().unwrap_or_default().to_owned();
    let text_of = |value: &Value| -> String {
        value
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    };
    let tool = |name: &str,
                summary: String,
                input: Option<Value>,
                output: Option<String>,
                failed: bool| {
        Some(Item::ToolCall {
            item_id: id.clone(),
            tool_call: ToolCall {
                tool_call_id: id.clone(),
                name: name.to_owned(),
                status: if failed {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                },
                summary: shorten(summary.trim(), 140),
                input,
                output: output
                    .map(|output| output.trim().to_owned())
                    .filter(|output| !output.is_empty())
                    .map(|output| shorten(&output, 2_000)),
                started_at,
                completed_at,
                stats: None,
            },
        })
    };
    match item["type"].as_str()? {
        "AgentMessage" => {
            let text = text_of(&item["content"]);
            let text = text.trim();
            (!text.is_empty()).then(|| Item::Message {
                item_id: id.clone(),
                role: MessageRole::Assistant,
                text: shorten(text, MESSAGE_CHARS),
                attachments: Vec::new(),
            })
        }
        "UserMessage" => {
            let text = text_of(&item["content"]);
            let text = text.trim();
            (!text.is_empty()).then(|| Item::Message {
                item_id: id.clone(),
                role: MessageRole::User,
                text: shorten(text, MESSAGE_CHARS),
                attachments: Vec::new(),
            })
        }
        "CommandExecution" => {
            let command = item["parsed_cmd"]
                .as_array()
                .and_then(|parsed| parsed.first())
                .and_then(|parsed| parsed["cmd"].as_str())
                .map(str::to_owned)
                .or_else(|| {
                    item["command"].as_array().map(|parts| {
                        parts
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                })
                .unwrap_or_default();
            let failed = item["exit_code"].as_i64().is_some_and(|code| code != 0)
                || item["status"].as_str() == Some("failed");
            tool(
                "command",
                command.clone(),
                Some(serde_json::json!({ "command": command })),
                item["aggregated_output"].as_str().map(str::to_owned),
                failed,
            )
        }
        "FileChange" => {
            let paths = item["changes"]
                .as_object()
                .map(|changes| changes.keys().cloned().collect::<Vec<_>>())
                .or_else(|| {
                    item["changes"].as_array().map(|changes| {
                        changes
                            .iter()
                            .filter_map(|change| change["path"].as_str().map(str::to_owned))
                            .collect()
                    })
                })
                .unwrap_or_default();
            tool(
                "file_change",
                paths.join(", "),
                None,
                None,
                item["status"].as_str() == Some("failed"),
            )
        }
        "McpToolCall" => {
            let name = format!(
                "{}/{}",
                item["server"].as_str().unwrap_or("mcp"),
                item["tool"].as_str().unwrap_or("tool")
            );
            tool(
                &name,
                crate::tool_summary::input_summary(&item["arguments"]),
                Some(item["arguments"].clone()),
                None,
                item["status"].as_str() == Some("failed"),
            )
        }
        "WebSearch" => tool(
            "web_search",
            item["query"].as_str().unwrap_or_default().to_owned(),
            None,
            None,
            false,
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, lines: &[&str]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    // Lines copied from a Claude Code 2.1.346 subagent transcript, trimmed.
    const CLAUDE_LINES: &[&str] = &[
        r#"{"type":"user","agentId":"a5cf","isSidechain":true,"message":{"role":"user","content":"Use your Write tool to create hello.txt"},"timestamp":"2026-12-14T00:12:04.020Z"}"#,
        r#"{"type":"attachment","agentId":"a5cf","isSidechain":true,"timestamp":"2026-12-14T00:12:04.031Z"}"#,
        r#"{"type":"api-request","agentId":"a5cf","timestamp":"2026-12-14T00:12:04.066Z"}"#,
        r#"{"type":"assistant","agentId":"a5cf","isSidechain":true,"message":{"model":"claude-haiku-5-5","id":"msg_1","role":"assistant","content":[{"type":"thinking","thinking":"","signature":"x"}]},"timestamp":"2026-12-14T00:12:04.896Z"}"#,
        r#"{"type":"assistant","agentId":"a5cf","isSidechain":true,"message":{"model":"claude-haiku-5-5","id":"msg_1","role":"assistant","content":[{"type":"tool_use","id":"toolu_W","name":"Write","input":{"file_path":"/w/hello.txt","content":"hi"}}]},"timestamp":"2026-12-14T00:12:05.072Z"}"#,
        r#"{"type":"user","agentId":"a5cf","isSidechain":true,"message":{"role":"user","content":[{"tool_use_id":"toolu_W","type":"tool_result","content":"File created successfully at: /w/hello.txt"}]},"timestamp":"2026-12-14T00:12:05.103Z"}"#,
        r#"{"type":"assistant","agentId":"a5cf","isSidechain":true,"message":{"model":"claude-haiku-5-5","id":"msg_2","role":"assistant","content":[{"type":"text","text":"The Write call succeeded."}]},"timestamp":"2026-12-14T00:12:05.959Z"}"#,
    ];

    #[test]
    fn a_claude_subagent_reads_as_its_prompt_tool_calls_and_reply() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Path::new("/home/you/my site");
        let path = home
            .path()
            .join("projects/-home-you-my-site/sess-1/subagents/agent-a5cf.jsonl");
        write(&path, CLAUDE_LINES);
        let transcript = read_native_transcript(
            home.path(),
            &TranscriptLookup {
                harness: HarnessKind::ClaudeCode,
                task_id: "a5cf",
                session_id: Some("sess-1"),
                workspace: Some(workspace),
                started_at: None,
            },
        )
        .unwrap();
        assert!(transcript.found);
        assert!(!transcript.truncated);
        let kinds: Vec<String> = transcript
            .entries
            .iter()
            .map(|entry| match &entry.item {
                Item::Message { role, text, .. } => format!("{role:?}: {text}"),
                Item::ToolCall { tool_call, .. } => {
                    format!(
                        "{} {:?} {}",
                        tool_call.name, tool_call.status, tool_call.summary
                    )
                }
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "User: Use your Write tool to create hello.txt",
                "Write Completed /w/hello.txt",
                "Assistant: The Write call succeeded.",
            ]
        );
        assert!(transcript.entries[0].at.is_some());
    }

    #[test]
    fn a_claude_subagent_is_found_without_its_session_or_folder_name() {
        let home = tempfile::tempdir().unwrap();
        let path = home
            .path()
            .join("projects/-shortened-by-claude/sess-9/subagents/agent-b1.jsonl");
        write(&path, CLAUDE_LINES);
        let by_session = |session: Option<&'static str>, workspace: Option<&'static Path>| {
            read_native_transcript(
                home.path(),
                &TranscriptLookup {
                    harness: HarnessKind::ClaudeCode,
                    task_id: "b1",
                    session_id: session,
                    workspace,
                    started_at: None,
                },
            )
            .unwrap()
            .found
        };
        assert!(by_session(Some("sess-9"), Some(Path::new("/elsewhere"))));
        assert!(!by_session(None, Some(Path::new("/elsewhere"))));
        let project = home
            .path()
            .join("projects/-w-x/sess-2/subagents/agent-b2.jsonl");
        write(&project, CLAUDE_LINES);
        assert!(
            read_native_transcript(
                home.path(),
                &TranscriptLookup {
                    harness: HarnessKind::ClaudeCode,
                    task_id: "b2",
                    session_id: None,
                    workspace: Some(Path::new("/w/x")),
                    started_at: None,
                },
            )
            .unwrap()
            .found,
            "any session of the folder's project"
        );
    }

    #[test]
    fn ids_that_could_leave_the_folder_are_not_looked_up() {
        let home = tempfile::tempdir().unwrap();
        for (task, session) in [("../x", None), ("a/b", None), ("a", Some("..")), ("", None)] {
            let transcript = read_native_transcript(
                home.path(),
                &TranscriptLookup {
                    harness: HarnessKind::ClaudeCode,
                    task_id: task,
                    session_id: session,
                    workspace: None,
                    started_at: None,
                },
            )
            .unwrap();
            assert!(!transcript.found, "{task:?} {session:?}");
        }
    }

    #[test]
    fn a_codex_subagent_reads_its_own_threads_items_only() {
        let home = tempfile::tempdir().unwrap();
        let child = "01a272a7-8f06-71b2-bc40-ec88dc0ae341";
        let path = home.path().join(format!(
            "sessions/2026/12/13/rollout-2026-12-13T19-45-13-{child}.jsonl"
        ));
        // Lines copied from a Codex 0.177.3 rollout, trimmed.
        write(
            &path,
            &[
                r#"{"timestamp":"2026-12-14T03:45:13.000Z","type":"session_meta","payload":{"id":"01a272a7-8f06-71b2-bc40-ec88dc0ae341"}}"#,
                r#"{"timestamp":"2026-12-14T03:45:12.000Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"parent","item":{"type":"AgentMessage","id":"p1","content":[{"type":"Text","text":"parent text"}]}}}"#,
                r#"{"timestamp":"2026-12-14T03:45:16.289Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"01a272a7-8f06-71b2-bc40-ec88dc0ae341","item":{"type":"Reasoning","id":"rs_1","summary_text":[]}}}"#,
                r#"{"timestamp":"2026-12-14T03:45:30.163Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"01a272a7-8f06-71b2-bc40-ec88dc0ae341","item":{"type":"CommandExecution","id":"exec-1","command":["/bin/bash","-lc","printf hi > sub.txt"],"parsed_cmd":[{"type":"unknown","cmd":"printf hi > sub.txt"}],"status":"completed","aggregated_output":"","exit_code":0},"started_at_ms":1797219918030,"completed_at_ms":1797219930156}}"#,
                r#"{"timestamp":"2026-12-14T03:45:31.555Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"01a272a7-8f06-71b2-bc40-ec88dc0ae341","item":{"type":"AgentMessage","id":"msg_1","content":[{"type":"Text","text":"Created `sub.txt` containing `hi`."}],"phase":"final_answer"}}}"#,
            ],
        );
        let started = DateTime::parse_from_rfc3339("2026-12-14T03:45:13Z")
            .unwrap()
            .with_timezone(&Utc);
        let transcript = read_native_transcript(
            home.path(),
            &TranscriptLookup {
                harness: HarnessKind::Codex,
                task_id: child,
                session_id: Some("parent"),
                workspace: None,
                started_at: Some(started),
            },
        )
        .unwrap();
        assert!(transcript.found);
        assert_eq!(transcript.entries.len(), 2, "{:?}", transcript.entries);
        let Item::ToolCall { tool_call, .. } = &transcript.entries[0].item else {
            panic!("{:?}", transcript.entries[0]);
        };
        assert_eq!(tool_call.summary, "printf hi > sub.txt");
        assert_eq!(tool_call.status, ToolCallStatus::Completed);
        assert!(matches!(
            &transcript.entries[1].item,
            Item::Message { role: MessageRole::Assistant, text, .. } if text == "Created `sub.txt` containing `hi`."
        ));
    }

    #[test]
    fn a_missing_record_is_not_found() {
        let home = tempfile::tempdir().unwrap();
        let transcript = read_native_transcript(
            home.path(),
            &TranscriptLookup {
                harness: HarnessKind::Codex,
                task_id: "nope",
                session_id: None,
                workspace: None,
                started_at: None,
            },
        )
        .unwrap();
        assert!(!transcript.found);
        assert!(transcript.entries.is_empty());
    }
}
