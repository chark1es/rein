//! `reind triage`: a troubleshooting prompt for an agent.
//!
//! By itself it only prints the prompt: nothing leaves this computer, and the
//! person can read it, change it or paste it anywhere. With `--send` it
//! starts a chat with the provider and model the person names, after showing
//! the prompt and asking.
//!
//! The prompt is built from a fixed list of facts: versions, counts, whether
//! things work. It holds no path, computer name, account, title, message or
//! log line. The person's own description goes in as they wrote it, less
//! anything shaped like a credential.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use rein_protocol::{HarnessKind, RuntimeMode, ThreadId};
use serde_json::json;

use super::client::{Client, Endpoint, Health};
use super::threads::{self, NewThread};
use super::{output, trace};
use crate::config::Config;
use crate::doctor::DoctorReport;
use crate::mcp_server::Redactor;

/// Turns of the thread the prompt covers.
const TRACE_TURNS: u32 = 50;

/// `reind triage`.
#[derive(Clone, Debug, Args)]
pub struct TriageArgs {
    /// What goes wrong, in your words.
    #[arg(value_name = "PROBLEM")]
    pub problem: Option<String>,
    /// Add a summary of this thread: times, counts and tool names, none of
    /// its text.
    #[arg(long, value_name = "THREAD")]
    pub thread: Option<String>,
    /// Count the problems in this log file (default: the background
    /// service's file, where it writes one).
    #[arg(long, value_name = "PATH")]
    pub log: Option<PathBuf>,
    /// Start a chat with the prompt instead of printing it.
    #[arg(long, requires_all = ["provider", "model"])]
    pub send: bool,
    /// Who gets the prompt: claude-code, codex, opencode, antigravity or acp.
    #[arg(long, value_name = "PROVIDER", value_parser = threads::parse_provider, requires = "send")]
    pub provider: Option<HarnessKind>,
    /// Which of its models; `reind thread models` lists them.
    #[arg(long, value_name = "MODEL", requires = "send")]
    pub model: Option<String>,
    /// The configured ACP agent, with `--provider acp`.
    #[arg(long, value_name = "ID", requires = "send")]
    pub agent: Option<String>,
    /// Agree to send the prompt without being asked.
    #[arg(long, requires = "send")]
    pub yes: bool,
    /// Your own id for this chat. Sending again with the same id never starts
    /// a second chat or sends the prompt twice.
    #[arg(long, value_name = "ID", requires = "send")]
    pub id: Option<String>,
    /// Print the answer as JSON.
    #[arg(long)]
    pub json: bool,
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

/// Which kind of address the daemon listens on, not which one.
fn bind_kind(config: &Config) -> &'static str {
    let ip = config.bind.ip();
    if ip.is_loopback() {
        "this computer only"
    } else if ip.is_unspecified() {
        "every network"
    } else {
        "one network address"
    }
}

/// The facts of the computer: a chosen few, not doctor's own report, which
/// names folders and hosts.
fn environment(config: &Config, report: &DoctorReport, health: Option<&Health>) -> String {
    let mut out = vec![
        format!("- reind installed: {}", report.version),
        match health {
            Some(health) => format!(
                "- reind running: yes, version {}, up {}, {} threads, {} turns active",
                output::line(&health.version, 40),
                output::duration(health.uptime_ms),
                health.threads,
                health.active_turns
            ),
            None => "- reind running: no answer".into(),
        },
        format!(
            "- system: {} {}{}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if report.inside_wsl { ", in WSL" } else { "" }
        ),
        format!(
            "- data folder writable: {}",
            yes_no(report.data_dir_writable)
        ),
        format!("- access token present: {}", yes_no(report.token_present)),
        format!("- listens on: {}", bind_kind(config)),
        format!(
            "- hosts: {} known, {} reachable",
            report.hosts.len(),
            report.hosts.iter().filter(|host| host.online).count()
        ),
    ];
    for harness in &report.harnesses {
        out.push(format!(
            "- {}: {}",
            harness.name(),
            match (&harness.path, &harness.version) {
                (None, _) => "not installed".to_owned(),
                (Some(_), None) => "installed, did not report a version".to_owned(),
                (Some(_), Some(version)) => version_number(version),
            }
        ));
    }
    out.join("\n")
}

/// The version in a CLI's own `--version` line. The rest of the line is the
/// CLI's words, which could be an error that names a folder.
fn version_number(line: &str) -> String {
    line.split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|word| {
            word.len() <= 40
                && word.contains('.')
                && word
                    .trim_start_matches('v')
                    .starts_with(|c: char| c.is_ascii_digit())
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte))
        })
        .map_or_else(
            || "installed, version not recognized".to_owned(),
            str::to_owned,
        )
}

