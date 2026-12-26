//! `reind trace thread|log`: where the time went and what failed.
//!
//! A summary is counts, times and names only. It never holds a prompt, a
//! reply, a command, a path or the text of a log line, so it can be shared
//! where the thread or the log itself could not.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Utc};
use clap::Subcommand;
use rein_protocol::{ThreadId, ThreadSummary, ToolCallStatus, TurnId};
use serde::Serialize;

use super::client::Client;
use super::output::{self, count};
use super::transcript::{self, Body, Transcript};
use crate::config::Config;

/// Trace subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum TraceCommand {
    /// Summarize a thread's turns: how they ended, how long they and their
    /// tools took, tokens and cost.
    Thread {
        /// The thread id (thr_…).
        thread: String,
        /// How many of its newest turns.
        #[arg(long, value_name = "N", default_value_t = 50,
              value_parser = clap::value_parser!(u32).range(1..=1000))]
        turns: u32,
    },
    /// Count the warnings and errors in reind's log, by part of rein.
    Log {
        /// The log file, or `-` for standard input (default: the background
        /// service's file, where it writes one).
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
    },
}

/// The most rows of each table.
const ROWS: usize = 15;

/// The turns named as slowest.
const SLOWEST: usize = 5;

/// One tool's calls.
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct ToolStat {
    name: String,
    calls: u64,
    failed: u64,
    denied: u64,
    running: u64,
    total_ms: u64,
    longest_ms: u64,
}

/// One turn's time.
#[derive(Clone, Debug, Serialize)]
pub(super) struct TurnStat {
    turn_id: TurnId,
    provider: Option<&'static str>,
    status: String,
    duration_ms: u64,
    tools: u64,
    started_at: Option<DateTime<Utc>>,
}

/// A thread's turns in numbers.
#[derive(Clone, Debug, Serialize)]
pub(super) struct ThreadTrace {
    thread_id: ThreadId,
    provider: &'static str,
    model: String,
    state: String,
    turns: u64,
    outcomes: BTreeMap<String, u64>,
    errors: u64,
    waiting_for_you: u64,
    duration_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cost_micros: u64,
    /// The tools that took longest, longest first.
    tools: Vec<ToolStat>,
    slowest_turns: Vec<TurnStat>,
    /// Older turns were left out.
    older_turns: bool,
}

/// A tool's name, when it is only a name. Some agents title a call with what
/// it does, which can hold a path or a command.
fn tool_name(name: &str) -> String {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.:".contains(&byte));
    if plain { name } else { "other" }.to_owned()
}

fn trace(summary: &ThreadSummary, transcript: &Transcript) -> ThreadTrace {
    let mut tools: BTreeMap<String, ToolStat> = BTreeMap::new();
    let mut per_turn: BTreeMap<&str, u64> = BTreeMap::new();
    let (mut errors, mut waiting_for_you) = (0, 0);
    for row in &transcript.rows {
        match &row.body {
            Body::Tool { call } => {
                let name = tool_name(&call.name);
                let stat = tools.entry(name.clone()).or_insert_with(|| ToolStat {
                    name,
                    ..ToolStat::default()
                });
                stat.calls += 1;
                match call.status {
                    ToolCallStatus::Running => stat.running += 1,
                    ToolCallStatus::Failed => stat.failed += 1,
                    ToolCallStatus::Denied => stat.denied += 1,
                    ToolCallStatus::Completed => {}
                }
                let ms: u64 = call
                    .completed_at
                    .map_or(0, |end| (end - call.started_at).num_milliseconds())
                    .try_into()
                    .unwrap_or(0);
                stat.total_ms += ms;
                stat.longest_ms = stat.longest_ms.max(ms);
                if let Some(turn_id) = &row.turn_id {
                    *per_turn.entry(turn_id.as_str()).or_default() += 1;
                }
            }
            Body::Error { .. } => errors += 1,
            Body::Waiting { .. } => waiting_for_you += 1,
            _ => {}
        }
    }
    let mut tools: Vec<ToolStat> = tools.into_values().collect();
    tools.sort_by_key(|tool| std::cmp::Reverse((tool.total_ms, tool.calls)));
    tools.truncate(ROWS);

    let mut outcomes: BTreeMap<String, u64> = BTreeMap::new();
    let mut slowest_turns = Vec::with_capacity(transcript.turns.len());
    for turn in &transcript.turns {
        let status = turn
            .status
            .as_ref()
            .map_or_else(|| "running".to_owned(), output::word);
        *outcomes.entry(status.clone()).or_default() += 1;
        slowest_turns.push(TurnStat {
            turn_id: turn.turn_id.clone(),
            provider: turn.harness.map(|harness| harness.slug()),
            status,
            duration_ms: turn.usage.duration_ms,
            tools: per_turn.get(turn.turn_id.as_str()).copied().unwrap_or(0),
            started_at: turn.started_at,
        });
    }
    slowest_turns.sort_by_key(|turn| std::cmp::Reverse(turn.duration_ms));
    slowest_turns.truncate(SLOWEST);

    let sum = |of: fn(&rein_protocol::Usage) -> u64| -> u64 {
        transcript.turns.iter().map(|turn| of(&turn.usage)).sum()
    };
    ThreadTrace {
        thread_id: summary.thread_id.clone(),
        provider: summary.harness.slug(),
        model: summary.model.clone(),
        state: output::word(&summary.agent_state),
        turns: transcript.turns.len() as u64,
        outcomes,
        errors,
        waiting_for_you,
        duration_ms: sum(|usage| usage.duration_ms),
        input_tokens: sum(|usage| usage.input_tokens),
        output_tokens: sum(|usage| usage.output_tokens),
        cached_input_tokens: sum(|usage| usage.cached_input_tokens),
        cost_micros: sum(|usage| usage.cost_micros),
        tools,
        slowest_turns,
        older_turns: transcript.earlier.is_some(),
    }
}

