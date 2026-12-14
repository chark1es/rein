//! `reind workflow list|run|runs|cancel`.
//!
//! The commands talk to the running daemon over its local socket with the
//! local access token, exactly like a client, so the daemon stays the only
//! writer of runs and every rule (the Labs switch, concurrency, validation)
//! applies the same way.
//!
//! The token only ever goes to a loopback address: a wildcard bind is reached
//! through the loopback address of the same family, and any other bind is
//! refused before anything is sent. The workflow request waits for the
//! daemon's `hello`, so an older daemon is reported as such instead of timing
//! out.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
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

/// The loopback address of this computer's daemon, from its binds.
///
/// A loopback bind is used as it is, and a wildcard bind (`0.0.0.0`, `::`)
/// answers on the loopback address of its family. Anything else would carry
/// the owner token off this computer in plain text, so it is refused.
fn local_target(config: &Config) -> Result<SocketAddr> {
    for addr in std::iter::once(config.bind).chain(config.extra_bind) {
        let ip = addr.ip();
        if ip.is_loopback() {
            return Ok(addr);
        }
        if ip.is_unspecified() {
            let loopback = match ip {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            };
            return Ok(SocketAddr::new(loopback, addr.port()));
        }
    }
    bail!(
        "reind listens on {}, which is not this computer's loopback address. `reind workflow` only sends the local access token to 127.0.0.1 or ::1; run it with a loopback --bind (the default).",
        config.bind
    )
}

/// One request over the local socket.
async fn request(config: &Config, request: WorkflowRequest) -> Result<ResponseBody> {
    let target = local_target(config)?;
    let token = crate::auth::TokenStore::new(&config.data_dir)
        .load()
        .context("read the local access token")?
        .ok_or_else(|| anyhow!("this computer has no access token yet; start reind first"))?;
    request_at(target, &token, request).await
}

/// [`request`] against a known loopback address.
async fn request_at(
    target: SocketAddr,
    token: &str,
    request: WorkflowRequest,
) -> Result<ResponseBody> {
    if !target.ip().is_loopback() {
        bail!("refusing to send the local access token to {target}");
    }
    let url = format!("ws://{target}/ws?token={token}");
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(url),
    )
    .await
    .map_err(|_| anyhow!("reind did not answer on {target}"))?
    .map_err(|_| {
        anyhow!(
            "reind is not running on {target}. Start it with `reind serve` (or the desktop app) and try again."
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
    let mut request = Some(request);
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
            (1, Ok(ResponseBody::Hello { workflows, .. })) => {
                if !workflows {
                    let _ = socket.close(None).await;
                    bail!(
                        "reind on this computer is too old for workflows. Update rein and try again."
                    );
                }
                if let Some(request) = request.take() {
                    socket
                        .send(send(2, ClientRequest::Workflow { request })?)
                        .await?;
                }
            }
            (1, Ok(_)) => bail!("reind answered the handshake with something else"),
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

    fn config(bind: &str, extra: Option<&str>) -> Config {
        Config {
            bind: bind.parse().unwrap(),
            extra_bind: extra.map(|extra| extra.parse().unwrap()),
            ..Config::default()
        }
    }

    #[test]
    fn the_token_only_goes_to_a_loopback_address() {
        let target = |bind: &str, extra: Option<&str>| local_target(&config(bind, extra));
        assert_eq!(
            target("127.0.0.1:47800", None).unwrap(),
            "127.0.0.1:47800".parse().unwrap()
        );
        assert_eq!(
            target("[::1]:47800", None).unwrap(),
            "[::1]:47800".parse().unwrap()
        );
        // A wildcard bind is reached through loopback on its port.
        assert_eq!(
            target("0.0.0.0:5000", None).unwrap(),
            "127.0.0.1:5000".parse().unwrap()
        );
        assert_eq!(
            target("[::]:5000", None).unwrap(),
            "[::1]:5000".parse().unwrap()
        );
        // A LAN bind is never used; a loopback extra bind is.
        assert!(target("192.168.1.20:47800", None).is_err());
        assert!(target("100.64.0.7:47800", Some("10.0.0.2:1")).is_err());
        assert_eq!(
            target("192.168.1.20:47800", Some("127.0.0.1:47801")).unwrap(),
            "127.0.0.1:47801".parse().unwrap()
        );
    }

    /// A daemon from before workflows answers the handshake without
    /// `workflows`. The CLI says so instead of sending a request the old
    /// daemon cannot read and waiting for an answer that never comes.
    #[tokio::test]
    async fn an_older_daemon_is_reported_instead_of_timing_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut requests = 0;
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                requests += 1;
                let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
                if frame["body"]["type"] == "hello" {
                    let hello: ResponseBody = serde_json::from_value(serde_json::json!({
                        "type": "hello",
                        "protocol_version": 1,
                        "server_version": "2.5.0",
                        "device_id": "dev_cli",
                        "local_host": "host_here",
                        "hosts": [],
                    }))
                    .unwrap();
                    let reply = ServerFrame::Response {
                        id: 1,
                        result: Ok(hello),
                    };
                    socket
                        .send(Message::Text(serde_json::to_string(&reply).unwrap().into()))
                        .await
                        .unwrap();
                }
                // Anything else goes unanswered, as an old daemon would.
            }
            requests
        });
        let started = std::time::Instant::now();
        let error = request_at(addr, "token", WorkflowRequest::List)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("too old for workflows"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(server.await.unwrap(), 1, "only the handshake was sent");
    }

    #[test]
    fn payload_pairs_parse() {
        let values = parse_values(&["tag=v1=2".into(), "note=".into()]).expect("parse");
        assert_eq!(values["tag"], "v1=2");
        assert_eq!(values["note"], "");
        assert!(parse_values(&["tag".into()]).is_err());
        assert!(parse_values(&["a=1".into(), "a=2".into()]).is_err());
    }
}