/// Puts the prompt together from its parts.
fn prompt(problem: &str, environment: &str, log: &str, thread: Option<&str>) -> String {
    let mut out = format!(
        "Help me troubleshoot rein, the app that runs coding agents on my computer through a \
background daemon called reind.

Work from the facts below. Say which cause is most likely and why, then what I should check or do \
next, simplest first. Say so when the facts do not settle it. `reind doctor` and `reind trace` show \
more on this computer. Ask before you change anything, and do not read or print rein's access token \
or the contents of its data folder.

## What goes wrong

{problem}

## This computer

{environment}

## Warnings and errors in the log

{log}
"
    );
    if let Some(thread) = thread {
        out.push_str(&format!(
            "\n## The thread it happens in\n\nTimes and counts only; its text is left out.\n\n{thread}\n"
        ));
    }
    out
}

/// The person's description, less anything shaped like a credential, their
/// home folder's name and terminal control characters.
fn cleaned(text: &str, redactor: &Redactor) -> String {
    let masked = crate::compaction::mask::mask_all(text, Some(redactor));
    let short = match dirs::home_dir().as_deref().and_then(|home| home.to_str()) {
        Some(home) if home.len() > 1 => masked.replace(home, "~"),
        _ => masked,
    };
    output::clean(short.trim())
}

/// The chat that gets the prompt. With an `id` the daemon already knows, it
/// answers with the chat that id started and sends nothing.
fn chat(
    harness: HarnessKind,
    agent: Option<String>,
    model: String,
    prompt: String,
    id: Option<String>,
) -> NewThread {
    NewThread {
        harness,
        agent,
        model,
        prompt,
        folder: None,
        // The agent asks before every command: it is here to advise.
        mode: RuntimeMode::ApprovalRequired,
        effort: None,
        fast: false,
        worktree: None,
        from_origin: false,
        id,
    }
}

/// What the person agrees to before the prompt goes out.
fn sending(to: &str, id: Option<&str>) -> String {
    format!(
        "This sends the prompt above to {to} in a new chat, and nothing else.{}",
        if id.is_some() {
            " If this --id already started a chat, nothing is sent."
        } else {
            ""
        }
    )
}