/// Reads and summarizes a thread's newest turns.
pub(super) async fn thread(
    client: &mut Client,
    thread_id: &ThreadId,
    turns: u32,
) -> Result<ThreadTrace> {
    let (summary, transcript) = transcript::load(client, thread_id, turns, None).await?;
    Ok(trace(&summary, &transcript))
}

/// The summary as text.
pub(super) fn thread_text(trace: &ThreadTrace) -> String {
    let outcomes = trace
        .outcomes
        .iter()
        .map(|(status, n)| format!("{n} {status}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = vec![
        format!(
            "{} · {} ({}) · {}",
            output::line(trace.thread_id.as_str(), 80),
            trace.provider,
            output::line(&trace.model, 120),
            trace.state
        ),
        format!(
            "{} turns{}{} · {}",
            count(trace.turns),
            if trace.older_turns {
                ", older ones left out"
            } else {
                ""
            },
            if outcomes.is_empty() {
                String::new()
            } else {
                format!(" ({outcomes})")
            },
            output::duration(trace.duration_ms)
        ),
        format!(
            "{} tokens in ({} from cache) · {} out · estimated {}",
            count(trace.input_tokens),
            count(trace.cached_input_tokens),
            count(trace.output_tokens),
            super::usage::money(trace.cost_micros)
        ),
        format!(
            "{} errors · {} waiting for you",
            count(trace.errors),
            count(trace.waiting_for_you)
        ),
    ];
    if !trace.tools.is_empty() {
        out.push("\nTools by time:".into());
        for tool in &trace.tools {
            let mut line = format!(
                "  {}: {} calls, {} in all, {} longest",
                tool.name,
                count(tool.calls),
                output::duration(tool.total_ms),
                output::duration(tool.longest_ms)
            );
            for (n, what) in [
                (tool.failed, "failed"),
                (tool.denied, "denied"),
                (tool.running, "still running"),
            ] {
                if n > 0 {
                    line.push_str(&format!(", {} {what}", count(n)));
                }
            }
            out.push(line);
        }
    }
    if !trace.slowest_turns.is_empty() {
        out.push("\nSlowest turns:".into());
        for turn in &trace.slowest_turns {
            out.push(format!(
                "  {} · {} · {} tool calls · {}{}",
                output::duration(turn.duration_ms),
                turn.status,
                count(turn.tools),
                output::line(turn.turn_id.as_str(), 80),
                turn.started_at
                    .map(|at| format!(" · {}", output::when(at)))
                    .unwrap_or_default()
            ));
        }
    }
    out.join("\n")
}

/// How often one part of rein warned or failed.
#[derive(Clone, Debug, Serialize)]
struct LogCount {
    level: &'static str,
    /// The part of rein, as a module path.
    from: String,
    count: u64,
}

/// A log in numbers.
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct LogTrace {
    first: Option<DateTime<Utc>>,
    last: Option<DateTime<Utc>>,
    levels: BTreeMap<&'static str, u64>,
    /// Lines that do not begin an entry, such as a backtrace's.
    other_lines: u64,
    /// The most frequent warnings and errors.
    problems: Vec<LogCount>,
}

/// `text` without terminal colours, which the log has when it went to one.
fn uncoloured(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        if c == '\u{1b}' {
            // `ESC [ … m`: skip to its last letter.
            let _ = rest.by_ref().skip(1).find(char::is_ascii_alphabetic);
        } else {
            out.push(c);
        }
    }
    out
}

