//! Pi, over its own RPC mode.
//!
//! Pi has no ACP server. `pi --mode rpc` reads JSON commands on stdin and
//! writes JSON responses and session events on stdout, one record per line:
//! see `docs/rpc.md`, `docs/rpc-commands.md` and `docs/json.md` in
//! <https://github.com/earendil-works/pi/tree/main/packages/coding-agent>.
//! This module runs a configured agent that names that command. It stays a
//! configured ACP agent everywhere else: the same list, instance id,
//! fingerprint and probe. The community `pi-acp` bridge is not involved, and
//! an agent that runs the bridge still goes through [`crate::acp`].
//!
//! # Permission level
//!
//! Pi never asks before it acts, so a session starts only when the thread is
//! in Full access. Any other level is refused before a process exists.
//!
//! # Sessions
//!
//! Pi saves its sessions per folder. A thread continues one with
//! `--session-id`, which opens exactly that id in this folder or else starts
//! an empty session under it. `--session` is not used: it also takes a prefix,
//! and asks a question on stdin when the id belongs to another folder. An
//! empty session therefore means the conversation is gone.
//!
//! # Process
//!
//! One process per session, in its own group like every agent. Closing stdin
//! with a `SIGTERM` is Pi's orderly shutdown; the group is killed when that
//! takes too long or the session is dropped.

mod events;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use futures::stream::{BoxStream, StreamExt};
use rein_protocol::{
    AcpAgentMode, AcpAgentModel, AcpAgentProbe, AcpAgentSpec, AgentState, ApprovalDecision,
    HarnessKind, RuntimeMode,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};
use tokio_stream::wrappers::ReceiverStream;

use crate::acp::{
    AcpClientConfig, GroupSignal, StderrRing, signal_group, spawn_agent, spawn_stderr_reader,
};
use crate::agent_process::Child;
use crate::attachments::{self, AttachmentClass, AttachmentDelivery};
use crate::models::is_default_placeholder;
use crate::worker_lines::Lines;
use crate::{
    AttachmentRef, HarnessError, HarnessEvent, HarnessSession, InterruptHandle, SessionControls,
    SessionSpec, TransportCloseKind, TransportHealth, TurnReport, UserInput,
};

use events::{Projection, TOO_OLD};

const HARNESS: HarnessKind = HarnessKind::Acp;

/// The first release whose `prompt` response says what Pi did with the
/// prompt. Without that, a prompt an extension handled would never end.
const MINIMUM_VERSION: (u64, u64, u64) = (0, 99, 0);

/// Loading extensions and connecting MCP servers happens before the first
/// answer.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const KILL_GRACE: Duration = Duration::from_secs(2);
/// How long the pipes may stay open after the process or its stdout ended.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

const EVENT_CHANNEL_CAPACITY: usize = 512;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 80 * 1024 * 1024;
/// How many models an error names; Pi can offer hundreds.
const LISTED_MODELS: usize = 20;

/// Options that choose a session, which is rein's to choose.
const SESSION_OPTIONS: &[&str] = &[
    "--session",
    "--session-id",
    "--continue",
    "-c",
    "--resume",
    "-r",
    "--fork",
];

/// Whether this agent is Pi's own RPC mode rather than an ACP server.
pub(crate) fn runs(agent: &AcpAgentSpec) -> bool {
    crate::acp_providers::provider_for(agent)
        .is_some_and(|provider| provider.id == crate::acp_providers::PI)
}

