//! The Google Antigravity adapter (ADR-026).
//!
//! # Transport
//!
//! ACP is the primary surface. One long-lived child per session:
//!
//! ```text
//! agy acp --process-per-session --sandbox \
//!     [--app-data-dir <dir>] [--gemini-dir <dir>] [--cloud_code_endpoint <url>]
//! ```
//!
//! The child speaks JSON-RPC 2.0 over NDJSON on stdio and is driven through
//! [`crate::acp::AcpClient`]. The shared ACP session runtime in
//! [`crate::acp`] negotiates capabilities, opens (or loads) a session, selects
//! the account-scoped model from the list `session/new` returned, sets an
//! explicit mode, and injects the rein MCP hub over HTTP when the agent
//! advertises `mcpCapabilities.http` (otherwise over the documented
//! `mcp-remote` stdio bridge).
//!
//! # Approvals
//!
//! ACP puts the decision on the client, so [`HarnessSession::respond_approval`]
//! answers the agent's `session/request_permission` request directly. The
//! adapter never passes `--dangerously-skip-permissions`: an approval-required
//! thread stays in `default` mode and the client decides.
//!
//! # Fallback
//!
//! Only when this `agy` does not speak ACP at all (it rejects the `acp`
//! subcommand or its flags with a usage error, or answers `initialize` with
//! "method not found") does the adapter drop to the CLI's turn-shaped
//! `stream-json` mode (see [`stream`]). Every other ACP failure (a spawn
//! error, sign-in, quota, a timeout, a session the agent cannot load) is
//! returned with the agent's own words. The fallback cannot raise approvals,
//! so it runs an explicit conservative mode, reports
//! [`HarnessError::Unsupported`] if a decision is requested, and shows a
//! notice naming what is missing.
//!
//! # Detection
//!
//! [`detect_agy`] looks for `agy` on `PATH`, then where the vendor installer
//! puts it (`~/.local/bin`, `%LOCALAPPDATA%\agy\bin` on Windows), then asks it
//! for `--version`. Nothing in the daemon hard-codes a path.
//!
//! # Scope
//!
//! This module owns only what is Antigravity-specific: its spawn line, its
//! stream-json fallback, its environment overrides, and its usage-limit
//! parsing. Session/protocol mapping lives in [`crate::acp`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use rein_protocol::{HarnessKind, RuntimeMode};

use crate::acp::{
    AcpClient, AcpClientConfig, AcpSessionPolicy, HandshakeError, StartedAcpSession, map_acp_error,
};
use crate::managed_program::{HarnessProgram, ManagedProgram};
use crate::{Harness, HarnessError, HarnessInstall, HarnessSession, SessionSpec, detect_limit};

mod outcome;
mod stream;

pub use stream::AgyStreamParser;

/// Overrides the `agy` executable used by the adapter.
pub const ENV_AGY_PATH: &str = "REIN_AGY_PATH";
/// Passes `--app-data-dir` to `agy acp` (one profile per Google account).
pub const ENV_APP_DATA_DIR: &str = "REIN_AGY_APP_DATA_DIR";
/// Passes `--gemini-dir` to `agy acp`.
pub const ENV_GEMINI_DIR: &str = "REIN_AGY_GEMINI_DIR";
/// Passes `--cloud_code_endpoint` to `agy acp` for gateway deployments.
pub const ENV_CLOUD_CODE_ENDPOINT: &str = "REIN_AGY_CLOUD_CODE_ENDPOINT";
/// Overrides the execution mode (`default`, `accept-edits`, `auto`, `plan`).
pub const ENV_AGY_MODE: &str = "REIN_AGY_MODE";
/// Forces one transport: `acp`, `stream-json`, or `auto` (the default).
pub const ENV_AGY_TRANSPORT: &str = "REIN_AGY_TRANSPORT";
/// The only API-key variable Antigravity's CLI accepts.
pub const ENV_GEMINI_API_KEY: &str = "GEMINI_API_KEY";
/// Documented custom Gemini endpoint override.
pub const ENV_GOOGLE_GEMINI_BASE_URL: &str = "GOOGLE_GEMINI_BASE_URL";
/// Model id Antigravity should request.
pub const ENV_GEMINI_MODEL: &str = "GEMINI_MODEL";

/// Environment variables a nested Antigravity must not inherit.
pub(crate) const SCRUBBED_ENV: &[&str] = &[
    "AGY_SESSION_ID",
    "ANTIGRAVITY_SESSION_ID",
    "GEMINI_CLI_SESSION_ID",
];

/// Model names that mean "the agent's own default".
const DEFAULT_MODELS: &[&str] = &["default", "antigravity-default", "auto"];

/// The Google Antigravity adapter.
#[derive(Clone, Debug, Default)]
pub struct AntigravityHarness {
    install: Option<HarnessInstall>,
    /// The program an administrator pinned; nothing else is started then.
    managed: Option<Arc<ManagedProgram>>,
}

impl AntigravityHarness {
    /// Creates an adapter that discovers `agy` on this host.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an adapter bound to a known installation.
    ///
    /// Tests and the daemon's inventory use this after running [`detect_agy`]
    /// once; nothing else should hard-code a path.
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
                HarnessKind::Antigravity,
                program,
                managed_version,
            )),
            ..Self::default()
        }
    }

    /// What starts `install`.
    fn program(&self, install: &HarnessInstall) -> HarnessProgram {
        crate::managed_program::program_for(self.managed.as_ref(), install)
    }
}

/// What starting the ACP transport came to.
enum AcpStart {
    /// The session is open (boxed: it is far larger than an error).
    Started(Box<StartedAcpSession>),
    /// This `agy` does not speak ACP as rein launches it (see
    /// [`HandshakeError::Unavailable`]); the error says what it printed, and
    /// the line is agy's own usage-error line when it printed one.
    Unavailable(HarnessError, Option<String>),
}

