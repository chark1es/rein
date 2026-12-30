//! The OpenCode adapter (ADR-005).
//!
//! # Transport
//!
//! One `opencode serve` process per session, on a random loopback port:
//!
//! ```text
//! opencode serve --hostname 127.0.0.1 --port <n>
//! ```
//!
//! The process is authenticated with a per-session `OPENCODE_SERVER_PASSWORD`
//! (`Basic opencode:<password>`), spawned into its own process group and
//! reaped by the same watchdog as the other adapters (ADR-021). Session
//! creation, prompts, model selection, permission replies and interrupts are
//! HTTP calls; the event stream is consumed from `GET /api/event` as SSE and
//! normalised by [`OpenCodeParser`]. The stream reconnects quietly and
//! catches up from OpenCode's state after each reconnect (`stream`, ADR-198).
//!
//! # Why one server per session
//!
//! OpenCode v2.2.7 binds a server's *location* (project, config, permission
//! defaults) to its working directory, and `POST /api/session` has no
//! directory parameter. Two workspaces therefore cannot safely share one
//! server: the second session would be created in the first workspace's
//! project. One server per session (equivalently, per workspace) is the only
//! shape the API guarantees today. A per-workspace pool is a future
//! optimisation once OpenCode exposes a location-scoped create call.
//!
//! # Configuration
//!
//! The daemon mirrors keyed CLIProxyAPI routing in opencode.json and auth.json
//! for standalone tools (ADR-171). Each session also receives a generated
//! `OPENCODE_CONFIG_CONTENT` document, which OpenCode merges over the user's
//! global config. A CLIProxyAPI/custom provider is declared there from
//! [`ENV_OPENCODE_BASE_URL`], [`ENV_OPENCODE_API_KEY`],
//! [`ENV_OPENCODE_PROVIDER`], [`ENV_OPENCODE_PACKAGE`] and
//! [`ENV_OPENCODE_MODELS`]. The API key rides the environment, never argv.
//! Model selection is `provider/model`.
//!
//! # MCP injection
//!
//! The rein hub is added at runtime with
//! `PUT /api/experimental/mcp/rein?location[directory]=<workspace>` and a
//! `remote` config whose `Authorization: Bearer` comes from the
//! `REIN_MCP_AUTH_TOKEN` entry of [`SessionSpec::env_overrides`] (ADR-006).
//! Nothing is written to the user's config; the server loses the entry when
//! the session shuts down. A hub that failed or went away is connected again
//! at the start and before a prompt (`hub`).
//!
//! # Approvals
//!
//! OpenCode emits `permission.asked`; the adapter answers with
//! `POST /api/session/{id}/permission/{request}/reply` using `once`, `always`
//! or `reject`. The session's permission rules are set from
//! [`SessionSpec::runtime_mode`] and the person's own rules before the first
//! prompt, and again on a mode switch, for the subagents' sessions too
//! (`permissions`, ADR-252).
//!
//! A question (`form.created`) is answered with
//! `POST /api/session/{id}/form/{form}/reply` or dismissed with
//! `DELETE /api/session/{id}/form/{form}?message=…` (`forms`, ADR-252).
//!
//! # Interrupt and shutdown
//!
//! Interrupt is `POST /api/session/{id}/interrupt`. Shutdown aborts the SSE
//! consumer, sends `SIGTERM` to the process group, waits five seconds, then
//! `SIGKILL`s the group.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use futures::stream::{BoxStream, StreamExt};
use rand::RngCore;
use rein_protocol::{AgentState, ApprovalDecision, HarnessKind, RuntimeMode};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::attachments::{self, AttachmentClass, AttachmentDelivery};
use crate::claude_code::process::{GroupSignal, StderrRing, signal_group};
use crate::managed_program::{HarnessProgram, ManagedProgram};
use crate::{
    AttachmentRef, Harness, HarnessError, HarnessEvent, HarnessInstall, HarnessSession,
    SessionSpec, TurnReport, UserInput,
};

mod forms;
mod hub;
#[cfg(test)]
mod instructions_tests;
mod limit;
mod permissions;
mod protocol;
mod stream;
mod subagents;

pub use protocol::OpenCodeParser;

/// The rein MCP hub bearer token, consumed by the adapter.
pub const ENV_MCP_AUTH_TOKEN: &str = "REIN_MCP_AUTH_TOKEN";
/// Alias for [`ENV_MCP_AUTH_TOKEN`].
pub const ENV_MCP_BEARER_TOKEN: &str = "REIN_MCP_BEARER_TOKEN";
/// Base URL of a custom OpenAI-compatible provider (for CLIProxyAPI).
pub const ENV_OPENCODE_BASE_URL: &str = "REIN_OPENCODE_BASE_URL";
/// API key for the custom provider.
pub const ENV_OPENCODE_API_KEY: &str = "REIN_OPENCODE_API_KEY";
/// Provider id used as the model prefix. Defaults to `cliproxy`.
pub const ENV_OPENCODE_PROVIDER: &str = "REIN_OPENCODE_PROVIDER";
/// OpenCode provider package. Defaults to `@ai-sdk/openai-compatible`.
pub const ENV_OPENCODE_PACKAGE: &str = "REIN_OPENCODE_PACKAGE";
/// Comma-separated model ids to publish on the generated provider.
pub const ENV_OPENCODE_MODELS: &str = "REIN_OPENCODE_MODELS";
/// Explicit `OPENCODE_CONFIG_CONTENT`; when set, it wins over generation.
pub const ENV_OPENCODE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";
/// Alias for the CLIProxyAPI base URL.
pub const ENV_CLIPROXY_BASE_URL: &str = "REIN_CLIPROXY_BASE_URL";
/// Alias for the CLIProxyAPI key.
pub const ENV_CLIPROXY_API_KEY: &str = "REIN_CLIPROXY_API_KEY";

/// OpenCode changed the location-scoped MCP API in 2.2.6; older servers can
/// still start, but rein cannot scope the hub to a workspace.
pub const MINIMUM_OPENCODE_VERSION: &str = "2.2.6";

/// Keeps OpenCode (since 2.2.6, [`MINIMUM_OPENCODE_VERSION`]) from reading
/// anything of the project: `opencode.json`, and `.opencode`, `.claude` and
/// `.agents` with their plugins, MCP servers, agents, commands and skills, and
/// `AGENTS.md`. The person's own files are still read (ADR-266). The first
/// name wins over the second, which is the documented one.
const NO_PROJECT_CONFIG: [(&str, &str); 2] = [
    ("OPENCODE_CONFIG_PROJECT_DISABLE", "1"),
    ("OPENCODE_DISABLE_PROJECT_CONFIG", "1"),
];

/// The person's formatters and language servers take their program from the
/// project's own packages, and run after an edit without asking (ADR-266).
/// Read in OpenCode 2.2.6 to 2.6.7: `false` in `OPENCODE_CONFIG_CONTENT` ranks
/// above the person's files, and taking out the part that reads `formatter`
/// also holds against an organisation's managed settings, which rank above
/// that. It has no language servers yet; `lsp` is for the version that does.
fn without_project_tools(config: &str) -> String {
    let mut config = match serde_json::from_str(config) {
        Ok(Value::Object(config)) => config,
        _ => {
            tracing::warn!("OPENCODE_CONFIG_CONTENT is not JSON and is left out for a fork's code");
            serde_json::Map::new()
        }
    };
    config.insert("formatter".into(), Value::Bool(false));
    config.insert("lsp".into(), Value::Bool(false));
    let mut plugins = match config.remove("plugins") {
        Some(Value::Array(plugins)) => plugins,
        _ => Vec::new(),
    };
    plugins.push("-opencode.config.formatter".into());
    config.insert("plugins".into(), Value::Array(plugins));
    Value::Object(config).to_string()
}

const SERVER_PASSWORD: &str = "OPENCODE_SERVER_PASSWORD";
const EVENT_CHANNEL_CAPACITY: usize = 512;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a Stop, an approval answer or a subagent stop waits for OpenCode.
/// The daemon holds the session while it waits, so a wedged server must not
/// block that session's Stop, approvals and sends for the full
/// [`REQUEST_TIMEOUT`]; force stop stays the way out of a server that never
/// answers.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
// A cold start (first run, migrations, a slow disk) can take a while; t3code
// waits 30 s too (#4132).
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// How many times a server that hit OpenCode's shared database lock while
/// booting is started.
const STARTUP_ATTEMPTS: u32 = 3;
/// The wait before restarting a server that hit the database lock, plus up
/// to as much again in jitter.
const LOCKED_RETRY: Duration = Duration::from_millis(250);
/// How long the event stream may take to start before the session is
/// handed over anyway.
const SUBSCRIBE_WAIT: Duration = Duration::from_secs(10);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const KILL_GRACE: Duration = Duration::from_secs(2);
const DIAGNOSTIC_CHARS: usize = 400;

/// Environment a nested OpenCode must not inherit.
///
/// A daemon started from an OpenCode session would otherwise pass that
/// session's id, password or config content into every agent it launches.
pub(crate) const SCRUBBED_ENV: &[&str] = &[
    "OPENCODE_PASSWORD",
    SERVER_PASSWORD,
    "OPENCODE_SESSION_ID",
    "OPENCODE_TERMINAL",
    "OPENCODE",
    "AI_AGENT",
    ENV_OPENCODE_CONFIG,
];

const REIN_ONLY_ENV: &[&str] = &[
    ENV_MCP_AUTH_TOKEN,
    ENV_MCP_BEARER_TOKEN,
    ENV_OPENCODE_BASE_URL,
    ENV_OPENCODE_API_KEY,
    ENV_OPENCODE_PROVIDER,
    ENV_OPENCODE_PACKAGE,
    ENV_OPENCODE_MODELS,
    ENV_CLIPROXY_BASE_URL,
    ENV_CLIPROXY_API_KEY,
    crate::extra_dirs::ENV_EXTRA_DIRS,
];

/// The OpenCode adapter.
#[derive(Clone, Debug, Default)]
pub struct OpenCodeHarness {
    install: Option<HarnessInstall>,
    /// The program an administrator pinned; nothing else is started then.
    managed: Option<Arc<ManagedProgram>>,
}

impl OpenCodeHarness {
    /// Creates an adapter that discovers `opencode` on this host.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an adapter bound to a known installation.
    pub fn with_install(install: HarnessInstall) -> Self {
        Self {
            install: Some(install),
            ..Self::default()
        }
    }

    /// Creates an adapter that starts only the program an administrator
    /// pinned (docs/managed-deployments.md).
    pub fn with_managed_program(program: HarnessProgram) -> Self {
        Self {
            managed: Some(ManagedProgram::new(
                HarnessKind::Opencode,
                program,
                version_from,
            )),
            ..Self::default()
        }
    }

    /// What starts `install`.
    fn program(&self, install: &HarnessInstall) -> HarnessProgram {
        crate::managed_program::program_for(self.managed.as_ref(), install)
    }
}

#[async_trait]
impl Harness for OpenCodeHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Opencode
    }

    fn detect(&self) -> Option<HarnessInstall> {
        self.detect_install().install()
    }

    fn detect_install(&self) -> crate::Detection {
        match (&self.managed, &self.install) {
            (Some(managed), _) => managed.detect(),
            (None, Some(install)) => crate::Detection::Installed(install.clone()),
            (None, None) => detect_opencode_install(),
        }
    }

    fn managed_program(&self) -> Option<&HarnessProgram> {
        self.managed.as_deref().map(ManagedProgram::program)
    }

    async fn list_models(
        &self,
        install: &HarnessInstall,
    ) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
        crate::models::probe_opencode(self.program(install), SCRUBBED_ENV).await
    }

    /// The OpenCode Go subscription's limits (ADR-065), read from
    /// `opencode.ai` with the Go key OpenCode keeps; no Go key leaves
    /// OpenCode out of the local account limits.
    async fn read_account_limits(
        &self,
        install: &HarnessInstall,
    ) -> Result<rein_protocol::AccountLimit, HarnessError> {
        use crate::account_limits::opencode_go;
        // The key OpenCode itself would use, a pinned one included.
        let program = self.program(install);
        let Some(env) = opencode_go::OpencodeGoEnv::from_lookup(
            |name| program.lookup(name),
            crate::account_limits::process_home(),
        ) else {
            return Err(HarnessError::Unsupported {
                harness: self.kind(),
                feature: "OpenCode Go limits without a home folder".into(),
            });
        };
        let http = reqwest::Client::builder()
            .timeout(opencode_go::TIMEOUT)
            .build()
            .map_err(|_| HarnessError::Transport {
                harness: self.kind(),
                message: "could not build an HTTP client".into(),
            })?;
        opencode_go::read_opencode_go(&env, &http, opencode_go::USAGE_URL).await
    }

    async fn start_session(
        &self,
        spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        let install = match &self.managed {
            Some(managed) => managed.detect_for_start().await?,
            None => {
                crate::versions::detect_for_start(
                    self.kind(),
                    self.install.clone(),
                    probe_opencode_install,
                )
                .await?
            }
        };
        let program = self.program(&install);
        crate::agent_process::check_workspace(self.kind(), &spec.workspace).await?;
        if let Some(version) = parse_semver(&install.version) {
            if version < parse_semver(MINIMUM_OPENCODE_VERSION).unwrap_or_default() {
                return Err(HarnessError::Spawn {
                    harness: self.kind(),
                    message: format!(
                        "opencode {} is too old; rein needs {MINIMUM_OPENCODE_VERSION} or newer",
                        install.version
                    ),
                });
            }
        }

        let Launched {
            child,
            pid,
            base_url,
            password,
            http,
            stderr: stderr_ring,
            stderr_task,
        } = launch_with_retry(|| launch(&program, &spec)).await?;

        let parser = Arc::new(Mutex::new(OpenCodeParser::new()));
        let subagents = Arc::new(Mutex::new(subagents::OpenCodeSubagentTracker::default()));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (subscribed_tx, subscribed_rx) = tokio::sync::oneshot::channel();
        let rules = Arc::new(
            permissions::SessionRules::new(
                http.clone(),
                base_url.clone(),
                password.clone(),
                spec.workspace.to_string_lossy().into_owned(),
                events_tx.downgrade(),
            )
            .with_project_folders(crate::extra_dirs::writable(&spec.env_overrides)),
        );
        let sse_task = stream::EventStream {
            ctx: stream::StreamContext {
                http: http.clone(),
                base_url: base_url.clone(),
                password: password.clone(),
                parser: parser.clone(),
                subagents: subagents.clone(),
                rules: rules.clone(),
                timing: stream::StreamTiming::default(),
            },
            workload: child.workload(),
            events_tx: events_tx.clone(),
            shutting_down: shutting_down.clone(),
            subscribed: Some(subscribed_tx),
        }
        .spawn();

        // The session is handed over only once the stream is attached, so
        // the first prompt's early events are not published to nobody.
        // The instruction entry (ADR-244): only for a block the daemon handed
        // over, on an OpenCode whose experimental entries API was checked.
        let channel = instruction_channel(&spec, &install.version);
        let (handshake, subscribed) = tokio::join!(
            handshake(
                &http, &base_url, &password, &spec, channel, &parser, &events_tx
            ),
            tokio::time::timeout(SUBSCRIBE_WAIT, subscribed_rx),
        );
        // The rules last: nothing runs before the first prompt.
        let opened = match handshake {
            Ok(applied) => {
                let session_id = lock(&parser).session_id().map(str::to_owned);
                rules
                    .open(&session_id.unwrap_or_default(), spec.runtime_mode)
                    .await
                    .map(|()| applied)
            }
            Err(error) => Err(error),
        };
        let channel_applied = match opened {
            Ok(applied) => applied,
            Err(error) => {
                shutting_down.store(true, Ordering::SeqCst);
                sse_task.abort();
                stderr_task.abort();
                signal_group(pid, GroupSignal::Kill);
                return Err(error);
            }
        };
        if !matches!(subscribed, Ok(Ok(()))) {
            tracing::warn!(
                target: "rein_harness::opencode",
                "opencode event stream did not start before the session opened"
            );
        }

        let hub = hub::Hub::new(&http, &base_url, &password, &spec);
        let supervisor = spawn_supervisor(
            child,
            shutting_down.clone(),
            events_tx.clone(),
            parser.clone(),
        );
        // Best effort, in the background: the catalogue names each model's
        // context window, which a step's usage does not.
        tokio::spawn(read_model_windows(
            http.clone(),
            base_url.clone(),
            password.clone(),
            spec.workspace.to_string_lossy().into_owned(),
            parser.clone(),
        ));

        Ok(Box::new(OpenCodeSession {
            native_steer: parse_semver(&install.version)
                .is_some_and(|version| version >= (2, 3, 1)),
            completion: Some(events_tx.downgrade()),
            kind: self.kind(),
            http,
            base_url,
            password,
            pid,
            parser,
            subagents,
            events_rx: Some(events_rx),
            sse_task: Some(sse_task),
            supervisor: Some(supervisor),
            stderr: stderr_ring,
            shutting_down,
            interrupt_requested: Arc::new(AtomicBool::new(false)),
            stops: Arc::default(),
            first_attachments: spec.attachments.clone(),
            first_send: true,
            closed: false,
            entry_fp: channel
                .filter(|_| channel_applied)
                .map(|block| block.fp.clone()),
            entry_refresh_off: false,
            channel_applied,
            rules,
            runtime_mode: spec.runtime_mode,
            hub,
            hub_loss_told: false,
        }))
    }
}