/// Starts or resumes a session. `config` is the resolved command, folder and
/// environment the generic adapter would have started.
pub(crate) async fn start(
    config: AcpClientConfig,
    agent: &AcpAgentSpec,
    spec: &SessionSpec,
) -> Result<Box<dyn HarnessSession>, HarnessError> {
    if spec.runtime_mode != RuntimeMode::FullAccess {
        return Err(only_full_access(&agent.name));
    }
    let resume = spec
        .resume_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    if resume.is_some() && !keeps_sessions(&config.args) {
        return Err(HarnessError::ResumeGone {
            harness: HARNESS,
            message: "This Pi agent runs without saved sessions".into(),
        });
    }
    let own: Vec<&str> = resume
        .map(|id| vec!["--session-id", id])
        .unwrap_or_default();
    let args = launch_args(&config.args, &own).map_err(|message| HarnessError::Spawn {
        harness: HARNESS,
        message,
    })?;
    let (pi, events_tx, events_rx) = Pi::launch(&config, args, agent.name.clone()).await?;
    let (version, opened) = tokio::join!(read_version(&config), Opened::read(&pi.link));
    refuse_old(version.as_deref())?;
    let mut opened = opened?;

    if let Some(id) = resume {
        let stats = pi
            .link
            .request(json!({"type": "get_session_stats"}), REQUEST_TIMEOUT)
            .await?;
        let messages = ["userMessages", "assistantMessages"]
            .iter()
            .filter_map(|key| stats[*key].as_u64())
            .sum::<u64>();
        if opened.session_id != id || messages == 0 {
            return Err(HarnessError::ResumeGone {
                harness: HARNESS,
                message: format!("Pi has no saved session `{id}` for this folder"),
            });
        }
    }
    let model = spec.model.trim();
    if !model.is_empty() && !is_default_placeholder(model) {
        opened.select_model(&pi.link, model).await?;
    }
    if let Some(effort) = spec
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    {
        opened.select_effort(&pi.link, effort).await?;
    }

    let _ = events_tx
        .send(HarnessEvent::SessionStarted {
            session_id: opened.session_id.clone(),
        })
        .await;
    // Only the menu depends on these, so a refusal costs nothing else.
    let mut compacts = true;
    if let Ok(reply) = pi
        .link
        .request(json!({"type": "get_commands"}), REQUEST_TIMEOUT)
        .await
    {
        let mut commands = commands_of(&reply);
        // Pi's own `/compact` exists only in its terminal, so rein calls the
        // command behind it, unless an extension or template has the name.
        compacts = !commands.iter().any(|(name, _, _)| name == "compact");
        if compacts {
            commands.push((
                "compact".into(),
                Some("Compact the conversation".into()),
                Some("[focus]".into()),
            ));
        }
        let _ = events_tx
            .send(HarnessEvent::CommandsAdvertised {
                commands: crate::commands::acp_commands(&commands),
            })
            .await;
    }

    Ok(Box::new(PiSession {
        live_id: Arc::new(Mutex::new(opened.session_id.clone())),
        workspace: config.workspace.clone(),
        pi,
        events_rx: Some(events_rx),
        opened,
        compacts,
        resumes: keeps_sessions(&agent.args),
        first_attachments: spec.attachments.clone(),
        closed: false,
    }))
}

/// Fills in what a Check reports: starts Pi without a saved session, reads its
/// models and thinking levels, and stops it.
pub(crate) async fn probe(
    config: AcpClientConfig,
    agent: &AcpAgentSpec,
    probe: &mut AcpAgentProbe,
) {
    let own: &[&str] = if keeps_sessions(&agent.args) {
        &["--no-session"]
    } else {
        &[]
    };
    let args = match launch_args(&config.args, own) {
        Ok(args) => args,
        Err(message) => {
            probe.error = Some(message);
            return;
        }
    };
    let mut pi = match Pi::launch(&config, args, agent.name.clone()).await {
        Ok((pi, _, _)) => pi,
        Err(error) => {
            probe.error = Some(error.to_string());
            return;
        }
    };
    let read = timeout(PROBE_TIMEOUT, async {
        tokio::join!(read_version(&config), Opened::read(&pi.link))
    })
    .await;
    match read {
        Ok((version, opened)) => {
            let opened = refuse_old(version.as_deref()).and(opened);
            probe.version = version;
            match opened {
                Ok(opened) => {
                    probe.models = opened
                        .models
                        .iter()
                        .map(|model| AcpAgentModel {
                            id: model.slug.clone(),
                            name: model.name.clone(),
                        })
                        .collect();
                    // The app reads the id with the shared table of mode ids.
                    probe.modes = vec![AcpAgentMode {
                        id: "auto".into(),
                        name: "Full access".into(),
                        description: None,
                    }];
                    probe.efforts = opened.efforts;
                    probe.current_model = opened.model;
                    probe.current_effort = opened.effort;
                    probe.resumes = keeps_sessions(&agent.args);
                }
                Err(error) => probe.error = Some(error.to_string()),
            }
        }
        Err(_) => probe.error = Some("the agent did not answer within 30 seconds".into()),
    }
    pi.stop().await;
}

fn only_full_access(name: &str) -> HarnessError {
    HarnessError::Unsupported {
        harness: HARNESS,
        feature: format!(
            "this permission level with {name}; Pi never asks before it acts, so rein can run it \
             in: Full access"
        ),
    }
}

fn refuse_old(version: Option<&str>) -> Result<(), HarnessError> {
    // A wrapper that prints something else is not refused here: the first
    // prompt still tells an old Pi.
    match version.and_then(crate::opencode::parse_semver) {
        Some(found) if found < MINIMUM_VERSION => Err(HarnessError::Spawn {
            harness: HARNESS,
            message: TOO_OLD.into(),
        }),
        _ => Ok(()),
    }
}

/// Whether the configured arguments let Pi save sessions.
fn keeps_sessions(args: &[String]) -> bool {
    !args.iter().any(|arg| arg == "--no-session")
}

