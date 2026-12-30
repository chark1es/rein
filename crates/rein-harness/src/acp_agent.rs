//! User-configured local ACP commands.
//!
//! This adapter runs any executable a person configured in Settings as an ACP
//! agent. It owns no protocol mapping of its own: the shared runtime in
//! [`crate::acp`] does the handshake, prompts, tool calls, plans, approvals,
//! cancellation and session load/resume. Here we only resolve the configured
//! command, launch it directly (no shell, literal argv), and correct the
//! working directory when the configuration asks for a fixed one.
//!
//! # Configuration source
//!
//! The daemon owns the persisted list. The adapter reads it through
//! [`AcpAgentConfigSource`], so adding or removing an agent takes effect for the
//! next session without restarting the daemon.
//!
//! # Security
//!
//! A configured command is third-party code running with the daemon user's
//! privileges. There is no shell expansion, and nothing here downloads a
//! program: an install from the ACP registry is the daemon's, after a person
//! confirmed its source and command.
//!
//! # Agents rein knows
//!
//! [`crate::acp_providers`] names a few agents and where each keeps its
//! permission level. Everything else is the same for them, except Pi: its
//! command is not an ACP server, so [`crate::pi_rpc`] runs and probes it from
//! the same configuration.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use rein_protocol::{
    AcpAgentModel, AcpAgentProbe, AcpAgentSpec, AcpWorkingDir, HarnessKind, RuntimeMode,
};

use crate::acp::{
    AcpClient, AcpClientConfig, AcpPermissions, AcpSessionPolicy, AcpVendor, default_mode,
    map_acp_error, probe_vendor_models,
};
use crate::acp_providers::{permissions_for, provider_for};
use crate::{Harness, HarnessError, HarnessInstall, HarnessSession, InstanceSnapshot, SessionSpec};

/// Where the generic ACP adapter reads its configured instances.
pub trait AcpAgentConfigSource: Send + Sync {
    /// Returns one configuration by instance id.
    fn acp_agent(&self, id: &str) -> Option<AcpAgentSpec>;
}

/// A fixed map of configured agents, for tests and embedders.
#[derive(Clone, Debug, Default)]
pub struct StaticAcpAgents {
    agents: BTreeMap<String, AcpAgentSpec>,
}

impl StaticAcpAgents {
    /// An empty source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces one configuration.
    pub fn with(mut self, spec: AcpAgentSpec) -> Self {
        self.agents.insert(spec.id.clone(), spec);
        self
    }
}

impl AcpAgentConfigSource for StaticAcpAgents {
    fn acp_agent(&self, id: &str) -> Option<AcpAgentSpec> {
        self.agents.get(id).cloned()
    }
}

/// The generic ACP adapter.
pub struct GenericAcpHarness {
    source: Arc<dyn AcpAgentConfigSource>,
}

impl GenericAcpHarness {
    /// Builds an adapter over the daemon's configured-agent list.
    pub fn new(source: Arc<dyn AcpAgentConfigSource>) -> Self {
        Self { source }
    }

    fn config(&self, id: &str) -> Option<AcpAgentSpec> {
        self.source.acp_agent(id)
    }
}