/// The session returned by [`OpenCodeHarness`].
pub struct OpenCodeSession {
    native_steer: bool,
    completion: Option<mpsc::WeakSender<HarnessEvent>>,
    kind: HarnessKind,
    http: reqwest::Client,
    base_url: String,
    password: String,
    pid: u32,
    parser: Arc<Mutex<OpenCodeParser>>,
    /// The session's own subagents (child sessions), kept apart from its
    /// turn (ADR-156).
    subagents: Arc<Mutex<subagents::OpenCodeSubagentTracker>>,
    events_rx: Option<mpsc::Receiver<HarnessEvent>>,
    sse_task: Option<tokio::task::JoinHandle<()>>,
    supervisor: Option<tokio::task::JoinHandle<()>>,
    stderr: StderrRing,
    shutting_down: Arc<AtomicBool>,
    /// A Stop since the last prompt began. Its request can overtake the
    /// prompt's, on another connection, and then finds nothing to stop.
    interrupt_requested: Arc<AtomicBool>,
    /// How many Stops were pressed. `interrupt_requested` stays set until the
    /// next prompt, so it cannot tell a new Stop from an earlier one.
    stops: Arc<AtomicU64>,
    first_attachments: Vec<AttachmentRef>,
    first_send: bool,
    closed: bool,
    /// Whether the session's instruction entry holds the block (ADR-244).
    channel_applied: bool,
    /// The fingerprint of the block the entry holds now.
    entry_fp: Option<String>,
    /// A mid-session PUT failed: the entry is not tried again in this
    /// session, and the daemon's in-message update carries later changes.
    entry_refresh_off: bool,
    /// The permission rules of the session and its subagents.
    rules: Arc<permissions::SessionRules>,
    /// The mode whose rules the session has now.
    runtime_mode: RuntimeMode,
    /// rein's MCP hub, when the session has one.
    hub: Option<hub::Hub>,
    /// The person was told that the hub is lost, and it has not come back.
    hub_loss_told: bool,
}

impl OpenCodeSession {
    /// The child's process id (also its process-group id on Unix).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The loopback base URL of this session's server.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The model reported by the event stream (`provider/model`).
    pub fn model(&self) -> Option<String> {
        lock(&self.parser).model().map(str::to_string)
    }

    fn current_session_id(&self) -> Option<String> {
        lock(&self.parser).session_id().map(str::to_string)
    }

    /// Posts one prompt. A prompt the server refused (4xx) or that never
    /// reached it is `NotSent`; anything after that is unclear.
    async fn post_prompt(&self, session_id: &str, body: &Value) -> Result<(), HarnessError> {
        let response = self
            .http
            .post(format!("{}/api/session/{session_id}/prompt", self.base_url))
            .basic_auth("opencode", Some(&self.password))
            .timeout(REQUEST_TIMEOUT)
            .json(body)
            .send()
            .await
            .map_err(|error| prompt_send_error(self.kind, &error))?;
        if response.status().is_client_error() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: format!(
                    "opencode refused the prompt ({status}): {}",
                    truncate(body.trim(), DIAGNOSTIC_CHARS)
                ),
            });
        }
        ensure_success(response, "prompt", self.kind).await?;
        Ok(())
    }

    /// Asks OpenCode to compact the session (`POST /api/session/{id}/compact`
    /// with `{}`, VT-8). A refusal (4xx) or a request that never reached the
    /// server is `NotSent`.
    async fn post_compact(&self, session_id: &str) -> Result<(), HarnessError> {
        let response = self
            .http
            .post(format!(
                "{}/api/session/{session_id}/compact",
                self.base_url
            ))
            .basic_auth("opencode", Some(&self.password))
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({}))
            .send()
            .await
            .map_err(|error| prompt_send_error(self.kind, &error))?;
        if response.status().is_client_error() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: format!(
                    "opencode refused to compact ({status}): {}",
                    truncate(body.trim(), DIAGNOSTIC_CHARS)
                ),
            });
        }
        ensure_success(response, "compact", self.kind).await?;
        Ok(())
    }

    /// Repeats a Stop pressed while the prompt was on its way: that one may
    /// have reached OpenCode first, when nothing ran yet.
    ///
    /// A failure is only logged. The prompt did go out, so the turn stays
    /// running and the person can press Stop again.
    async fn settle_early_stop(&self, session_id: &str, sent: &Result<(), HarnessError>) {
        if !self.interrupt_requested.load(Ordering::SeqCst)
            || matches!(sent, Err(HarnessError::NotSent { .. }))
        {
            return;
        }
        self.repeat_stop(session_id).await;
    }

    async fn repeat_stop(&self, session_id: &str) {
        if let Err(error) = post_interrupt(
            &self.http,
            &self.base_url,
            &self.password,
            session_id,
            self.kind,
        )
        .await
        {
            tracing::warn!(
                target: "rein_harness::opencode",
                %error,
                "could not repeat a stop pressed while the prompt was sent"
            );
        }
    }

    /// Brings rein's MCP hub back before a prompt when OpenCode lost it.
    ///
    /// The prompt goes out either way, as it did before the hub was looked at.
    /// When the hub is gone for good the person is told once. A Stop ends the
    /// wait.
    async fn check_hub(&mut self) {
        let Some(hub) = &self.hub else { return };
        // A turn or a subagent that still runs may be in a call to the hub,
        // which connecting again would end.
        let running = lock(&self.parser).turn_probe().is_some();
        let delegating = !lock(&self.subagents).live_children().is_empty();
        if running || delegating {
            return;
        }
        let state = tokio::select! {
            state = hub.check() => state,
            () = stop_requested(&self.interrupt_requested) => return,
        };
        match state {
            hub::HubState::Connected => self.hub_loss_told = false,
            hub::HubState::Down { message, retry } if !self.hub_loss_told => {
                let next = if retry {
                    "; rein tries again before the next message"
                } else {
                    ""
                };
                let notice = HarnessEvent::Notice {
                    message: format!(
                        "OpenCode lost its connection to rein's tools and could not get it back ({}). \
                         It works without them for now{next}.",
                        truncate(message.trim(), DIAGNOSTIC_CHARS)
                    ),
                };
                // Never waits: the daemon may hold what drains the channel.
                self.hub_loss_told = self
                    .completion
                    .as_ref()
                    .and_then(|tx| tx.upgrade())
                    .is_some_and(|tx| tx.try_send(notice).is_ok());
            }
            hub::HubState::Down { .. } | hub::HubState::Settling | hub::HubState::Missing => {}
        }
    }

    fn ensure_open(&self) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        Ok(())
    }
}

#[async_trait]
impl HarnessSession for OpenCodeSession {
    fn instruction_channel_applied(&self) -> bool {
        self.channel_applied
    }

    fn instruction_channel_replaces(&self) -> bool {
        // The entry is put again on every session open.
        self.channel_applied
    }

    async fn refresh_instructions(
        &mut self,
        block: &crate::StableInstructions,
    ) -> crate::InstructionRefresh {
        if !self.channel_applied || self.entry_refresh_off {
            return crate::InstructionRefresh::Unchanged;
        }
        let Some(session_id) = self.current_session_id() else {
            return crate::InstructionRefresh::Unchanged;
        };
        match refresh_entry(
            &self.http,
            &self.base_url,
            &self.password,
            &session_id,
            &mut self.entry_fp,
            block,
        )
        .await
        {
            // The PUT returned: the entry holds the changed block now.
            Some(true) => crate::InstructionRefresh::Delivered,
            Some(false) => crate::InstructionRefresh::Unchanged,
            None => {
                self.entry_refresh_off = true;
                crate::InstructionRefresh::Unchanged
            }
        }
    }

    fn steer_mode(&self) -> rein_protocol::SteerMode {
        if self.native_steer {
            rein_protocol::SteerMode::Native
        } else {
            rein_protocol::SteerMode::Restart
        }
    }

    async fn steer(&mut self, input: UserInput) -> Result<(), HarnessError> {
        let tag = rein_protocol::QueuedMessageId::new_uuid_v7();
        self.steer_tagged(input, tag.as_str()).await.map(|_| ())
    }

    // OpenCode delivers an inbox steer at its next step boundary, which can
    // be a long tool call away. The POST returning is the transport's
    // answer; `session.inbox.delivered` or `.cancelled` answers the steer
    // later as a `SteerReceipt` (ADR-183).
    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<crate::SteerWrite, HarnessError> {
        if !self.native_steer {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "steering a running turn".into(),
            });
        }
        let stops = self.stops.load(Ordering::SeqCst);
        let session_id = self
            .current_session_id()
            .ok_or_else(|| HarnessError::NotSent {
                harness: self.kind,
                message: "OpenCode session ended".into(),
            })?;
        let id = format!("msg_rein_{}", rein_protocol::QueuedMessageId::new_uuid_v7());
        let (text, files) = prompt_parts(input.text, input.attachments).await?;
        let mut body = json!({"text":text,"delivery":"steer","id":id});
        if !files.is_empty() {
            body["files"] = Value::Array(files);
        }
        let request = self
            .http
            .post(format!("{}/api/session/{session_id}/prompt", self.base_url))
            .basic_auth("opencode", Some(&self.password))
            .timeout(Duration::from_secs(8))
            .json(&body);
        // Order Stop and the start of the POST under the same lock. In
        // particular, a Stop during JSON encoding still wins. Never wait
        // for the HTTP reply with the parser locked.
        let writing = Arc::new(());
        let mut write = std::pin::pin!(async move { request.send().await });
        let first = std::future::poll_fn(|cx| {
            let mut parser = lock(&self.parser);
            if parser.turn_ended() {
                return std::task::Poll::Ready(Err(HarnessError::NotSent {
                    harness: self.kind,
                    message: "OpenCode already ended the turn".into(),
                }));
            }
            // A Stop pressed while the images were read is ahead of this
            // steer: sent now, OpenCode could run it as new work.
            if self.stops.load(Ordering::SeqCst) != stops {
                return std::task::Poll::Ready(Err(HarnessError::NotSent {
                    harness: self.kind,
                    message: "the turn was stopped".into(),
                }));
            }
            // Registered before the POST: the SSE receipt can precede its
            // reply.
            parser.steer_write = Arc::downgrade(&writing);
            parser.admission.begin(id.clone(), steer_id.to_owned());
            std::task::Poll::Ready(Ok(write.as_mut().poll(cx)))
        })
        .await?;
        let response = match first {
            std::task::Poll::Ready(result) => result,
            std::task::Poll::Pending => write.await,
        };
        // The first poll can wait for a connection. A Stop can overtake
        // the POST even after the stream released the held end.
        // The session still has the write lock, so this cannot stop a later
        // prompt. Never submit the steer twice, even on a lost reply.
        if self.stops.load(Ordering::SeqCst) != stops
            && !matches!(&response, Ok(reply) if reply.status().is_client_error())
        {
            self.repeat_stop(&session_id).await;
        }
        let kind = self.kind;
        let error = match response {
            Ok(response) if response.status().is_success() => {
                return Ok(crate::SteerWrite::Pending);
            }
            Ok(response) if response.status().is_client_error() => HarnessError::NotSent {
                harness: kind,
                message: format!("OpenCode declined the steer ({})", response.status()),
            },
            // A server error or a lost reply cannot prove the prompt was
            // refused, so the daemon shows it as maybe delivered. It is
            // withdrawn from the pending steers all the same: holding the
            // turn's end for a receipt that may never come would leave the
            // thread working after the agent finished. The id stays known,
            // so a late echo of it is still never taken for rein's prompt.
            _ => HarnessError::Transport {
                harness: kind,
                message: "OpenCode did not confirm the steer".into(),
            },
        };
        let released = lock(&self.parser).withdraw_steer(&id);
        if let Some(tx) = self.completion.as_ref().and_then(|tx| tx.upgrade()) {
            for event in released {
                let _ = tx.send(event).await;
            }
        }
        Err(error)
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn own_ports(&self) -> Vec<u16> {
        port_of(&self.base_url).into_iter().collect()
    }

    fn kind(&self) -> HarnessKind {
        self.kind
    }

    async fn set_runtime_mode(&mut self, mode: RuntimeMode) -> Result<(), HarnessError> {
        self.ensure_open()?;
        let missed = self
            .rules
            .switch(mode, || lock(&self.subagents).children())
            .await?;
        // A running subagent that keeps wider rules than the person just asked
        // for must not go unsaid. `runtime_mode` stays, so a retry is again a
        // narrowing.
        if missed > 0 && access(mode) < access(self.runtime_mode) {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: format!(
                    "{missed} running subagent(s) could not be switched and may keep the earlier access; try again or stop them"
                ),
            });
        }
        self.runtime_mode = mode;
        Ok(())
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        self.ensure_open()?;
        let Some((provider, model)) = parse_model(model) else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: unsupported_model(model),
            });
        };
        let session_id = self
            .current_session_id()
            .ok_or_else(|| HarnessError::Transport {
                harness: self.kind,
                message: "opencode session has no server session id".into(),
            })?;
        let response = self
            .http
            .post(format!("{}/api/session/{session_id}/model", self.base_url))
            .basic_auth("opencode", Some(self.password.as_str()))
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({ "model": { "id": model, "providerID": provider } }))
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: self.kind,
                message: format!("opencode model switch failed: {error}"),
            })?;
        ensure_success(response, "model switch", self.kind).await?;
        Ok(())
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        self.ensure_open()?;
        let session_id = self
            .current_session_id()
            .ok_or_else(|| HarnessError::Transport {
                harness: self.kind,
                message: "opencode session has no id".into(),
            })?;
        self.interrupt_requested.store(false, Ordering::SeqCst);

        // Compact now (ADR-245): OpenCode queues its summary through its own
        // endpoint (VT-8; there is no `session.summarize`). It runs as an
        // execution of its own and reports like one.
        if crate::compact_command(&input.text).is_some() {
            let generation =
                lock(&self.parser).begin_post(chrono::Utc::now().timestamp_millis(), None);
            let result = self.post_compact(&session_id).await;
            lock(&self.parser).posted();
            self.settle_early_stop(&session_id, &result).await;
            if result.is_err() {
                lock(&self.parser).abandon_send(generation);
            }
            result?;
            lock(&self.parser).note_thinking();
            return Ok(());
        }

        let mut attachments = input.attachments;
        if self.first_send {
            attachments.extend(self.first_attachments.iter().cloned());
        }
        let (text, files) = prompt_parts(input.text, attachments).await?;
        let id = format!("msg_rein_{}", rein_protocol::QueuedMessageId::new_uuid_v7());
        let mut body = json!({ "text": text, "id": id });
        if !files.is_empty() {
            body["files"] = Value::Array(files);
        }
        self.check_hub().await;

        // Stop can run on its own connection while we decode images or wait
        // for tools. Its interrupt found no execution, so don't start one.
        // Once the POST starts, settle_early_stop handles the opposite race.
        if self.interrupt_requested.load(Ordering::SeqCst) {
            self.first_send = false;
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "the turn was stopped before its prompt was written".into(),
            });
        }

        // The turn opens before the POST: its events can arrive before the
        // reply does, and a reconcile must know since when it runs.
        let generation =
            lock(&self.parser).begin_post(chrono::Utc::now().timestamp_millis(), Some(id));
        let result = self.post_prompt(&session_id, &body).await;
        lock(&self.parser).posted();
        self.settle_early_stop(&session_id, &result).await;
        // A prompt that surely never arrived is put back by the daemon and
        // sent again: it still carries the session's start attachments.
        // Anything else may have delivered them.
        if !matches!(result, Err(HarnessError::NotSent { .. })) {
            self.first_send = false;
        }
        if result.is_err() {
            lock(&self.parser).abandon_send(generation);
        }
        result?;
        lock(&self.parser).note_thinking();
        Ok(())
    }

    fn interrupt_handle(&self) -> Option<crate::InterruptHandle> {
        let kind = self.kind;
        let http = self.http.clone();
        let password = self.password.clone();
        let base_url = self.base_url.clone();
        let parser = self.parser.clone();
        let completion = self.completion.clone();
        let interrupt_requested = self.interrupt_requested.clone();
        let stops = self.stops.clone();
        Some(crate::InterruptHandle::new(move || {
            let http = http.clone();
            let password = password.clone();
            let base_url = base_url.clone();
            let parser = parser.clone();
            let completion = completion.as_ref().and_then(|tx| tx.upgrade());
            let interrupt_requested = interrupt_requested.clone();
            let stops = stops.clone();
            async move {
                interrupt_requested.store(true, Ordering::SeqCst);
                // The execution already ended and only an unread steer held
                // its end. Settle without inventing a cancellation receipt.
                let released = {
                    let mut parser = lock(&parser);
                    stops.fetch_add(1, Ordering::SeqCst);
                    if parser.admission.holds() {
                        parser.close_inbox()
                    } else {
                        Vec::new()
                    }
                };
                if let Some(tx) = completion {
                    for event in released {
                        let _ = tx.send(event).await;
                    }
                }
                let Some(id) = lock(&parser).session_id().map(str::to_owned) else {
                    return Ok(());
                };
                post_interrupt(&http, &base_url, &password, &id, kind).await
            }
        }))
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        // Nothing is sent on these: the answer certainly did not arrive.
        self.ensure_open().map_err(|_| HarnessError::NotSent {
            harness: self.kind,
            message: "session is shut down".into(),
        })?;
        let session_id = self
            .current_session_id()
            .ok_or_else(|| HarnessError::NotSent {
                harness: self.kind,
                message: "opencode session has no id".into(),
            })?;
        // A subagent's permission is answered on its own session.
        let child = lock(&self.subagents)
            .approval_session(approval_id)
            .map(str::to_owned);
        // A question is answered from its form, under the owner it is filed
        // under (ADR-252).
        let form = lock(&self.parser).form(approval_id).cloned();
        let (operation, request) = match &form {
            Some(form) => (
                "question reply",
                match decision {
                    ApprovalDecision::Approve => {
                        let answer =
                            form.answer(option_id)
                                .map_err(|message| HarnessError::NotSent {
                                    harness: self.kind,
                                    message,
                                })?;
                        self.http
                            .post(format!(
                                "{}/api/session/{}/form/{}/reply",
                                self.base_url,
                                path_segment(&form.session),
                                path_segment(approval_id)
                            ))
                            .json(&json!({ "answer": answer }))
                    }
                    // Told so, the agent carries on without an answer.
                    ApprovalDecision::Deny => cancel_form(
                        &self.http,
                        &self.base_url,
                        &form.session,
                        approval_id,
                        Some(forms::DISMISSED),
                    ),
                    // Without a message the step ends, as Cancel means.
                    ApprovalDecision::Cancel => {
                        cancel_form(&self.http, &self.base_url, &form.session, approval_id, None)
                    }
                },
            ),
            // The turn or the subagent that asked is over, and OpenCode
            // cancelled its question with it.
            None if forms::is_form_id(approval_id) => {
                return Err(HarnessError::Withdrawn {
                    harness: self.kind,
                    message: "OpenCode no longer waits for this question".into(),
                });
            }
            None => {
                let asker = child.as_deref().unwrap_or(&session_id);
                (
                    "permission reply",
                    self.http
                        .post(format!(
                            "{}/api/session/{asker}/permission/{approval_id}/reply",
                            self.base_url
                        ))
                        .json(&json!({ "decision": permission_decision(decision, option_id) })),
                )
            }
        };
        // OpenCode confirms a reply on its event stream, which can come before
        // the reply's own response, or instead of one that timed out. While
        // the reply is out, such a confirmation is this reply's.
        if child.is_some() {
            lock(&self.subagents).note_answering(approval_id);
        } else {
            lock(&self.parser).note_answering(approval_id);
        }
        let sent = request
            .basic_auth("opencode", Some(&self.password))
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await;
        let (outcome, in_transit) = match sent {
            Ok(response) => (
                ensure_success(response, operation, self.kind)
                    .await
                    .map(|_| ()),
                false,
            ),
            Err(error) => (Err(control_send_error(self.kind, operation, &error)), true),
        };
        let confirmed = if child.is_some() {
            lock(&self.subagents).finish_answering(approval_id)
        } else {
            lock(&self.parser).finish_answering(approval_id)
        };
        match outcome {
            Ok(()) => {}
            // The reply's response was lost (a timeout, a reset), but OpenCode
            // said on its stream that it took the answer.
            Err(_) if in_transit && confirmed => {}
            // OpenCode refused this answer and said meanwhile that it has one:
            // somebody else's. Nothing would take the card down later.
            Err(_) if confirmed => {
                lock(&self.subagents).note_answered(approval_id);
                lock(&self.parser).note_answered(approval_id);
                return Err(HarnessError::Withdrawn {
                    harness: self.kind,
                    message: "OpenCode already has an answer to this request".into(),
                });
            }
            Err(error) => return Err(error),
        }
        // OpenCode confirms on its event stream; until then, remember
        // which request this was, so only it is retired.
        lock(&self.subagents).note_replied(approval_id);
        lock(&self.parser).note_answered(approval_id);
        Ok(())
    }

    async fn stop_native_subagent(&mut self, task_id: &str) -> Result<(), HarnessError> {
        self.ensure_open()?;
        // A subagent is its own session: interrupting it stops it.
        if !lock(&self.subagents).knows(task_id) {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "stopping a subagent this session did not start".into(),
            });
        }
        let response = self
            .http
            .post(format!("{}/api/session/{task_id}/interrupt", self.base_url))
            .basic_auth("opencode", Some(&self.password))
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: self.kind,
                message: format!("opencode subagent stop failed: {error}"),
            })?;
        ensure_success(response, "subagent stop", self.kind).await?;
        Ok(())
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        match self.events_rx.take() {
            Some(receiver) => ReceiverStream::new(receiver).boxed(),
            None => futures::stream::empty().boxed(),
        }
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.shutting_down.store(true, Ordering::SeqCst);
        if let Some(task) = self.sse_task.take() {
            task.abort();
        }
        signal_group(self.pid, GroupSignal::Terminate);

        if let Some(mut supervisor) = self.supervisor.take() {
            match tokio::time::timeout(SHUTDOWN_GRACE, &mut supervisor).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(
                        target: "rein_harness::opencode",
                        %error,
                        "opencode supervisor task failed"
                    );
                }
                Err(_) => {
                    signal_group(self.pid, GroupSignal::Kill);
                    match tokio::time::timeout(KILL_GRACE, &mut supervisor).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(
                                target: "rein_harness::opencode",
                                %error,
                                "opencode supervisor task failed after kill"
                            );
                        }
                        Err(_) => supervisor.abort(),
                    }
                }
            }
        }
        Ok(())
    }

    fn session_id(&self) -> Option<String> {
        self.current_session_id()
    }

    fn agent_state(&self) -> AgentState {
        lock(&self.parser).agent_state()
    }

    fn last_turn(&self) -> Option<TurnReport> {
        lock(&self.parser).last_turn().cloned()
    }

    fn touched_paths(&self) -> Vec<String> {
        lock(&self.parser).touched_paths().to_vec()
    }

    fn stderr_tail(&self) -> String {
        self.stderr.snapshot()
    }
}

