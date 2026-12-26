//! `reind workflow list|run|runs|show|signal|retry|cancel`.
//!
//! The commands talk to the running daemon over the CLI's shared connection
//! ([`crate::cli::client`]), so the daemon stays the only writer of runs and
//! every rule (the Labs switch, concurrency, validation) applies the same way.
//!
//! That connection sends the local access token only to a loopback address, and
//! only after the program there proved it is this computer's daemon. The
//! workflow request waits for the daemon's `hello`, so a daemon without
//! workflows is reported as such instead of timing out.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Subcommand;
use rein_protocol::{
    ClientRequest, ResponseBody, WorkflowEventKind, WorkflowRequest, WorkflowRunDetail,
    WorkflowRunId, WorkflowRunStatus, WorkflowRunSummary, WorkflowStepKind, WorkflowStepRun,
    WorkflowStepStatus,
};
use serde_json::{Map, Value};

use crate::cli::client::Client;
use crate::config::Config;

/// How long the daemon gets to say hello, and then to answer the request.
const ANSWER_WAIT: Duration = Duration::from_secs(30);

/// Workflow subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum WorkflowCommand {
    /// List the workflow definitions, with any file errors.
    List,
    /// Start a run.
    Run {
        /// The workflow's name (its file name without .toml).
        name: String,
        /// A payload value, as name=value. Repeat for more fields.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        values: Vec<String>,
        /// A tag to find the run by. Repeat for more.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// What the run is about, such as app@v2.7.0.
        #[arg(long, value_name = "TEXT")]
        subject: Option<String>,
        /// Your own key for this start. Running the command again with it
        /// shows the run it already started.
        #[arg(long = "key", value_name = "KEY")]
        idempotency_key: Option<String>,
    },
    /// List recent runs, newest first.
    Runs {
        /// Only this workflow's runs.
        #[arg(long, value_name = "NAME")]
        workflow: Option<String>,
        /// At most this many finished runs.
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Only runs with this tag. Repeat to ask for several at once.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// Only runs with exactly this subject.
        #[arg(long, value_name = "TEXT")]
        subject: Option<String>,
    },
    /// Show one run with its steps.
    Show {
        /// The run id (wfr_…).
        run: String,
    },
    /// Send a run a signal it waits for, now or later.
    Signal {
        /// The run id (wfr_…).
        run: String,
        /// The signal's name.
        name: String,
        /// A field, as name=value. A value that reads as JSON (3, true, null,
        /// [1]) is sent as that; anything else is sent as text.
        #[arg(long = "set", value_name = "NAME=VALUE", conflicts_with = "json")]
        values: Vec<String>,
        /// Every field at once, as a JSON object. Use it for text that reads
        /// as something else, such as "3".
        #[arg(long, value_name = "OBJECT")]
        json: Option<String>,
        /// Your own id for this signal. Sending it again changes nothing.
        #[arg(long = "id", value_name = "ID")]
        signal_id: Option<String>,
    },
    /// Run a failed run's failed step again.
    Retry {
        /// The run id (wfr_…).
        run: String,
    },
    /// Cancel a run.
    Cancel {
        /// The run id (wfr_…).
        run: String,
    },
}

/// Parses `name=value` pairs.
fn parse_values(values: &[String]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for pair in values {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("`{pair}` is not NAME=VALUE"))?;
        if out.insert(name.to_owned(), value.to_owned()).is_some() {
            bail!("`{name}` is set twice");
        }
    }
    Ok(out)
}

/// A signal's payload from `--set` pairs or one `--json` object.
fn parse_signal(values: &[String], json: Option<&str>) -> Result<Map<String, Value>> {
    if let Some(json) = json {
        return match serde_json::from_str(json).context("--json is not valid JSON")? {
            Value::Object(payload) => Ok(payload),
            _ => bail!("--json must be an object, such as '{{\"ok\": true}}'"),
        };
    }
    Ok(parse_values(values)?
        .into_iter()
        .map(|(name, value)| {
            let value = serde_json::from_str(&value).unwrap_or(Value::String(value));
            (name, value)
        })
        .collect())
}