impl AntigravityHarness {
    /// Starts the ACP transport over `client`.
    ///
    /// Every failure except "ACP is not there" is returned as is, with the
    /// agent's own words: a spawn failure, a sign-in or quota error, a timeout
    /// or a stored session the agent cannot load would fail the stream-json
    /// fallback the same way, only later and with less detail.
    async fn acp_session(
        &self,
        client: AcpClient,
        install: &HarnessInstall,
        spec: &SessionSpec,
    ) -> Result<AcpStart, HarnessError> {
        let policy = antigravity_policy();
        match crate::acp::handshake(&client, &policy).await {
            Ok(()) => {}
            Err(HandshakeError::Unavailable(error, said)) => {
                client.kill();
                return Ok(AcpStart::Unavailable(error, said));
            }
            Err(HandshakeError::Failed(error)) => {
                client.kill();
                return Err(error);
            }
        }
        match crate::acp::session_start(&client, spec, policy, &spec.workspace).await {
            Ok(mut session) => {
                session.enable_prompt_steering(&install.version);
                // agy ends a turn that died upstream with a plain `end_turn`;
                // its own conversation log says what happened (ADR-213).
                if let Some(log) = outcome::ConversationLog::locate(
                    &spec.env_overrides,
                    crate::account_limits::process_home(),
                    session.session_id(),
                ) {
                    session.watch_turn_outcome(std::sync::Arc::new(log));
                }
                Ok(AcpStart::Started(Box::new(session)))
            }
            Err(error) => {
                client.kill();
                Err(error)
            }
        }
    }
}

/// The first agy release with `agy acp` as rein launches it.
const FIRST_ACP_VERSION: (u64, u64, u64) = (1, 5, 0);

/// The notice a stream-json fallback session shows first, naming what the
/// person loses and what agy said (`said`, already cut short and redacted).
///
/// An agy older than [`FIRST_ACP_VERSION`] (or one whose version rein cannot
/// read) is told to update. A newer one that still refused the launch most
/// likely dropped or renamed a flag rein passes, and updating would not help.
fn fallback_notice(install: &HarnessInstall, spec: &SessionSpec, said: Option<&str>) -> String {
    let mode = stream_mode(spec);
    let edits = if mode == "plan" {
        " This thread asks for approvals, so it runs in plan mode and Antigravity cannot change files."
    } else {
        ""
    };
    let said = said
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| format!(" (agy said: {line})"))
        .unwrap_or_default();
    let has_acp = crate::opencode::parse_semver(&install.version)
        .is_some_and(|version| version >= FIRST_ACP_VERSION);
    let (why, fix) = if has_acp {
        (
            "rein's launch flags were rejected by agy",
            "Report this so rein can match this agy's flags.",
        )
    } else {
        (
            "this agy cannot run Antigravity's ACP mode",
            "Update agy to get them back.",
        )
    };
    format!(
        "Agy ({}): {why}{said}, so rein uses its limited stream mode: no approval requests, \
         and model or mode changes wait for the next session.{edits} {fix}",
        install.version
    )
}

/// Kills the probe's agent when the probe ends for any reason (finished,
/// failed, timed out or cancelled): the ACP transport owns background tasks,
/// so dropping its handle alone does not stop the child.
struct ProbeClient(AcpClient);

impl Drop for ProbeClient {
    fn drop(&mut self) {
        self.0.kill();
    }
}

/// Opens one throwaway ACP session to read the account's models.
///
/// Side effects, checked against `agy`: `agy acp` has no option to skip
/// persisting a session (`agy acp --help` offers none), so the probe closes
/// the session it opened with `session/close` when the agent advertises it.
/// The process is killed as soon as the probe ends.
async fn probe_models(
    program: HarnessProgram,
) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
    let dir = crate::models::probe_dir();
    let client = ProbeClient(
        AcpClient::spawn(acp_config(&program, &dir, &Default::default()))
            .map_err(|error| map_acp_error(error, HarnessKind::Antigravity))?,
    );
    let session = async {
        client.0.initialize().await?;
        client.0.new_session(&dir, &[]).await
    }
    .await
    .map_err(|error| {
        // The agent's stderr (redacted, a line or two) says why it failed.
        crate::models::with_stderr(
            map_acp_error(error, HarnessKind::Antigravity),
            &client.0.stderr_tail(),
        )
    })?;
    if client.0.capabilities().close_session {
        let _ = client.0.close_session(&session.session_id).await;
    }
    Ok(crate::models::acp_models(
        &session.models,
        session.current_model_id.as_deref(),
    ))
}