impl Drop for OpenCodeSession {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.shutting_down.store(true, Ordering::SeqCst);
        if let Some(task) = self.sse_task.take() {
            task.abort();
        }
        signal_group(self.pid, GroupSignal::Kill);
    }
}

/// Parses a `provider/model` selection.
///
/// Empty values and the sentinels `default`/`auto` mean "no explicit
/// selection": a session start lets the server pick, which is why they are not
/// a `(provider, model)` pair. A live session cannot switch back to that choice
/// (`[`unsupported_model`]` says so), only to a named model.
pub fn parse_model(model: &str) -> Option<(String, String)> {
    let model = model.trim();
    if model.is_empty()
        || model.eq_ignore_ascii_case("default")
        || model.eq_ignore_ascii_case("auto")
    {
        return None;
    }
    let (provider, id) = model.split_once('/')?;
    if provider.is_empty() || id.is_empty() {
        return None;
    }
    Some((provider.to_string(), id.to_string()))
}

/// Why [`parse_model`] returned nothing, in the person's terms.
fn unsupported_model(model: &str) -> String {
    let model = model.trim();
    if model.is_empty()
        || model.eq_ignore_ascii_case("default")
        || model.eq_ignore_ascii_case("auto")
    {
        "the server's default model; a session start lets OpenCode pick it, while a live session can only switch to a `provider/model`".to_string()
    } else {
        format!("model `{model}`; OpenCode models are `provider/model`")
    }
}

/// Builds the generated `OPENCODE_CONFIG_CONTENT` document for a session.
///
/// Returns `None` when no custom provider override was supplied. Callers then
/// send `{}`, which leaves the user's global config intact.
pub fn provider_config(spec: &SessionSpec) -> Option<Value> {
    let base_url = env_override(spec, ENV_OPENCODE_BASE_URL)
        .or_else(|| env_override(spec, ENV_CLIPROXY_BASE_URL));
    let api_key = env_override(spec, ENV_OPENCODE_API_KEY)
        .or_else(|| env_override(spec, ENV_CLIPROXY_API_KEY));
    if base_url.is_none() && api_key.is_none() {
        return None;
    }

    let provider = env_override(spec, ENV_OPENCODE_PROVIDER).unwrap_or_else(|| "cliproxy".into());
    let package = env_override(spec, ENV_OPENCODE_PACKAGE)
        .unwrap_or_else(|| "@ai-sdk/openai-compatible".into());

    let mut settings = serde_json::Map::new();
    if let Some(base_url) = base_url {
        settings.insert("baseURL".into(), Value::String(base_url));
    }
    if let Some(api_key) = api_key {
        settings.insert("apiKey".into(), Value::String(api_key));
    }

    let mut models = serde_json::Map::new();
    if let Some(list) = env_override(spec, ENV_OPENCODE_MODELS) {
        for model in list
            .split(',')
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            models.insert(model.to_string(), json!({}));
        }
    }
    if let Some((model_provider, model_id)) = parse_model(&spec.model) {
        if model_provider == provider {
            models.insert(model_id, json!({}));
        }
    }

    let mut providers = serde_json::Map::new();
    providers.insert(
        provider,
        json!({
            "name": "CLIProxyAPI",
            "package": package,
            "settings": Value::Object(settings),
            "models": Value::Object(models),
        }),
    );
    Some(json!({ "providers": Value::Object(providers) }))
}

/// The `OPENCODE_CONFIG_CONTENT` value a session's child receives.
pub fn config_content_for(spec: &SessionSpec) -> String {
    let config = own_config_content(spec);
    if spec.foreign {
        without_project_tools(&config)
    } else {
        config
    }
}

fn own_config_content(spec: &SessionSpec) -> String {
    if let Some(explicit) = spec.env_overrides.get(ENV_OPENCODE_CONFIG) {
        if !explicit.trim().is_empty() {
            return explicit.clone();
        }
    }
    provider_config(spec)
        .map(|config| config.to_string())
        .unwrap_or_else(|| "{}".into())
}

/// Builds the prompt text and the `files` array for the prompt API.
///
/// Images become `file://` parts, which OpenCode reads and inlines on the
/// server; every other attachment degrades to a path line in the prompt so it
/// is never silently dropped (ADR-008). So does an image that does not decode:
/// OpenCode refuses the whole prompt over one.
///
/// Blocking: it decodes the images, so an async caller uses [`prompt_parts`].
pub fn build_prompt(text: &str, attachments: &[AttachmentRef]) -> (String, Vec<Value>) {
    let mut text = text.to_string();
    let mut files = Vec::new();
    for attachment in attachments {
        let media_type = attachments::media_type(attachment);
        let class = AttachmentClass::of(&media_type, &attachment.path);
        let name = attachment
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("attachment");
        // OpenCode reads a `file://` part on the server, so images ride that
        // channel when the file is local. Everything else degrades to a path
        // mention, matching the ADR-008 matrix.
        let url = (attachments::strategy(HarnessKind::Opencode, class)
            == AttachmentDelivery::FileUrl
            && attachment.path.is_file())
        .then(|| reqwest::Url::from_file_path(&attachment.path).ok())
        .flatten();
        if let Some(url) = &url
            && image_decodes(&attachment.path)
        {
            let uri = url.as_str().to_string();
            files.push(json!({
                "uri": uri,
                "source": { "type": "uri", "uri": uri },
                "name": name,
            }));
            continue;
        }
        text.push('\n');
        text.push_str(&attachments::path_line(attachment));
        if url.is_some() {
            text.push(' ');
            text.push_str(IMAGE_LEFT_OUT);
        }
    }
    (text, files)
}

/// What the agent reads beside the path of an image it was not given. rein's
/// decoder also turns down an image over its memory budget.
const IMAGE_LEFT_OUT: &str =
    "[The image itself was left out: it is damaged, or too large for rein to check.]";

/// Whether an image file holds one of the formats a model reads and decodes.
fn image_decodes(path: &Path) -> bool {
    use image::ImageFormat;
    // One decode at a time, as each may hold hundreds of megabytes.
    static DECODING: Mutex<()> = Mutex::new(());
    let _turn = lock(&DECODING);
    crate::image_decode::decode(path).is_some_and(|image| {
        matches!(
            image.format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
        )
    })
}

/// [`build_prompt`], off the async workers while it decodes images.
async fn prompt_parts(
    text: String,
    attachments: Vec<AttachmentRef>,
) -> Result<(String, Vec<Value>), HarnessError> {
    attachments::build_off_thread(HarnessKind::Opencode, attachments, move |attachments| {
        Ok(build_prompt(&text, attachments))
    })
    .await
}

/// Waits until a Stop was pressed.
async fn stop_requested(requested: &AtomicBool) {
    while !requested.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// How much a mode's rules let through, to tell a narrowing switch.
fn access(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Plan => 0,
        RuntimeMode::AutoAcceptEdits => 1,
        RuntimeMode::FullAccess => 2,
    }
}

/// Stops what runs in an OpenCode session.
async fn post_interrupt(
    http: &reqwest::Client,
    base_url: &str,
    password: &str,
    session_id: &str,
    kind: HarnessKind,
) -> Result<(), HarnessError> {
    let response = http
        .post(format!("{base_url}/api/session/{session_id}/interrupt"))
        .basic_auth("opencode", Some(password))
        .timeout(CONTROL_TIMEOUT)
        .send()
        .await
        .map_err(|error| HarnessError::Transport {
            harness: kind,
            message: format!("opencode interrupt failed: {error}"),
        })?;
    ensure_success(response, "interrupt", kind).await?;
    Ok(())
}

/// The request that cancels a form. `message` is what the agent reads as the
/// question's outcome; without one OpenCode ends the step that asked.
fn cancel_form(
    http: &reqwest::Client,
    base_url: &str,
    session: &str,
    form: &str,
    message: Option<&str>,
) -> reqwest::RequestBuilder {
    let request = http.delete(format!(
        "{base_url}/api/session/{}/form/{}",
        path_segment(session),
        path_segment(form)
    ));
    match message {
        Some(message) => request.query(&[("message", message)]),
        None => request,
    }
}

/// Maps an approval decision to an OpenCode permission reply. The "reject"
/// option is a denial even when an older client sends it as an approval.
pub fn permission_decision(decision: ApprovalDecision, option_id: Option<&str>) -> &'static str {
    match decision {
        ApprovalDecision::Approve => match option_id {
            Some("always") => "always",
            Some("reject") => "reject",
            _ => "once",
        },
        ApprovalDecision::Deny | ApprovalDecision::Cancel => "reject",
    }
}

/// The MCP add payload for the rein hub, when the spec supplies an endpoint.
pub fn mcp_payload(spec: &SessionSpec) -> Option<Value> {
    let endpoint = spec
        .mcp_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())?;
    let token = spec
        .env_overrides
        .get(ENV_MCP_AUTH_TOKEN)
        .or_else(|| spec.env_overrides.get(ENV_MCP_BEARER_TOKEN))
        .map(String::as_str)
        .filter(|token| !token.is_empty());

    let mut config = json!({
        "type": "remote",
        "url": endpoint,
        "oauth": false,
    });
    if let Some(token) = token {
        config["headers"] = json!({ "Authorization": format!("Bearer {token}") });
    }
    Some(json!({ "config": config }))
}

/// Detects an `opencode` installation on this host.
pub fn detect_opencode() -> Option<HarnessInstall> {
    detect_opencode_install().install()
}

/// Like [`detect_opencode`], telling a CLI that did not answer `--version` in time
/// from one that is not there.
pub fn detect_opencode_install() -> crate::Detection {
    probe_opencode_install(crate::versions::VERSION_TIMEOUT).detection
}

/// Like [`detect_opencode_install`] with `timeout` per candidate, also naming the candidates
/// that timed out. A session start uses it with its longer budget.
pub fn probe_opencode_install(timeout: std::time::Duration) -> crate::versions::Probed {
    let candidates = candidate_dirs().into_iter().flat_map(|directory| {
        candidate_names()
            .into_iter()
            .map(move |name| directory.join(name))
    });
    crate::versions::probe_first(candidates, |path| probe_version(path, timeout))
}

/// The port in a loopback base URL such as `http://127.0.0.1:4096`.
fn port_of(base_url: &str) -> Option<u16> {
    let authority = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    let authority = authority.split('/').next().unwrap_or(authority);
    authority.rsplit_once(':')?.1.parse().ok()
}

/// A started `opencode serve` that answers on its port.
struct Launched {
    child: crate::agent_process::Child,
    pid: u32,
    base_url: String,
    password: String,
    http: reqwest::Client,
    stderr: StderrRing,
    stderr_task: tokio::task::JoinHandle<()>,
}

/// Why a server did not start.
enum LaunchError {
    /// It exited because another server held OpenCode's shared SQLite
    /// database while it booted; a fresh start usually succeeds.
    DatabaseLocked(HarnessError),
    Other(HarnessError),
}

/// Whether startup stderr names SQLite's busy lock (t3code #17922).
fn is_database_locked(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    stderr.contains("database is locked") || stderr.contains("sqlite_busy")
}

/// Starts a server, again on a fresh port when it lost the race for
/// OpenCode's database lock to another server booting at the same time
/// (several threads waking together, subagents). Anything else fails at
/// once.
async fn launch_with_retry<T, F, Fut>(mut attempt: F) -> Result<T, HarnessError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, LaunchError>>,
{
    let mut tries = 0;
    loop {
        tries += 1;
        match attempt().await {
            Ok(launched) => return Ok(launched),
            Err(LaunchError::Other(error)) => return Err(error),
            Err(LaunchError::DatabaseLocked(error)) if tries >= STARTUP_ATTEMPTS => {
                return Err(error);
            }
            Err(LaunchError::DatabaseLocked(_)) => {
                tracing::info!(
                    target: "rein_harness::opencode",
                    attempt = tries,
                    "opencode hit its database lock while starting; retrying"
                );
                let jitter = rand::random_range(0..=LOCKED_RETRY.as_millis() as u64);
                tokio::time::sleep(LOCKED_RETRY + Duration::from_millis(jitter)).await;
            }
        }
    }
}