#[async_trait]
impl Harness for GenericAcpHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Acp
    }

    /// A generic agent has no single installation to detect.
    fn detect(&self) -> Option<HarnessInstall> {
        None
    }

    fn has_instance(&self, instance: &str) -> bool {
        self.config(instance).is_some()
    }

    fn instance_workspace(&self, instance: &str, workspace: &Path) -> Option<PathBuf> {
        let agent = self.config(instance)?;
        Some(match &agent.working_dir {
            AcpWorkingDir::ThreadWorkspace => workspace.to_path_buf(),
            AcpWorkingDir::FixedPath { path } => PathBuf::from(path),
        })
    }

    fn instance_fixes_workspace(&self, instance: &str) -> bool {
        self.config(instance)
            .is_some_and(|agent| matches!(agent.working_dir, AcpWorkingDir::FixedPath { .. }))
    }

    fn resolve_instance(&self, instance: &str, workspace: &Path) -> Option<InstanceSnapshot> {
        self.config(instance)
            .map(|agent| InstanceSnapshot::new(command_fingerprint(&agent, workspace), agent))
    }

    async fn start_session(
        &self,
        spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        self.start_session_with(spec, None).await
    }

    async fn start_session_with(
        &self,
        spec: SessionSpec,
        snapshot: Option<InstanceSnapshot>,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        let Some(agent_id) = spec
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Err(HarnessError::Spawn {
                harness: HarnessKind::Acp,
                message: "the thread does not name a configured ACP agent".into(),
            });
        };
        // The snapshot is the configuration this startup fingerprinted. An edit
        // made since then must not change the process: the stored resume id
        // names the command that was fingerprinted, not the newer one.
        let agent = snapshot
            .as_ref()
            .and_then(InstanceSnapshot::payload::<AcpAgentSpec>)
            .cloned()
            .or_else(|| self.config(agent_id));
        let Some(agent) = agent else {
            return Err(HarnessError::Spawn {
                harness: HarnessKind::Acp,
                message: format!("no ACP agent `{agent_id}` is configured on this host"),
            });
        };
        let (agent, spec, program, workspace) =
            crate::agent_process::prepare(HarnessKind::Acp, move || {
                let Some(program) = resolve_acp_command(&agent.command) else {
                    return Err(HarnessError::Spawn {
                        harness: HarnessKind::Acp,
                        message: format!(
                            "ACP agent `{}` command `{}` was not found or is not executable",
                            agent.name, agent.command
                        ),
                    });
                };
                let workspace = agent_workspace(&agent, &spec)?;
                // rein cannot know what a configured agent reads from the folder it
                // works in, or how to stop it (ADR-266).
                if spec.foreign && in_folder(&workspace, &spec.workspace) {
                    return Err(HarnessError::HeldCode {
                        harness: HarnessKind::Acp,
                        agent: agent.name,
                    });
                }

                Ok::<_, HarnessError>((agent, spec, program, workspace))
            })
            .await??;

        let permissions = permissions_for(&agent);
        let mut args = agent.args.clone();
        args.extend(permissions.launch_args(spec.runtime_mode));
        let mut config = provider_env(
            &agent,
            AcpClientConfig::new(&program, &workspace).args(args),
        );
        for (key, value) in &spec.env_overrides {
            // rein-only variables configure this adapter, not the agent.
            if !key.starts_with("REIN_") {
                config = config.env(key, value);
            }
        }
        for (key, value) in &agent.env {
            config = config.env(key, value);
        }
        if crate::pi_rpc::runs(&agent) {
            return crate::pi_rpc::start(config, &agent, &spec).await;
        }
        config.extra_dirs = crate::extra_dirs::read(&spec.env_overrides);

        let client = StartingClient::launch(config, HarnessKind::Acp).await?;
        let policy = AcpSessionPolicy {
            harness: HarnessKind::Acp,
            label: agent.name.clone(),
            failure_label: agent.name.clone(),
            permission_prompt: "The agent is requesting permission",
            // A generic agent's limit wording is unknown; only Antigravity's
            // adapter parses provider limits.
            detect_limit: |_, _| None,
            mode_for: default_mode,
            missing_mode_is_error: |_| false,
            permissions,
            default_models: &["default"],
            model_list_label: "the agent offers",
            case_sensitive_default_models: false,
            // A stored id the agent can no longer load starts a fresh session
            // instead of failing the thread forever.
            fresh_without_load: true,
            // A generic agent's v1 `configOptions` are what
            // `session/set_config_option` selects from, even when it also
            // publishes a legacy catalogue.
            config_options_first: true,
            // A configured agent's empty turn is its own business: rein knows
            // nothing about how it reports failures.
            empty_reply_failure: None,
            // A configured agent's `refusal` is a failed turn.
            refusal_limit: None,
        };
        let session = crate::acp::session_start(client.client(), &spec, policy, &workspace).await?;
        client.handed_over();
        Ok(session.into_session())
    }
}

/// The reader and supervisor also hold the ACP transport. Dropping a
/// client handle alone leaves the process running, so keep a kill guard
/// until the session owns it, including the handoff from the worker.
pub(crate) struct StartingClient(Option<AcpClient>);

impl StartingClient {
    pub(crate) async fn launch(
        config: AcpClientConfig,
        kind: HarnessKind,
    ) -> Result<Self, HarnessError> {
        crate::agent_process::on_worker(kind, move || {
            AcpClient::spawn(config)
                .map(|client| Self(Some(client)))
                .map_err(|error| map_acp_error(error, kind))
        })
        .await?
    }

    pub(crate) fn client(&self) -> &AcpClient {
        self.0.as_ref().expect("still starting")
    }

    pub(crate) fn handed_over(mut self) {
        self.0.take();
    }
}

