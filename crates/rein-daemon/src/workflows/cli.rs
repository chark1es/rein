//! `reind workflow list|run|runs|cancel`.
//!
//! The commands talk to the running daemon over its local socket with the
//! local access token, exactly like a client, so the daemon stays the only
//! writer of runs and every rule (the Labs switch, concurrency, validation)
//! applies the same way.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Subcommand;
use futures::{SinkExt, StreamExt};
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, ResponseBody, ServerFrame, WorkflowRequest,
    WorkflowRunId, WorkflowRunStatus, WorkflowRunSummary,
};
use tokio_tungstenite::tungstenite::Message;

use crate::config::Config;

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
    },
    /// List recent runs, newest first.
    Runs {
        /// Only this workflow's runs.
        #[arg(long, value_name = "NAME")]
        workflow: Option<String>,
        /// At most this many finished runs.
        #[arg(long, default_value_t = 20)]
        limit: u32,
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
    let mut line = format!(
        "{}  {:<10}  {}  {}",
        run.run_id,
        status_word(run.status),
        run.workflow,
        run.created_at.format("%Y-%m-%d %H:%M UTC")
    );
    if let Some(ask) = &run.ask {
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

/// One request over the local socket.
async fn request(config: &Config, request: WorkflowRequest) -> Result<ResponseBody> {
    let token = crate::auth::TokenStore::new(&config.data_dir)
        .load()
        .context("read the local access token")?
        .ok_or_else(|| anyhow!("this computer has no access token yet; start reind first"))?;
    let url = format!("ws://{}/ws?token={token}", config.bind);
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(url),
    )
    .await
    .map_err(|_| anyhow!("reind did not answer on {}", config.bind))?
    .map_err(|_| {
        anyhow!(
            "reind is not running on {}. Start it with `reind serve` (or the desktop app) and try again.",
            config.bind
        )
    })?;
    let send = |id: u64, body: ClientRequest| {
        serde_json::to_string(&ClientFrame { id, body }).map(|text| Message::Text(text.into()))
    };
    socket
        .send(send(
            1,
            ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_reind_cli"),
                    name: "reind workflow".into(),
                    platform: std::env::consts::OS.to_owned(),
                    app_version: crate::version().to_owned(),
                },
            },
        )?)
        .await?;
    socket
        .send(send(2, ClientRequest::Workflow { request })?)
        .await?;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(30), socket.next())
            .await
            .map_err(|_| anyhow!("reind did not answer in time"))?
            .ok_or_else(|| anyhow!("reind closed the connection"))??;
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(ServerFrame::Response { id, result }) = serde_json::from_str::<ServerFrame>(&text)
        else {
            continue;
        };
        match (id, result) {
            (1, Ok(ResponseBody::Hello { .. })) => {}
            (1, Ok(_)) => {}
            (1, Err(error)) => bail!("{}", error.message),
            (2, Ok(body)) => {
                let _ = socket.close(None).await;
                return Ok(body);
            }
            (2, Err(error)) => {
                let _ = socket.close(None).await;
                match error.hint {
                    Some(hint) if !hint.is_empty() => bail!("{} {}", error.message, hint),
                    _ => bail!("{}", error.message),
                }
            }
            _ => {}
        }
    }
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
                            if definition.active_runs + definition.queued_runs > 0 {
                                line.push_str(&format!(
                                    "  · {} active, {} queued",
                                    definition.active_runs, definition.queued_runs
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
        WorkflowCommand::Run { name, values } => {
            let payload = parse_values(&values)?;
            match request(
                config,
                WorkflowRequest::Start {
                    workflow: name,
                    payload,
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
        WorkflowCommand::Runs { workflow, limit } => {
            match request(
                config,
                WorkflowRequest::Runs {
                    workflow,
                    limit: Some(limit),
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
    use super::*;

    #[test]
    fn payload_pairs_parse() {
        let values = parse_values(&["tag=v1=2".into(), "note=".into()]).expect("parse");
        assert_eq!(values["tag"], "v1=2");
        assert_eq!(values["note"], "");
        assert!(parse_values(&["tag".into()]).is_err());
        assert!(parse_values(&["a=1".into(), "a=2".into()]).is_err());
    }
}