/// The configured arguments with rein's own put before `--mode`: after a
/// `--`, Pi would read them as a message.
fn launch_args(configured: &[String], own: &[&str]) -> Result<Vec<String>, String> {
    if let Some(option) = configured
        .iter()
        .map(|arg| arg.split_once('=').map_or(arg.as_str(), |(name, _)| name))
        .find(|name| SESSION_OPTIONS.contains(name))
    {
        return Err(format!(
            "remove `{option}` from this agent's arguments: rein chooses the Pi session"
        ));
    }
    // Never turn a probe into a prompt. A second mode could select the
    // interactive CLI, and a separator makes the following words positional.
    let at = mode_position(configured);
    if configured.get(at + 1).map(String::as_str) != Some("rpc")
        || configured.iter().enumerate().any(|(index, arg)| {
            arg == "--" || arg.starts_with("--mode=") || (index != at && arg == "--mode")
        })
    {
        return Err("Use one `--mode rpc` and no `--` separator for Pi".into());
    }
    let mut args = configured.to_vec();
    drop(args.splice(at..at, own.iter().map(|arg| (*arg).to_owned())));
    Ok(args)
}

fn mode_position(args: &[String]) -> usize {
    args.iter()
        .position(|arg| arg == "--mode")
        .unwrap_or(args.len())
}

/// Asks the same command for its version. RPC mode has no way to say it.
async fn read_version(config: &AcpClientConfig) -> Option<String> {
    let mut args = config.args[..mode_position(&config.args)].to_vec();
    args.push("--version".into());
    let config = config.clone();
    let mut child = crate::agent_process::on_worker(HARNESS, move || {
        spawn_agent(
            &config.program,
            &args,
            &config.workspace,
            &config.env,
            &scrubbed(&config),
        )
    })
    .await
    .ok()?
    .ok()?;
    drop(child.stdin.take());
    let stdout = child.stdout.take()?;
    let mut output = String::new();
    let read = timeout(
        VERSION_TIMEOUT,
        stdout.take(4096).read_to_string(&mut output),
    )
    .await;
    // Reaped here when it is done; otherwise dropping it ends it.
    let _ = timeout(DRAIN_GRACE, child.wait()).await;
    read.ok()?.ok()?;
    let version = output.lines().next_back()?.trim().trim_start_matches('v');
    crate::opencode::parse_semver(version).map(|_| version.to_owned())
}

fn scrubbed(config: &AcpClientConfig) -> Vec<&str> {
    config.scrubbed_env.iter().map(String::as_str).collect()
}

/// Name, description and argument hint, as [`crate::commands`] takes them.
fn commands_of(reply: &Value) -> Vec<(String, Option<String>, Option<String>)> {
    reply["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|command| {
            Some((
                command["name"].as_str()?.to_owned(),
                command["description"].as_str().map(str::to_owned),
                None,
            ))
        })
        .collect()
}

/// One model Pi has credentials for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Model {
    /// `provider/id`, which is how a thread names it.
    slug: String,
    provider: String,
    id: String,
    name: String,
    images: bool,
    window: Option<u64>,
}

impl Model {
    fn from_value(value: &Value) -> Option<Self> {
        let provider = value["provider"].as_str()?.to_owned();
        let id = value["id"].as_str()?.to_owned();
        Some(Self {
            slug: format!("{provider}/{id}"),
            name: value["name"].as_str().unwrap_or(&id).to_owned(),
            images: value["input"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "image")),
            window: value["contextWindow"].as_u64().filter(|window| *window > 0),
            provider,
            id,
        })
    }
}

/// The model `wanted` names: its `provider/id`, or a bare id that only one
/// provider offers.
fn find_model<'a>(models: &'a [Model], wanted: &str) -> Option<&'a Model> {
    models
        .iter()
        .find(|model| model.slug == wanted)
        .or_else(|| {
            let mut same = models.iter().filter(|model| model.id == wanted);
            same.next().filter(|_| same.next().is_none())
        })
}

/// What a live session is set to and can be set to.
#[derive(Debug)]
struct Opened {
    session_id: String,
    models: Vec<Model>,
    model: Option<String>,
    efforts: Vec<String>,
    effort: Option<String>,
}