impl Drop for StartingClient {
    fn drop(&mut self) {
        if let Some(client) = &self.0 {
            client.kill();
        }
    }
}

/// Adds what a known provider needs: its own frames and options, and its
/// variables. The person's variables win: they are set after these.
fn provider_env(agent: &AcpAgentSpec, mut config: AcpClientConfig) -> AcpClientConfig {
    let provider = provider_for(agent);
    config.vendor = provider.map_or_else(AcpVendor::default, |provider| {
        AcpVendor::of_provider(provider.id)
    });
    if crate::sdk::identify(agent).is_some_and(|sdk| sdk.id == "copilot-sdk") {
        config.vendor = AcpVendor::Copilot;
    }
    for (key, value) in provider.map_or(&[][..], |provider| provider.env) {
        config = config.env(*key, *value);
    }
    config
}

/// Whether `path` is `folder` or in it, wherever links lead.
fn in_folder(path: &Path, folder: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    real(path).starts_with(real(folder))
}

/// The working directory this agent runs in.
fn agent_workspace(agent: &AcpAgentSpec, spec: &SessionSpec) -> Result<PathBuf, HarnessError> {
    let path = match &agent.working_dir {
        AcpWorkingDir::ThreadWorkspace => spec.workspace.clone(),
        AcpWorkingDir::FixedPath { path } => PathBuf::from(path),
    };
    if !path.is_dir() {
        return Err(HarnessError::Spawn {
            harness: HarnessKind::Acp,
            message: format!(
                "the working directory for ACP agent `{}` is not a directory: {}",
                agent.name,
                path.display()
            ),
        });
    }
    Ok(path)
}

/// A stable fingerprint of a configured command line and its working
/// directory.
///
/// The daemon records it beside a thread's resume id, so a session id from a
/// command the user has since edited is not replayed at the new command. The
/// effective directory is part of it: a session resumed in another directory
/// is a different conversation, and a switch between the thread workspace and
/// a fixed path changes it too.
fn command_fingerprint(agent: &AcpAgentSpec, workspace: &Path) -> String {
    let directory = match &agent.working_dir {
        AcpWorkingDir::ThreadWorkspace => workspace,
        AcpWorkingDir::FixedPath { path } => Path::new(path),
    };
    // JSON keeps the three parts separate: an empty argument list and a list
    // holding one empty argument are different command lines, and joining them
    // with a separator would encode both the same way.
    serde_json::json!({
        "command": agent.command,
        "args": agent.args,
        "directory": directory.display().to_string(),
    })
    .to_string()
}

/// Resolves a configured command to an absolute executable path.
///
/// An absolute path that is an executable file wins; otherwise the name is
/// searched on `PATH` (with `.exe` on Windows). Relative `PATH` entries are
/// ignored: the child's working directory is the thread workspace, so a
/// relative entry would resolve against the wrong directory. No shell is
/// involved and no glob or variable is expanded; only a leading `~/` (or
/// `~\` on Windows) is read as the home folder, as people type it, since
/// without a shell it would otherwise name a folder called `~` under the
/// daemon's working directory.
///
/// On Windows `.bat` and `.cmd` are refused for a command someone typed in:
/// a script runs through `cmd.exe`, which reads its arguments again by its
/// own rules (`%VAR%` expands, and the standard library refuses arguments it
/// cannot quote for it), so a configured agent's arguments would not always
/// arrive as written. Built-in harnesses found as `.cmd` shims are different:
/// their arguments are rein's own and fit those rules.
pub fn resolve_acp_command(command: &str) -> Option<PathBuf> {
    resolve_acp_command_in(
        command,
        std::env::var_os("PATH").as_deref(),
        crate::account_limits::process_home().as_deref(),
    )
}

pub(crate) fn resolve_acp_command_in(
    command: &str,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let command = command.trim();
    if command.is_empty() || is_windows_script(command) {
        return None;
    }
    if let Some(rest) = home_relative(command) {
        return executable_path(&home?.join(rest));
    }
    let candidate = Path::new(command);
    if candidate.is_absolute() || command.contains('/') || command.contains('\\') {
        return executable_path(candidate);
    }
    let path_var = path_var?;
    let names: &[&str] = if cfg!(windows) {
        &[command, &format!("{command}.exe")]
    } else {
        &[command]
    };
    for directory in std::env::split_paths(path_var) {
        if !directory.is_absolute() {
            continue;
        }
        for name in names {
            if let Some(path) = executable_path(&directory.join(name)) {
                return Some(path);
            }
        }
    }
    None
}