/// Spawns one `opencode serve` and waits until it answers.
async fn launch(program: &HarnessProgram, spec: &SessionSpec) -> Result<Launched, LaunchError> {
    let kind = HarnessKind::Opencode;
    let port = reserve_port().map_err(|message| {
        LaunchError::Other(HarnessError::Spawn {
            harness: kind,
            message,
        })
    })?;
    let password = random_password();
    let base_url = format!("http://127.0.0.1:{port}");
    let stderr_ring = StderrRing::hiding(program.hidden_values());

    // An npm install is `opencode.cmd` on Windows.
    let mut command = program.command();
    command
        .arg("serve")
        .arg("--hostname")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .current_dir(&spec.workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

    for key in SCRUBBED_ENV {
        command.env_remove(key);
    }
    for (key, value) in &spec.env_overrides {
        if !REIN_ONLY_ENV.contains(&key.as_str()) {
            command.env(key, value);
        }
    }
    // The administrator's value wins over the session's own. A pin never has
    // the two below, which are rein's.
    program.apply_env(&mut command);
    command.env(SERVER_PASSWORD, &password);
    command.env(ENV_OPENCODE_CONFIG, config_content_for(spec));
    if spec.foreign {
        command.envs(NO_PROJECT_CONFIG);
    }

    let mut child =
        crate::agent_process::on_worker(kind, move || crate::agent_process::spawn(command))
            .await
            .map_err(LaunchError::Other)?
            .map_err(|error| {
                LaunchError::Other(HarnessError::Spawn {
                    harness: kind,
                    message: format!("failed to spawn {}: {error}", program.path().display()),
                })
            })?;
    let pid = child.id().ok_or_else(|| {
        LaunchError::Other(HarnessError::Spawn {
            harness: kind,
            message: "opencode exited before it reported a process id".into(),
        })
    })?;

    let Some(stderr) = child.stderr.take() else {
        signal_group(pid, GroupSignal::Kill);
        return Err(LaunchError::Other(HarnessError::Spawn {
            harness: kind,
            message: "opencode was spawned without a stderr pipe".into(),
        }));
    };
    let mut stderr_task = spawn_stderr_reader(stderr, stderr_ring.clone());

    let http = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .build()
    {
        Ok(http) => http,
        Err(error) => {
            stderr_task.abort();
            signal_group(pid, GroupSignal::Kill);
            return Err(LaunchError::Other(HarnessError::Spawn {
                harness: kind,
                message: format!("failed to build the OpenCode HTTP client: {error}"),
            }));
        }
    };

    match wait_ready(&http, &base_url, &password, &mut child, &stderr_ring).await {
        Ok(()) => Ok(Launched {
            child,
            pid,
            base_url,
            password,
            http,
            stderr: stderr_ring,
            stderr_task,
        }),
        Err(ReadyError::Exited(status)) => {
            // The pipe closes with the process: drain what it said.
            let _ = tokio::time::timeout(Duration::from_millis(500), &mut stderr_task).await;
            stderr_task.abort();
            signal_group(pid, GroupSignal::Kill);
            let stderr = stderr_ring.snapshot();
            let error = HarnessError::Spawn {
                harness: kind,
                message: format!(
                    "opencode exited during startup ({status}): {}",
                    truncate(stderr.trim(), DIAGNOSTIC_CHARS)
                ),
            };
            Err(if is_database_locked(&stderr) {
                LaunchError::DatabaseLocked(error)
            } else {
                LaunchError::Other(error)
            })
        }
        Err(ReadyError::Failed(error)) => {
            stderr_task.abort();
            signal_group(pid, GroupSignal::Kill);
            Err(LaunchError::Other(error))
        }
    }
}

/// Opens (or looks up) the session and sets it up. Answers whether the
/// instruction entry took `channel`'s block.
async fn handshake(
    http: &reqwest::Client,
    base_url: &str,
    password: &str,
    spec: &SessionSpec,
    channel: Option<&crate::StableInstructions>,
    parser: &Arc<Mutex<OpenCodeParser>>,
    events_tx: &mpsc::Sender<HarnessEvent>,
) -> Result<bool, HarnessError> {
    let kind = HarnessKind::Opencode;
    let session_id = match spec.resume_id.as_deref().filter(|id| !id.is_empty()) {
        Some(resume_id) => {
            let response = http
                .get(format!(
                    "{base_url}/api/session/{}",
                    path_segment(resume_id)
                ))
                .basic_auth("opencode", Some(password))
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|error| HarnessError::Transport {
                    harness: kind,
                    message: format!("opencode session lookup failed: {error}"),
                })?;
            // OpenCode answers 404 for a session it no longer has (deleted, or
            // made under another project or data directory). The daemon then
            // continues on a fresh session with the history (ADR-200); every
            // other failure keeps the stored session for the next try.
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(HarnessError::ResumeGone {
                    harness: kind,
                    message: format!("opencode has no session {resume_id}"),
                });
            }
            let value = ensure_success(response, "session lookup", kind).await?;
            let value: Value = value.json().await.map_err(|error| HarnessError::Protocol {
                harness: kind,
                message: format!("opencode session lookup returned invalid JSON: {error}"),
            })?;
            value["data"]["id"]
                .as_str()
                .unwrap_or(resume_id)
                .to_string()
        }
        None => {
            let response = http
                .post(format!("{base_url}/api/session"))
                .basic_auth("opencode", Some(password))
                .timeout(REQUEST_TIMEOUT)
                .json(&json!({}))
                .send()
                .await
                .map_err(|error| HarnessError::Transport {
                    harness: kind,
                    message: format!("opencode session creation failed: {error}"),
                })?;
            let value = ensure_success(response, "session creation", kind).await?;
            let value: Value = value.json().await.map_err(|error| HarnessError::Protocol {
                harness: kind,
                message: format!("opencode session creation returned invalid JSON: {error}"),
            })?;
            value["data"]["id"]
                .as_str()
                .ok_or_else(|| HarnessError::Protocol {
                    harness: kind,
                    message: "opencode did not return a session id".into(),
                })?
                .to_string()
        }
    };

    let announce = lock(parser).adopt_session(&session_id);
    if announce {
        let _ = events_tx
            .send(HarnessEvent::SessionStarted {
                session_id: session_id.clone(),
            })
            .await;
    }

    if let Some((provider, model)) = parse_model(&spec.model) {
        let response = http
            .post(format!("{base_url}/api/session/{session_id}/model"))
            .basic_auth("opencode", Some(password))
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({ "model": { "id": model, "providerID": provider } }))
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: kind,
                message: format!("opencode model selection failed: {error}"),
            })?;
        ensure_success(response, "model selection", kind).await?;
    }

    if let Some(hub) = hub::Hub::new(http, base_url, password, spec) {
        hub.open().await?;
    }

    let Some(block) = channel else {
        return Ok(false);
    };
    let applied = put_instructions(http, base_url, password, &session_id, &block.text).await;
    if applied {
        let _ = events_tx
            .send(HarnessEvent::InstructionsDelivered {
                fp: block.fp.clone(),
                via: crate::InstructionsVia::Channel,
            })
            .await;
    }
    Ok(applied)
}

/// Puts a changed block in the session's entry mid-session (WP05: "on every
/// fp change"). OpenCode records the change as superseding the previous
/// value, later in the conversation than anything before it (VT-3).
/// `Some(true)`: the entry took it; `Some(false)`: it already holds this
/// block; `None`: the PUT failed, and the entry still holds the old one.
async fn refresh_entry(
    http: &reqwest::Client,
    base_url: &str,
    password: &str,
    session_id: &str,
    entry_fp: &mut Option<String>,
    block: &crate::StableInstructions,
) -> Option<bool> {
    if entry_fp.as_deref() == Some(block.fp.as_str()) {
        return Some(false);
    }
    if !put_instructions(http, base_url, password, session_id, &block.text).await {
        return None;
    }
    *entry_fp = Some(block.fp.clone());
    Some(true)
}

/// How long the instruction entry PUT may take before the session starts
/// without it (ADR-244).
const INSTRUCTION_ENTRY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The block for the session's instruction entry: only one the daemon handed
/// over (DL-56), and only on an OpenCode whose experimental entries API was
/// checked ([`crate::instruction_channel::OPENCODE_MIN_VERSION`]).
fn instruction_channel<'a>(
    spec: &'a SessionSpec,
    version: &str,
) -> Option<&'a crate::StableInstructions> {
    spec.stable_instructions.as_ref().filter(|_| {
        crate::versions::at_least(version, crate::instruction_channel::OPENCODE_MIN_VERSION)
    })
}

/// Puts the block in the session's `rein` instruction entry (VT-3): durable
/// with the session, and OpenCode tells the model itself that a changed value
/// supersedes the previous one. Answers whether OpenCode took it; any failure
/// (a missing route, a refusal, no answer) leaves the in-message fallback and
/// never fails the session. A per-prompt `system` field is never used:
/// OpenCode drops it silently.
async fn put_instructions(
    http: &reqwest::Client,
    base_url: &str,
    password: &str,
    session_id: &str,
    block: &str,
) -> bool {
    let url = format!(
        "{base_url}/api/experimental/session/{}/instructions/entries/{}",
        path_segment(session_id),
        crate::instruction_channel::OPENCODE_ENTRY_KEY
    );
    let reply = http
        .put(url)
        .basic_auth("opencode", Some(password))
        // An experimental route with a working fallback: it never holds a
        // session start for long.
        .timeout(INSTRUCTION_ENTRY_TIMEOUT)
        .json(&json!({ "value": block }))
        .send()
        .await;
    match reply {
        Ok(response) if response.status().is_success() => true,
        Ok(response) => {
            tracing::info!(
                target: "rein_harness::opencode",
                status = %response.status(),
                "opencode did not take the instruction entry; the instructions go in the message"
            );
            false
        }
        Err(error) => {
            tracing::info!(
                target: "rein_harness::opencode",
                %error,
                "opencode instruction entry failed; the instructions go in the message"
            );
            false
        }
    }
}

/// Reads OpenCode's model catalogue for `directory` and hands the parser
/// each model's context window. A failed read leaves the windows unknown;
/// the daemon then falls back to what it learned or the proxy catalogue.
/// `id` as one URL path segment. A stored id is not ours to trust: a `/`,
/// `?`, `#` or dot segment in it would name another resource, whose 404 would
/// then read as the conversation being gone. Only letters, digits, `-`, `_`
/// and `~` stay as they are; every other byte, the dot included, is
/// percent-encoded.
fn path_segment(id: &str) -> String {
    let mut encoded = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

async fn read_model_windows(
    http: reqwest::Client,
    base_url: String,
    password: String,
    directory: String,
    parser: Arc<Mutex<OpenCodeParser>>,
) {
    let reply = http
        .get(format!("{base_url}/api/model"))
        .query(&[("location[directory]", directory.as_str())])
        .basic_auth("opencode", Some(password.as_str()))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await;
    let Ok(reply) = reply else { return };
    if !reply.status().is_success() {
        return;
    }
    let Ok(value) = reply.json::<Value>().await else {
        return;
    };
    let windows = protocol::model_windows(&value);
    if !windows.is_empty() {
        lock(&parser).set_model_windows(windows);
    }
}

enum ReadyError {
    /// The server exited before it answered.
    Exited(std::process::ExitStatus),
    Failed(HarnessError),
}

async fn wait_ready(
    http: &reqwest::Client,
    base_url: &str,
    password: &str,
    child: &mut tokio::process::Child,
    stderr: &StderrRing,
) -> Result<(), ReadyError> {
    let kind = HarnessKind::Opencode;
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().map_err(|error| {
            ReadyError::Failed(HarnessError::Spawn {
                harness: kind,
                message: format!("failed to inspect the opencode process: {error}"),
            })
        })? {
            return Err(ReadyError::Exited(status));
        }

        match http
            .get(format!("{base_url}/api/info"))
            .basic_auth("opencode", Some(password))
            .timeout(Duration::from_secs(1))
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(response) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
                return Err(ReadyError::Failed(HarnessError::Protocol {
                    harness: kind,
                    message: "opencode rejected the generated server password".into(),
                }));
            }
            _ => {}
        }

        if tokio::time::Instant::now() >= deadline {
            return Err(ReadyError::Failed(HarnessError::Spawn {
                harness: kind,
                message: format!(
                    "opencode did not become ready within {}s: {}",
                    READY_TIMEOUT.as_secs(),
                    truncate(stderr.snapshot().trim(), DIAGNOSTIC_CHARS)
                ),
            }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A control POST (an approval reply) that failed in transit. A connection
/// that never opened cannot have delivered it ([`HarnessError::NotSent`]);
/// any later failure, such as a response that never came, leaves it unclear
/// whether OpenCode took it ([`HarnessError::Transport`], which the daemon
/// reports as "may not have reached", ADR-210).
fn control_send_error(kind: HarnessKind, operation: &str, error: &reqwest::Error) -> HarnessError {
    if error.is_connect() {
        HarnessError::NotSent {
            harness: kind,
            message: format!("opencode {operation} was not sent: {error}"),
        }
    } else {
        HarnessError::Transport {
            harness: kind,
            message: format!("opencode {operation} may not have reached opencode: {error}"),
        }
    }
}

/// A prompt POST that failed in transit. A connection that never opened
/// cannot have delivered the prompt, so the daemon may put it back; any
/// later failure (a timeout, a reset after the body was written) leaves the
/// delivery unclear.
fn prompt_send_error(kind: HarnessKind, error: &reqwest::Error) -> HarnessError {
    if error.is_connect() {
        HarnessError::NotSent {
            harness: kind,
            message: format!("opencode prompt was not sent: {error}"),
        }
    } else {
        HarnessError::Transport {
            harness: kind,
            message: format!("opencode prompt failed: {error}"),
        }
    }
}

async fn ensure_success(
    response: reqwest::Response,
    operation: &str,
    kind: HarnessKind,
) -> Result<reqwest::Response, HarnessError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(HarnessError::Protocol {
        harness: kind,
        message: format!(
            "opencode {operation} failed ({status}): {}",
            truncate(body.trim(), DIAGNOSTIC_CHARS)
        ),
    })
}

fn spawn_stderr_reader(
    stderr: tokio::process::ChildStderr,
    ring: StderrRing,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = crate::worker_lines::Lines::stderr(stderr);
        while let Ok(Some(line)) = lines.next_line().await {
            ring.push(&line);
        }
    })
}

/// Decodes streamed bytes without turning a split UTF-8 sequence into U+FFFD.
///
/// Chunks end at arbitrary byte boundaries; an incomplete trailing sequence is
/// carried into the next chunk, while genuinely invalid bytes decode lossily.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        // Only the incomplete suffix of the previous chunk is carried over, so
        // walking a chunk of invalid bytes never shifts the whole buffer.
        self.pending.extend_from_slice(bytes);
        let mut text = String::with_capacity(self.pending.len());
        let mut cursor = 0;
        loop {
            match std::str::from_utf8(&self.pending[cursor..]) {
                Ok(complete) => {
                    text.push_str(complete);
                    cursor = self.pending.len();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if let Ok(prefix) = std::str::from_utf8(&self.pending[cursor..cursor + valid]) {
                        text.push_str(prefix);
                    }
                    cursor += valid;
                    match error.error_len() {
                        Some(len) => {
                            text.push(char::REPLACEMENT_CHARACTER);
                            cursor += len;
                        }
                        None => break,
                    }
                }
            }
        }
        // Keep only the bytes that could start a sequence continued by the
        // next chunk.
        self.pending.drain(..cursor);
        text
    }

    /// Flushes the end of a stream: leftover partial bytes become one U+FFFD
    /// instead of being dropped silently.
    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        self.pending.clear();
        String::from(char::REPLACEMENT_CHARACTER)
    }
}

/// Turns one OpenCode event-stream chunk into complete lines.
///
/// The UTF-8 decoder and the line buffer are one step, so this is the function
/// the stream loop calls: a character split across two chunks is decoded once,
/// not two replacement characters, and a line split across chunks is joined
/// before the parser sees it. The unfinished line stays buffered for the next
/// chunk.
///
/// Only the bytes after the last search are scanned for a line end, so one
/// event of tens of megabytes read in small chunks costs linear time, not a
/// rescan of the whole buffer per chunk (t3code #46643).
#[derive(Default)]
struct SseLines {
    utf8: Utf8Stream,
    buffer: String,
    /// How much of `buffer` is already known to hold no line end.
    scanned: usize,
    /// Bytes searched for a line end so far (tests only).
    #[cfg(test)]
    searched: usize,
}

impl SseLines {
    /// Decodes a chunk and returns the lines it completed.
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let text = self.utf8.push(chunk);
        self.split(&text)
    }

    /// Finishes the stream. A truncated trailing character becomes one
    /// replacement character; an unterminated last line is not dispatched, just
    /// as it never was on a live stream.
    fn finish(&mut self) -> Vec<String> {
        let text = self.utf8.finish();
        self.split(&text)
    }

    fn split(&mut self, text: &str) -> Vec<String> {
        self.buffer.push_str(text);
        let mut lines = Vec::new();
        let mut start = 0;
        let mut from = self.scanned;
        // `\n` is one byte that never occurs inside a multi-byte character,
        // so every index found is a character boundary.
        while let Some(offset) = self.buffer.as_bytes()[from..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            #[cfg(test)]
            {
                self.searched += offset + 1;
            }
            let end = from + offset;
            lines.push(self.buffer[start..end].to_string());
            start = end + 1;
            from = start;
        }
        #[cfg(test)]
        {
            self.searched += self.buffer.len() - from;
        }
        // One drain per chunk, however many lines it completed.
        if start > 0 {
            self.buffer.drain(..start);
        }
        self.scanned = self.buffer.len();
        lines
    }

    /// Bytes held for a line that has not ended yet.
    fn pending(&self) -> usize {
        self.buffer.len()
    }
}

/// Feeds one SSE line: the session's own events to its parser, a subagent
/// session's to the subagent tracker (ADR-156). A subagent's permission or
/// question still becomes the card, naming the subagent.
fn route_line(
    parser: &Arc<Mutex<OpenCodeParser>>,
    subagents: &Arc<Mutex<subagents::OpenCodeSubagentTracker>>,
    line: &str,
) -> Vec<HarnessEvent> {
    let payload = line.trim_end_matches('\r').trim();
    let payload = payload
        .strip_prefix("data:")
        .map(str::trim_start)
        .unwrap_or(payload);
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return lock(parser).push_line(line);
    };
    if !value.is_object() {
        return lock(parser).push_line(line);
    }
    route_value(parser, subagents, &value)
}

/// [`route_line`] for an event already parsed, or one a reconcile
/// synthesised from OpenCode's history.
fn route_value(
    parser: &Arc<Mutex<OpenCodeParser>>,
    subagents: &Arc<Mutex<subagents::OpenCodeSubagentTracker>>,
    value: &Value,
) -> Vec<HarnessEvent> {
    let own = lock(parser).session_id().map(str::to_owned);
    let route = lock(subagents).route(own.as_deref(), value, chrono::Utc::now());
    match route {
        subagents::Route::Parent(views) => {
            let mut events = lock(parser).push_value(value);
            events.extend(views);
            events
        }
        subagents::Route::Child { mut events, asks } => {
            if let Some(kind) = value["type"].as_str() {
                lock(parser).note_form_ended(kind, &value["data"]);
            }
            // A question that went away with its subagent keeps no form.
            for event in &events {
                if let HarnessEvent::ApprovalWithdrawn { approval_id } = event {
                    lock(parser).note_answered(approval_id);
                }
            }
            if asks {
                let session = subagents::event_session(value).unwrap_or_default();
                for mut asked in lock(parser).push_value(value) {
                    if let HarnessEvent::ApprovalRequested {
                        approval_id,
                        native_subagent,
                        ..
                    } = &mut asked
                    {
                        let mut tracker = lock(subagents);
                        if tracker.knows(session) {
                            *native_subagent = Some(session.to_owned());
                            events.extend(tracker.note_asked(session, approval_id));
                        }
                    }
                    events.push(asked);
                }
            }
            events
        }
    }
}