impl Opened {
    async fn read(link: &Link) -> Result<Self, HarnessError> {
        let state = link
            .request(json!({"type": "get_state"}), START_TIMEOUT)
            .await?;
        let session_id = state["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| HarnessError::Protocol {
                harness: HARNESS,
                message: "Pi's `get_state` reply names no session".into(),
            })?
            .to_owned();
        let mut opened = Self {
            session_id,
            models: Vec::new(),
            model: None,
            efforts: Vec::new(),
            effort: None,
        };
        opened.read_models(link).await?;
        opened.apply_state(&state);
        opened.read_efforts(link).await?;
        Ok(opened)
    }

    fn apply_state(&mut self, state: &Value) {
        self.model = Model::from_value(&state["model"]).map(|model| model.slug);
        self.effort = state["thinkingLevel"].as_str().map(str::to_owned);
    }

    async fn read_models(&mut self, link: &Link) -> Result<(), HarnessError> {
        let reply = link
            .request(json!({"type": "get_available_models"}), REQUEST_TIMEOUT)
            .await?;
        self.models = reply["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Model::from_value)
            .collect();
        let windows: HashMap<String, u64> = self
            .models
            .iter()
            .filter_map(|model| Some((model.slug.clone(), model.window?)))
            .collect();
        lock(&link.turns).set_windows(windows);
        Ok(())
    }

    /// The levels depend on the model that is set.
    async fn read_efforts(&mut self, link: &Link) -> Result<(), HarnessError> {
        let reply = link
            .request(
                json!({"type": "get_available_thinking_levels"}),
                REQUEST_TIMEOUT,
            )
            .await?;
        self.efforts = reply["levels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|level| level.as_str().map(str::to_owned))
            .collect();
        // A model that cannot think offers `off` alone, which is no choice.
        if self.efforts.iter().all(|level| level == "off") {
            self.efforts.clear();
            self.effort = None;
        }
        Ok(())
    }

    async fn select_model(&mut self, link: &Link, wanted: &str) -> Result<(), HarnessError> {
        if self.model.as_deref() == Some(wanted) {
            return Ok(());
        }
        if find_model(&self.models, wanted).is_none() {
            // Pi refreshes its catalogue in the background after it starts.
            self.read_models(link).await?;
        }
        let Some(model) = find_model(&self.models, wanted).cloned() else {
            let mut offered: Vec<&str> = self
                .models
                .iter()
                .take(LISTED_MODELS)
                .map(|model| model.slug.as_str())
                .collect();
            if self.models.len() > LISTED_MODELS {
                offered.push("…");
            }
            return Err(HarnessError::Unsupported {
                harness: HARNESS,
                feature: format!("model `{wanted}`; Pi offers: {}", offered.join(", ")),
            });
        };
        link.request(
            json!({"type": "set_model", "provider": model.provider, "modelId": model.id}),
            REQUEST_TIMEOUT,
        )
        .await?;
        self.model = Some(model.slug);
        // Pi moves the thinking level to one the new model has.
        let state = link
            .request(json!({"type": "get_state"}), REQUEST_TIMEOUT)
            .await?;
        self.apply_state(&state);
        self.read_efforts(link).await
    }

    async fn select_effort(&mut self, link: &Link, wanted: &str) -> Result<(), HarnessError> {
        // Pi would quietly use the nearest level instead of refusing.
        if !self.efforts.iter().any(|level| level == wanted) {
            return Err(HarnessError::Unsupported {
                harness: HARNESS,
                feature: if self.efforts.is_empty() {
                    format!("reasoning effort `{wanted}`; this model has no thinking levels")
                } else {
                    format!(
                        "reasoning effort `{wanted}`; this model offers: {}",
                        self.efforts.join(", ")
                    )
                },
            });
        }
        link.request(
            json!({"type": "set_thinking_level", "level": wanted}),
            REQUEST_TIMEOUT,
        )
        .await?;
        self.effort = Some(wanted.to_owned());
        Ok(())
    }

    fn takes_images(&self) -> bool {
        self.model
            .as_deref()
            .and_then(|model| find_model(&self.models, model))
            .is_some_and(|model| model.images)
    }
}

/// One record on its way to Pi's stdin.
struct Outgoing {
    bytes: Vec<u8>,
    written: Option<oneshot::Sender<Result<(), String>>>,
}

/// The process's pipes, shared by the session, its interrupt handle and the
/// task that reads stdout.
struct Link {
    label: String,
    pid: u32,
    /// `None` once the session closes; the writer then closes stdin.
    stdin: Mutex<Option<mpsc::UnboundedSender<Outgoing>>>,
    /// Commands waiting for their response. `None` once the process is gone.
    pending: Mutex<Option<HashMap<String, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
    turns: Mutex<Projection>,
    health: TransportHealth,
    stderr: StderrRing,
    /// How the process ended, for whoever was waiting on it.
    death: Mutex<Option<String>>,
    shutting_down: AtomicBool,
}

impl Link {
    fn next_id(&self) -> String {
        format!("rein-{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Queues one record. The writer keeps the order and never splits one.
    fn queue(
        &self,
        record: &Value,
        written: Option<oneshot::Sender<Result<(), String>>>,
    ) -> Result<(), HarnessError> {
        let mut bytes = record.to_string().into_bytes();
        bytes.push(b'\n');
        lock(&self.stdin)
            .as_ref()
            .and_then(|stdin| stdin.send(Outgoing { bytes, written }).ok())
            .ok_or_else(|| HarnessError::NotSent {
                harness: HARNESS,
                message: self.gone(),
            })
    }

    /// Writes one record and waits until it is on Pi's stdin.
    async fn write(&self, record: Value) -> Result<(), HarnessError> {
        let (written_tx, written_rx) = oneshot::channel();
        self.queue(&record, Some(written_tx))?;
        let message = match timeout(WRITE_TIMEOUT, written_rx).await {
            Ok(Ok(Ok(()))) => return Ok(()),
            Ok(Ok(Err(error))) => format!("writing to {} failed: {error}", self.label),
            Ok(Err(_)) => self.gone(),
            Err(_) => {
                // Part of the record may be in the pipe, so nothing written
                // after it could be read.
                self.health.close_with(TransportCloseKind::Write);
                self.signal(GroupSignal::Kill);
                format!("{} stopped reading its input", self.label)
            }
        };
        Err(HarnessError::Transport {
            harness: HARNESS,
            message,
        })
    }

    /// Sends one command and returns its response's `data`.
    async fn request(&self, mut command: Value, wait: Duration) -> Result<Value, HarnessError> {
        let name = command["type"].as_str().unwrap_or_default().to_owned();
        let id = self.next_id();
        command["id"] = json!(id);
        let (reply_tx, reply_rx) = oneshot::channel();
        match lock(&self.pending).as_mut() {
            Some(pending) => pending.insert(id.clone(), reply_tx),
            None => {
                return Err(HarnessError::Transport {
                    harness: HARNESS,
                    message: self.gone(),
                });
            }
        };
        let forget = || {
            if let Some(pending) = lock(&self.pending).as_mut() {
                pending.remove(&id);
            }
        };
        if let Err(error) = self.queue(&command, None) {
            forget();
            return Err(error);
        }
        let mut reply = match timeout(wait, reply_rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => {
                return Err(HarnessError::Transport {
                    harness: HARNESS,
                    message: self.gone(),
                });
            }
            Err(_) => {
                forget();
                return Err(HarnessError::Transport {
                    harness: HARNESS,
                    message: format!(
                        "{} did not answer `{name}` within {}s",
                        self.label,
                        wait.as_secs()
                    ),
                });
            }
        };
        if reply["success"] != true {
            return Err(HarnessError::Protocol {
                harness: HARNESS,
                message: format!(
                    "{} refused `{name}`: {}",
                    self.label,
                    reply["error"].as_str().unwrap_or("no reason given")
                ),
            });
        }
        Ok(reply["data"].take())
    }

    async fn refresh_session(
        &self,
        live: &Mutex<String>,
        workspace: &std::path::Path,
    ) -> Option<HarnessEvent> {
        if self.health.is_closed() {
            return None;
        }
        let state = self
            .request(json!({"type":"get_state"}), Duration::from_secs(2))
            .await
            .inspect_err(|error| tracing::warn!(%error, "could not refresh Pi's session id"))
            .ok()?;
        // Never adopt sessionFile. Pi resolves --session-id in this folder.
        let id = state["sessionId"]
            .as_str()
            .filter(|id| crate::native_session_id(id))?;
        if let Some(cwd) = state.get("cwd")
            && cwd.as_str().map(std::path::Path::new) != Some(workspace)
        {
            return None;
        }
        let mut current = lock(live);
        if id == *current {
            return None;
        }
        *current = id.to_owned();
        Some(HarnessEvent::SessionChanged {
            session_id: id.to_owned(),
        })
    }

    fn gone(&self) -> String {
        lock(&self.death)
            .clone()
            .unwrap_or_else(|| format!("{} is not running", self.label))
    }

    fn signal(&self, signal: GroupSignal) {
        signal_group(self.pid, signal);
    }

    /// Hands a response to the caller waiting for it, or gives the record
    /// back.
    fn answer(&self, record: Value) -> Option<Value> {
        if record["type"] != "response" {
            return Some(record);
        }
        let waiting = record["id"]
            .as_str()
            .and_then(|id| lock(&self.pending).as_mut()?.remove(id));
        match waiting {
            Some(waiting) => {
                let _ = waiting.send(record);
                None
            }
            None => Some(record),
        }
    }

    async fn deliver(&self, line: &str, events: &mpsc::Sender<HarnessEvent>) {
        if line.trim().is_empty() {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            tracing::warn!(
                target: "rein_harness::pi_rpc",
                bytes = line.len(),
                "skipped a line from Pi that is not a protocol record"
            );
            return;
        };
        let Some(record) = self.answer(record) else {
            return;
        };
        let step = lock(&self.turns).record(&record);
        for reply in step.replies {
            // A closed stdin is reported by the process's own end.
            let _ = self.queue(&reply, None);
        }
        for event in step.events {
            let _ = events.send(event).await;
        }
    }
}

/// Writes queued records until the session closes, then closes stdin.
async fn write_records(
    mut stdin: tokio::process::ChildStdin,
    mut records: mpsc::UnboundedReceiver<Outgoing>,
    link: Arc<Link>,
) {
    while let Some(Outgoing { bytes, written }) = records.recv().await {
        let result = async {
            stdin.write_all(&bytes).await?;
            stdin.flush().await
        }
        .await;
        let failed = result.is_err();
        if let Some(written) = written {
            let _ = written.send(result.map_err(|error| error.to_string()));
        }
        if failed {
            link.health.close_with(TransportCloseKind::Write);
            // The reader reports the end once the process is reaped.
            link.signal(GroupSignal::Kill);
            return;
        }
    }
}

/// Reads stdout until the process ends, then reports how it ended.
async fn read_records(
    mut child: Child,
    stdout: tokio::process::ChildStdout,
    link: Arc<Link>,
    events: mpsc::Sender<HarnessEvent>,
) {
    let mut lines = Lines::protocol(stdout, child.workload());
    let status = {
        let exited = child.wait();
        tokio::pin!(exited);
        let mut status = None;
        // A tool Pi left behind can hold the pipe open after Pi is gone.
        let mut drained_by: Option<Instant> = None;
        loop {
            tokio::select! {
                biased;
                line = lines.next_line() => match line {
                    Ok(Some(line)) => link.deliver(&line, &events).await,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(
                            target: "rein_harness::pi_rpc",
                            %error,
                            "reading Pi's output failed"
                        );
                        break;
                    }
                },
                result = &mut exited, if status.is_none() => {
                    status = Some(result);
                    drained_by = Some(Instant::now() + DRAIN_GRACE);
                }
                () = tokio::time::sleep_until(drained_by.unwrap_or_else(Instant::now)),
                    if drained_by.is_some() => break,
            }
        }
        if status.is_none() {
            status = timeout(DRAIN_GRACE, &mut exited).await.ok();
        }
        if status.is_none() {
            // Without its output there is nothing left to follow.
            link.signal(GroupSignal::Kill);
            status = timeout(KILL_GRACE, &mut exited).await.ok();
        }
        status
    };
    link.stderr.wait_closed(DRAIN_GRACE).await;
    let status = match status {
        Some(Ok(status)) => status.to_string(),
        Some(Err(error)) => format!("its exit status could not be read: {error}"),
        None => "its output closed".into(),
    };
    let stderr = link.stderr.snapshot();
    let message = match stderr.trim() {
        "" => format!("{} exited ({status})", link.label),
        stderr => format!("{} exited ({status}): {stderr}", link.label),
    };
    *lock(&link.death) = Some(message.clone());
    link.health.close_with(TransportCloseKind::Exit);
    *lock(&link.stdin) = None;
    // Dropping the senders wakes every caller.
    *lock(&link.pending) = None;
    if link.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    let _ = events
        .send(HarnessEvent::TransportClosed {
            message,
            retryable: false,
            kind: TransportCloseKind::Exit,
            reset_at: None,
        })
        .await;
    let ended = lock(&link.turns).close();
    for event in ended {
        let _ = events.send(event).await;
    }
}

/// A running Pi process. Dropping it kills the process group.
struct Pi {
    link: Arc<Link>,
    reader: Option<tokio::task::JoinHandle<()>>,
}

/// A started process, and both ends of what the daemon reads from it.
type Spawned = (Pi, mpsc::Sender<HarnessEvent>, mpsc::Receiver<HarnessEvent>);

impl Pi {
    async fn launch(
        config: &AcpClientConfig,
        args: Vec<String>,
        label: String,
    ) -> Result<Spawned, HarnessError> {
        let config = config.clone();
        crate::agent_process::on_worker(HARNESS, move || Self::spawn(&config, &args, &label))
            .await?
    }

    fn spawn(
        config: &AcpClientConfig,
        args: &[String],
        label: &str,
    ) -> Result<Spawned, HarnessError> {
        let failed = |message: String| HarnessError::Spawn {
            harness: HARNESS,
            message,
        };
        let mut child = spawn_agent(
            &config.program,
            args,
            &config.workspace,
            &config.env,
            &scrubbed(config),
        )
        .map_err(|error| failed(format!("{}: {error}", config.program.display())))?;
        let (Some(pid), Some(stdin), Some(stdout), Some(stderr)) = (
            child.id(),
            child.stdin.take(),
            child.stdout.take(),
            child.stderr.take(),
        ) else {
            return Err(failed(format!("{label} exited as it started")));
        };
        let stderr_ring = StderrRing::new();
        spawn_stderr_reader(stderr, stderr_ring.clone());
        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel();
        let link = Arc::new(Link {
            label: label.to_owned(),
            pid,
            stdin: Mutex::new(Some(stdin_tx)),
            pending: Mutex::new(Some(HashMap::new())),
            next_id: AtomicU64::new(1),
            turns: Mutex::new(Projection::default()),
            health: TransportHealth::new(),
            stderr: stderr_ring,
            death: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
        });
        tokio::spawn(write_records(stdin, stdin_rx, Arc::clone(&link)));
        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let reader = tokio::spawn(read_records(
            child,
            stdout,
            Arc::clone(&link),
            events_tx.clone(),
        ));
        let pi = Self {
            link,
            reader: Some(reader),
        };
        Ok((pi, events_tx, events_rx))
    }

    /// Asks Pi to exit, and kills it when it does not.
    async fn stop(&mut self) {
        self.link.shutting_down.store(true, Ordering::SeqCst);
        self.link.health.close();
        *lock(&self.link.stdin) = None;
        let Some(mut reader) = self.reader.take() else {
            return;
        };
        if reader.is_finished() {
            return;
        }
        // Pi treats a closed stdin and one SIGTERM together as one request.
        self.link.signal(GroupSignal::Terminate);
        if timeout(SHUTDOWN_GRACE, &mut reader).await.is_ok() {
            return;
        }
        self.link.signal(GroupSignal::Kill);
        if timeout(KILL_GRACE, &mut reader).await.is_err() {
            reader.abort();
        }
    }
}

impl Drop for Pi {
    fn drop(&mut self) {
        let Some(reader) = self.reader.take() else {
            return;
        };
        self.link.shutting_down.store(true, Ordering::SeqCst);
        self.link.health.close();
        *lock(&self.link.stdin) = None;
        if !reader.is_finished() {
            self.link.signal(GroupSignal::Kill);
            // The task owns the child, whose drop ends what is left of it.
            reader.abort();
        }
    }
}

/// One live Pi session.
struct PiSession {
    live_id: Arc<Mutex<String>>,
    workspace: std::path::PathBuf,
    pi: Pi,
    events_rx: Option<mpsc::Receiver<HarnessEvent>>,
    opened: Opened,
    /// Whether rein answers `/compact` with Pi's compaction command.
    compacts: bool,
    resumes: bool,
    first_attachments: Vec<AttachmentRef>,
    closed: bool,
}

impl PiSession {
    fn open(&self) -> Result<(), HarnessError> {
        if self.is_closed() {
            return Err(HarnessError::NotSent {
                harness: HARNESS,
                message: self.pi.link.gone(),
            });
        }
        Ok(())
    }
}

#[async_trait]
impl HarnessSession for PiSession {
    fn kind(&self) -> HarnessKind {
        HARNESS
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        self.open()?;
        let mut files = input.attachments;
        files.append(&mut self.first_attachments);
        let link = &self.pi.link;
        let id = link.next_id();
        let focus =
            crate::compact_command(&input.text).filter(|_| self.compacts && files.is_empty());
        let mut command = match focus {
            Some("") => json!({"type": "compact"}),
            Some(focus) => json!({"type": "compact", "customInstructions": focus}),
            None => prompt(&input.text, &files, self.opened.takes_images()),
        };
        command["id"] = json!(id);
        if !lock(&link.turns).begin(&id, focus.is_some()) {
            return Err(HarnessError::Transport {
                harness: HARNESS,
                message: "a turn is already running".into(),
            });
        }
        // Pi's answer settles the turn through the event stream: a prompt an
        // extension handles is answered only when it is done.
        let written = link.write(command).await;
        if written.is_err() {
            lock(&link.turns).withdraw(&id);
        }
        written
    }

    fn interrupt_handle(&self) -> Option<InterruptHandle> {
        let link = Arc::clone(&self.pi.link);
        Some(InterruptHandle::new(move || {
            let link = Arc::clone(&link);
            async move {
                let running = lock(&link.turns).interrupt();
                if running {
                    // Messages an extension queued would start after the abort.
                    link.write(json!({"type": "clear_queue"})).await?;
                    link.write(json!({"type": "abort"})).await?;
                }
                Ok(())
            }
        }))
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        _decision: ApprovalDecision,
        _option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        Err(HarnessError::Protocol {
            harness: HARNESS,
            message: format!("approval `{approval_id}` is not pending: Pi never asks"),
        })
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        match self.events_rx.take() {
            Some(receiver) if self.resumes => {
                // Wait on the consumer side. The stdout reader must remain
                // free to dispatch the reply. Each request has its own id,
                // and a timeout removes it before the next turn can start.
                let link = Arc::clone(&self.pi.link);
                let live_id = Arc::clone(&self.live_id);
                let workspace = Arc::new(self.workspace.clone());
                ReceiverStream::new(receiver)
                    .then(move |event| {
                        let refresh = matches!(
                            event,
                            HarnessEvent::TurnCompleted { .. }
                                | HarnessEvent::ProviderTurnCompleted { .. }
                        )
                        .then(|| {
                            (
                                Arc::clone(&link),
                                Arc::clone(&live_id),
                                Arc::clone(&workspace),
                            )
                        });
                        async move {
                            let changed = if let Some((link, live_id, workspace)) = refresh {
                                link.refresh_session(&live_id, &workspace).await
                            } else {
                                None
                            };
                            futures::stream::iter(changed.into_iter().chain(std::iter::once(event)))
                        }
                    })
                    .flatten()
                    .boxed()
            }
            Some(receiver) => ReceiverStream::new(receiver).boxed(),
            None => futures::stream::empty().boxed(),
        }
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        if !self.closed {
            self.closed = true;
            self.pi.stop().await;
        }
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed || self.pi.link.health.is_closed()
    }

    fn transport_health(&self) -> Option<TransportHealth> {
        Some(self.pi.link.health.clone())
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pi.link.pid)
    }

    fn session_id(&self) -> Option<String> {
        Some(lock(&self.live_id).clone())
    }

    fn agent_state(&self) -> AgentState {
        lock(&self.pi.link.turns).agent_state()
    }

    fn last_turn(&self) -> Option<TurnReport> {
        lock(&self.pi.link.turns).last_turn()
    }

    fn touched_paths(&self) -> Vec<String> {
        lock(&self.pi.link.turns).touched()
    }

    fn stderr_tail(&self) -> String {
        self.pi.link.stderr.snapshot()
    }

    fn controls(&self) -> Option<SessionControls> {
        Some(SessionControls {
            modes: vec![RuntimeMode::FullAccess],
            models: (!self.opened.models.is_empty()).then(|| {
                self.opened
                    .models
                    .iter()
                    .map(|model| model.slug.clone())
                    .collect()
            }),
            current_model: self.opened.model.clone(),
            default_models: vec!["default".into()],
            efforts: self.opened.efforts.clone(),
            fast: None,
            fast_by_model: Default::default(),
            switch_mode: true,
            switch_model: true,
            switch_effort: true,
            switch_fast: false,
            version: 0,
            resumes: self.resumes,
        })
    }

    async fn set_runtime_mode(&mut self, mode: RuntimeMode) -> Result<(), HarnessError> {
        if mode == RuntimeMode::FullAccess {
            return Ok(());
        }
        Err(only_full_access(&self.pi.link.label))
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        self.open()?;
        let model = model.trim();
        if model.is_empty() || is_default_placeholder(model) {
            // Pi has no command that goes back to its own default.
            return Err(HarnessError::Deferred {
                harness: HARNESS,
                feature: "Pi's default model".into(),
            });
        }
        self.opened.select_model(&self.pi.link, model).await
    }

    async fn set_reasoning_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        self.open()?;
        let Some(effort) = effort.map(str::trim).filter(|effort| !effort.is_empty()) else {
            return Err(HarnessError::Unsupported {
                harness: HARNESS,
                feature: "resetting reasoning effort on a live session; restart the session".into(),
            });
        };
        self.opened.select_effort(&self.pi.link, effort).await
    }
}