fn step_word(step: &WorkflowStepRun) -> &'static str {
    match (step.status, step.kind) {
        (WorkflowStepStatus::Waiting, WorkflowStepKind::Ask) => "needs you",
        (WorkflowStepStatus::Waiting, WorkflowStepKind::Signal) => "waiting for its signal",
        (WorkflowStepStatus::Waiting, WorkflowStepKind::Sleep) => "sleeping",
        (WorkflowStepStatus::Waiting, _) => "waiting to try again",
        (status, _) => status.as_str(),
    }
}

/// A run with one line per step.
fn run_text(run: &WorkflowRunDetail) -> String {
    let mut lines = vec![run_line(&run.summary)];
    if let Some(parent) = &run.summary.parent {
        lines.push(format!(
            "    started by {} (step {})",
            parent.run_id, parent.step_id
        ));
    }
    for step in &run.steps {
        let mut line = format!("  {}  {}", step.id, step_word(step));
        if let (Some(attempt), Some(attempts)) = (step.attempt, step.attempts) {
            line.push_str(&format!("  · attempt {attempt} of {attempts}"));
        }
        if let Some(at) = step.wake_at {
            line.push_str(&format!("  · until {}", at.format("%Y-%m-%d %H:%M UTC")));
        }
        if let Some(child) = &step.child_run_id {
            line.push_str(&format!("  · {child}"));
        }
        if let Some(error) = &step.error {
            line.push_str(&format!("\n      {error}"));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn status_word(status: WorkflowRunStatus) -> &'static str {
    match status {
        WorkflowRunStatus::Queued => "queued",
        WorkflowRunStatus::Running => "running",
        WorkflowRunStatus::Waiting => "needs you",
        WorkflowRunStatus::Succeeded => "succeeded",
        WorkflowRunStatus::Stopped => "stopped",
        WorkflowRunStatus::Failed => "failed",
        WorkflowRunStatus::Cancelled => "cancelled",
    }
}

fn run_line(run: &WorkflowRunSummary) -> String {
    let status = if run.signal.is_some() {
        "waiting"
    } else {
        status_word(run.status)
    };
    let mut line = format!(
        "{}  {:<10}  {}  {}",
        run.run_id,
        status,
        run.workflow,
        run.created_at.format("%Y-%m-%d %H:%M UTC")
    );
    if let Some(subject) = &run.subject {
        line.push_str(&format!("  · {subject}"));
    }
    for tag in &run.tags {
        line.push_str(&format!("  #{tag}"));
    }
    if let Some(signal) = &run.signal {
        let fields: Vec<String> = signal
            .fields
            .iter()
            .map(|field| format!("{}{}", field.name, if field.required { "" } else { "?" }))
            .collect();
        line.push_str(&format!(
            "\n    waits for the signal {} [{}]",
            signal.name,
            fields.join(", ")
        ));
    } else if let Some(ask) = &run.ask {
        line.push_str(&format!(
            "\n    asks: {} [{}]",
            ask.title,
            ask.choices.join(" / ")
        ));
    } else if let Some(detail) = &run.detail {
        line.push_str(&format!("\n    {detail}"));
    }
    line
}

/// One request over the CLI's connection to this computer's daemon.
async fn request(config: &Config, request: WorkflowRequest) -> Result<ResponseBody> {
    let mut client = tokio::time::timeout(ANSWER_WAIT, Client::connect(config))
        .await
        .map_err(|_| anyhow!("reind did not answer in time"))??;
    if !client.workflows {
        client.close().await;
        bail!("reind on this computer is too old for workflows. Update rein and try again.");
    }
    let answer = client
        .request_within(ClientRequest::Workflow { request }, ANSWER_WAIT)
        .await;
    client.close().await;
    Ok(answer?)
}

/// Runs one workflow subcommand and returns what to print.
pub async fn run(config: &Config, command: WorkflowCommand) -> Result<String> {
    match command {
        WorkflowCommand::List => match request(config, WorkflowRequest::List).await? {
            ResponseBody::WorkflowDefinitions { definitions } => {
                if definitions.is_empty() {
                    return Ok(format!(
                        "No workflows yet. Add a .toml file to {}.",
                        config.data_dir.join(super::DIR).display()
                    ));
                }
                let mut out = Vec::new();
                for definition in definitions {
                    match &definition.error {
                        Some(error) => {
                            out.push(format!("{}  (cannot run)\n    {error}", definition.file))
                        }
                        None => {
                            let mut line = format!(
                                "{}  v{}  {} steps",
                                definition.name,
                                definition.version,
                                definition.steps.len()
                            );
                            if let Some(schedule) = &definition.schedule {
                                line.push_str(&format!("  · {schedule}"));
                            }
                            if definition.webhook {
                                line.push_str("  · webhook");
                            }
                            if let Some(events) = &definition.events {
                                for event in &events.events {
                                    line.push_str(match event {
                                        WorkflowEventKind::IssueOpened => "  · new issues",
                                        WorkflowEventKind::PullRequestOpened => {
                                            "  · new pull requests"
                                        }
                                    });
                                }
                                let watched = events.repo.as_ref().unwrap_or(&events.project);
                                line.push_str(&format!(" in {watched}"));
                            }
                            if definition.active_runs + definition.queued_runs > 0 {
                                line.push_str(&format!(
                                    "  · {} active, {} queued",
                                    definition.active_runs, definition.queued_runs
                                ));
                            }
                            if let Some(error) = definition
                                .events
                                .as_ref()
                                .and_then(|events| events.error.as_ref())
                            {
                                line.push_str(&format!(
                                    "\n    could not check for new items: {error}"
                                ));
                            }
                            out.push(line);
                        }
                    }
                }
                Ok(out.join("\n"))
            }
            other => bail!("unexpected answer: {other:?}"),
        },
        WorkflowCommand::Run {
            name,
            values,
            tags,
            subject,
            idempotency_key,
        } => {
            let payload = parse_values(&values)?;
            match request(
                config,
                WorkflowRequest::Start {
                    workflow: name,
                    payload,
                    tags,
                    subject,
                    idempotency_key,
                },
            )
            .await?
            {
                ResponseBody::WorkflowRuns { runs } => Ok(runs
                    .first()
                    .map(|run| format!("Started {}.\n{}", run.run_id, run_line(run)))
                    .unwrap_or_else(|| "Started.".into())),
                other => bail!("unexpected answer: {other:?}"),
            }
        }
        WorkflowCommand::Runs {
            workflow,
            limit,
            tags,
            subject,
        } => {
            match request(
                config,
                WorkflowRequest::Runs {
                    workflow,
                    limit: Some(limit),
                    tags,
                    subject,
                },
            )
            .await?
            {
                ResponseBody::WorkflowRuns { runs } if runs.is_empty() => Ok("No runs yet.".into()),
                ResponseBody::WorkflowRuns { runs } => {
                    Ok(runs.iter().map(run_line).collect::<Vec<_>>().join("\n"))
                }
                other => bail!("unexpected answer: {other:?}"),
            }
        }
        WorkflowCommand::Show { run } => {
            let run_id = WorkflowRunId(run);
            match request(config, WorkflowRequest::Run { run_id }).await? {
                ResponseBody::WorkflowRun { run } => Ok(run_text(&run)),
                other => bail!("unexpected answer: {other:?}"),
            }
        }
        WorkflowCommand::Signal {
            run,
            name,
            values,
            json,
            signal_id,
        } => {
            let payload = parse_signal(&values, json.as_deref())?;
            request(
                config,
                WorkflowRequest::Signal {
                    run_id: WorkflowRunId(run.clone()),
                    name: name.clone(),
                    payload,
                    signal_id,
                },
            )
            .await?;
            Ok(format!("Sent {name} to {run}."))
        }
        WorkflowCommand::Retry { run } => {
            request(
                config,
                WorkflowRequest::Retry {
                    run_id: WorkflowRunId(run.clone()),
                },
            )
            .await?;
            Ok(format!("Retrying {run}."))
        }
        WorkflowCommand::Cancel { run } => {
            request(
                config,
                WorkflowRequest::Cancel {
                    run_id: WorkflowRunId(run.clone()),
                },
            )
            .await?;
            Ok(format!("Cancelled {run}."))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use futures::{SinkExt as _, StreamExt as _};
    use rein_protocol::{ClientFrame, ServerFrame};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::cli::client::tests::{TOKEN, heard, listen, prove};

    /// A data directory with the token, and the config that names it.
    fn config(bind: SocketAddr) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(crate::auth::TokenStore::new(dir.path()).path(), TOKEN).unwrap();
        let config = Config {
            data_dir: dir.path().to_owned(),
            bind,
            ..Config::default()
        };
        (dir, config)
    }

    /// Proves itself on one connection, says hello with or without workflows,
    /// answers a workflow request with `answer`, and returns what it was sent.
    async fn daemon(
        listener: TcpListener,
        workflows: bool,
        answer: ResponseBody,
    ) -> Vec<ClientRequest> {
        let stream = prove(&listener, "").await;
        // Nothing may need a second connection.
        drop(listener);
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let mut seen = Vec::new();
        while let Some(Ok(message)) = socket.next().await {
            let Message::Text(text) = message else {
                continue;
            };
            let frame: ClientFrame = serde_json::from_str(&text).unwrap();
            let body = match &frame.body {
                ClientRequest::Hello { .. } => {
                    let mut hello = serde_json::json!({
                        "type": "hello",
                        "protocol_version": 1,
                        "server_version": "2.5.0",
                        "device_id": "dev_cli",
                        "local_host": "host_here",
                        "hosts": [],
                    });
                    // A daemon from before workflows leaves the field out.
                    if workflows {
                        hello["workflows"] = true.into();
                    }
                    serde_json::from_value(hello).unwrap()
                }
                _ => answer.clone(),
            };
            seen.push(frame.body);
            let reply = ServerFrame::Response {
                id: frame.id,
                result: Ok(body),
            };
            socket
                .send(Message::Text(serde_json::to_string(&reply).unwrap().into()))
                .await
                .unwrap();
        }
        seen
    }

    fn no_definitions() -> ResponseBody {
        ResponseBody::WorkflowDefinitions {
            definitions: Vec::new(),
        }
    }

    /// The CLI says a daemon has no workflows instead of sending a request it
    /// cannot read and waiting for an answer that never comes.
    #[tokio::test]
    async fn an_older_daemon_is_reported_instead_of_timing_out() {
        let (listener, target) = listen().await;
        let (_dir, config) = config(target);
        let daemon = tokio::spawn(daemon(listener, false, no_definitions()));
        let error = run(&config, WorkflowCommand::List)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("too old for workflows"), "{error}");
        let seen = daemon.await.unwrap();
        assert!(
            matches!(seen.as_slice(), [ClientRequest::Hello { .. }]),
            "only the handshake was sent"
        );
    }

    #[tokio::test]
    async fn a_request_follows_the_hello_on_the_proven_connection() {
        let (listener, target) = listen().await;
        let (_dir, config) = config(target);
        let daemon = tokio::spawn(daemon(listener, true, no_definitions()));
        let text = run(&config, WorkflowCommand::List).await.unwrap();
        assert!(text.starts_with("No workflows yet."), "{text}");
        assert!(matches!(
            daemon.await.unwrap().as_slice(),
            [
                ClientRequest::Hello { .. },
                ClientRequest::Workflow {
                    request: WorkflowRequest::List
                }
            ]
        ));
    }

    /// Whatever took the port gets the challenge and nothing else.
    #[tokio::test]
    async fn a_program_without_a_proof_never_gets_the_token() {
        let (listener, target) = listen().await;
        let (_dir, config) = config(target);
        let stranger = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            heard(&mut stream).await
        });
        let error = run(&config, WorkflowCommand::List)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("nothing was sent"), "{error}");
        let seen = stranger.await.unwrap();
        assert!(seen.starts_with("GET /loopback-proof?"), "{seen}");
        assert!(!seen.contains(TOKEN), "{seen}");
    }

    #[test]
    fn payload_pairs_parse() {
        let values = parse_values(&["tag=v1=2".into(), "note=".into()]).expect("parse");
        assert_eq!(values["tag"], "v1=2");
        assert_eq!(values["note"], "");
        assert!(parse_values(&["tag".into()]).is_err());
        assert!(parse_values(&["a=1".into(), "a=2".into()]).is_err());
    }

    #[test]
    fn signal_fields_keep_their_types() {
        let payload = parse_signal(
            &["url=https://x.test".into(), "n=3".into(), "ok=true".into()],
            None,
        )
        .expect("parse");
        assert_eq!(
            Value::Object(payload),
            serde_json::json!({ "url": "https://x.test", "n": 3, "ok": true })
        );
        let payload = parse_signal(&[], Some(r#"{"n":"3"}"#)).expect("parse");
        assert_eq!(payload["n"], Value::String("3".into()));
        assert!(parse_signal(&[], Some("[1]")).is_err());
        assert!(parse_signal(&[], Some("{")).is_err());
        assert!(parse_signal(&[], None).expect("no fields").is_empty());
    }
}