/// The time, level and module of an entry's first line:
/// `2026-12-01T10:00:00.123456Z  WARN rein_daemon::server: …`.
fn entry(line: &str) -> Option<(DateTime<Utc>, &'static str, String)> {
    let mut words = line.split_whitespace();
    let at = DateTime::parse_from_rfc3339(words.next()?)
        .ok()?
        .with_timezone(&Utc);
    let level = match words.next()? {
        "ERROR" => "error",
        "WARN" => "warn",
        "INFO" => "info",
        "DEBUG" => "debug",
        "TRACE" => "trace",
        _ => return None,
    };
    // Only a module path is kept: a span's fields or a message are not.
    let module = words
        .next()
        .and_then(|word| word.strip_suffix(':'))
        .filter(|word| {
            word.len() <= 100
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_:".contains(&byte))
        })
        .unwrap_or("other");
    Some((at, level, module.to_owned()))
}

fn log(reader: impl BufRead) -> Result<LogTrace> {
    let mut trace = LogTrace::default();
    let mut problems: BTreeMap<(&'static str, String), u64> = BTreeMap::new();
    // Bytes, not `lines()`: one odd byte must not end the count.
    for line in reader.split(b'\n') {
        let line = line.context("read the log")?;
        if line.is_empty() {
            continue;
        }
        let Some((at, level, module)) = entry(&uncoloured(&String::from_utf8_lossy(&line))) else {
            trace.other_lines += 1;
            continue;
        };
        trace.first = Some(trace.first.map_or(at, |first| first.min(at)));
        trace.last = Some(trace.last.map_or(at, |last| last.max(at)));
        *trace.levels.entry(level).or_default() += 1;
        if matches!(level, "error" | "warn") {
            *problems.entry((level, module)).or_default() += 1;
        }
    }
    trace.problems = problems
        .into_iter()
        .map(|((level, from), count)| LogCount { level, from, count })
        .collect();
    // Errors before warnings, then the most frequent.
    trace
        .problems
        .sort_by_key(|problem| (problem.level, std::cmp::Reverse(problem.count)));
    trace.problems.truncate(ROWS);
    Ok(trace)
}

/// The file the background service logs to, when it writes one.
pub(super) fn default_log() -> Option<PathBuf> {
    let captured = super::CAPTURED_LOG_FILE
        .get()
        .and_then(|value| value.clone())
        .map(PathBuf::from);
    let home = dirs::home_dir();
    let inherited = home.into_iter().flat_map(|home| {
        [
            home.join("Library")
                .join("Logs")
                .join("rein")
                .join("reind.log"),
            home.join(".rein").join("reind.log"),
        ]
    });
    captured
        .into_iter()
        .chain(inherited)
        .find(|path| path.is_file())
}

/// Summarizes one log file.
pub(super) fn log_file(path: &Path) -> Result<LogTrace> {
    let file =
        std::fs::File::open(path).with_context(|| format!("open the log {}", path.display()))?;
    log(BufReader::new(file))
}

/// The summary as text.
pub(super) fn log_text(trace: &LogTrace) -> String {
    let (Some(first), Some(last)) = (trace.first, trace.last) else {
        return "No log entries found.".into();
    };
    let levels = trace
        .levels
        .iter()
        .map(|(level, n)| format!("{} {level}", count(*n)))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = vec![
        format!("{} to {}", output::when(first), output::when(last)),
        levels,
    ];
    if trace.problems.is_empty() {
        out.push("No warnings or errors.".into());
    }
    for problem in &trace.problems {
        out.push(format!(
            "  {} {} from {}",
            count(problem.count),
            problem.level,
            problem.from
        ));
    }
    out.join("\n")
}

/// Runs one trace subcommand and returns what to print.
pub(super) async fn run(config: &Config, command: TraceCommand, json: bool) -> Result<String> {
    match command {
        TraceCommand::Thread { thread: id, turns } => {
            let mut client = Client::connect(config).await?;
            let trace = thread(&mut client, &ThreadId::new(id), turns).await?;
            client.close().await;
            if json {
                output::json(&trace)
            } else {
                Ok(thread_text(&trace))
            }
        }
        TraceCommand::Log { file } => {
            let trace = match file {
                Some(path) if path.as_os_str() == "-" => log(std::io::stdin().lock())?,
                Some(path) => log_file(&path)?,
                None => match default_log() {
                    Some(path) => log_file(&path)?,
                    None => bail!(
                        "reind writes no log file here. Name one with --file, or on Linux: journalctl --user -u {} -o cat | reind trace log --file -",
                        crate::service::UNIT_NAME
                    ),
                },
            };
            if json {
                output::json(&trace)
            } else {
                Ok(log_text(&trace))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rein_protocol::TurnStatus;

    use super::super::transcript::tests::{completed, fold, started, tool};
    use super::*;

    #[test]
    fn tools_and_turns_add_up_without_what_they_said() {
        let transcript = fold(
            Some(3),
            vec![
                started("t1"),
                tool("t1", "c1", "Bash", ToolCallStatus::Running, 0),
                tool("t1", "c1", "Bash", ToolCallStatus::Completed, 1_500),
                tool("t1", "c2", "Bash", ToolCallStatus::Failed, 500),
                tool("t1", "c3", "Read ~/private.txt", ToolCallStatus::Denied, 1),
                completed("t1", TurnStatus::Completed, 4_000),
                started("t2"),
                completed("t2", TurnStatus::Failed, 9_000),
            ],
        );
        let summary: ThreadSummary = serde_json::from_value(serde_json::json!({
            "thread_id": "thr_1",
            "host": "host_1",
            "harness": "codex",
            "title": "private title",
            "workspace_path": "/home/sam/private",
            "model": "gpt-5",
            "tab": "working",
            "pinned": false,
            "snoozed_until": null,
            "last_activity": "2026-12-01T10:00:00Z",
            "agent_state": "idle",
            "usage": rein_protocol::Usage::default(),
            "needs_attention": false,
            "unread": false
        }))
        .unwrap();
        let trace = trace(&summary, &transcript);
        assert_eq!(trace.turns, 2);
        assert_eq!(trace.duration_ms, 13_000);
        assert_eq!(trace.input_tokens, 200);
        assert_eq!(trace.outcomes["failed"], 1);
        let bash = &trace.tools[0];
        assert_eq!(
            (bash.name.as_str(), bash.calls, bash.failed),
            ("Bash", 2, 1)
        );
        assert_eq!((bash.total_ms, bash.longest_ms), (2_000, 1_500));
        assert_eq!(trace.tools[1].name, "other");
        assert_eq!(trace.slowest_turns[0].turn_id.as_str(), "t2");
        assert_eq!(trace.slowest_turns[1].tools, 3);
        assert!(trace.older_turns);
        for text in [thread_text(&trace), output::json(&trace).unwrap()] {
            assert!(!text.contains("private"), "{text}");
        }
    }

    #[test]
    fn a_log_is_counted_without_its_messages() {
        let text = "\
2026-12-01T10:00:00.1Z  INFO rein_daemon::daemon: listening secret-a
2026-12-01T10:00:01.1Z  WARN rein_daemon::server: secret-b
2026-12-01T10:00:02.1Z  WARN rein_daemon::server: secret-c
\u{1b}[2m2026-12-01T10:00:03.1Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m \u{1b}[2mrein_daemon::journal\u{1b}[0m\u{1b}[2m:\u{1b}[0m secret-d
2026-12-01T10:00:04.1Z ERROR turn{path=\"/home/sam\"}: rein_daemon::x: secret-e
   0: a backtrace secret-f
";
        let trace = log(text.as_bytes()).unwrap();
        assert_eq!(trace.levels["warn"], 2);
        assert_eq!(trace.levels["error"], 2);
        assert_eq!(trace.other_lines, 1);
        let problems: Vec<_> = trace
            .problems
            .iter()
            .map(|p| (p.level, p.from.as_str(), p.count))
            .collect();
        assert_eq!(
            problems,
            [
                ("error", "other", 1),
                ("error", "rein_daemon::journal", 1),
                ("warn", "rein_daemon::server", 2)
            ]
        );
        for text in [log_text(&trace), output::json(&trace).unwrap()] {
            assert!(!text.contains("secret") && !text.contains("sam"), "{text}");
        }
        assert_eq!(log_text(&log(&b""[..]).unwrap()), "No log entries found.");
    }
}
