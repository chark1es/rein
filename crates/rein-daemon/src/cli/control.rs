//! The commands that drive a running daemon from a terminal: threads,
//! projects, usage, the theme, troubleshooting and traces.
//!
//! They use the daemon's own interfaces and nothing else, so what they do is
//! what an app would do. Each prints text for a person, or JSON with
//! `--json`.

use anyhow::Result;
use clap::Subcommand;

use super::output;
use super::projects::{self, ProjectCommand};
use super::theme::{self, ThemeCommand};
use super::threads::{self, ThreadCommand};
use super::trace::{self, TraceCommand};
use super::triage::{self, TriageArgs};
use super::usage::{self, UsageCommand};
use crate::config::Config;

/// Commands answered by the running daemon.
#[derive(Clone, Debug, Subcommand)]
pub enum ControlCommand {
    /// List, read, start, message and configure threads.
    Thread {
        /// Print the answer as JSON.
        #[arg(long, global = true)]
        json: bool,
        /// What to do.
        #[command(subcommand)]
        command: ThreadCommand,
    },
    /// List, add, rename and remove projects.
    Project {
        /// Print the answer as JSON.
        #[arg(long, global = true)]
        json: bool,
        /// What to do.
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Show account limits, token totals and estimated cost.
    Usage {
        /// Print the answer as JSON.
        #[arg(long, global = true)]
        json: bool,
        /// What to show.
        #[command(subcommand)]
        command: UsageCommand,
    },
    /// Show, choose or clear the theme of a connected rein app.
    Theme {
        /// Print the answer as JSON.
        #[arg(long, global = true)]
        json: bool,
        /// What to do.
        #[command(subcommand)]
        command: ThemeCommand,
    },
    /// Write a troubleshooting prompt for an agent.
    ///
    /// It prints the prompt and sends nothing. With `--send`, `--provider`
    /// and `--model` it starts a chat with it, after asking you. The prompt
    /// holds versions and counts, not paths, names, messages or log lines.
    Triage(TriageArgs),
    /// Summarize where a thread's time went, or what the log warns about.
    Trace {
        /// Print the answer as JSON.
        #[arg(long, global = true)]
        json: bool,
        /// What to summarize.
        #[command(subcommand)]
        command: TraceCommand,
    },
}

/// Runs one command and prints its answer.
pub async fn run(config: &Config, command: ControlCommand) -> Result<()> {
    let text = match command {
        ControlCommand::Thread { json, command } => threads::run(config, command, json).await?,
        ControlCommand::Project { json, command } => projects::run(config, command, json).await?,
        ControlCommand::Usage { json, command } => usage::run(config, command, json).await?,
        ControlCommand::Theme { json, command } => theme::run(config, command, json).await?,
        ControlCommand::Triage(args) => triage::run(config, args).await?,
        ControlCommand::Trace { json, command } => trace::run(config, command, json).await?,
    };
    output::print(&text)
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};
    use rein_protocol::{HarnessKind, RuntimeMode};

    use super::*;
    use crate::cli::{Cli, Command};

    fn parse(args: &[&str]) -> Result<ControlCommand, clap::Error> {
        let args = std::iter::once("reind").chain(args.iter().copied());
        match Cli::try_parse_from(args)?.command {
            Some(Command::Control(command)) => Ok(command),
            other => panic!("not a control command: {other:?}"),
        }
    }

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn json_goes_before_or_after_the_subcommand() {
        for args in [["thread", "--json", "list"], ["thread", "list", "--json"]] {
            assert!(matches!(
                parse(&args).unwrap(),
                ControlCommand::Thread { json: true, .. }
            ));
        }
    }

    #[test]
    fn a_start_names_its_provider_and_model() {
        assert!(parse(&["thread", "start", "fix it"]).is_err());
        assert!(parse(&["thread", "start", "fix it", "--provider", "codex"]).is_err());
        let started = parse(&[
            "thread",
            "start",
            "--provider",
            "codex",
            "--model",
            "gpt-5",
            "--worktree",
            "fix it",
        ])
        .unwrap();
        let ControlCommand::Thread {
            command: ThreadCommand::Start(args),
            ..
        } = started
        else {
            panic!("start");
        };
        assert_eq!(args.prompt, "fix it");
        assert_eq!(args.provider, HarnessKind::Codex);
        assert_eq!(args.worktree, Some(None));
        // Nothing runs without asking unless the person says so.
        assert_eq!(args.mode, RuntimeMode::ApprovalRequired);
        assert!(
            parse(&[
                "thread",
                "start",
                "hi",
                "--provider",
                "codex",
                "--model",
                "gpt-5",
                "--chat",
                "--project",
                ".",
            ])
            .is_err()
        );
    }

    #[test]
    fn configuring_needs_a_change_and_a_provider_needs_a_model() {
        assert!(parse(&["thread", "configure", "thr_1"]).is_err());
        assert!(parse(&["thread", "configure", "thr_1", "--share-history"]).is_err());
        assert!(parse(&["thread", "configure", "thr_1", "--provider", "codex"]).is_err());
        let changed = parse(&["thread", "configure", "thr_1", "--fast", "off"]).unwrap();
        assert!(matches!(
            changed,
            ControlCommand::Thread {
                command: ThreadCommand::Configure(args),
                ..
            } if args.fast == Some(false) && !args.share_history
        ));
    }

    #[test]
    fn projects_usage_themes_and_traces_parse() {
        for args in [
            &["project", "add", ".", "--name", "api"][..],
            &["project", "rename", "api", "API"],
            &["project", "remove", "api"],
            &["usage", "limits", "--refresh"],
            &["usage", "totals", "--since", "7d", "--by", "model"],
            &["theme", "show"],
            &["theme", "set", "paper", "--scheme", "dark"],
            &["theme", "set", "--file", "mine.json", "--preview"],
            &["theme", "clear"],
            &["trace", "thread", "thr_1"],
            &["trace", "log", "--file", "-"],
        ] {
            assert!(parse(args).is_ok(), "{args:?}");
        }
        assert!(parse(&["theme", "set"]).is_err());
        assert!(parse(&["theme", "set", "paper", "--file", "x"]).is_err());
        assert!(parse(&["usage", "totals", "--thread", "t", "--project", "."]).is_err());
    }

    #[test]
    fn a_troubleshooting_prompt_is_sent_only_to_a_named_model() {
        assert!(matches!(
            parse(&["triage", "it hangs"]).unwrap(),
            ControlCommand::Triage(args) if !args.send && !args.yes
        ));
        assert!(parse(&["triage", "--send"]).is_err());
        assert!(parse(&["triage", "--send", "--provider", "codex"]).is_err());
        assert!(parse(&["triage", "--provider", "codex"]).is_err());
        assert!(parse(&["triage", "--yes"]).is_err());
        assert!(
            parse(&[
                "triage",
                "--send",
                "--provider",
                "codex",
                "--model",
                "gpt-5"
            ])
            .is_ok()
        );
    }
}