/// Runs `reind triage` and returns what to print.
pub(super) async fn run(config: &Config, args: TriageArgs) -> Result<String> {
    if let Some(provider) = args.provider {
        threads::check_agent(provider, args.agent.as_deref())?;
    }
    let report = crate::doctor::report(config).await;
    // Triage is for when things are broken: a daemon that is down is a fact
    // to report, not an error.
    let health = match Endpoint::load(config) {
        Ok(endpoint) => endpoint.health().await,
        Err(_) => None,
    };
    let thread = match args.thread {
        Some(id) => {
            let mut client = Client::connect(config).await?;
            let trace = trace::thread(&mut client, &ThreadId::new(id), TRACE_TURNS).await?;
            client.close().await;
            Some(trace::thread_text(&trace))
        }
        None => None,
    };
    let log = match args.log {
        Some(path) => trace::log_text(&trace::log_file(&path)?),
        None => trace::default_log()
            .and_then(|path| trace::log_file(&path).ok())
            .map_or_else(
                || "No log file was read.".to_owned(),
                |log| trace::log_text(&log),
            ),
    };
    let redactor = Redactor::new();
    redactor.set_owner_token(&crate::auth::TokenStore::new(&config.data_dir));
    let problem = args
        .problem
        .map(|problem| cleaned(&problem, &redactor))
        .filter(|problem| !problem.is_empty())
        .unwrap_or_else(|| "I have not described it yet. Ask me first.".into());
    let prompt = prompt(
        &problem,
        &environment(config, &report, health.as_ref()),
        &log,
        thread.as_deref(),
    );

    let (true, Some(harness), Some(model)) = (args.send, args.provider, args.model) else {
        return if args.json {
            output::json(&json!({"prompt": prompt, "sent": false}))
        } else {
            Ok(prompt)
        };
    };
    let to = threads::recipient(harness, args.agent.as_deref(), &model);
    if !args.yes {
        eprintln!("{prompt}");
    }
    output::agree(&sending(&to, args.id.as_deref()), "--yes", args.yes)?;
    let mut client = Client::connect(config).await?;
    let (thread_id, _, summary) = threads::create(
        &mut client,
        chat(harness, args.agent, model, prompt.clone(), args.id),
    )
    .await?;
    client.close().await;
    if args.json {
        return output::json(&json!({
            "prompt": prompt,
            "sent": true,
            "thread_id": thread_id,
            "thread": summary,
        }));
    }
    Ok(format!(
        "Started {thread_id} on {to}.\nFollow it with: reind thread show {thread_id}"
    ))
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use rein_protocol::{ClientRequest, HostId};

    use super::*;
    use crate::doctor::HarnessStatus;

    #[test]
    fn the_environment_names_no_folder_host_or_address() {
        let config = Config {
            bind: "192.168.7.20:47800".parse().unwrap(),
            ..Config::default()
        };
        let report = DoctorReport {
            version: "2.9.1".into(),
            data_dir: "/home/sam/.local/share/rein".into(),
            data_dir_writable: true,
            token_present: true,
            token_path: "/home/sam/.local/share/rein/access_token".into(),
            bind: "192.168.7.20:47800".into(),
            extra_bind: Some("100.64.0.7:47800".into()),
            hosts: Vec::new(),
            harnesses: vec![
                HarnessStatus {
                    kind: HarnessKind::Codex,
                    path: Some("/home/sam/bin/codex".into()),
                    version: Some("codex-cli 0.50.1".into()),
                },
                HarnessStatus {
                    kind: HarnessKind::Opencode,
                    path: Some("/home/sam/bin/opencode".into()),
                    version: Some("error: cannot open /home/sam/x.json".into()),
                },
            ],
            inside_wsl: true,
            wsl_distro: Some("Sams-Ubuntu".into()),
            wsl_distros: vec!["Sams-Ubuntu".into()],
        };
        let text = environment(&config, &report, None);
        for private in ["sam", "Sams", "192.168", "100.64"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
        assert!(text.contains("- codex: 0.50.1"), "{text}");
        assert!(text.contains("one network address"), "{text}");
        assert!(text.contains("- reind running: no answer"), "{text}");
    }

    #[test]
    fn a_version_is_only_ever_a_version() {
        assert_eq!(version_number("2.0.14 (Claude Code)"), "2.0.14");
        assert_eq!(version_number("opencode v1.2.3-beta.1"), "v1.2.3-beta.1");
        assert_eq!(
            version_number("cannot read /home/sam/1.2"),
            "installed, version not recognized"
        );
    }

    #[test]
    fn a_pasted_credential_stays_out_of_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = crate::auth::TokenStore::new(dir.path());
        let token = tokens.load_or_create().unwrap();
        let redactor = Redactor::new();
        redactor.set_owner_token(&tokens);
        let text = cleaned(&format!("it hangs\nafter {token}"), &redactor);
        assert!(text.contains("it hangs"), "{text}");
        assert!(!text.contains(&token), "{text}");
    }

    #[derive(Debug, clap::Parser)]
    struct Line {
        #[command(flatten)]
        args: TriageArgs,
    }

    fn parse(args: &[&str]) -> Result<TriageArgs, clap::Error> {
        let args = std::iter::once("triage").chain(args.iter().copied());
        Line::try_parse_from(args).map(|line| line.args)
    }

    #[test]
    fn an_id_goes_with_a_send_only() {
        assert!(parse(&["it hangs", "--id", "abc"]).is_err());
        let send = [
            "it hangs",
            "--send",
            "--provider",
            "codex",
            "--model",
            "gpt-5",
        ];
        assert_eq!(parse(&send).unwrap().id, None);
        let with_id: Vec<&str> = send.into_iter().chain(["--id", "abc"]).collect();
        assert_eq!(parse(&with_id).unwrap().id.as_deref(), Some("abc"));
    }

    /// The prompt is written anew on each try (uptime and counts move), so
    /// only the id can tell the daemon that it is the same chat.
    #[test]
    fn a_retry_asks_for_the_same_start() {
        let start = |prompt: &str, id: Option<&str>| {
            let new = chat(
                HarnessKind::Codex,
                None,
                "gpt-5".into(),
                prompt.into(),
                id.map(str::to_owned),
            );
            let (named, request) = threads::start_request(HostId::new("host_local"), new);
            let ClientRequest::CreateThread { start_id, chat, .. } = request else {
                panic!("not a start");
            };
            assert!(chat);
            // The id an error would name is the one the daemon was given.
            assert_eq!(start_id.as_deref(), Some(named.as_str()));
            named
        };
        assert_eq!(start("up 1m", Some("abc")), "abc");
        assert_eq!(start("up 2m", Some("abc")), "abc");
        assert_ne!(start("up 1m", None), start("up 1m", None));
    }

    #[test]
    fn a_retry_says_that_nothing_may_be_sent() {
        assert!(!sending("codex (gpt-5)", None).contains("--id"));
        assert!(sending("codex (gpt-5)", Some("abc")).contains("nothing is sent"));
    }

    #[test]
    fn the_thread_part_is_there_only_when_asked_for() {
        assert!(!prompt("p", "e", "l", None).contains("## The thread"));
        assert!(prompt("p", "e", "l", Some("trace")).ends_with("\n\ntrace\n"));
    }
}