#[async_trait]
impl Harness for AntigravityHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }

    fn detect(&self) -> Option<HarnessInstall> {
        self.detect_install().install()
    }

    fn detect_install(&self) -> crate::Detection {
        match &self.managed {
            Some(managed) => managed.detect(),
            None => self
                .install
                .clone()
                .or_else(detect_agy)
                .map_or(crate::Detection::Missing, crate::Detection::Installed),
        }
    }

    fn managed_program(&self) -> Option<&HarnessProgram> {
        self.managed.as_deref().map(ManagedProgram::program)
    }

    async fn list_models(
        &self,
        install: &HarnessInstall,
    ) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
        crate::models::with_deadline(
            HarnessKind::Antigravity,
            crate::models::SLOW_PROBE_TIMEOUT,
            probe_models(self.program(install)),
        )
        .await
    }

    /// The signed-in Google account's quota (ADR-065), read from Cloud Code
    /// with the sign-in `agy` saved in the profile the adapter uses.
    async fn read_account_limits(
        &self,
        install: &HarnessInstall,
    ) -> Result<rein_protocol::AccountLimit, HarnessError> {
        use crate::account_limits::antigravity as limits;
        let lookup = |name: &str| std::env::var(name).ok();
        let Some(profile) = limits::profile_dir(lookup, crate::account_limits::process_home())
        else {
            return Err(HarnessError::Unsupported {
                harness: self.kind(),
                feature: "Antigravity limits without a home folder".into(),
            });
        };
        // A pinned key is the one agy uses.
        let api_key = self
            .program(install)
            .lookup(ENV_GEMINI_API_KEY)
            .is_some_and(|key| !key.trim().is_empty());
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| HarnessError::Transport {
                harness: self.kind(),
                message: "could not build an HTTP client".into(),
            })?;
        limits::read_antigravity(
            &profile,
            api_key,
            &http,
            &limits::Endpoints::default(),
            chrono::Utc::now(),
        )
        .await
    }

    async fn start_session(
        &self,
        spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        // Without a terminal agy runs the hooks and MCP servers in a folder's
        // `.agents` and never asks whether to trust it (reported for 1.5.20
        // and 1.5.28), and it has no switch against that (ADR-266).
        if spec.foreign {
            return Err(HarnessError::HeldCode {
                harness: self.kind(),
                agent: "Antigravity".into(),
            });
        }
        // Agy's detection does not tell a slow `--version` apart, so it has
        // no timed-out candidate to fall back to.
        let install = match &self.managed {
            Some(managed) => managed.detect_for_start().await?,
            None => {
                crate::versions::detect_for_start(self.kind(), self.install.clone(), |_timeout| {
                    crate::versions::Probed::plain(
                        detect_agy().map_or(crate::Detection::Missing, crate::Detection::Installed),
                    )
                })
                .await?
            }
        };
        let program = self.program(&install);
        if !spec.workspace.is_dir() {
            return Err(HarnessError::Spawn {
                harness: self.kind(),
                message: format!(
                    "workspace {} is not a directory on this host",
                    spec.workspace.display()
                ),
            });
        }

        let transport = transport_preference(&spec);
        let mut notice = None;
        if transport != TransportPreference::StreamJson {
            // A spawn failure is returned: stream-json runs the same binary.
            let client =
                AcpClient::spawn(acp_config(&program, &spec.workspace, &spec.env_overrides))
                    .map_err(|error| map_acp_error(error, HarnessKind::Antigravity))?;
            match self.acp_session(client, &install, &spec).await? {
                AcpStart::Started(session) => return Ok(session.into_session()),
                AcpStart::Unavailable(error, _) if transport == TransportPreference::Acp => {
                    return Err(error);
                }
                AcpStart::Unavailable(error, said) => {
                    tracing::warn!(
                        target: "rein_harness::antigravity",
                        %error,
                        "this agy has no ACP mode; falling back to stream-json"
                    );
                    notice = Some(fallback_notice(&install, &spec, said.as_deref()));
                }
            }
        }

        let mode = stream_mode(&spec);
        let mut session = stream::spawn(&program, &spec, &mode)?;
        if let Some(notice) = notice {
            session.announce_fallback(notice);
        }
        Ok(Box::new(session))
    }
}

/// The Antigravity ACP policy: its own mode override, its limit parser, and
/// the model aliases that mean "whatever agy defaults to".
fn antigravity_policy() -> AcpSessionPolicy {
    AcpSessionPolicy {
        harness: HarnessKind::Antigravity,
        label: "agy".into(),
        failure_label: "Antigravity".into(),
        permission_prompt: "Antigravity is requesting permission",
        detect_limit,
        mode_for: wanted_mode,
        missing_mode_is_error: |spec| spec.env_overrides.contains_key(ENV_AGY_MODE),
        permissions: crate::acp::AcpPermissions::Advertised,
        default_models: DEFAULT_MODELS,
        // The catalogue is the account's, not the CLI's own list.
        model_list_label: "the account offers",
        // Antigravity's own aliases are case-sensitive; `auto` is not.
        case_sensitive_default_models: true,
        // Antigravity keeps its explicit unsupported error for an agent that
        // cannot load a stored session.
        fresh_without_load: false,
        // Its `models`/`modes` objects are the complete account catalogue;
        // Antigravity advertises `configOptions` alongside them.
        config_options_first: false,
        // agy 1.5 ends a turn that died mid-way (a network drop, a 502, a
        // quota error) with a plain `end_turn` and no reply.
        empty_reply_failure: Some("Antigravity ended the turn without a reply"),
        // agy maps only its SDK's quota-exhausted stop reason to `refusal`.
        refusal_limit: Some(outcome::QUOTA_MESSAGE),
    }
}

/// Detects an `agy` installation on this host.
///
/// Candidates are the `REIN_AGY_PATH` override, `agy` on `PATH`, where the
/// vendor installer puts it (`~/.local/bin`, `%LOCALAPPDATA%\agy\bin`), and
/// the per-user bin folders. The version comes from `agy --version`; an
/// install that cannot be queried still counts as detected and reports
/// `unknown`.
pub fn detect_agy() -> Option<HarnessInstall> {
    let path = std::env::var_os(ENV_AGY_PATH)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| find_executable("agy"))?;
    let version = version_of(&path).unwrap_or_else(|| "unknown".to_string());
    Some(HarnessInstall { path, version })
}

/// `agy` on `PATH`, where Antigravity's installer puts it, or a per-user
/// bin folder; the first that is a file.
fn find_executable(name: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            name.to_owned(),
        ]
    } else {
        vec![name.to_owned()]
    };
    crate::versions::install_search_dirs(HarnessKind::Antigravity, &[".local/bin", "bin"])
        .into_iter()
        .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
        .find(|path| path.is_file())
}

fn version_of(path: &Path) -> Option<String> {
    version_from(
        crate::models::command_for(path),
        crate::versions::VERSION_TIMEOUT,
    )
    .ok()
    .flatten()
}