fn spawn_supervisor(
    mut child: crate::agent_process::Child,
    shutting_down: Arc<AtomicBool>,
    events_tx: mpsc::Sender<HarnessEvent>,
    parser: Arc<Mutex<OpenCodeParser>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let status = child.wait().await;
        if !shutting_down.load(Ordering::SeqCst) {
            shutting_down.store(true, Ordering::SeqCst);
            let message = match status {
                Ok(status) => format!("opencode server exited unexpectedly ({status})"),
                Err(error) => format!("failed waiting for opencode server: {error}"),
            };
            report_exit(&parser, &events_tx, message).await;
        }
    })
}

/// There will be no full block to repair a gap. Publish the words we
/// received before the error that ends the daemon's event pump.
async fn report_exit(
    parser: &Mutex<OpenCodeParser>,
    events_tx: &mpsc::Sender<HarnessEvent>,
    message: String,
) {
    let tails = {
        let mut parser = lock(parser);
        [parser.flush_resumed_text(), parser.flush_unplaced()]
    };
    for tail in tails.into_iter().flatten() {
        let _ = events_tx.send(tail).await;
    }
    let _ = events_tx
        .send(HarnessEvent::Error {
            message,
            retryable: false,
        })
        .await;
}

fn env_override(spec: &SessionSpec, key: &str) -> Option<String> {
    spec.env_overrides
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn reserve_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("failed to reserve a loopback port: {error}"))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("failed to read the reserved loopback port: {error}"))
}

fn random_password() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn candidate_dirs() -> Vec<PathBuf> {
    crate::versions::install_search_dirs(
        HarnessKind::Opencode,
        &[
            ".local/bin",
            ".opencode/bin",
            ".bun/bin",
            ".npm-global/bin",
            "bin",
        ],
    )
}

fn candidate_names() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["opencode.exe", "opencode.cmd", "opencode.bat", "opencode"]
    } else {
        vec!["opencode"]
    }
}

fn probe_version(
    path: &Path,
    timeout: std::time::Duration,
) -> Result<Option<String>, crate::versions::VersionError> {
    version_from(cli_command(path), timeout)
}

/// The version `command` reports when asked with `--version`.
fn version_from(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> Result<Option<String>, crate::versions::VersionError> {
    command.arg("--version");
    let output = crate::versions::run_version(command, timeout)?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_version(&stdout).or_else(|| parse_version(&String::from_utf8_lossy(&output.stderr))))
}

fn cli_command(path: &Path) -> std::process::Command {
    #[cfg(windows)]
    {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(extension.as_deref(), Some("cmd" | "bat")) {
            let mut command = std::process::Command::new("cmd");
            command.arg("/C").arg(path);
            return command;
        }
    }
    std::process::Command::new(path)
}

/// Extracts `2.2.7` from `opencode v2.2.7`.
pub fn parse_version(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?.trim();
    for token in line.split_whitespace() {
        let token = token.trim_start_matches('v');
        if !token.starts_with(|character: char| character.is_ascii_digit()) {
            continue;
        }
        let version: String = token
            .chars()
            .take_while(|character| {
                character.is_ascii_digit() || *character == '.' || *character == '-'
            })
            .collect();
        let version = version.trim_end_matches(['.', '-']);
        if !version.is_empty() {
            return Some(version.to_string());
        }
    }
    None
}