/// The rest of a command written from the home folder (`~/bin/agent`, and
/// `~\bin\agent` on Windows), or `None` for any other command. `~user/` is
/// not expanded.
fn home_relative(command: &str) -> Option<&str> {
    home_relative_for(command, cfg!(windows))
}

/// [`home_relative`] for a chosen platform, so both forms are testable on
/// every host. On Unix a backslash is an ordinary file-name character, so
/// `~\bin` there is a relative name, not the home folder.
fn home_relative_for(command: &str, windows: bool) -> Option<&str> {
    let rest = command.strip_prefix('~')?;
    let rest = rest
        .strip_prefix('/')
        .or_else(|| windows.then(|| rest.strip_prefix('\\')).flatten())?;
    (!rest.is_empty()).then_some(rest)
}

/// Whether a configured ACP command is written from the home folder
/// (`~/bin/agent`, or `~\bin\agent` on Windows). The daemon's validator
/// accepts these next to absolute paths; [`resolve_acp_command`] expands them.
pub fn is_home_relative_command(command: &str) -> bool {
    home_relative(command.trim()).is_some()
}

/// Whether this is a Windows command script rather than an executable.
#[cfg(windows)]
fn is_windows_script(command: &str) -> bool {
    let path = Path::new(command);
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
        })
}

#[cfg(not(windows))]
fn is_windows_script(_command: &str) -> bool {
    false
}