/// A pinned agy's version. Like [`detect_agy`], one that ran but could not say
/// is still installed; one that could not be started is not.
fn managed_version(
    command: std::process::Command,
    timeout: std::time::Duration,
) -> Result<Option<String>, crate::versions::VersionError> {
    match version_from(command, timeout) {
        Err(crate::versions::VersionError::NotStarted) => {
            Err(crate::versions::VersionError::NotStarted)
        }
        said => Ok(Some(
            said.ok().flatten().unwrap_or_else(|| "unknown".to_owned()),
        )),
    }
}

/// The first line `command` prints when asked with `--version`.
fn version_from(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> Result<Option<String>, crate::versions::VersionError> {
    command.arg("--version");
    let output = crate::versions::run_version(command, timeout)?;
    let bytes = if output.stdout.is_empty() {
        output.stderr
    } else {
        output.stdout
    };
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('v').to_string()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportPreference {
    Auto,
    Acp,
    StreamJson,
}

fn transport_preference(spec: &SessionSpec) -> TransportPreference {
    match spec
        .env_overrides
        .get(ENV_AGY_TRANSPORT)
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("acp") => TransportPreference::Acp,
        Some("stream-json" | "stream_json" | "stream") => TransportPreference::StreamJson,
        _ => TransportPreference::Auto,
    }
}

/// ACP mode for the thread's autonomy, with the explicit override in front.
fn wanted_mode(spec: &SessionSpec) -> String {
    if let Some(mode) = spec
        .env_overrides
        .get(ENV_AGY_MODE)
        .map(|mode| mode.trim())
        .filter(|mode| !mode.is_empty())
    {
        return mode.to_string();
    }
    crate::acp::default_mode(spec)
}

/// Stream-json mode for the fallback, which cannot answer approvals.
fn stream_mode(spec: &SessionSpec) -> String {
    if let Some(mode) = spec
        .env_overrides
        .get(ENV_AGY_MODE)
        .map(|mode| mode.trim())
        .filter(|mode| !mode.is_empty())
    {
        return mode.to_string();
    }
    match spec.runtime_mode {
        // No client-side approval path exists here, so the safest fallback is
        // plan mode rather than silently auto-approving actions.
        RuntimeMode::ApprovalRequired | RuntimeMode::Plan => "plan",
        RuntimeMode::AutoAcceptEdits => "accept-edits",
        RuntimeMode::FullAccess => "auto",
    }
    .to_string()
}

fn is_rein_only_env(key: &str) -> bool {
    key.starts_with("REIN_")
}

fn acp_config(
    program: &HarnessProgram,
    cwd: &Path,
    env_overrides: &std::collections::BTreeMap<String, String>,
) -> AcpClientConfig {
    let mut config = AcpClientConfig::new(program.path(), cwd)
        .args(program.args())
        .args(["acp", "--process-per-session", "--sandbox"]);
    config.hidden = program.hidden_values();
    for key in SCRUBBED_ENV {
        config = config.scrub(*key);
    }
    if let Some(dir) = env_overrides
        .get(ENV_APP_DATA_DIR)
        .filter(|dir| !dir.trim().is_empty())
    {
        config = config.arg("--app-data-dir").arg(dir.trim());
    }
    if let Some(dir) = env_overrides
        .get(ENV_GEMINI_DIR)
        .filter(|dir| !dir.trim().is_empty())
    {
        config = config.arg("--gemini-dir").arg(dir.trim());
    }
    if let Some(endpoint) = env_overrides
        .get(ENV_CLOUD_CODE_ENDPOINT)
        .filter(|endpoint| !endpoint.trim().is_empty())
    {
        config = config.arg("--cloud_code_endpoint").arg(endpoint.trim());
    }
    for (key, value) in env_overrides {
        if !is_rein_only_env(key) {
            config = config.env(key, value);
        }
    }
    // Last: the administrator's value wins over the session's own.
    for (key, value) in program.env() {
        config = config.env(key, value);
    }
    config.extra_dirs = crate::extra_dirs::read(env_overrides);
    config
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::stream::StreamExt;
    use rein_protocol::{AgentState, TurnStatus};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::{HarnessEvent, UserInput};

    fn silent_policy() -> AcpSessionPolicy {
        AcpSessionPolicy {
            detect_limit,
            ..antigravity_policy()
        }
    }

    pub(super) fn acp_pair(
        workspace: &Path,
    ) -> (
        AcpClient,
        BufReader<tokio::io::DuplexStream>,
        tokio::io::DuplexStream,
    ) {
        let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
        let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let client = AcpClient::start_for_test(
            AcpClientConfig::new("/usr/local/bin/fake-acp", workspace),
            client_read,
            client_write,
        );
        (client, BufReader::new(agent_read), agent_write)
    }

    pub(super) fn acp_spec(workspace: &Path) -> SessionSpec {
        SessionSpec {
            foreign: false,
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: workspace.to_path_buf(),
            model: "default".into(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            resume_id: None,
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: std::collections::BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: None,
            rewind: None,
        }
    }

    pub(super) async fn next_frame(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read a frame");
        serde_json::from_str(line.trim()).expect("valid json")
    }

    pub(super) async fn send_frame(writer: &mut tokio::io::DuplexStream, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).expect("encode");
        bytes.push(b'\n');
        writer.write_all(&bytes).await.expect("write");
        writer.flush().await.expect("flush");
    }

    pub(super) async fn handshake(
        reader: &mut BufReader<tokio::io::DuplexStream>,
        writer: &mut tokio::io::DuplexStream,
    ) {
        let initialize = next_frame(reader).await;
        assert_eq!(initialize["method"], "initialize");
        send_frame(
            writer,
            json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
        )
        .await;

        let new_session = next_frame(reader).await;
        assert_eq!(new_session["method"], "session/new");
        send_frame(
            writer,
            json!({"jsonrpc": "2.0", "id": new_session["id"], "result": {"sessionId": "s-1"}}),
        )
        .await;
    }

    #[test]
    fn wanted_mode_honours_the_explicit_override() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut spec = acp_spec(workspace.path());
        assert_eq!(wanted_mode(&spec), "default");
        spec.env_overrides
            .insert(ENV_AGY_MODE.to_string(), "plan".into());
        assert_eq!(wanted_mode(&spec), "plan");
    }

    #[test]
    fn stream_json_mode_never_auto_approves_approval_required() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let spec = acp_spec(workspace.path());
        assert_eq!(stream_mode(&spec), "plan");
    }

    #[test]
    fn the_antigravity_policy_parses_its_own_limits() {
        let policy = antigravity_policy();
        assert!(
            (policy.detect_limit)("rate limit reached, resets at 3:00 PM", chrono::Utc::now())
                .is_some()
        );
    }

    /// A prompt that never reaches an agent that stopped reading its stdin is a
    /// write timeout, not a quiet turn: the agent's printed reset time is still
    /// the most specific detail, so the failure is the typed limit the daemon
    /// schedules a resume from.
    #[tokio::test(start_paused = true)]
    async fn a_prompt_write_timeout_keeps_the_stderr_reset_as_a_typed_limit() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // A tiny stdin buffer that nobody drains: the prompt fills it and the
        // writer blocks mid-frame until the write deadline.
        let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
        let (mut agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let mut agent_read = BufReader::new(agent_read);
        let stderr = crate::acp::StderrRing::new();
        stderr.push("API usage limit reached; resets at 3:00 PM");
        let client = AcpClient::start_for_test_with_stderr(
            AcpClientConfig::new("/usr/local/bin/fake-acp", workspace.path()),
            client_read,
            client_write,
            stderr,
        );

        // The agent answers the handshake, then stops reading stdin while it
        // keeps the pipe open.
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let agent = tokio::spawn(async move {
            handshake(&mut agent_read, &mut agent_write).await;
            let _ = stop_rx.await;
        });

        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            silent_policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let error = session
            .send(UserInput {
                text: "x".repeat(1024 * 1024),
                attachments: Vec::new(),
            })
            .await
            .expect_err("a prompt the agent never reads must not claim to be on the wire");
        match error {
            HarnessError::RateLimited { message, limit, .. } => {
                assert!(
                    message.to_ascii_lowercase().contains("usage limit reached"),
                    "the failure keeps the agent's last words: {message}"
                );
                assert!(
                    limit.reset_at.is_some(),
                    "the stderr named a reset time: {limit:?}"
                );
            }
            other => panic!("expected the typed limit, got {other:?}"),
        }
        assert_eq!(session.agent_state(), AgentState::RateLimited);

        let _ = stop_tx.send(());
        agent.await.expect("agent");
    }

    /// A prompt that fails because the agent's stdout closed is an EOF, not a
    /// writer failure: the close the client observed travels with the error, so
    /// the daemon never blames the writer for a stdout death.
    #[tokio::test(flavor = "current_thread")]
    async fn a_prompt_that_fails_on_a_stdout_close_reports_eof() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            // The agent goes away without answering. Closing its stdout is the
            // EOF the client observes; the client's own writer is fine.
            drop(writer);
        });

        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("the prompt frame is flushed before the agent leaves");

        let mut kinds = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), events.next())
                .await
                .expect("the prompt failure is reported")
                .expect("the event stream ended before the turn completed");
            match event {
                HarnessEvent::TransportClosed { kind, .. } => kinds.push(kind),
                HarnessEvent::TurnCompleted { .. } => break,
                _ => {}
            }
        }
        assert!(
            kinds.len() >= 2,
            "both the prompt path and the bridge report this death: {kinds:?}"
        );
        assert!(
            kinds
                .iter()
                .all(|kind| *kind == crate::TransportCloseKind::Eof),
            "a stdout close is an EOF, never a writer failure: {kinds:?}"
        );
        agent.await.expect("agent");
        let _ = session.shutdown().await;
    }

    #[tokio::test]
    async fn steer_with_a_second_antigravity_prompt_ends_only_on_its_reply() {
        let workspace = tempfile::tempdir().unwrap();
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent = tokio::spawn(async move {
            let init = next_frame(&mut reader).await;
            send_frame(&mut writer,json!({"jsonrpc":"2.0","id":init["id"],"result":{"protocolVersion":1,"agentInfo":{"name":"Antigravity","version":"1.6.0"}}})).await;
            let new = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc":"2.0","id":new["id"],"result":{"sessionId":"s-1"}}),
            )
            .await;
            let first = next_frame(&mut reader).await;
            let next = next_frame(&mut reader).await;
            assert_eq!(next["method"], "session/prompt");
            for (frame, reason) in [(first, "end_turn"), (next, "max_tokens")] {
                send_frame(
                    &mut writer,
                    json!({"jsonrpc":"2.0","id":frame["id"],"result":{"stopReason":reason}}),
                )
                .await;
            }
        });
        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .unwrap()
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "first".into(),
                attachments: vec![],
            })
            .await
            .unwrap();
        session
            .steer(UserInput {
                text: "second".into(),
                attachments: vec![],
            })
            .await
            .unwrap();
        agent.await.unwrap();
        let status = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::TurnCompleted { status, .. } = event {
                    return status;
                }
            }
            panic!("no completion")
        })
        .await
        .unwrap();
        assert_eq!(status, TurnStatus::TokenLimit);
        session.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn interrupt_cancels_only_after_the_prompt_is_on_the_wire() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            let cancel = next_frame(&mut reader).await;
            assert_eq!(cancel["method"], "session/cancel");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "cancelled"}}),
            )
            .await;
        });

        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        session.interrupt().await.expect("interrupt");

        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_token_limited_turn_is_not_reported_as_completed() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "max_tokens"}}),
            )
            .await;
        });

        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");

        let status = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::TurnCompleted { status, .. } = event {
                    return status;
                }
            }
            panic!("the event stream ended before the turn completed");
        })
        .await
        .expect("timed out waiting for the turn");
        assert_eq!(status, TurnStatus::TokenLimit);

        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// Runs one prompt against an agent that answers it with `frames` (raw
    /// stdout lines, written after the prompt arrives) and then `stopReason`,
    /// and returns every event up to the turn's completion.
    async fn run_turn(text: &str, frames: Vec<String>, stop_reason: &str) -> Vec<HarnessEvent> {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let stop_reason = stop_reason.to_owned();
        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            for frame in frames {
                writer.write_all(frame.as_bytes()).await.expect("write");
                writer.write_all(b"\n").await.expect("write");
            }
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": stop_reason}}),
            )
            .await;
            // Keep stdout open until the test is done reading.
            let mut rest = String::new();
            let _ = reader.read_line(&mut rest).await;
        });
        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: text.into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = events.next().await {
                let done = matches!(event, HarnessEvent::TurnCompleted { .. });
                seen.push(event);
                if done {
                    return;
                }
            }
            panic!("the event stream ended before the turn completed: {seen:?}");
        })
        .await
        .expect("the turn completes");
        if seen.iter().any(|event| {
            matches!(
                event,
                HarnessEvent::TurnCompleted {
                    status: TurnStatus::Failed,
                    ..
                }
            )
        }) {
            assert!(session.last_turn().is_some_and(|turn| turn.is_error));
            assert_eq!(session.agent_state(), AgentState::Error);
        }
        let _ = session.shutdown().await;
        agent.abort();
        seen
    }

    pub(super) fn chunk(text: &str) -> String {
        json!({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "s-1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}
        }})
        .to_string()
    }

    pub(super) fn status_of(events: &[HarnessEvent]) -> TurnStatus {
        events
            .iter()
            .find_map(|event| match event {
                HarnessEvent::TurnCompleted { status, .. } => Some(*status),
                _ => None,
            })
            .expect("a completion")
    }

    pub(super) fn errors_of(events: &[HarnessEvent]) -> Vec<(String, bool)> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Error { message, retryable } => Some((message.clone(), *retryable)),
                _ => None,
            })
            .collect()
    }

    /// agy 1.5 ends a turn that died on a network drop or a 502 with a plain
    /// `end_turn` and nothing else. That is a retryable failure with a clear
    /// message, not a "completed" turn with an empty reply.
    #[tokio::test(flavor = "current_thread")]
    async fn an_end_turn_without_a_reply_fails_retryably() {
        let events = run_turn("fix the bug", Vec::new(), "end_turn").await;
        assert_eq!(status_of(&events), TurnStatus::Failed, "{events:?}");
        assert_eq!(
            errors_of(&events),
            vec![(
                "Antigravity ended the turn without a reply".to_owned(),
                true
            )]
        );
        let error = events
            .iter()
            .position(|event| matches!(event, HarnessEvent::Error { .. }))
            .expect("an error");
        let completed = events
            .iter()
            .position(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
            .expect("a completion");
        assert!(
            error < completed,
            "the error row lands before the turn ends"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_end_turn_with_a_reply_still_completes() {
        let events = run_turn("hello", vec![chunk("Hi there.")], "end_turn").await;
        assert_eq!(status_of(&events), TurnStatus::Completed, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_whitespace_only_reply_is_no_reply() {
        let events = run_turn("hello", vec![chunk("\n  ")], "end_turn").await;
        assert_eq!(status_of(&events), TurnStatus::Failed, "{events:?}");
    }

    /// A slash command can finish without a word; it is not a failure.
    #[tokio::test(flavor = "current_thread")]
    async fn a_silent_slash_command_completes() {
        let events = run_turn("/compact", Vec::new(), "end_turn").await;
        assert_eq!(status_of(&events), TurnStatus::Completed, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
    }

    /// A stray log line on agy's stdout is skipped: the turn that follows it
    /// completes with no failure row.
    #[tokio::test(flavor = "current_thread")]
    async fn a_stray_stdout_line_is_not_a_failure() {
        let events = run_turn(
            "hello",
            vec![
                "agy: warming up the model cache".into(),
                "{\"note\": \"not a frame\"}".into(),
                chunk("Done."),
            ],
            "end_turn",
        )
        .await;
        assert_eq!(status_of(&events), TurnStatus::Completed, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
    }

    /// Only a long unbroken run of lines that are not ACP is a failure, and it
    /// is one row that never repeats the agent's output.
    #[tokio::test(flavor = "current_thread")]
    async fn a_long_run_of_broken_output_raises_one_failure() {
        let mut frames: Vec<String> = (0..200).map(|n| format!("garbage line {n}")).collect();
        frames.push(chunk("Done."));
        let events = run_turn("hello", frames, "end_turn").await;
        let errors = errors_of(&events);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].0.starts_with("unparseable ACP output"),
            "{errors:?}"
        );
        assert!(
            !errors[0].0.contains("garbage"),
            "the line itself is never repeated"
        );
    }

    fn tool_call() -> String {
        json!({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "s-1",
            "update": {"sessionUpdate": "tool_call", "toolCallId": "t-1",
                "title": "Read README.md", "kind": "read", "status": "completed"}
        }})
        .to_string()
    }

    /// A turn that only ran a tool showed the person something: it completes.
    #[tokio::test(flavor = "current_thread")]
    async fn a_tool_call_only_turn_completes() {
        let events = run_turn("read the readme", vec![tool_call()], "end_turn").await;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ToolCall { .. })),
            "{events:?}"
        );
        assert_eq!(status_of(&events), TurnStatus::Completed, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
    }

    /// A turn whose only output was a permission request completes too.
    #[tokio::test(flavor = "current_thread")]
    async fn a_permission_only_turn_completes() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": 900, "method": "session/request_permission",
                "params": {"sessionId": "s-1",
                    "toolCall": {"toolCallId": "t-1", "title": "Edit main.rs", "kind": "edit"},
                    "options": [
                        {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                        {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
                    ]}}),
            )
            .await;
            let answer = next_frame(&mut reader).await;
            assert_eq!(answer["id"], 900, "{answer}");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
            )
            .await;
            let mut rest = String::new();
            let _ = reader.read_line(&mut rest).await;
        });
        let mut session = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "edit main.rs".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::ApprovalRequested { approval_id, .. } = &event {
                    session
                        .respond_approval(approval_id, rein_protocol::ApprovalDecision::Deny, None)
                        .await
                        .expect("answer the request");
                }
                let done = matches!(event, HarnessEvent::TurnCompleted { .. });
                seen.push(event);
                if done {
                    return;
                }
            }
            panic!("the event stream ended before the turn completed: {seen:?}");
        })
        .await
        .expect("the turn completes");
        assert_eq!(status_of(&seen), TurnStatus::Completed, "{seen:?}");
        assert!(errors_of(&seen).is_empty(), "{seen:?}");
        let _ = session.shutdown().await;
        agent.abort();
    }

    /// A limit with nothing else to show keeps its limit row and is not
    /// rewritten into "ended without a reply", whether agy wrote it as a
    /// thought or as a notification of its own.
    #[tokio::test(flavor = "current_thread")]
    async fn an_empty_turn_that_hit_a_limit_is_not_called_empty() {
        let thought = json!({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "s-1",
            "update": {"sessionUpdate": "agent_thought_chunk",
                "content": {"type": "text", "text": "rate limit reached, resets at 3:00 PM"}}
        }})
        .to_string();
        let notification = json!({"jsonrpc": "2.0", "method": "agy/status", "params": {
            "message": "rate limit reached, resets at 3:00 PM"
        }})
        .to_string();
        for frame in [thought, notification] {
            let events = run_turn("hello", vec![frame.clone()], "end_turn").await;
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, HarnessEvent::LimitHit { .. })),
                "{frame}: {events:?}"
            );
            assert_ne!(
                status_of(&events),
                TurnStatus::Failed,
                "{frame}: {events:?}"
            );
            assert!(errors_of(&events).is_empty(), "{frame}: {events:?}");
        }
    }

    /// An empty turn the person stopped stays a Stop, never "no reply".
    #[tokio::test(flavor = "current_thread")]
    async fn an_empty_turn_ended_by_stop_stays_interrupted() {
        let events = run_turn("hello", Vec::new(), "cancelled").await;
        assert_eq!(status_of(&events), TurnStatus::Interrupted, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
    }

    /// The fallback notice repeats agy's own usage line, and only tells an
    /// agy older than the first ACP release to update.
    #[test]
    fn the_fallback_notice_names_agy_words_and_the_right_fix() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let spec = acp_spec(workspace.path());
        let install = |version: &str| HarnessInstall {
            path: PathBuf::from("/usr/local/bin/agy"),
            version: version.into(),
        };
        let line = "error: unexpected argument '--sandbox' found";

        let new = fallback_notice(&install("1.5.20"), &spec, Some(line));
        assert!(new.contains("launch flags were rejected by agy"), "{new}");
        assert!(new.contains(&format!("agy said: {line}")), "{new}");
        assert!(!new.contains("Update agy"), "{new}");

        let old = fallback_notice(&install("1.4.2"), &spec, Some(line));
        assert!(old.contains("Update agy"), "{old}");
        assert!(!old.contains("launch flags"), "{old}");

        let unknown = fallback_notice(&install("unknown"), &spec, None);
        assert!(unknown.contains("Update agy"), "{unknown}");
        assert!(!unknown.contains("agy said"), "{unknown}");
    }

    /// The usage line in the notice is cut short and has its secrets removed.
    #[tokio::test(flavor = "current_thread")]
    async fn the_usage_line_is_bounded_and_redacted() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
        let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let stderr = crate::acp::StderrRing::new();
        stderr.push(&format!(
            "error: unexpected argument '--api_key=sk-abcdefghijklmnopqrstuvwxyz0123' {}",
            "x".repeat(600)
        ));
        let client = AcpClient::start_for_test_with_stderr(
            AcpClientConfig::new("/usr/local/bin/agy", workspace.path()),
            client_read,
            client_write,
            stderr,
        );
        drop(agent_write);
        let result = crate::acp::handshake(&client, &antigravity_policy()).await;
        drop(agent_read);
        let Err(HandshakeError::Unavailable(_, Some(said))) = result else {
            panic!("expected a usage error with agy's line, got {result:?}");
        };
        assert!(said.starts_with("error: unexpected argument"), "{said}");
        assert!(!said.contains("sk-abcdef"), "{said}");
        assert!(
            said.chars().count() <= 201,
            "{} chars",
            said.chars().count()
        );
    }

    /// A fake `agy` that logs each launch's first argument beside itself.
    #[cfg(unix)]
    fn fake_agy(dir: &Path, acp_branch: &str) -> HarnessInstall {
        let path = dir.join("agy");
        let calls = dir.join("calls");
        crate::test_scripts::write_script(
            &path,
            &format!(
                "#!/bin/sh\necho \"$1\" >> '{calls}'\nif [ \"$1\" = acp ]; then\n{acp_branch}\nfi\n\
                 # stream-json: wait for the prompt that never comes\ncat > /dev/null\n",
                calls = calls.display()
            ),
        );
        HarnessInstall {
            path,
            version: "1.5.20".into(),
        }
    }

    #[cfg(unix)]
    fn launches(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The launches once at least `count` fake agy processes have logged
    /// theirs. A spawned child logs its launch on its own schedule, so a
    /// test that has only seen the session open must wait for it.
    #[cfg(unix)]
    async fn launches_once(dir: &Path, count: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let seen = launches(dir);
            if seen.len() >= count || tokio::time::Instant::now() >= deadline {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A signed-out agy answers `initialize` with an error. Auto must show
    /// that error, not hide it behind a weaker stream-json session.
    #[cfg(unix)]
    #[tokio::test]
    async fn auto_returns_a_real_acp_failure_instead_of_falling_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = tempfile::tempdir().expect("workspace");
        let install = fake_agy(
            dir.path(),
            r#"read line
printf '{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"Authentication required: run agy login"}}\n'
sleep 30
exit 0"#,
        );
        let harness = AntigravityHarness::with_install(install);
        let error = match harness.start_session(acp_spec(workspace.path())).await {
            Ok(_) => panic!("a failed ACP start must not open a fallback session"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("Authentication required"),
            "the agent's own words: {error}"
        );
        assert_eq!(
            launches(dir.path()),
            vec!["acp"],
            "stream-json never launched"
        );
    }

    /// A stranger's code (ADR-266): nothing is launched, on either transport,
    /// for a new and a resumed conversation, and the person is told why.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_strangers_project_starts_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = tempfile::tempdir().expect("workspace");
        let harness = AntigravityHarness::with_install(fake_agy(dir.path(), "exit 0"));
        for transport in ["auto", "acp", "stream-json"] {
            for resume in [None, Some("c1")] {
                let mut spec = acp_spec(workspace.path());
                spec.foreign = true;
                spec.resume_id = resume.map(str::to_owned);
                let env = &mut spec.env_overrides;
                env.insert(ENV_AGY_TRANSPORT.into(), transport.into());
                let error = harness.start_session(spec).await.err().expect("refused");
                assert!(
                    matches!(&error, HarnessError::HeldCode { agent, .. } if agent == "Antigravity"),
                    "{error}"
                );
            }
        }
        assert!(launches(dir.path()).is_empty());
    }

    /// An agy without ACP still runs, on the reduced transport, and says so
    /// first: a notice, then the controls it has.
    #[cfg(unix)]
    #[tokio::test]
    async fn auto_falls_back_with_a_notice_only_when_agy_has_no_acp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = tempfile::tempdir().expect("workspace");
        let install = fake_agy(
            dir.path(),
            "echo \"error: unrecognized subcommand 'acp'\" >&2\necho 'Usage: agy [OPTIONS] [PROMPT]' >&2\nexit 2",
        );
        let harness = AntigravityHarness::with_install(install);
        let mut session = harness
            .start_session(acp_spec(workspace.path()))
            .await
            .expect("the fallback session starts");
        let mut events = session.events();
        let first = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .expect("the notice is first")
            .expect("an event");
        match first {
            HarnessEvent::Notice { message } => {
                assert!(message.contains("limited stream mode"), "{message}");
                assert!(
                    message.contains("agy said: error: unrecognized subcommand 'acp'"),
                    "agy's own words: {message}"
                );
                assert!(
                    message.contains("plan mode"),
                    "an approval thread is told: {message}"
                );
            }
            other => panic!("expected the fallback notice, got {other:?}"),
        }
        let second = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .expect("then the controls")
            .expect("an event");
        assert!(
            matches!(second, HarnessEvent::ControlsChanged),
            "{second:?}"
        );
        // The notice and controls are queued in memory when the session
        // opens, so they can arrive before the stream-json child has run its
        // first line and logged its launch. Wait for that line, not a race.
        let launched = launches_once(dir.path(), 2).await;
        assert_eq!(
            launched,
            vec!["acp", "--input-format"],
            "ACP, then stream-json"
        );
        session.shutdown().await.expect("shutdown");
    }

    /// With the transport forced to ACP, even a missing ACP is an error.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_forced_acp_transport_never_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = tempfile::tempdir().expect("workspace");
        let install = fake_agy(
            dir.path(),
            "echo \"error: unrecognized subcommand 'acp'\" >&2\nexit 2",
        );
        let mut spec = acp_spec(workspace.path());
        spec.env_overrides
            .insert(ENV_AGY_TRANSPORT.to_owned(), "acp".into());
        let error = match AntigravityHarness::with_install(install)
            .start_session(spec)
            .await
        {
            Ok(_) => panic!("a forced ACP transport must not fall back"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("unrecognized subcommand"),
            "{error}"
        );
        assert_eq!(launches(dir.path()), vec!["acp"]);
    }

    #[test]
    fn the_adapter_reports_its_kind() {
        let harness = AntigravityHarness::new();
        assert_eq!(harness.kind(), HarnessKind::Antigravity);
        // A configured ACP instance never belongs to Antigravity.
        assert!(!harness.has_instance("anything"));
    }

    #[test]
    fn antigravity_aliases_are_case_sensitive_except_auto() {
        let policy = antigravity_policy();
        assert!(policy.is_default_model("default"));
        assert!(policy.is_default_model("antigravity-default"));
        assert!(
            !policy.is_default_model("Default"),
            "Antigravity's own aliases are exact"
        );
        assert!(
            !policy.is_default_model("ANTIGRAVITY-DEFAULT"),
            "Antigravity's own aliases are exact"
        );
        assert!(policy.is_default_model("AUTO"));
        assert!(!policy.is_default_model("gemini-4-argon-medium"));
    }

    #[test]
    fn antigravity_keeps_its_own_wording() {
        let policy = antigravity_policy();
        assert_eq!(
            policy.stop_message("max_output_tokens"),
            "Antigravity stopped the turn: max_output_tokens"
        );
        assert_eq!(
            policy.permission_prompt,
            "Antigravity is requesting permission"
        );
        assert_eq!(
            policy.unknown_model(
                "gemini-1",
                &crate::acp::AcpSessionInfo::from_value(
                    &json!({"models": {"availableModels": [{"modelId": "gemini-4", "name": "G"}]}}),
                    "s-1"
                )
            ),
            "model `gemini-1`; the account offers: gemini-4",
            "the unknown-model text names the account, as it always has"
        );
        assert!(
            !policy.fresh_without_load,
            "Antigravity keeps its explicit unsupported error"
        );
    }
}