/// Parses a dotted version into comparable parts.
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let patch = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Some((major, minor, patch))
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    /// A stored id is looked up as one path segment, whatever it holds.
    #[test]
    fn a_resume_id_is_one_path_segment() {
        assert_eq!(super::path_segment("ses_01J-abc~"), "ses_01J-abc~");
        assert_eq!(super::path_segment("../x?y#z"), "%2E%2E%2Fx%3Fy%23z");
        assert_eq!(super::path_segment(".."), "%2E%2E");
        assert_eq!(super::path_segment("é"), "%C3%A9");
    }

    use std::collections::BTreeMap;

    use rein_protocol::AttachmentId;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::permissions::tests::agent_rules;
    use super::*;

    /// A stranger's code (ADR-266): the server reads no config of the project,
    /// for a new and a resumed session alike.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_strangers_project_configures_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("env");
        let program = dir.path().join("opencode");
        let script = format!("#!/bin/sh\nenv > '{}'\nexit 1\n", log.display());
        crate::test_scripts::write_script(&program, &script);
        let program = HarnessProgram::new(program);
        for foreign in [false, true] {
            for resume in [None, Some("ses_1")] {
                let mut spec = spec();
                spec.workspace = dir.path().to_path_buf();
                spec.resume_id = resume.map(str::to_owned);
                spec.foreign = foreign;
                assert!(launch(&program, &spec).await.is_err(), "it only logs");
                let env = std::fs::read_to_string(&log).expect("env");
                for (name, value) in NO_PROJECT_CONFIG {
                    let set = env.lines().any(|line| line == format!("{name}={value}"));
                    assert_eq!(set, foreign, "{name}");
                }
            }
        }
    }

    fn spec() -> SessionSpec {
        crate::test_spec()
    }

    #[test]
    fn the_server_port_is_read_from_its_base_url() {
        assert_eq!(port_of("http://127.0.0.1:4096"), Some(4096));
        assert_eq!(port_of("http://127.0.0.1:4096/"), Some(4096));
        assert_eq!(port_of("http://[::1]:5000/api"), Some(5000));
        assert_eq!(port_of("http://127.0.0.1"), None);
    }

    #[test]
    fn parses_provider_model_selections() {
        assert_eq!(
            parse_model("cliproxy/deepseek-v4.1-flash"),
            Some(("cliproxy".into(), "deepseek-v4.1-flash".into()))
        );
        assert_eq!(
            parse_model("synthetic/hf:deepseek-ai/DeepSeek-V4.1-Flash"),
            Some((
                "synthetic".into(),
                "hf:deepseek-ai/DeepSeek-V4.1-Flash".into()
            ))
        );
        assert_eq!(parse_model("default"), None);
        assert_eq!(parse_model("deepseek-v4.1-flash"), None);
        assert_eq!(parse_model(""), None);
    }

    #[test]
    fn a_default_model_is_refused_in_words_that_match_the_parser() {
        let message = unsupported_model("default");
        assert!(
            message.contains("server's default") && message.contains("session start"),
            "the reason explains what the sentinel means: {message}"
        );
        assert!(
            !message.contains("OpenCode models are"),
            "the sentinel is not a malformed provider/model: {message}"
        );
        assert!(unsupported_model("no-slash").contains("provider/model"));
    }

    #[test]
    fn generated_config_declares_the_custom_provider() {
        let mut spec = spec();
        spec.model = "cpa/gpt-5.1".into();
        spec.env_overrides.insert(
            ENV_OPENCODE_BASE_URL.into(),
            "http://127.0.0.1:8317/v1".into(),
        );
        spec.env_overrides
            .insert(ENV_OPENCODE_API_KEY.into(), "secret".into());
        spec.env_overrides
            .insert(ENV_OPENCODE_PROVIDER.into(), "cpa".into());

        let config = provider_config(&spec).expect("config");
        assert_eq!(
            config["providers"]["cpa"]["settings"]["baseURL"],
            "http://127.0.0.1:8317/v1"
        );
        assert_eq!(config["providers"]["cpa"]["settings"]["apiKey"], "secret");
        assert_eq!(config["providers"]["cpa"]["models"]["gpt-5.1"], json!({}));
        assert!(config_content_for(&spec).contains("\"cpa\""));
    }

    /// A stranger's code (ADR-266): no tool of the person's starts a program
    /// that the project brings, whatever else is configured.
    #[test]
    fn a_strangers_project_brings_no_formatter_or_language_server() {
        let explicit = r#"{"model":"a/b","formatter":true,"plugins":["mine"]}"#;
        for (given, kept) in [
            (None, json!({})),
            (Some(explicit), json!({ "model": "a/b" })),
            (Some("{ // not JSON\n}"), json!({})),
        ] {
            let mut spec = spec();
            if let Some(given) = given {
                let key = ENV_OPENCODE_CONFIG.to_owned();
                spec.env_overrides.insert(key, given.into());
            }
            spec.foreign = true;
            let config: Value = serde_json::from_str(&config_content_for(&spec)).expect("JSON");
            assert_eq!(config["formatter"], json!(false));
            assert_eq!(config["lsp"], json!(false));
            let plugins = config["plugins"].as_array().expect("plugins");
            assert_eq!(plugins.last(), Some(&json!("-opencode.config.formatter")));
            assert_eq!(plugins.len(), usize::from(kept != json!({})) + 1);
            assert_eq!(config.get("model"), kept.get("model"));
        }
    }

    #[test]
    fn an_explicit_config_content_wins() {
        let mut spec = spec();
        spec.env_overrides.insert(
            ENV_OPENCODE_CONFIG.into(),
            "{\"model\":\"cliproxy/x\"}".into(),
        );
        assert_eq!(
            config_content_for(&spec),
            "{\"model\":\"cliproxy/x\"}".to_string()
        );
    }

    /// One HTTP request the adapter sent to the fake OpenCode server.
    struct CapturedRequest {
        method: String,
        path: String,
        authorization: Option<String>,
        body: Value,
    }

    /// Stands in for `opencode serve`: answers one request and returns it.
    async fn one_request_server() -> (String, tokio::task::JoinHandle<CapturedRequest>) {
        one_reply_server(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}")
            .await
    }

    /// [`one_request_server`] with a given raw reply; an empty one closes
    /// the connection without answering.
    async fn one_reply_server(
        reply: &'static [u8],
    ) -> (String, tokio::task::JoinHandle<CapturedRequest>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let address = listener.local_addr().expect("the bound address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept a request");
            let request = read_request(&mut socket).await;
            if !reply.is_empty() {
                socket.write_all(reply).await.expect("answer the request");
            }
            request
        });
        (format!("http://{address}"), server)
    }

    /// Reads one whole request.
    async fn read_request(socket: &mut tokio::net::TcpStream) -> CapturedRequest {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = socket.read(&mut chunk).await.expect("read the request");
            assert!(read > 0, "the request ended before its headers");
            buffer.extend_from_slice(&chunk[..read]);
            let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&buffer[..end]).to_string();
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            while buffer.len() < end + 4 + content_length {
                let read = socket.read(&mut chunk).await.expect("read the body");
                assert!(read > 0, "the request ended before its body");
                buffer.extend_from_slice(&chunk[..read]);
            }
            let mut lines = headers.lines();
            let request_line = lines.next().unwrap_or_default().to_string();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or_default().to_string();
            let path = parts.next().unwrap_or_default().to_string();
            let authorization = lines.find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.trim().to_string())
            });
            let body = String::from_utf8_lossy(&buffer[end + 4..]).to_string();
            return CapturedRequest {
                method,
                path,
                authorization,
                body: serde_json::from_str(&body).unwrap_or(Value::Null),
            };
        }
    }

    /// Answers every request with `reply(method, path)` and keeps them all.
    async fn recording_server(
        reply: impl Fn(&str, &str) -> (u16, Value) + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let address = listener.local_addr().expect("the bound address");
        let requests: Arc<Mutex<Vec<CapturedRequest>>> = Arc::default();
        let kept = requests.clone();
        let reply = Arc::new(reply);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let kept = kept.clone();
                let reply = reply.clone();
                tokio::spawn(async move {
                    let request = read_request(&mut socket).await;
                    let (status, body) = reply(&request.method, &request.path);
                    lock(&kept).push(request);
                    let body = body.to_string();
                    let head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all((head + &body).as_bytes()).await;
                });
            }
        });
        (format!("http://{address}"), requests)
    }

    /// A live session pointed at a fake server, already on a session id.
    fn test_session(base_url: String) -> OpenCodeSession {
        let parser = Arc::new(Mutex::new(OpenCodeParser::new()));
        assert!(lock(&parser).adopt_session("ses_test"));
        let (rules, _, _) = open_rules(&base_url, RuntimeMode::ApprovalRequired);
        OpenCodeSession {
            native_steer: true,
            completion: None,
            kind: HarnessKind::Opencode,
            http: reqwest::Client::new(),
            base_url,
            password: "test-password".into(),
            pid: 0,
            parser,
            subagents: Arc::default(),
            events_rx: None,
            sse_task: None,
            supervisor: None,
            stderr: StderrRing::new(),
            shutting_down: Arc::new(AtomicBool::new(false)),
            interrupt_requested: Arc::new(AtomicBool::new(false)),
            stops: Arc::default(),
            first_attachments: Vec::new(),
            first_send: true,
            closed: false,
            channel_applied: false,
            entry_fp: None,
            entry_refresh_off: false,
            rules: Arc::new(rules),
            runtime_mode: RuntimeMode::ApprovalRequired,
            hub: None,
            hub_loss_told: false,
        }
    }

    #[tokio::test]
    async fn a_server_exit_delivers_buffered_words_before_the_error() {
        let mut parser = OpenCodeParser::new();
        parser.begin_send(100);
        parser.reconnected().unwrap();
        let buffered = parser.push_value(&json!({
            "type":"session.text.delta",
            "data":{"assistantMessageID":"a","delta":"last words"}
        }));
        // The watchdog hears from a live stream even while the words wait
        // for history to fill a gap before them.
        assert_eq!(buffered, [HarnessEvent::Progress]);
        let parser = Mutex::new(parser);
        let (tx, mut rx) = mpsc::channel(2);
        report_exit(&parser, &tx, "server exited".into()).await;
        assert!(
            matches!(rx.try_recv(), Ok(HarnessEvent::TextDelta {text}) if text == "last words")
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(HarnessEvent::Error {
                retryable: false,
                ..
            })
        ));
        assert!(lock(&parser).flush_resumed_text().is_none());
    }

    fn completes(events: &[HarnessEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
    }

    /// Writes one steer and returns its inbox id. The steer returns once the
    /// POST is answered; nothing on the event stream has said anything yet.
    async fn pending_steer(session: &mut OpenCodeSession) -> String {
        let (url, server) = one_request_server().await;
        session.base_url = url;
        let written = tokio::time::timeout(
            Duration::from_secs(3),
            session.steer_tagged(
                UserInput {
                    text: "left".into(),
                    attachments: vec![],
                },
                "qm_steer",
            ),
        )
        .await
        .expect("the steer returns without waiting for its delivery")
        .unwrap();
        assert_eq!(written, crate::SteerWrite::Pending);
        let request = server.await.unwrap();
        assert_eq!(request.path, "/api/session/ses_test/prompt");
        assert_eq!(request.body["delivery"], "steer");
        request.body["id"].as_str().unwrap().to_owned()
    }

    fn receipt(accepted: bool) -> HarnessEvent {
        HarnessEvent::SteerReceipt {
            steer_id: "qm_steer".into(),
            accepted,
        }
    }

    #[tokio::test]
    async fn a_late_inbox_delivery_continues_the_turn_and_its_end_waits_for_it() {
        let mut session = test_session("http://127.0.0.1:9".into());
        let id = pending_steer(&mut session).await;
        assert!(id.starts_with("msg_"));
        // Well past any fixed wait: the steer is still pending, not unclear.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        let mut parser = lock(&session.parser);
        let held = parser.push_value(
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        assert!(!completes(&held), "the execution's end waits for the steer");
        let delivered = parser.push_value(
            &json!({"type":"session.inbox.delivered","data":{"sessionID":"ses_test","inboxID":id}}),
        );
        assert_eq!(delivered, vec![receipt(true)]);
        assert!(
            parser.turn_probe().is_some(),
            "a gap can still be reconciled"
        );
        let end = parser.push_value(
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        assert!(completes(&end), "the steer's own execution ends the turn");
    }

    #[tokio::test]
    async fn a_failed_steer_write_releases_words_even_without_a_held_end() {
        for status in [400, 503] {
            let mut session = test_session("http://127.0.0.1:9".into());
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            session.completion = Some(tx.downgrade());
            let parser = session.parser.clone();
            lock(&parser).begin_post(100, Some("original".into()));
            lock(&parser).posted();
            let (url, _) = recording_server(move |_, _| {
                let mut parser = lock(&parser);
                parser.reconnected().unwrap();
                parser.push_value(&json!({
                    "type":"session.text.delta","data":{"assistantMessageID":"a","delta":"held"}
                }));
                (status, json!({}))
            })
            .await;
            session.base_url = url;
            assert!(session.steer_tagged(prompt(), "qm_steer").await.is_err());
            assert!(
                matches!(rx.try_recv(), Ok(HarnessEvent::TextDelta { text }) if text == "held")
            );
            assert!(rx.try_recv().is_err());
            let next = lock(&session.parser).push_value(&json!({
                "type":"session.text.delta","data":{"assistantMessageID":"b","delta":"live"}
            }));
            assert!(
                matches!(next.as_slice(), [HarnessEvent::TextDelta { text }] if text == "live")
            );
        }
    }

    #[tokio::test]
    async fn a_cancelled_inbox_steer_is_declined_and_releases_the_end() {
        let mut session = test_session("http://127.0.0.1:9".into());
        let id = pending_steer(&mut session).await;
        let mut parser = lock(&session.parser);
        parser.push_value(
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        let cancelled = parser.push_value(
            &json!({"type":"session.inbox.cancelled","data":{"sessionID":"ses_test","inboxID":id}}),
        );
        assert_eq!(cancelled[0], receipt(false));
        assert!(completes(&cancelled), "the held end settles the turn");
    }

    /// OpenCode would run it as a turn of its own, which the daemon would
    /// then send a second time.
    #[tokio::test]
    async fn a_steer_after_the_turns_end_is_not_sent() {
        let mut session = test_session("http://127.0.0.1:9".into());
        lock(&session.parser).push_value(
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        let written = session
            .steer_tagged(
                UserInput {
                    text: "left".into(),
                    attachments: vec![],
                },
                "qm_steer",
            )
            .await;
        // A request would have failed as `Transport`: nothing listens there.
        assert!(
            matches!(written, Err(HarnessError::NotSent { .. })),
            "{written:?}"
        );
    }

    #[tokio::test]
    async fn a_steer_while_the_end_is_reading_history_is_not_sent() {
        let (url, requests) = recording_server(|_, _| (200, json!({}))).await;
        let mut session = test_session(url);
        {
            let mut parser = lock(&session.parser);
            parser.begin_send(100);
            let probe = parser.reconnected().unwrap();
            assert!(!parser.mark_ending("ses_child", &probe));
            assert!(!parser.turn_ended());
            assert!(parser.mark_ending("ses_test", &probe));
        }
        let written = session.steer_tagged(prompt(), "qm_steer").await;
        assert!(matches!(written, Err(HarnessError::NotSent { .. })));
        assert_eq!(asked(&requests, "/prompt"), 0);
        lock(&session.parser).begin_send(200);
        pending_steer(&mut session).await;
    }

    #[tokio::test]
    async fn an_interrupted_execution_cannot_prove_the_inbox_refused_a_steer() {
        let mut session = test_session("http://127.0.0.1:9".into());
        pending_steer(&mut session).await;
        let mut parser = lock(&session.parser);
        let stopped = parser.push_value(
            &json!({"type":"session.execution.interrupted","data":{"sessionID":"ses_test"}}),
        );
        assert!(!stopped.contains(&receipt(false)));
        assert!(completes(&stopped));
    }

    #[tokio::test]
    async fn a_steer_the_server_never_confirms_does_not_hold_the_turns_end() {
        // Nothing listens on port 9: the POST's answer is lost, which cannot
        // prove OpenCode refused the steer, so it is reported as unclear.
        let mut session = test_session("http://127.0.0.1:9".into());
        let written = tokio::time::timeout(
            Duration::from_secs(10),
            session.steer_tagged(
                UserInput {
                    text: "left".into(),
                    attachments: vec![],
                },
                "qm_steer",
            ),
        )
        .await
        .expect("the steer returns");
        assert!(
            matches!(written, Err(HarnessError::Transport { .. })),
            "{written:?}"
        );
        // No receipt may ever come, so the agent's end is not held for one.
        let end = lock(&session.parser).push_value(
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        assert!(completes(&end), "the turn settles when the agent finishes");
    }

    #[tokio::test]
    async fn a_stop_releases_the_held_end_without_claiming_the_steer_was_refused() {
        let mut session = test_session("http://127.0.0.1:9".into());
        let (tx, mut rx) = mpsc::channel(8);
        session.completion = Some(tx.downgrade());
        let id = pending_steer(&mut session).await;
        let _ = id;
        lock(&session.parser).push_value(
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        let (url, _server) = one_request_server().await;
        session.base_url = url;
        let handle = session.interrupt_handle().unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(3), handle.interrupt()).await;
        assert!(matches!(
            rx.recv().await,
            Some(HarnessEvent::TurnCompleted { .. })
        ));
    }

    /// A server that takes the connection and never answers.
    async fn silent_server() -> (String, tokio::net::TcpListener) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        (url, listener)
    }

    /// The daemon holds the session while an approval answer is out: a
    /// wedged server gives up on it after the control deadline, not 120 s.
    #[tokio::test(start_paused = true)]
    async fn a_silent_server_holds_an_approval_answer_only_briefly() {
        let (url, _listener) = silent_server().await;
        let mut session = test_session(url);
        let started = tokio::time::Instant::now();
        let answered = session
            .respond_approval("per_1", ApprovalDecision::Approve, None)
            .await;
        assert!(
            matches!(answered, Err(HarnessError::Transport { .. })),
            "{answered:?}"
        );
        assert!(
            started.elapsed() <= CONTROL_TIMEOUT + Duration::from_secs(1),
            "waited {:?}",
            started.elapsed()
        );
    }

    /// Stopping a subagent is bounded the same way.
    #[tokio::test(start_paused = true)]
    async fn a_silent_server_holds_a_subagent_stop_only_briefly() {
        let (url, _listener) = silent_server().await;
        let mut session = test_session(url);
        lock(&session.subagents).route(
            Some("ses_test"),
            &json!({"type":"session.created","data":{"sessionID":"ses_child","parentID":"ses_test"}}),
            chrono::Utc::now(),
        );
        let started = tokio::time::Instant::now();
        let stopped = session.stop_native_subagent("ses_child").await;
        assert!(
            matches!(stopped, Err(HarnessError::Transport { .. })),
            "{stopped:?}"
        );
        assert!(
            started.elapsed() <= CONTROL_TIMEOUT + Duration::from_secs(1),
            "waited {:?}",
            started.elapsed()
        );
    }

    fn withdrawn(events: &[HarnessEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Raises `id` as one of the session's own approvals.
    fn ask(session: &OpenCodeSession, id: &str) {
        let asked = route_value(
            &session.parser,
            &session.subagents,
            &json!({"type":"permission.asked","data":{"sessionID":"ses_test","id":id,
                "action":"shell","resources":["ls"]}}),
        );
        assert!(
            asked
                .iter()
                .any(|event| matches!(event, HarnessEvent::ApprovalRequested { .. })),
            "{asked:?}"
        );
    }

    fn replied(
        session_parser: &Arc<Mutex<OpenCodeParser>>,
        subagents: &Arc<Mutex<subagents::OpenCodeSubagentTracker>>,
        id: &str,
    ) -> Vec<HarnessEvent> {
        route_value(
            session_parser,
            subagents,
            &json!({"type":"permission.replied","data":{"sessionID":"ses_test","requestID":id,"reply":"once"}}),
        )
    }

    /// OpenCode takes the reply and confirms it on its event stream, but the
    /// reply's response headers never come back before the deadline. The
    /// confirmation makes it an answer that landed: no failure, no
    /// withdrawal.
    #[tokio::test]
    async fn a_reply_confirmed_live_while_its_headers_are_late_is_taken() {
        let (url, listener) = silent_server().await;
        let mut session = test_session(url);
        ask(&session, "per_1");
        let (parser, subagents) = (session.parser.clone(), session.subagents.clone());
        let answering = tokio::spawn(async move {
            let answered = session
                .respond_approval("per_1", ApprovalDecision::Approve, None)
                .await;
            (session, answered)
        });
        // The reply reached the server, which holds its headers back.
        let (mut socket, _) = listener.accept().await.expect("the reply arrives");
        let mut request = [0_u8; 1_024];
        let read = tokio::io::AsyncReadExt::read(&mut socket, &mut request)
            .await
            .expect("read the reply");
        assert!(read > 0);
        let confirmed = replied(&parser, &subagents, "per_1");
        assert!(
            withdrawn(&confirmed).is_empty(),
            "rein's own reply landed: {confirmed:?}"
        );

        let (_session, answered) = answering.await.expect("answer task");
        assert!(answered.is_ok(), "{answered:?}");
        drop(socket);
    }

    /// The reply's response is lost with no confirmation: it may or may not
    /// have reached OpenCode, which the daemon reports as unclear (ADR-210),
    /// not as a failure. When OpenCode confirms it later, the card comes down.
    #[tokio::test]
    async fn a_lost_reply_is_unclear_and_a_late_confirmation_withdraws_the_card() {
        let (url, listener) = silent_server().await;
        let mut session = test_session(url);
        ask(&session, "per_2");
        let (parser, subagents) = (session.parser.clone(), session.subagents.clone());
        let answering = tokio::spawn(async move {
            let answered = session
                .respond_approval("per_2", ApprovalDecision::Approve, None)
                .await;
            (session, answered)
        });
        let (mut socket, _) = listener.accept().await.expect("the reply arrives");
        let mut request = [0_u8; 1_024];
        let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
        // The server goes away without answering.
        drop(socket);
        let (_session, answered) = answering.await.expect("answer task");
        assert!(
            matches!(answered, Err(HarnessError::Transport { .. })),
            "{answered:?}"
        );

        let late = replied(&parser, &subagents, "per_2");
        assert_eq!(withdrawn(&late), ["per_2"]);
    }

    /// OpenCode refuses the reply because the request was answered elsewhere,
    /// and says so on its stream while the reply is out: the card comes down
    /// instead of being offered for an answer nothing waits for.
    #[tokio::test]
    async fn a_reply_refused_for_one_answered_elsewhere_withdraws_the_card() {
        let (url, listener) = silent_server().await;
        let mut session = test_session(url);
        ask(&session, "per_3");
        let (parser, subagents) = (session.parser.clone(), session.subagents.clone());
        let answering = tokio::spawn(async move {
            let answered = session
                .respond_approval("per_3", ApprovalDecision::Approve, None)
                .await;
            (session, answered)
        });
        let (mut socket, _) = listener.accept().await.expect("the reply arrives");
        let mut request = [0_u8; 1_024];
        let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
        replied(&parser, &subagents, "per_3");
        tokio::io::AsyncWriteExt::write_all(
            &mut socket,
            b"HTTP/1.1 409 Conflict\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        )
        .await
        .expect("refuse");
        let (_session, answered) = answering.await.expect("answer task");
        assert!(
            matches!(answered, Err(HarnessError::Withdrawn { .. })),
            "{answered:?}"
        );
    }

    /// A reply that never left (nothing listens) is definitely not sent.
    #[tokio::test]
    async fn a_reply_that_cannot_connect_is_not_sent() {
        let (url, listener) = silent_server().await;
        drop(listener);
        let mut session = test_session(url);
        ask(&session, "per_3");
        let answered = session
            .respond_approval("per_3", ApprovalDecision::Approve, None)
            .await;
        assert!(
            matches!(answered, Err(HarnessError::NotSent { .. })),
            "{answered:?}"
        );
    }

    fn prompt() -> UserInput {
        UserInput {
            text: "hello".into(),
            attachments: vec![],
        }
    }

    /// A Stop travels on its own connection and can reach OpenCode before the
    /// prompt it is for. It is sent once more when the prompt is in.
    #[tokio::test]
    async fn a_stop_that_overtakes_the_prompt_is_sent_again() {
        stop_during_post(false).await;
    }

    #[tokio::test]
    async fn a_stop_that_overtakes_a_steer_is_sent_again_after_acceptance() {
        stop_during_post(true).await;
    }

    async fn stop_during_post(steering: bool) {
        const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let (prompt_seen, seen) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut prompt, _) = listener.accept().await.expect("the prompt");
            let mut paths = vec![read_request(&mut prompt).await.path];
            prompt_seen.send(()).expect("the test waits");
            let (mut stop, _) = listener.accept().await.expect("the stop");
            paths.push(read_request(&mut stop).await.path);
            stop.write_all(OK).await.expect("answer the stop");
            prompt.write_all(OK).await.expect("answer the prompt");
            let (mut again, _) = listener.accept().await.expect("the stop again");
            paths.push(read_request(&mut again).await.path);
            again.write_all(OK).await.expect("answer it");
            paths
        });
        let mut session = test_session(url);
        let stop = session.interrupt_handle().expect("a handle");
        let parser = session.parser.clone();
        let send = async {
            if steering {
                session.steer_tagged(prompt(), "qm_steer").await.map(|_| ())
            } else {
                session.send(prompt()).await
            }
        };
        let (sent, ()) = tokio::join!(send, async {
            seen.await.expect("the prompt is out");
            if steering {
                // The turn ended, held for the unread steer. Stop closes
                // admission before OpenCode even acknowledges the POST.
                lock(&parser).push_value(&json!({
                    "type":"session.execution.succeeded", "data":{"sessionID":"ses_test"}
                }));
                assert!(lock(&parser).admission.holds());
            }
            stop.interrupt().await.expect("stop");
            assert!(!lock(&parser).admission.holds());
        });
        sent.expect("the prompt was taken");
        let paths = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the stop is repeated")
            .expect("server");
        assert_eq!(
            paths,
            [
                "/api/session/ses_test/prompt",
                "/api/session/ses_test/interrupt",
                "/api/session/ses_test/interrupt",
            ]
        );
    }

    /// A prompt that never reached a server cannot have been delivered, so
    /// the daemon may put it back; the turn it opened is closed again.
    #[tokio::test]
    async fn a_prompt_that_cannot_connect_is_not_sent() {
        // Nothing listens on port 9.
        let mut session = test_session("http://127.0.0.1:9".into());
        let error = session.send(prompt()).await.unwrap_err();
        assert!(matches!(error, HarnessError::NotSent { .. }), "{error:?}");
        assert!(lock(&session.parser).turn_probe().is_none());
        // Sent again, it still carries the session's start attachments.
        assert!(session.first_send);
    }

    #[tokio::test]
    async fn a_prompt_the_server_refuses_is_not_sent() {
        let (url, server) = one_reply_server(
            b"HTTP/1.1 400 Bad Request\r\ncontent-length: 12\r\nconnection: close\r\n\r\nbad request.",
        )
        .await;
        let mut session = test_session(url);
        let error = session.send(prompt()).await.unwrap_err();
        assert!(
            matches!(&error, HarnessError::NotSent { message, .. } if message.contains("400")),
            "{error:?}"
        );
        assert_eq!(server.await.unwrap().path, "/api/session/ses_test/prompt");
        assert!(
            session.first_send,
            "a put-back prompt keeps the start attachments"
        );
    }

    /// A connection lost after the prompt was written leaves the delivery
    /// unclear. The daemon fails the turn on any write error, so the turn
    /// rein opened is closed again (unless OpenCode already reported the
    /// execution starting), and the start attachments count as delivered.
    #[tokio::test]
    async fn a_prompt_lost_after_writing_is_unclear() {
        let (url, server) = one_reply_server(b"").await;
        let mut session = test_session(url);
        let error = session.send(prompt()).await.unwrap_err();
        assert!(matches!(error, HarnessError::Transport { .. }), "{error:?}");
        server.await.unwrap();
        assert!(lock(&session.parser).turn_probe().is_none());
        assert!(!session.first_send);
    }

    /// Compact now (ADR-245, VT-8): a `/compact` prompt goes to OpenCode's
    /// compact endpoint with `{}`, never to the prompt endpoint, and opens
    /// the turn its execution reports on.
    #[tokio::test]
    async fn a_compact_prompt_posts_to_the_compact_endpoint() {
        let (url, server) = one_request_server().await;
        let mut session = test_session(url);
        session
            .send(UserInput {
                text: "/compact keep the decisions".into(),
                attachments: vec![],
            })
            .await
            .unwrap();
        let request = server.await.unwrap();
        assert_eq!(request.path, "/api/session/ses_test/compact");
        assert_eq!(request.body, serde_json::json!({}));
        assert_eq!(request.method, "POST");
        assert!(lock(&session.parser).turn_probe().is_some());
        assert!(
            session.first_send,
            "the start attachments wait for a prompt"
        );
    }

    #[tokio::test]
    async fn an_accepted_prompt_opens_the_turn() {
        let (url, server) = one_request_server().await;
        let mut session = test_session(url);
        session.send(prompt()).await.unwrap();
        let request = server.await.unwrap();
        let id = request.body["id"].as_str().unwrap();
        assert!(id.starts_with("msg_"));
        let parser = lock(&session.parser);
        let probe = parser.turn_probe().unwrap();
        // Only the POST id ties this execution to us after a clock rollback.
        assert!(
            parser
                .open_history_end(
                    &[
                        json!({"type":"idle","outcome":"succeeded","time":{"created":1}}),
                        json!({"type":"user","id":id}),
                    ],
                    probe.since_ms
                )
                .is_some()
        );
        assert!(!session.first_send);
    }

    #[test]
    fn startup_lock_errors_are_recognised() {
        assert!(is_database_locked(
            "Error: SQLITE_BUSY: database is locked\n    at open"
        ));
        assert!(is_database_locked("error: Database is locked"));
        assert!(!is_database_locked(
            "Error: invalid config at opencode.json"
        ));
    }

    fn spawn_error() -> HarnessError {
        HarnessError::Spawn {
            harness: HarnessKind::Opencode,
            message: "exited".into(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_locked_startup_is_retried_on_a_fresh_start() {
        let tries = std::cell::Cell::new(0);
        let started = launch_with_retry(|| {
            tries.set(tries.get() + 1);
            let attempt = tries.get();
            async move {
                if attempt < STARTUP_ATTEMPTS {
                    Err(LaunchError::DatabaseLocked(spawn_error()))
                } else {
                    Ok(attempt)
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(started, STARTUP_ATTEMPTS);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lock_that_persists_fails_after_the_last_attempt() {
        let tries = std::cell::Cell::new(0);
        let result: Result<(), _> = launch_with_retry(|| {
            tries.set(tries.get() + 1);
            async { Err(LaunchError::DatabaseLocked(spawn_error())) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(tries.get(), STARTUP_ATTEMPTS);
    }

    #[tokio::test(start_paused = true)]
    async fn any_other_startup_failure_is_not_retried() {
        let tries = std::cell::Cell::new(0);
        let result: Result<(), _> = launch_with_retry(|| {
            tries.set(tries.get() + 1);
            async { Err(LaunchError::Other(spawn_error())) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(tries.get(), 1);
    }

    /// A real process that loses the lock race is classified from its
    /// drained stderr.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_that_exits_on_the_lock_is_classified_as_locked() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("opencode");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'Error: SQLITE_BUSY: database is locked' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = HarnessProgram::new(script);
        let mut spec = spec();
        spec.workspace = directory.path().to_path_buf();
        match launch(&program, &spec).await {
            Err(LaunchError::DatabaseLocked(error)) => {
                assert!(error.to_string().contains("database is locked"), "{error}");
            }
            Err(LaunchError::Other(error)) => panic!("not classified as locked: {error}"),
            Ok(_) => panic!("the script never serves"),
        }
    }

    /// Runs the handshake for a stored session against a server that answers
    /// the lookup with `reply`.
    async fn resume_handshake(reply: &'static [u8]) -> (Result<bool, HarnessError>, String) {
        let (base_url, server) = one_reply_server(reply).await;
        let parser = Arc::new(Mutex::new(OpenCodeParser::new()));
        let (events_tx, _events_rx) = mpsc::channel(8);
        let mut spec = spec();
        spec.resume_id = Some("ses_gone".into());
        let http = reqwest::Client::new();
        let result = handshake(
            &http,
            &base_url,
            "test-password",
            &spec,
            None,
            &parser,
            &events_tx,
        )
        .await;
        let request = server.await.expect("the fake server");
        (result, request.path)
    }

    /// A session OpenCode answers 404 for is gone: the daemon continues on a
    /// fresh session with the history (ADR-200).
    #[tokio::test]
    async fn a_session_lookup_404_means_the_conversation_is_gone() {
        let (result, path) = resume_handshake(
            b"HTTP/1.1 404 Not Found\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        )
        .await;
        assert_eq!(path, "/api/session/ses_gone");
        match result {
            Err(HarnessError::ResumeGone { message, .. }) => {
                assert!(message.contains("ses_gone"), "{message}")
            }
            other => panic!("expected ResumeGone, got {other:?}"),
        }
    }

    /// Any other failed lookup keeps the stored session: a server error or a
    /// dropped connection says nothing about the conversation.
    #[tokio::test]
    async fn a_failed_session_lookup_keeps_the_conversation() {
        let (server_error, _) = resume_handshake(
            b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        )
        .await;
        assert!(
            !matches!(server_error, Err(HarnessError::ResumeGone { .. }) | Ok(_)),
            "a 500 is an ordinary failure: {server_error:?}"
        );
        let (dropped, _) = resume_handshake(b"").await;
        assert!(
            !matches!(dropped, Err(HarnessError::ResumeGone { .. }) | Ok(_)),
            "a dropped connection is an ordinary failure: {dropped:?}"
        );
    }

    /// What OpenCode's plugin list says once the config's rules are loaded.
    fn plugins_loaded() -> Value {
        json!({ "data": [
            { "id": "opencode.agent", "state": { "status": "active" } },
            { "id": "opencode.config.agent", "state": { "status": "active" } },
        ] })
    }

    /// A default agent that is refused `rm`, and a reviewer that is refused
    /// edits as well.
    fn agents() -> Value {
        json!({ "data": [
            { "id": "build", "permissions": agent_rules(&[("shell", "rm *", "deny")]) },
            { "id": "reviewer", "permissions": agent_rules(&[
                ("shell", "rm *", "deny"),
                ("edit", "*", "deny"),
            ]) },
        ] })
    }

    /// Answers the reads of the agents' rules, everything else with nothing.
    fn answer_agents(path: &str) -> (u16, Value) {
        match path.split('?').next().unwrap_or_default() {
            "/api/plugin" => (200, plugins_loaded()),
            "/api/agent" => (200, agents()),
            _ => (200, json!({})),
        }
    }

    /// The rules written so far, by session path.
    fn written(requests: &Arc<Mutex<Vec<CapturedRequest>>>) -> Vec<(String, Vec<Value>)> {
        lock(requests)
            .iter()
            .filter(|request| request.method == "PATCH")
            .map(|request| {
                (
                    request.path.clone(),
                    request.body["permissions"].as_array().cloned().unwrap(),
                )
            })
            .collect()
    }

    fn rule(action: &str, resource: &str, effect: &str) -> Value {
        json!({ "action": action, "resource": resource, "effect": effect })
    }

    /// Rules for `ses_test`, open in `mode`, whose notices go to the receiver.
    fn open_rules(
        base_url: &str,
        mode: RuntimeMode,
    ) -> (
        permissions::SessionRules,
        mpsc::Sender<HarnessEvent>,
        mpsc::Receiver<HarnessEvent>,
    ) {
        let (tx, rx) = mpsc::channel(8);
        let rules = permissions::SessionRules::new(
            reqwest::Client::new(),
            base_url.to_owned(),
            "test-password".into(),
            "/work".into(),
            tx.downgrade(),
        )
        .opened("ses_test", mode);
        (rules, tx, rx)
    }

    #[tokio::test]
    async fn the_permission_switch_patches_the_sessions_ruleset() {
        let (base_url, requests) = recording_server(|_, path| answer_agents(path)).await;
        let mut session = test_session(base_url);
        session
            .set_runtime_mode(RuntimeMode::FullAccess)
            .await
            .expect("switch the permission mode");

        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", "opencode", "test-password"))
        );
        assert!(
            lock(&requests)
                .iter()
                .all(|request| request.authorization.as_deref() == Some(expected.as_str()))
        );
        // What asked is allowed; the person's deny still comes last.
        assert_eq!(
            written(&requests),
            [(
                "/api/session/ses_test".to_owned(),
                vec![
                    rule("read", "*.env", "allow"),
                    rule("read", "*.env.example", "allow"),
                    rule("question", "*", "allow"),
                    rule("shell", "rm *", "deny"),
                ]
            )]
        );
    }

    /// A starting server lists its built-in agents before the config's rules
    /// are in them; those would miss what the person denied.
    #[tokio::test]
    async fn an_opening_session_waits_for_the_configs_rules() {
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (base_url, requests) = recording_server(move |_, path| {
            if path.starts_with("/api/plugin") && reads.fetch_add(1, Ordering::SeqCst) < 2 {
                return (200, json!({ "data": [] }));
            }
            match path {
                "/api/session/ses_test" => (
                    200,
                    json!({ "data": { "id": "ses_test", "agent": "reviewer" } }),
                ),
                _ => answer_agents(path),
            }
        })
        .await;
        let (rules, _tx, mut rx) = open_rules(&base_url, RuntimeMode::ApprovalRequired);
        rules
            .open("ses_test", RuntimeMode::FullAccess)
            .await
            .expect("open");
        let written = written(&requests);
        assert_eq!(written.len(), 1);
        assert_eq!(
            written[0].1.last(),
            Some(&rule("edit", "*", "deny")),
            "the session's own agent decides"
        );
        assert!(rx.try_recv().is_err(), "nothing to report");
    }

    /// Rules that cannot be read never widen the access, and it is said.
    #[tokio::test]
    async fn unread_rules_leave_full_access_off_and_say_so() {
        let (base_url, requests) = recording_server(|_, path| {
            if path.starts_with("/api/agent") {
                (500, json!({}))
            } else {
                answer_agents(path)
            }
        })
        .await;
        let (rules, _tx, mut rx) = open_rules(&base_url, RuntimeMode::ApprovalRequired);
        rules
            .open("ses_test", RuntimeMode::FullAccess)
            .await
            .expect("the session still opens");
        assert_eq!(
            written(&requests),
            [("/api/session/ses_test".to_owned(), Vec::new())]
        );
        assert!(
            matches!(rx.try_recv(), Ok(HarnessEvent::Notice { message }) if message.contains("Full access is not applied")),
        );
    }

    /// A subagent copies its parent's rules, which would undo what the person
    /// denied that agent alone. What OpenCode added for it stays.
    #[tokio::test]
    async fn a_new_subagent_gets_its_own_agents_rules() {
        let (base_url, requests) = recording_server(|method, path| match (method, path) {
            ("GET", "/api/session/ses_child") => {
                let mut copied = vec![
                    rule("read", "*.env", "allow"),
                    rule("read", "*.env.example", "allow"),
                    rule("question", "*", "allow"),
                    rule("shell", "rm *", "deny"),
                ];
                copied.push(rule("agent_output", "*", "allow"));
                (
                    200,
                    json!({ "data": { "id": "ses_child", "agent": "reviewer", "permissions": copied } }),
                )
            }
            _ => answer_agents(path),
        })
        .await;
        let (rules, _tx, mut rx) = open_rules(&base_url, RuntimeMode::ApprovalRequired);
        rules
            .switch(RuntimeMode::FullAccess, Vec::new)
            .await
            .expect("switch");
        rules.adopt("ses_child".into()).await;
        let written = written(&requests);
        assert_eq!(written.len(), 2);
        assert_eq!(written[1].0, "/api/session/ses_child");
        assert_eq!(
            written[1].1[3..],
            [
                rule("shell", "rm *", "deny"),
                rule("edit", "*", "deny"),
                rule("agent_output", "*", "allow"),
            ]
        );
        assert!(rx.try_recv().is_err(), "nothing to report");
    }

    /// A deny added to the config while the thread runs holds from then on.
    #[tokio::test]
    async fn a_config_change_rewrites_the_rules() {
        let edited = Arc::new(AtomicBool::new(false));
        let now = edited.clone();
        let (base_url, requests) = recording_server(move |_, path| {
            if path.starts_with("/api/agent") && now.load(Ordering::SeqCst) {
                return (
                    200,
                    json!({ "data": [{
                        "id": "build",
                        "permissions": agent_rules(&[("webfetch", "*", "deny")]),
                    }] }),
                );
            }
            answer_agents(path)
        })
        .await;
        let (rules, _tx, _rx) = open_rules(&base_url, RuntimeMode::ApprovalRequired);
        rules
            .switch(RuntimeMode::FullAccess, Vec::new)
            .await
            .expect("switch");
        rules.refresh(Vec::new()).await;
        assert_eq!(written(&requests).len(), 1, "nothing changed");
        edited.store(true, Ordering::SeqCst);
        rules.refresh(Vec::new()).await;
        let written = written(&requests);
        assert_eq!(written.len(), 2);
        assert_eq!(written[1].1.last(), Some(&rule("webfetch", "*", "deny")));
    }

    /// The read after a config change can fail. It is tried again; when it
    /// keeps failing, nothing written before may undo a deny that rein does
    /// not know, and the person is told.
    #[tokio::test]
    async fn an_unread_config_change_never_keeps_what_was_allowed() {
        for (failures, last, notices) in [
            (1, vec![rule("webfetch", "*", "deny")], 0),
            (usize::MAX, vec![], 1),
        ] {
            let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (base_url, requests) = recording_server(move |_, path| {
                if !path.starts_with("/api/agent") {
                    return answer_agents(path);
                }
                match reads.fetch_add(1, Ordering::SeqCst) {
                    0 => (
                        200,
                        json!({ "data": [{
                            "id": "build",
                            "permissions": agent_rules(&[("webfetch", "*", "ask")]),
                        }] }),
                    ),
                    read if read <= failures => (503, json!({})),
                    _ => (
                        200,
                        json!({ "data": [{
                            "id": "build",
                            "permissions": agent_rules(&[("webfetch", "*", "deny")]),
                        }] }),
                    ),
                }
            })
            .await;
            let (rules, _tx, mut rx) = open_rules(&base_url, RuntimeMode::ApprovalRequired);
            rules
                .switch(RuntimeMode::FullAccess, Vec::new)
                .await
                .expect("switch");
            let first = written(&requests);
            assert_eq!(first[0].1.last(), Some(&rule("webfetch", "*", "allow")));

            rules.refresh(Vec::new()).await;
            let after = written(&requests);
            assert_eq!(after.len(), 2, "{failures} failed reads");
            assert_eq!(after[1].1.last(), last.last());
            let mut told = 0;
            while let Ok(event) = rx.try_recv() {
                assert!(
                    matches!(&event, HarnessEvent::Notice { message }
                        if message.contains("could not be read")),
                    "{event:?}"
                );
                told += 1;
            }
            assert_eq!(told, notices);
            // Still unreadable: said once.
            rules.refresh(Vec::new()).await;
            assert!(rx.try_recv().is_err());
        }
    }

    /// Announces `session` as a running subagent.
    fn start_child(session: &OpenCodeSession, child: &str) {
        route_value(
            &session.parser,
            &session.subagents,
            &json!({"type":"session.created","data":{"sessionID":child,"parentID":"ses_test"}}),
        );
    }

    /// The stream hears of subagents that need rules and of changed agents.
    #[test]
    fn rules_news_come_from_the_event_stream() {
        let session = test_session("http://127.0.0.1:9".into());
        start_child(&session, "ses_child");
        let news = lock(&session.subagents).take_rules_news();
        assert_eq!(news.adopt, ["ses_child"]);
        assert!(!news.agents_changed);
        for value in [
            json!({"type":"session.agent.selected","data":{"sessionID":"ses_child","agent":"plan"}}),
            json!({"type":"agent.updated","data":{}}),
        ] {
            assert!(route_value(&session.parser, &session.subagents, &value).is_empty());
        }
        let news = lock(&session.subagents).take_rules_news();
        assert_eq!(news.adopt, ["ses_child"]);
        assert!(news.agents_changed);
        assert!(lock(&session.subagents).take_rules_news().adopt.is_empty());
    }

    /// A switch reaches a running subagent too, and keeps what that subagent
    /// was denied beyond the mode.
    #[tokio::test]
    async fn the_permission_switch_reaches_a_running_subagent() {
        let (base_url, requests) = recording_server(|method, path| match (method, path) {
            ("GET", "/api/session/ses_child") => (
                200,
                json!({ "data": { "id": "ses_child", "permissions": [
                    { "action": "*", "resource": "*", "effect": "allow" },
                    { "action": "subagent", "resource": "*", "effect": "deny" },
                ] } }),
            ),
            _ => answer_agents(path),
        })
        .await;
        let mut session = test_session(base_url);
        session.runtime_mode = RuntimeMode::FullAccess;
        start_child(&session, "ses_child");
        session
            .set_runtime_mode(RuntimeMode::ApprovalRequired)
            .await
            .expect("switch the permission mode");

        let written = written(&requests);
        let [(own, rules), (child, child_rules)] = written.as_slice() else {
            panic!("two sessions are written: {written:?}");
        };
        assert_eq!(own, "/api/session/ses_test");
        assert_eq!(child, "/api/session/ses_child");
        assert_eq!(
            rules[..3],
            [
                rule("shell", "*", "ask"),
                rule("edit", "*", "ask"),
                rule("external_directory", "*", "ask"),
            ]
        );
        assert_eq!(rules.last(), Some(&rule("shell", "rm *", "deny")));
        let mut expected = rules.clone();
        expected.push(rule("subagent", "*", "deny"));
        assert_eq!(child_rules, &expected);
    }

    /// Narrowing the access fails when a running subagent keeps the wider
    /// one; widening it does not.
    #[tokio::test]
    async fn a_narrowing_that_misses_a_running_subagent_is_reported() {
        let (base_url, _requests) = recording_server(|_, path| match path {
            "/api/session/ses_child" => (500, json!({})),
            _ => answer_agents(path),
        })
        .await;
        let mut session = test_session(base_url);
        start_child(&session, "ses_child");
        session
            .set_runtime_mode(RuntimeMode::FullAccess)
            .await
            .expect("a wider mode is not held back");
        let narrowed = session.set_runtime_mode(RuntimeMode::AutoAcceptEdits).await;
        assert!(
            matches!(&narrowed, Err(HarnessError::Transport { message, .. }) if message.contains("1 running subagent")),
            "{narrowed:?}"
        );
        // Asked again, it is still a narrowing.
        assert!(
            session
                .set_runtime_mode(RuntimeMode::AutoAcceptEdits)
                .await
                .is_err()
        );
    }

    /// Raises a question with one suggestion, asked by `asker`.
    fn ask_form(session: &OpenCodeSession, asker: &str, id: &str) -> Vec<HarnessEvent> {
        route_value(
            &session.parser,
            &session.subagents,
            &json!({"type":"form.created","data":{"form":{"id":id,"sessionID":asker,"title":"Questions",
                "fields":[{"key":"q0","type":"string","title":"Color","description":"Which color?","custom":true,
                    "options":[{"value":"red-1","label":"Red"}]}]}}}),
        )
    }

    #[tokio::test]
    async fn a_question_is_answered_on_its_form() {
        let (base_url, server) = one_request_server().await;
        let mut session = test_session(base_url);
        let asked = ask_form(&session, "ses_test", "frm_1");
        assert!(
            matches!(&asked[..], [HarnessEvent::ApprovalRequested { approval_id, kind, questions, native_subagent: None, .. }]
                if approval_id == "frm_1"
                    && *kind == rein_protocol::ApprovalKind::Question
                    && questions.len() == 1),
            "{asked:?}"
        );
        session
            .respond_approval("frm_1", ApprovalDecision::Approve, Some("q1.o1"))
            .await
            .expect("answer the question");
        let request = server.await.expect("the fake server");
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/session/ses_test/form/frm_1/reply");
        assert_eq!(request.body, json!({ "answer": { "q0": "red-1" } }));
        assert!(lock(&session.parser).form("frm_1").is_none());
    }

    /// Denying a question tells the agent, so it carries on; Cancel does not,
    /// which ends the step.
    #[tokio::test]
    async fn a_denied_question_is_dismissed_with_a_message() {
        for (decision, told) in [
            (ApprovalDecision::Deny, true),
            (ApprovalDecision::Cancel, false),
        ] {
            let (base_url, server) = one_request_server().await;
            let mut session = test_session(base_url);
            ask_form(&session, "ses_test", "frm_1");
            session
                .respond_approval("frm_1", decision, None)
                .await
                .expect("dismiss the question");
            let request = server.await.expect("the fake server");
            assert_eq!(request.method, "DELETE");
            let (path, query) = request
                .path
                .split_once('?')
                .unwrap_or((request.path.as_str(), ""));
            assert_eq!(path, "/api/session/ses_test/form/frm_1");
            assert_eq!(
                query.starts_with("message=The+user+dismissed"),
                told,
                "{query}"
            );
            assert_eq!(query.is_empty(), !told, "{query}");
        }
    }

    /// A question the turn left open is refused by the daemon after the end
    /// (ADR-196): one filed under no session still is waiting and is
    /// cancelled, the turn's own went with it.
    #[tokio::test]
    async fn a_question_left_open_by_a_settled_turn_is_refused() {
        let (base_url, server) = one_request_server().await;
        let mut session = test_session(base_url);
        ask_form(&session, "ses_test", "frm_own");
        ask_form(&session, "global", "frm_any");
        route_value(
            &session.parser,
            &session.subagents,
            &json!({"type":"session.execution.succeeded","data":{"sessionID":"ses_test"}}),
        );
        let own = session
            .respond_approval("frm_own", ApprovalDecision::Deny, None)
            .await;
        assert!(
            matches!(own, Err(HarnessError::Withdrawn { .. })),
            "{own:?}"
        );
        session
            .respond_approval("frm_any", ApprovalDecision::Deny, None)
            .await
            .expect("dismiss the question");
        let request = server.await.expect("the fake server");
        assert_eq!(request.method, "DELETE");
        assert!(
            request
                .path
                .starts_with("/api/session/global/form/frm_any?message="),
            "{}",
            request.path
        );
    }

    /// A subagent's question names it and is answered on its own session; it
    /// goes away with the subagent.
    #[tokio::test]
    async fn a_subagents_question_is_answered_on_its_session() {
        let (base_url, server) = one_request_server().await;
        let mut session = test_session(base_url);
        start_child(&session, "ses_child");
        let asked = ask_form(&session, "ses_child", "frm_1");
        assert!(
            asked.iter().any(|event| matches!(
                event,
                HarnessEvent::ApprovalRequested { native_subagent: Some(child), .. } if child == "ses_child"
            )),
            "{asked:?}"
        );
        ask_form(&session, "ses_child", "frm_2");
        session
            .respond_approval("frm_1", ApprovalDecision::Approve, Some("blue"))
            .await
            .expect("answer the question");
        let request = server.await.expect("the fake server");
        assert_eq!(request.path, "/api/session/ses_child/form/frm_1/reply");
        assert_eq!(request.body, json!({ "answer": { "q0": "blue" } }));

        let stopped = route_value(
            &session.parser,
            &session.subagents,
            &json!({"type":"session.execution.interrupted","data":{"sessionID":"ses_child"}}),
        );
        assert!(withdrawn(&stopped).contains(&"frm_2".to_owned()));
        assert!(lock(&session.parser).form("frm_2").is_none());
    }

    #[tokio::test]
    async fn the_model_switch_posts_the_provider_and_model() {
        let (base_url, server) = one_request_server().await;
        let mut session = test_session(base_url);
        session
            .set_model("cliproxy/deepseek-v4.1-flash")
            .await
            .expect("switch the model");
        let request = server.await.expect("the fake server");

        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/session/ses_test/model");
        assert_eq!(
            request.body,
            json!({
                "model": {
                    "id": "deepseek-v4.1-flash",
                    "providerID": "cliproxy",
                },
            }),
            "OpenCode takes the provider and the model id, split at the first slash"
        );
    }

    #[tokio::test]
    async fn a_model_switch_keeps_a_slash_inside_the_model_id() {
        let (base_url, server) = one_request_server().await;
        let mut session = test_session(base_url);
        session
            .set_model("synthetic/hf:deepseek-ai/DeepSeek-V4.1-Flash")
            .await
            .expect("switch the model");
        let request = server.await.expect("the fake server");

        assert_eq!(request.path, "/api/session/ses_test/model");
        assert_eq!(
            request.body,
            json!({
                "model": {
                    "id": "hf:deepseek-ai/DeepSeek-V4.1-Flash",
                    "providerID": "synthetic",
                },
            })
        );
    }

    #[test]
    fn approval_options_map_to_opencode_replies() {
        assert_eq!(permission_decision(ApprovalDecision::Approve, None), "once");
        // An older app sends every option as an approval: "reject" still rejects.
        assert_eq!(
            permission_decision(ApprovalDecision::Approve, Some("reject")),
            "reject"
        );
        assert_eq!(
            permission_decision(ApprovalDecision::Approve, Some("always")),
            "always"
        );
        assert_eq!(permission_decision(ApprovalDecision::Deny, None), "reject");
        assert_eq!(
            permission_decision(ApprovalDecision::Cancel, None),
            "reject"
        );
    }

    #[test]
    fn the_mcp_payload_carries_the_bearer() {
        let mut spec = spec();
        spec.mcp_endpoint = Some("http://127.0.0.1:9100/mcp".into());
        spec.env_overrides
            .insert(ENV_MCP_AUTH_TOKEN.into(), "bearer".into());
        let payload = mcp_payload(&spec).expect("payload");
        assert_eq!(payload["config"]["type"], "remote");
        assert_eq!(payload["config"]["url"], "http://127.0.0.1:9100/mcp");
        assert_eq!(
            payload["config"]["headers"]["Authorization"],
            "Bearer bearer"
        );
    }

    fn write_png(path: &Path) {
        image::DynamicImage::new_rgb8(8, 8)
            .save_with_format(path, image::ImageFormat::Png)
            .expect("write a png");
    }

    /// A whole image and one cut short, attached to one message.
    fn whole_and_cut_images(directory: &Path) -> Vec<AttachmentRef> {
        let whole = directory.join("whole.png");
        write_png(&whole);
        let bytes = std::fs::read(&whole).expect("read");
        let cut = directory.join("cut.png");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).expect("write");
        [cut, whole]
            .into_iter()
            .map(|path| AttachmentRef {
                id: AttachmentId::from_content(path.to_string_lossy().as_bytes()),
                path,
                media_type: "image/png".into(),
            })
            .collect()
    }

    /// OpenCode refuses a whole prompt over one image it cannot decode, so
    /// the damaged one goes by path and the rest still arrives.
    #[test]
    fn a_damaged_image_goes_by_path_and_the_others_still_go() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (text, files) = build_prompt("look", &whole_and_cut_images(directory.path()));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["name"], "whole.png");
        assert!(
            text.starts_with("look\n[Attached image \"cut.png\" is saved at: "),
            "{text}"
        );
        assert!(text.ends_with(IMAGE_LEFT_OUT), "{text}");
        assert!(!text.contains("whole.png"), "{text}");
    }

    #[tokio::test]
    async fn a_steer_leaves_a_damaged_image_out_too() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (url, server) = one_request_server().await;
        let mut session = test_session(url);
        let written = session
            .steer_tagged(
                UserInput {
                    text: "look".into(),
                    attachments: whole_and_cut_images(directory.path()),
                },
                "qm_steer",
            )
            .await
            .expect("steered");
        assert_eq!(written, crate::SteerWrite::Pending);
        let body = server.await.expect("the request").body;
        assert_eq!(body["files"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["files"][0]["name"], "whole.png");
        assert!(
            body["text"]
                .as_str()
                .is_some_and(|text| text.contains("cut.png") && text.ends_with(IMAGE_LEFT_OUT)),
            "{body}"
        );
    }

    /// Reading images lets a Stop in before the steer is written; the steer
    /// must not start new work after it, whether or not an earlier Stop left
    /// its mark on the session.
    #[test]
    fn a_stop_while_a_steers_images_are_read_declines_it() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .expect("test runtime");
        for stopped_earlier in [false, true] {
            runtime.block_on(stop_during_image_read(stopped_earlier));
        }
    }

    async fn stop_during_image_read(stopped_earlier: bool) {
        let directory = tempfile::tempdir().expect("tempdir");
        let (url, requests) = recording_server(|_, _| (200, json!({}))).await;
        let mut session = test_session(url);
        session
            .interrupt_requested
            .store(stopped_earlier, Ordering::SeqCst);
        let stop = session.interrupt_handle().expect("a handle");
        let input = UserInput {
            text: "look".into(),
            attachments: whole_and_cut_images(directory.path()),
        };
        // Occupy the only blocking worker until Stop is recorded. Even
        // a tiny image cannot finish decoding in the steer's first poll.
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || wait.blocking_recv());
        let mut steer = std::pin::pin!(session.steer_tagged(input, "qm_steer"));
        assert!(futures::poll!(steer.as_mut()).is_pending());
        stop.interrupt().await.expect("the stop went out");
        release.send(()).expect("the worker was waiting");
        blocker.await.unwrap().unwrap();
        let steered = steer.await;
        assert!(
            matches!(steered, Err(HarnessError::NotSent { .. })),
            "{steered:?}"
        );
        assert_eq!(asked(&requests, "/prompt"), 0);
    }

    /// A session whose hub OpenCode lists as failed, whatever rein does.
    async fn session_without_hub() -> (
        OpenCodeSession,
        Arc<Mutex<Vec<CapturedRequest>>>,
        mpsc::Sender<HarnessEvent>,
        mpsc::Receiver<HarnessEvent>,
    ) {
        let (url, requests) = recording_server(|_, path| {
            let listed = json!({ "data": [
                { "name": "rein", "status": { "status": "failed", "error": "refused" } },
            ] });
            let body = if path.starts_with("/api/mcp") {
                listed
            } else {
                json!({})
            };
            (200, body)
        })
        .await;
        let mut session = test_session(url);
        let mut spec = spec();
        spec.mcp_endpoint = Some("http://127.0.0.1:9100/mcp".into());
        session.hub = hub::Hub::new(&session.http, &session.base_url, "test-password", &spec);
        let (events_tx, events_rx) = mpsc::channel(8);
        session.completion = Some(events_tx.downgrade());
        (session, requests, events_tx, events_rx)
    }

    fn asked(requests: &Arc<Mutex<Vec<CapturedRequest>>>, part: &str) -> usize {
        lock(requests)
            .iter()
            .filter(|request| request.path.contains(part))
            .count()
    }

    #[tokio::test]
    async fn a_stop_during_prompt_preparation_prevents_the_post() {
        let (mut session, requests, _events_tx, _events) = session_without_hub().await;
        let stop = session.interrupt_handle().expect("a handle");
        // The first poll starts the hub check before Stop overtakes it.
        let (sent, stopped) = tokio::join!(biased; session.send(prompt()), stop.interrupt());
        stopped.expect("the stop went out");
        assert!(matches!(sent, Err(HarnessError::NotSent { .. })));
        assert_eq!(asked(&requests, "/prompt"), 0);
        assert!(lock(&session.parser).turn_probe().is_none());
    }

    /// A hub that stays lost never holds a prompt back or sends it twice, and
    /// is reported once.
    #[tokio::test]
    async fn a_prompt_goes_out_once_without_the_hub_and_says_so_once() {
        let (mut session, requests, _events_tx, mut events) = session_without_hub().await;
        for sent in 1..=2 {
            session.send(prompt()).await.expect("sent");
            assert_eq!(asked(&requests, "/prompt"), sent);
            assert_eq!(asked(&requests, "/mcp/rein/connect"), sent);
            lock(&session.parser).push_value(&json!({
                "type": "session.execution.succeeded",
                "data": { "sessionID": "ses_test" },
            }));
        }
        assert!(matches!(
            events.try_recv(),
            Ok(HarnessEvent::Notice { message }) if message.contains("refused")
        ));
        assert!(events.try_recv().is_err(), "told once");
    }

    /// Connecting again would end a call a subagent has on the hub.
    #[tokio::test]
    async fn a_running_subagent_keeps_the_hubs_connection() {
        let (mut session, requests, _events_tx, _events) = session_without_hub().await;
        start_child(&session, "ses_child");
        session.send(prompt()).await.expect("sent");
        assert_eq!(asked(&requests, "/mcp"), 0);
        assert_eq!(asked(&requests, "/prompt"), 1);
    }

    #[test]
    fn images_become_file_uri_parts() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("pixel.png");
        write_png(&path);
        let attachment = AttachmentRef {
            id: AttachmentId::from_content(b"png"),
            path,
            media_type: "image/png".into(),
        };
        let (text, files) = build_prompt("read this", &[attachment]);
        assert_eq!(text, "read this");
        assert_eq!(files.len(), 1);
        assert!(
            files[0]["uri"]
                .as_str()
                .is_some_and(|uri| uri.starts_with("file://"))
        );
        assert_eq!(files[0]["name"], "pixel.png");
    }

    #[test]
    fn non_images_fall_back_to_a_path_mention() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "hello").expect("write");
        let attachment = AttachmentRef {
            id: AttachmentId::from_content(b"hello"),
            path,
            media_type: "text/plain".into(),
        };
        let path_text = attachment.path.display().to_string();
        let (text, files) = build_prompt("read this", &[attachment]);
        assert!(files.is_empty());
        assert!(text.starts_with("read this\n[Attached file \"notes.txt\" is saved at: "));
        assert!(text.contains(&path_text));
    }

    #[test]
    fn a_missing_attachment_degrades_to_path_text() {
        let attachment = AttachmentRef {
            id: AttachmentId::from_content(b"x"),
            path: PathBuf::from("/missing/does-not-exist.txt"),
            media_type: "text/plain".into(),
        };
        let (text, files) = build_prompt("read this", &[attachment]);
        assert!(files.is_empty());
        assert!(text.contains("/missing/does-not-exist.txt"));
    }

    #[test]
    fn parses_the_opencode_version_banner() {
        assert_eq!(parse_version("opencode v2.2.7").as_deref(), Some("2.2.7"));
        assert_eq!(parse_version("2.2.7\n").as_deref(), Some("2.2.7"));
        assert_eq!(parse_version("\n\n"), None);
        assert_eq!(parse_semver("2.2.7"), Some((2, 2, 7)));
        assert!(parse_semver("2.1.0") < parse_semver("2.2.6"));
    }

    #[test]
    fn the_stream_loop_decodes_a_character_split_across_chunks() {
        // Exactly the line the OpenCode event loop parses, split inside the
        // emoji between two network chunks. The loop must join it and decode it
        // once: reverting the read loop to per-chunk lossy decoding would turn
        // the emoji into two replacement characters here.
        let payload = "data: {\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"s1\",\"delta\":\"🚀日本\"}}\n";
        let bytes = payload.as_bytes();
        let split = payload.find('🚀').expect("the emoji") + 1;
        assert!(split < payload.len());
        let mut lines = SseLines::default();
        let mut parser = OpenCodeParser::new();
        let mut text = String::new();
        let mut started = false;
        for chunk in [&bytes[..split], &bytes[split..]] {
            for line in lines.push(chunk) {
                for event in parser.push_line(&line) {
                    match event {
                        HarnessEvent::TextDelta { text: delta } => text.push_str(&delta),
                        HarnessEvent::SessionStarted { .. } => started = true,
                        _ => {}
                    }
                }
            }
        }
        assert!(started, "the joined line named the session");
        assert_eq!(text, "🚀日本", "the split character arrived intact");
    }

    #[test]
    fn streamed_utf8_survives_every_split_boundary() {
        let text = "a🚀日本z";
        let bytes = text.as_bytes();
        for split in 0..=bytes.len() {
            let mut decoder = Utf8Stream::default();
            let mut decoded = decoder.push(&bytes[..split]);
            decoded.push_str(&decoder.push(&bytes[split..]));
            assert_eq!(decoded, text, "split at byte {split}");
        }
    }

    #[test]
    fn utf8_stream_stays_linear_on_a_chunk_of_invalid_bytes() {
        let mut stream = Utf8Stream::default();
        let garbage = vec![0xFFu8; 512 * 1024];
        let text = stream.push(&garbage);
        assert_eq!(text.chars().count(), garbage.len());
        assert!(text.chars().all(|ch| ch == char::REPLACEMENT_CHARACTER));
        assert_eq!(stream.finish(), "", "nothing was left incomplete");
    }

    #[test]
    fn utf8_stream_finishes_a_truncated_character() {
        let mut stream = Utf8Stream::default();
        assert_eq!(stream.push(b"ok\xE2\x82"), "ok");
        assert_eq!(stream.finish(), "\u{FFFD}");
        assert_eq!(stream.finish(), "", "finish is idempotent");
    }

    /// One 20 MB event read in 8 KB chunks is searched once, not once per
    /// chunk: the old splitter rescanned the whole buffer on every chunk
    /// (about 25 GB of searching for this line).
    #[test]
    fn a_huge_event_is_split_in_linear_time() {
        let text = "x".repeat(20 * 1024 * 1024);
        let payload = format!("data: {text}\nnext\n");
        let mut lines = SseLines::default();
        let mut out = Vec::new();
        for chunk in payload.as_bytes().chunks(8 * 1024) {
            out.extend(lines.push(chunk));
        }
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].len(), "data: ".len() + text.len());
        assert_eq!(out[1], "next");
        assert_eq!(lines.pending(), 0);
        assert!(
            lines.searched <= payload.len() * 2,
            "searched {} bytes for a {} byte stream",
            lines.searched,
            payload.len()
        );
    }

    #[test]
    fn lines_split_the_same_at_every_chunk_size() {
        let payload = "data: {\"a\":1}\n: heartbeat\n\ndata: 日本\r\npartial";
        for size in 1..payload.len() {
            let mut lines = SseLines::default();
            let mut out = Vec::new();
            for chunk in payload.as_bytes().chunks(size) {
                out.extend(lines.push(chunk));
            }
            assert_eq!(
                out,
                ["data: {\"a\":1}", ": heartbeat", "", "data: 日本\r"],
                "chunk size {size}"
            );
            assert_eq!(lines.pending(), "partial".len(), "chunk size {size}");
        }
    }

    #[test]
    fn rein_only_environment_is_consumed() {
        let mut spec = spec();
        spec.env_overrides = BTreeMap::from([
            (ENV_OPENCODE_BASE_URL.into(), "http://proxy".into()),
            (ENV_OPENCODE_API_KEY.into(), "secret".into()),
            ("OPENCODE_CONFIG".into(), "/tmp/config.json".into()),
        ]);
        let config = config_content_for(&spec);
        assert!(config.contains("http://proxy"));
        assert!(REIN_ONLY_ENV.contains(&ENV_OPENCODE_API_KEY));
        assert!(!REIN_ONLY_ENV.contains(&"OPENCODE_CONFIG"));
    }
}