/// The `prompt` command: images as Pi's own blocks when the model reads them,
/// every other file as a path in the text.
fn prompt(message: &str, files: &[AttachmentRef], takes_images: bool) -> Value {
    let mut text = message.to_owned();
    let mut images = Vec::new();
    let mut total = 0usize;
    for file in files {
        let media_type = attachments::media_type(file);
        let class = AttachmentClass::of(&media_type, &file.path);
        if takes_images
            && attachments::strategy(HARNESS, class) == AttachmentDelivery::AcpImageBlock
            && let Ok(bytes) = std::fs::read(&file.path)
            && bytes.len() <= MAX_IMAGE_BYTES
            && total.saturating_add(bytes.len()) <= MAX_TOTAL_IMAGE_BYTES
        {
            total += bytes.len();
            images.push(json!({
                "type": "image",
                "data": base64::engine::general_purpose::STANDARD.encode(&bytes),
                "mimeType": media_type,
            }));
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&attachments::path_line(file));
    }
    // An idle Pi ignores the queueing choice. While an extension's own run is
    // going, the prompt waits for it instead of being refused.
    let mut command = json!({
        "type": "prompt",
        "message": text,
        "streamingBehavior": "followUp",
    });
    if !images.is_empty() {
        command["images"] = Value::Array(images);
    }
    command
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