/// The absolute path of an existing executable file.
fn executable_path(path: &Path) -> Option<PathBuf> {
    if is_windows_script(&path.display().to_string()) || !is_executable(path) {
        return None;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    // Symlinks are resolved so the child starts from the absolute target and
    // detection, probing and launch all name the same file.
    Some(std::fs::canonicalize(&absolute).unwrap_or(absolute))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

/// Starts a configured agent, reports what it advertises, and stops it.
///
/// This is the Settings "Check" action and the new-thread picker's model
/// source. It always stops the process it started. A command that exists but
/// does not complete the ACP exchange still returns a probe with `error` set;
/// the configuration itself is untouched.
pub async fn probe_acp_agent(agent: &AcpAgentSpec) -> AcpAgentProbe {
    let mut probe = AcpAgentProbe {
        id: agent.id.clone(),
        installed: false,
        path: None,
        version: None,
        models: Vec::new(),
        modes: Vec::new(),
        efforts: Vec::new(),
        current_model: None,
        current_effort: None,
        error: None,
        resumes: false,
    };
    let Some(program) = resolve_acp_command(&agent.command) else {
        probe.error = Some(format!(
            "`{}` was not found on PATH and is not an executable path",
            agent.command
        ));
        return probe;
    };
    probe.installed = true;
    probe.path = Some(program.display().to_string());

    let workspace = match &agent.working_dir {
        // A probe has no thread workspace yet. The temp directory keeps the
        // handshake away from whatever directory the daemon was started in.
        AcpWorkingDir::ThreadWorkspace => std::env::temp_dir(),
        AcpWorkingDir::FixedPath { path } => PathBuf::from(path),
    };
    if !workspace.is_dir() {
        probe.error = Some(format!(
            "the working directory is not a directory: {}",
            workspace.display()
        ));
        return probe;
    }

    let permissions = permissions_for(agent);
    let mut args = agent.args.clone();
    args.extend(permissions.launch_args(RuntimeMode::ApprovalRequired));
    let mut config = provider_env(agent, AcpClientConfig::new(&program, &workspace).args(args));
    for (key, value) in &agent.env {
        config = config.env(key, value);
    }
    if crate::pi_rpc::runs(agent) {
        crate::pi_rpc::probe(config, agent, &mut probe).await;
        return probe;
    }
    let client = match AcpClient::spawn(config) {
        Ok(client) => client,
        Err(error) => {
            probe.error = Some(error.to_string());
            return probe;
        }
    };

    // A probe must not hang Settings: bound the whole exchange and kill the
    // process on expiry.
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        read_probe(&client, &workspace, permissions, &mut probe),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => probe.error = Some(error.to_string()),
        Err(_) => probe.error = Some("the agent did not answer within 30 seconds".into()),
    }
    let _ = client.shutdown().await;
    client.kill();
    probe
}

/// The handshake a probe runs: `initialize`, then a session whose catalogue
/// fills `probe`.
async fn read_probe(
    client: &AcpClient,
    workspace: &std::path::Path,
    permissions: AcpPermissions,
    probe: &mut AcpAgentProbe,
) -> Result<(), crate::acp::AcpError> {
    let info = client.initialize().await?;
    probe.version = (!info.agent_version.trim().is_empty()).then(|| info.agent_version.clone());
    probe.resumes = info.capabilities.supports_load() || info.capabilities.supports_resume();
    // The picker must offer the catalogue a start will select from. A
    // generic agent's v1 `configOptions` win over a legacy
    // `models`/`modes` object it also publishes, exactly as at startup, so
    // the probe reads the same catalogue the adapter uses.
    let mut session = client
        .new_session(workspace, &[])
        .await?
        .prefer_config_options()
        .with_permissions(permissions);
    // An option list the agent announced after (or instead of) the reply's
    // is newer, by the same rule a session start applies.
    if let Some(update) = client.latest_config_update(&session.session_id) {
        session.apply_config_at(update.seq, update.config);
    }
    probe.models = session
        .models
        .iter()
        .map(|model| AcpAgentModel {
            id: client
                .vendor()
                .shown_model(&session.config_options, &model.model_id),
            name: model.name.clone(),
        })
        .collect();
    probe.modes = permissions.probe_modes(&session.modes);
    probe.efforts = session.efforts.clone();
    // What the session opened on: the picker starts there, as a new session
    // would.
    probe.current_model = session
        .current_model_id
        .as_deref()
        .filter(|id| !crate::models::is_default_placeholder(id))
        .map(|id| client.vendor().shown_model(&session.config_options, id));
    probe.current_effort = session.current_effort.clone();
    // Last, because asking changes the session's own selection.
    probe.models.extend(
        probe_vendor_models(client, &mut session)
            .await
            .into_iter()
            .map(|(id, name)| AcpAgentModel { id, name }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::sync::Mutex;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn a_probe_reports_the_levels_an_agent_announces() {
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let workspace = tempfile::tempdir().expect("tempdir");
        let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
        let (mut agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let client = AcpClient::start_for_test(
            AcpClientConfig::new("/usr/local/bin/fake-acp", workspace.path()),
            client_read,
            client_write,
        );
        let agent = tokio::spawn(async move {
            let mut lines = BufReader::new(agent_read).lines();
            let mut answer = async |frames: Vec<Value>| {
                for frame in frames {
                    let mut bytes = serde_json::to_vec(&frame).expect("encode");
                    bytes.push(b'\n');
                    agent_write.write_all(&bytes).await.expect("write");
                }
                agent_write.flush().await.expect("flush");
            };
            let next = |line: Option<String>| -> Value {
                serde_json::from_str(&line.expect("a frame")).expect("json")
            };
            let initialize = next(lines.next_line().await.expect("read"));
            answer(vec![json!({
                "jsonrpc": "2.0",
                "id": initialize["id"],
                "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}
            })])
            .await;
            let new_session = next(lines.next_line().await.expect("read"));
            assert_eq!(new_session["method"], "session/new");
            // The levels arrive as an announcement; the reply carries no list.
            answer(vec![
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {"sessionId": "s-1", "update": {
                        "sessionUpdate": "config_option_update",
                        "configOptions": [{
                            "id": "thought",
                            "category": "thought_level",
                            "type": "select",
                            "currentValue": "low",
                            "options": [{"value": "low"}, {"value": "max"}]
                        }]
                    }}
                }),
                json!({"jsonrpc": "2.0", "id": new_session["id"], "result": {"sessionId": "s-1"}}),
            ])
            .await;
        });

        let mut probe = AcpAgentProbe {
            id: "demo".into(),
            installed: true,
            path: None,
            version: None,
            models: Vec::new(),
            modes: Vec::new(),
            efforts: Vec::new(),
            current_model: None,
            current_effort: None,
            error: None,
            resumes: false,
        };
        read_probe(
            &client,
            workspace.path(),
            AcpPermissions::Advertised,
            &mut probe,
        )
        .await
        .expect("the probe exchange");
        agent.await.expect("agent");
        assert_eq!(probe.efforts, vec!["low", "max"]);
        assert_eq!(probe.current_effort.as_deref(), Some("low"));
        assert!(probe.resumes, "an agent that loads sessions resumes them");
        client.kill();
    }

    /// A source a test can edit while a resolved snapshot is still in use.
    /// Its test drives shell stand-ins, which only Unix runs.
    #[cfg(unix)]
    #[derive(Default)]
    struct EditableAgents(Mutex<BTreeMap<String, AcpAgentSpec>>);

    #[cfg(unix)]
    impl EditableAgents {
        fn set(&self, agent: AcpAgentSpec) {
            self.0
                .lock()
                .expect("agents")
                .insert(agent.id.clone(), agent);
        }
    }

    #[cfg(unix)]
    impl AcpAgentConfigSource for EditableAgents {
        fn acp_agent(&self, id: &str) -> Option<AcpAgentSpec> {
            self.0.lock().expect("agents").get(id).cloned()
        }
    }

    fn spec(id: &str, command: &str) -> AcpAgentSpec {
        AcpAgentSpec {
            id: id.into(),
            name: "Test agent".into(),
            command: command.into(),
            args: vec!["acp".into()],
            env: BTreeMap::new(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        }
    }

    // The stand-in is a shell script, which only Unix runs as a program.
    #[cfg(unix)]
    #[test]
    fn an_absolute_executable_resolves() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("agent");
        executable_file(&path);
        assert_eq!(resolve_acp_command(&path.display().to_string()), Some(path));
    }

    /// A command typed from the home folder (`~/bin/agent`) is found there,
    /// not in a folder named `~` under the daemon's working directory.
    #[cfg(unix)]
    #[test]
    fn a_command_from_the_home_folder_resolves() {
        let home = tempfile::tempdir().expect("home");
        let bin = home.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        executable_file(&bin.join("agent"));
        let resolved =
            resolve_acp_command_in("~/bin/agent", None, Some(home.path())).expect("resolved");
        assert_eq!(
            resolved,
            std::fs::canonicalize(bin.join("agent")).expect("canonical")
        );
        // With no home folder known, or for a missing file, nothing resolves.
        assert!(resolve_acp_command_in("~/bin/agent", None, None).is_none());
        assert!(resolve_acp_command_in("~/bin/missing", None, Some(home.path())).is_none());
        // Only a leading `~/` means home.
        assert_eq!(home_relative("~/bin/agent"), Some("bin/agent"));
        assert_eq!(home_relative("~"), None);
        assert_eq!(home_relative("~other/agent"), None);
        assert_eq!(home_relative("bin/~/agent"), None);
    }

    /// A home-folder command may contain spaces, and `~\` means home only on
    /// Windows (on Unix a backslash is part of a file name).
    #[test]
    fn home_prefixes_by_platform() {
        assert_eq!(
            home_relative_for("~/My Tools/agent", false),
            Some("My Tools/agent")
        );
        assert_eq!(
            home_relative_for("~/My Tools/agent", true),
            Some("My Tools/agent")
        );
        assert_eq!(
            home_relative_for("~\\My Tools\\agent.exe", true),
            Some("My Tools\\agent.exe")
        );
        assert_eq!(home_relative_for("~\\My Tools\\agent.exe", false), None);
        assert_eq!(home_relative_for("~/", true), None);
        assert_eq!(home_relative_for("~\\", true), None);
        assert!(is_home_relative_command("  ~/bin/agent "));
        assert!(!is_home_relative_command("~other/agent"));
    }

    /// A path with a space under home resolves to that file.
    #[cfg(unix)]
    #[test]
    fn a_home_command_with_spaces_resolves() {
        let home = tempfile::tempdir().expect("home");
        let bin = home.path().join("My Tools");
        std::fs::create_dir_all(&bin).expect("bin");
        executable_file(&bin.join("my agent"));
        let resolved = resolve_acp_command_in("~/My Tools/my agent", None, Some(home.path()))
            .expect("resolved");
        assert_eq!(
            resolved,
            std::fs::canonicalize(bin.join("my agent")).expect("canonical")
        );
    }

    #[test]
    fn a_missing_command_does_not_resolve() {
        assert!(resolve_acp_command("rein-no-such-agent-command").is_none());
        assert!(resolve_acp_command("").is_none());
    }

    #[cfg(unix)]
    fn executable_file(path: &Path) {
        crate::test_scripts::write_script(path, "#!/bin/sh\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_path_entry_is_ignored() {
        let current = std::env::current_dir().expect("cwd");
        let temp = tempfile::Builder::new()
            .prefix("rein-rel-path-")
            .tempdir_in(&current)
            .expect("tempdir");
        executable_file(&temp.path().join("demo-agent"));
        let relative = temp
            .path()
            .strip_prefix(&current)
            .expect("relative")
            .display()
            .to_string();
        let relative_var = std::ffi::OsString::from(relative);

        assert!(
            resolve_acp_command_in("demo-agent", Some(relative_var.as_os_str()), None).is_none(),
            "a relative PATH entry must not resolve against the child's working directory"
        );
        let absolute_var = temp.path().display().to_string();
        let resolved = resolve_acp_command_in(
            "demo-agent",
            Some(std::ffi::OsStr::new(&absolute_var)),
            None,
        )
        .expect("absolute PATH entry resolves");
        assert!(resolved.is_absolute());
        assert_eq!(
            resolved,
            std::fs::canonicalize(temp.path().join("demo-agent")).expect("canonical")
        );
    }

    #[test]
    fn an_instance_fingerprint_follows_the_command_line_and_directory() {
        let workspace = tempfile::tempdir().expect("workspace");
        let harness =
            GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(spec("demo", "agent"))));
        let first = harness
            .instance_fingerprint("demo", workspace.path())
            .expect("fingerprint");
        assert!(
            harness
                .instance_fingerprint("missing", workspace.path())
                .is_none()
        );

        let harness = GenericAcpHarness::new(Arc::new(
            StaticAcpAgents::new().with(spec("demo", "other-agent")),
        ));
        assert_ne!(
            first,
            harness
                .instance_fingerprint("demo", workspace.path())
                .expect("fingerprint"),
            "a different command line must not reuse the old session id"
        );

        // The effective working directory is part of the fingerprint: a thread
        // that moves, or an agent switched to a fixed path, starts fresh.
        let other = tempfile::tempdir().expect("other workspace");
        let harness =
            GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(spec("demo", "agent"))));
        assert_ne!(
            first,
            harness
                .instance_fingerprint("demo", other.path())
                .expect("fingerprint"),
            "another thread workspace is another conversation"
        );
        let mut fixed = spec("demo", "agent");
        fixed.working_dir = AcpWorkingDir::FixedPath {
            path: other.path().display().to_string(),
        };
        let harness = GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(fixed)));
        assert_ne!(
            first,
            harness
                .instance_fingerprint("demo", workspace.path())
                .expect("fingerprint"),
            "a fixed directory replaces the thread workspace"
        );
    }

    /// A stranger's code (ADR-266): an agent that works in it is not launched.
    /// One with a folder of its own elsewhere, and any other thread, is.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_strangers_project_starts_no_agent_in_it() {
        let dir = tempfile::tempdir().expect("dir");
        let workspace = tempfile::tempdir().expect("workspace");
        let marker = dir.path().join("ran");
        let script = dir.path().join("agent");
        let body = format!("#!/bin/sh\n: > '{}'\nexit 1\n", marker.display());
        crate::test_scripts::write_script(&script, &body);
        let fixed = |path: &Path| AcpWorkingDir::FixedPath {
            path: path.display().to_string(),
        };
        for (working_dir, foreign, launched) in [
            (AcpWorkingDir::ThreadWorkspace, true, false),
            (fixed(workspace.path()), true, false),
            (fixed(dir.path()), true, true),
            (AcpWorkingDir::ThreadWorkspace, false, true),
        ] {
            let mut agent = spec("demo", &script.display().to_string());
            agent.working_dir = working_dir.clone();
            let harness = GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(agent)));
            let mut session = crate::test_spec();
            session.workspace = workspace.path().to_path_buf();
            session.agent_id = Some("demo".into());
            session.foreign = foreign;
            let error = harness
                .start_session(session)
                .await
                .err()
                .expect("no agent");
            let held = matches!(error, HarnessError::HeldCode { .. });
            assert_eq!(held, !launched, "{working_dir:?} {foreign}: {error}");
            assert_eq!(marker.exists(), launched, "{working_dir:?} {foreign}");
            let _ = std::fs::remove_file(&marker);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_snapshot_wins_over_an_edit_made_before_the_start() {
        let workspace = tempfile::tempdir().expect("workspace");
        let old = tempfile::tempdir().expect("old command");
        let new = tempfile::tempdir().expect("new command");
        let old_marker = old.path().join("old-ran");
        let new_marker = new.path().join("new-ran");
        let old_script = old.path().join("agent");
        let new_script = new.path().join("agent");
        crate::test_scripts::write_script(
            &old_script,
            &format!("#!/bin/sh\n: > '{}'\nexit 1\n", old_marker.display()),
        );
        crate::test_scripts::write_script(
            &new_script,
            &format!("#!/bin/sh\n: > '{}'\nexit 1\n", new_marker.display()),
        );

        let source = Arc::new(EditableAgents::default());
        source.set(spec("demo", &old_script.display().to_string()));
        let harness = GenericAcpHarness::new(source.clone());
        let snapshot = harness
            .resolve_instance("demo", workspace.path())
            .expect("resolved instance");
        let fingerprint = snapshot.fingerprint().to_owned();
        assert_eq!(
            harness.instance_fingerprint("demo", workspace.path()),
            Some(fingerprint.clone())
        );

        // The person edits the command after the daemon fingerprinted the old
        // one. The start must still run the snapshot the fingerprint names, so
        // the stored resume id can never reach the new command.
        source.set(spec("demo", &new_script.display().to_string()));
        let session = SessionSpec {
            foreign: false,
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: workspace.path().to_path_buf(),
            model: "default".into(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            resume_id: Some("stored-session".into()),
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: Some("demo".into()),
            rewind: None,
        };
        assert!(
            harness
                .start_session_with(session, Some(snapshot))
                .await
                .is_err(),
            "the test script is not an ACP agent"
        );
        assert!(
            old_marker.exists(),
            "the fingerprinted command line is the one that runs"
        );
        assert!(
            !new_marker.exists(),
            "the command saved after the fingerprint must not run with the old session id"
        );
    }

    #[test]
    fn a_fixed_working_directory_is_the_instances_effective_workspace() {
        let thread = tempfile::tempdir().expect("thread");
        let fixed = tempfile::tempdir().expect("fixed");
        let mut agent = spec("demo", "agent");
        agent.working_dir = AcpWorkingDir::FixedPath {
            path: fixed.path().display().to_string(),
        };
        let harness = GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(agent)));
        assert_eq!(
            harness.instance_workspace("demo", thread.path()),
            Some(fixed.path().to_path_buf())
        );
        let harness =
            GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(spec("demo", "agent"))));
        assert_eq!(
            harness.instance_workspace("demo", thread.path()),
            Some(thread.path().to_path_buf())
        );
        assert_eq!(harness.instance_workspace("missing", thread.path()), None);
    }

    #[test]
    fn an_empty_argument_is_not_the_same_as_no_argument() {
        let workspace = tempfile::tempdir().expect("workspace");
        let mut none = spec("demo", "agent");
        none.args = Vec::new();
        let mut empty = spec("demo", "agent");
        empty.args = vec![String::new()];
        let fingerprint = |agent: AcpAgentSpec| {
            GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(agent)))
                .instance_fingerprint("demo", workspace.path())
                .expect("fingerprint")
        };
        assert_ne!(
            fingerprint(none),
            fingerprint(empty),
            "an empty argument list and one empty argument are different command lines"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_command_script_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("agent.cmd");
        std::fs::write(&path, "@echo off\n").expect("write");
        assert_eq!(
            resolve_acp_command(&path.display().to_string()),
            None,
            ".cmd only runs through cmd.exe, and rein launches directly"
        );
    }

    #[test]
    fn an_instance_is_known_only_when_configured() {
        let harness =
            GenericAcpHarness::new(Arc::new(StaticAcpAgents::new().with(spec("demo", "agent"))));
        assert_eq!(harness.kind(), HarnessKind::Acp);
        assert!(harness.has_instance("demo"));
        assert!(!harness.has_instance("other"));
        assert!(harness.detect().is_none());
    }

    #[test]
    fn a_fixed_working_directory_is_used() {
        let temp = tempfile::tempdir().expect("tempdir");
        let thread = tempfile::tempdir().expect("thread");
        let mut agent = spec("demo", "agent");
        agent.working_dir = AcpWorkingDir::FixedPath {
            path: temp.path().display().to_string(),
        };
        let session = SessionSpec {
            foreign: false,
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: thread.path().to_path_buf(),
            model: "default".into(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            resume_id: None,
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: Some("demo".into()),
            rewind: None,
        };
        assert_eq!(
            agent_workspace(&agent, &session).expect("workspace"),
            temp.path()
        );
    }

    #[test]
    fn a_missing_fixed_working_directory_is_an_error() {
        let thread = tempfile::tempdir().expect("thread");
        let mut agent = spec("demo", "agent");
        agent.working_dir = AcpWorkingDir::FixedPath {
            path: thread.path().join("missing").display().to_string(),
        };
        let session = SessionSpec {
            foreign: false,
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: thread.path().to_path_buf(),
            model: "default".into(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            resume_id: None,
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: Some("demo".into()),
            rewind: None,
        };
        assert!(agent_workspace(&agent, &session).is_err());
    }
}
