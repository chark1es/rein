//! The Claude Code adapter (ADR-005).
//!
//! # Transport
//!
//! One long-lived process per session:
//!
//! ```text
//! claude -p --input-format stream-json --output-format stream-json \
//!        --verbose --include-partial-messages --replay-user-messages \
//!        [--model <m>] [--resume <id>] \
//!        [--mcp-config <0600 tempfile> --strict-mcp-config] \
//!        [--permission-mode <m>] --permission-prompt-tool stdio \
//!        [--prompt-suggestions]
//! ```
//!
//! Answers arrive as newline-delimited JSON on stdout and are normalised by
//! [`protocol::ClaudeStreamParser`]. User turns are written to stdin as
//! `{"type":"user", ...}` stream-json frames; the process stays alive between
//! turns, so no `--resume` is needed until the daemon restarts.
//!
//! # MCP injection
//!
//! The hub endpoint is written to a `0600` temp file that is deleted when the
//! session shuts down. Only the `rein` entry is present and
//! `--strict-mcp-config` keeps the user's own servers out (ADR-006). The
//! bearer token is read from the `REIN_MCP_AUTH_TOKEN` (or
//! `REIN_MCP_BEARER_TOKEN`) entry of [`SessionSpec::env_overrides`] and never
//! appears in argv or the child's environment.
//!
//! # Approvals (ADR-155)
//!
//! Claude Code in print mode has no interactive prompt of its own: anything
//! that would prompt is auto-denied unless a prompt handler is configured.
//! rein answers prompts the way the Agent SDK does, over the stdio control
//! channel (`--permission-prompt-tool stdio`): the CLI writes a
//! `control_request` with subtype `can_use_tool` and waits for the matching
//! `control_response`. The root agent and every subagent ask there, background
//! ones included, and a subagent's request names it with `agent_id`, so a
//! subagent blocks until the person answers on the parent thread's card.
//! [`HarnessSession::respond_approval`] writes that answer. A Stop, or a
//! stopped subagent, makes the CLI withdraw its prompts with a
//! `control_cancel_request`, which the adapter reports as
//! [`HarnessEvent::ApprovalWithdrawn`].
//!
//! With a prompt handler the CLI also offers `AskUserQuestion` and the plan
//! tools (ADR-156). `AskUserQuestion` asks over the same channel and becomes
//! a question card: its suggestions are buttons, and the person may answer
//! in their own words; the answers go back in the call's `updatedInput`.
//! `ExitPlanMode` becomes a plan card that shows the plan's Markdown: approve
//! lets Claude start, with the thread's own mode restored through an
//! `updatedPermissions` `setMode`; keep planning denies it with the person's
//! feedback. `EnterPlanMode` is allowed, as T3 Code allows it; the CLI then
//! reports `permissionMode: "plan"`, and the next prompt puts the thread's own
//! mode back. `REIN_CLAUDE_PERMISSION_PROMPT_TOOL` still names a different
//! handler (an MCP tool) when set; then the adapter cannot answer prompts
//! itself.
//!
//! # Interrupt and shutdown
//!
//! Interrupt uses the SDK control channel: `{"type":"control_request",
//! "request":{"subtype":"interrupt"}}` on stdin, which the CLI acknowledges
//! with a `control_response`. Shutdown closes stdin, sends `SIGTERM` to the
//! child's process group, waits five seconds, then `SIGKILL`s the group. The
//! child is spawned into its own process group so `Bash` tools die with it
//! (ADR-021).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use base64::Engine as _;
use futures::stream::{BoxStream, StreamExt};
use rein_protocol::{
    AgentState, ApprovalDecision, HarnessKind, RewindMethod, RuntimeMode, SessionRewind, TurnStatus,
};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::managed_program::{HarnessProgram, ManagedProgram};
use crate::stop_gate::StopGate;
use crate::{
    AttachmentRef, Harness, HarnessError, HarnessEvent, HarnessInstall, HarnessSession,
    SessionSpec, TransportCloseKind, UserInput,
};

mod background;
mod cost;
// Every test here drives a fake `sh` CLI.
#[cfg(all(test, unix))]
mod cost_session_tests;
#[cfg(test)]
mod env_tests;
mod goal;
mod grant;
mod language_servers;
mod limit;
mod private_files;
pub(crate) mod process;
mod protocol;
#[cfg(test)]
mod session_reliability_tests;
mod subagents;
mod transcript;

pub use grant::ALLOW_SESSION_OPTION;
pub use limit::{LimitSignal, detect_limit, parse_reset_time};
pub use process::StderrRing;
pub use protocol::{
    ApiRetry, ClaudeStreamParser, ControlReply, TurnReport, parse_control_response, state_for_tool,
    tool_paths, tool_summary,
};

use process::{GroupSignal, signal_group};

/// Extra environment key the daemon may set to give the MCP hub a bearer token.
///
/// It is consumed by the adapter and removed from the child's environment.
pub const ENV_MCP_AUTH_TOKEN: &str = "REIN_MCP_AUTH_TOKEN";
/// Alias for [`ENV_MCP_AUTH_TOKEN`].
pub const ENV_MCP_BEARER_TOKEN: &str = "REIN_MCP_BEARER_TOKEN";
/// Overrides `--permission-mode` (`manual`, `acceptEdits`, `plan`, ...).
pub const ENV_PERMISSION_MODE: &str = "REIN_CLAUDE_PERMISSION_MODE";
/// Names another handler for permission prompts (an MCP tool) instead of
/// rein's own stdio answers.
pub const ENV_PERMISSION_PROMPT_TOOL: &str = "REIN_CLAUDE_PERMISSION_PROMPT_TOOL";
/// Asks for `--system-prompt-snapshot off
/// --exclude-dynamic-system-prompt-sections` (ADR-243): the conversation's
/// recorded system prompt is replaced by this launch's appended file. The
/// daemon sets it on every spawn of a conversation once it was used, because
/// a spawn without it brings back the prompt of the conversation's first
/// request (VT-1). A CLI older than [`MIN_SNAPSHOT_OFF_VERSION`] starts
/// without it, and [`HarnessSession::system_prompt_snapshot_off`] says so.
pub const ENV_SYSTEM_PROMPT_SNAPSHOT_OFF: &str = "REIN_CLAUDE_SYSTEM_PROMPT_SNAPSHOT_OFF";
/// Claude Code's switch for its own auto-memory (`~/.claude/projects/*/memory`).
/// The daemon sets it to `1` on the sessions it starts when the person chose
/// rein memory instead (DESIGN DL-20): checked live on 2.1.353 (VT-11), the
/// CLI then neither reads nor writes those files. It passes to the CLI like
/// any other override.
pub const ENV_DISABLE_AUTO_MEMORY: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";
/// The first Claude Code release with `--system-prompt-snapshot off`.
pub const MIN_SNAPSHOT_OFF_VERSION: &str = "2.1.267";

/// Drops the snapshot-off ask (ADR-243) unless the CLI knows the flag and
/// the session has an appended file to run on; answers whether it stays.
fn keep_snapshot_off(spec: &mut SessionSpec, version: &str, appended: bool) -> bool {
    if !snapshot_off_supported(version) || !appended {
        spec.env_overrides.remove(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF);
    }
    spec.env_overrides
        .contains_key(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF)
}

/// Whether the installed Claude Code can replace a resumed conversation's
/// recorded system prompt. An unknown version is treated as too old: an
/// unknown flag would stop the CLI from starting.
pub fn snapshot_off_supported(version: &str) -> bool {
    crate::versions::at_least(version, MIN_SNAPSHOT_OFF_VERSION)
}
/// The permission-prompt handler rein uses unless told otherwise: the SDK
/// control channel on the CLI's own stdin and stdout (ADR-155).
const STDIO_PROMPT_TOOL: &str = "stdio";
/// Claude Code gateway base URL, **without** a trailing `/v1`.
pub const ENV_ANTHROPIC_BASE_URL: &str = "ANTHROPIC_BASE_URL";
/// Bearer token Claude Code sends to a gateway.
pub const ENV_ANTHROPIC_AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
/// Main model id.
pub const ENV_ANTHROPIC_MODEL: &str = "ANTHROPIC_MODEL";
/// Small/fast model id.
pub const ENV_ANTHROPIC_SMALL_FAST_MODEL: &str = "ANTHROPIC_SMALL_FAST_MODEL";
/// Enables `/model` discovery from the gateway's `/v1/models`.
pub const ENV_GATEWAY_MODEL_DISCOVERY: &str = "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY";

/// The CLI's switch for connecting MCP servers in the background.
const ENV_MCP_NONBLOCKING: &str = "MCP_CONNECTION_NONBLOCKING";

/// How many lines in a row that are not the protocol end a session.
///
/// A shim (mise, asdf, an npm wrapper) can print to stdout; such lines are
/// logged and skipped. This many in a row means the CLI is not speaking the
/// protocol at all, so the session is closed with one error (the Codex rule,
/// t3code #52479).
const STRAY_LINE_LIMIT: u32 = 100;

/// The failure a prompt reports when Claude marks it done without running a
/// turn for it (ADR-214).
const PROMPT_NOT_RUN_MESSAGE: &str =
    "Claude took this message but never ran it. Send it again to retry.";

/// How many written prompts the session remembers until Claude starts them.
///
/// A CLI that writes no `command_lifecycle` frames never clears the list, so
/// it is bounded; rein writes one prompt per turn.
const MAX_UNSTARTED_PROMPTS: usize = 16;

/// A fresh uuid for one user frame.
///
/// Claude Code skips a prompt whose uuid its transcript already holds, so no
/// write reuses one, not even a prompt written again (ADR-214).
fn fresh_message_uuid() -> String {
    rein_protocol::TurnId::new_uuid_v7()
        .as_str()
        .rsplit('_')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The variable a resumed start sets so the CLI waits for rein's MCP server
/// before its first request (t3code #34822), unless the person set it
/// themselves.
///
/// Claude Code connects MCP servers in the background. On a resumed
/// conversation its first request then finds every `rein` tool missing and
/// tells the model they disconnected, and reconnected a request later. The
/// wait is bounded by the CLI's own connect timeout; a fresh start keeps the
/// CLI's default.
fn resume_env(
    spec: &SessionSpec,
    inherited: impl Fn(&str) -> bool,
) -> Option<(&'static str, &'static str)> {
    let resuming = spec.resume_id.as_deref().is_some_and(|id| !id.is_empty());
    (resuming
        && !spec.env_overrides.contains_key(ENV_MCP_NONBLOCKING)
        && !inherited(ENV_MCP_NONBLOCKING))
    .then_some((ENV_MCP_NONBLOCKING, "0"))
}

const MCP_TIMEOUT_MS: u64 = 65 * 60 * 1000;
const EVENT_CHANNEL_CAPACITY: usize = 512;
const STDIN_CHANNEL_CAPACITY: usize = 64;
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
const KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a control request may take before the CLI is treated as mute.
///
/// A refused switch is reported by the CLI in a `control_response`; waiting
/// forever would hang the request that asked for it, and assuming success
/// would report a setting the session never took.
const CONTROL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Environment variables a Claude Code session exports to what it launches,
/// which no agent rein starts may inherit (t3code #29169).
///
/// People start `reind`, or the desktop app, from inside Claude Code. A
/// `claude` spawned with these acts as part of that terminal session: it
/// takes its session id, its messaging socket and token, its task list and
/// its effort. rein sets the values it wants itself; a variable the person
/// names in a session's own environment still applies.
pub const CLAUDE_PARENT_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_CODE_ENTRYPOINT",
    // Claude Code 2.1.352 also exports these to its tools' processes.
    "CLAUDE_CODE_TASK_LIST_ID",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
    // An Electron host (an editor's terminal) would make a Node CLI run as
    // plain Node.
    "ELECTRON_RUN_AS_NODE",
];

/// Environment variables a nested Claude Code must not inherit.
pub(crate) const SCRUBBED_ENV: &[&str] = CLAUDE_PARENT_ENV;

const REIN_ONLY_ENV: &[&str] = &[
    ENV_MCP_AUTH_TOKEN,
    ENV_MCP_BEARER_TOKEN,
    ENV_PERMISSION_MODE,
    ENV_PERMISSION_PROMPT_TOOL,
    ENV_SYSTEM_PROMPT_SNAPSHOT_OFF,
    crate::extra_dirs::ENV_EXTRA_DIRS,
];

const PERMISSION_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
];

/// The Claude Code adapter.
#[derive(Clone, Debug, Default)]
pub struct ClaudeCodeHarness {
    install: Option<HarnessInstall>,
    /// The program an administrator pinned; nothing else is started then.
    managed: Option<Arc<ManagedProgram>>,
    /// Each session's cost total at its last result, for the process that
    /// resumes it (t3code #44311).
    cost_anchors: cost::CostAnchors,
}

impl ClaudeCodeHarness {
    /// Creates an adapter that discovers `claude` on this host.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an adapter bound to a known installation.
    ///
    /// Tests and the daemon's inventory use this after running
    /// [`detect_claude`] once; nothing else should hard-code a path.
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
                HarnessKind::ClaudeCode,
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

    /// The parser for a process `spec` starts, primed with what rein knows of
    /// the session's cost total.
    ///
    /// A new session's total starts at zero. A plain resume continues the
    /// session's total (Claude Code 2.1.280 and later), so it starts from the
    /// anchor the session's previous process left. A fork or a truncating
    /// resume copies a session whose restored total rein cannot know, so its
    /// first turn is priced from its tokens.
    fn cost_parser(&self, spec: &SessionSpec) -> ClaudeStreamParser {
        let mut parser = ClaudeStreamParser::new();
        if let Some(resume_id) = spec.resume_id.as_deref().filter(|id| !id.is_empty()) {
            let continues_in_place = !spec.native_fork && spec.rewind.is_none();
            parser.resume_cost_from(
                continues_in_place
                    .then(|| self.cost_anchors.get(resume_id))
                    .flatten(),
            );
        }
        parser
    }
}

#[async_trait]
impl Harness for ClaudeCodeHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::ClaudeCode
    }

    fn detect(&self) -> Option<HarnessInstall> {
        self.detect_install().install()
    }

    fn detect_install(&self) -> crate::Detection {
        match (&self.managed, &self.install) {
            (Some(managed), _) => managed.detect(),
            (None, Some(install)) => crate::Detection::Installed(install.clone()),
            (None, None) => detect_claude_install(),
        }
    }

    fn managed_program(&self) -> Option<&HarnessProgram> {
        self.managed.as_deref().map(ManagedProgram::program)
    }

    fn native_fork_scope(&self) -> Option<crate::NativeFork> {
        // Claude Code copies the session it resumes in full. A turn that is no
        // longer the session's tip cannot be forked natively: the copy would
        // carry the later turns, so the daemon re-checks the tip at the fork's
        // first start.
        Some(crate::NativeFork::LatestOnly)
    }

    fn rewind_method(&self) -> RewindMethod {
        RewindMethod::Native
    }

    async fn list_models(
        &self,
        install: &HarnessInstall,
    ) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
        crate::models::probe_claude(self.program(install), SCRUBBED_ENV).await
    }

    async fn list_commands(
        &self,
        install: &HarnessInstall,
        workspace: Option<&std::path::Path>,
    ) -> Result<Vec<rein_protocol::HarnessCommand>, HarnessError> {
        Ok(self.list_command_set(install, workspace).await?.commands)
    }

    async fn list_command_set(
        &self,
        install: &HarnessInstall,
        workspace: Option<&std::path::Path>,
    ) -> Result<crate::commands::CommandSet, HarnessError> {
        // Built-ins from the CLI; a failed read still lists the files.
        let program = self.program(install);
        let builtin = match crate::models::probe_claude_commands(program, SCRUBBED_ENV).await {
            Ok(commands) => commands,
            Err(error) => {
                tracing::debug!(%error, "claude did not list its built-in commands");
                Vec::new()
            }
        };
        let config = crate::commands::user_home().and_then(|home| {
            crate::homes::harness_home(HarnessKind::ClaudeCode, &home)
                .ok()
                .flatten()
        });
        let roots = crate::commands::claude_roots(config.as_deref(), workspace);
        let files = tokio::task::spawn_blocking(move || crate::commands::claude_files(&roots))
            .await
            .unwrap_or_default();
        // Project files first, then the person's own, then the CLI's. Only
        // the CLI's own list says it has `/goal`: a project command file named
        // `goal` on an older CLI is not the goal feature (ADR-144).
        Ok(crate::commands::command_set(files, builtin))
    }

    async fn read_account_limits(
        &self,
        install: &HarnessInstall,
    ) -> Result<rein_protocol::AccountLimit, HarnessError> {
        crate::account_limits::probe_claude_limits(self.program(install), SCRUBBED_ENV).await
    }

    async fn start_session(
        &self,
        mut spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        if matches!(spec.rewind, Some(SessionRewind::BeforeTurn { .. })) {
            return Err(HarnessError::Unsupported {
                harness: self.kind(),
                feature: "that rewind boundary; Claude Code resumes at a message id".into(),
            });
        }
        let install = match &self.managed {
            Some(managed) => managed.detect_for_start().await?,
            None => {
                crate::versions::detect_for_start(
                    self.kind(),
                    self.install.clone(),
                    probe_claude_install,
                )
                .await?
            }
        };
        let program = self.program(&install);
        // An older CLI refuses to start on `--prompt-suggestions`: it starts
        // without suggestions instead (ADR-143). The flag lasts for the
        // session, so the gate is asked once, here: a session that starts
        // near an account's limit never suggests. A session already running
        // relies on the CLI's own limit check, and the daemon drops what it
        // predicts once the gate closes.
        if !crate::prompt_suggestions::version_supported(self.kind(), &install.version)
            || !spec
                .prompt_suggestions
                .as_ref()
                .is_some_and(crate::PromptSuggestions::allow)
        {
            spec.prompt_suggestions = None;
        }
        crate::agent_process::check_workspace(self.kind(), &spec.workspace).await?;

        // A CLI stopped between its `init` and saving the first prompt leaves
        // a transcript with no message. Claude can neither resume that id nor
        // make it again, so the spawn would only fail (ADR-200).
        if let Some(resume_id) = spec.resume_id.as_deref()
            && transcript::is_empty(&spec, resume_id).await
        {
            return Err(HarnessError::ResumeGone {
                harness: self.kind(),
                message: format!("Claude session {resume_id} has no conversation to resume"),
            });
        }

        // Private files and project settings can be on a network mount.
        let (mut spec, mcp_config, instructions, settings) = crate::agent_process::prepare(self.kind(), move || {
            let mcp_token = spec
                .env_overrides
                .get(ENV_MCP_AUTH_TOKEN)
                .or_else(|| spec.env_overrides.get(ENV_MCP_BEARER_TOKEN))
                .map(String::as_str);
            // Without a token the hub answers 401 and Claude Code falls back to
            // OAuth discovery, which reports a misleading registration error and
            // leaves the session without rein's tools. The session still starts.
            if mcp_token.is_none()
                && spec
                    .mcp_endpoint
                    .as_deref()
                    .is_some_and(|endpoint| !endpoint.trim().is_empty())
            {
                tracing::warn!(
                    target: "rein_harness::claude",
                    "Claude Code was given rein's MCP endpoint without a token; rein's tools will be unavailable"
                );
            }
            // Configs a crashed daemon left behind hold a live bearer token.
            private_files::sweep_if_due();
            let mcp_config = spec
                .mcp_endpoint
                .as_deref()
                .filter(|endpoint| !endpoint.trim().is_empty())
                .map(|endpoint| write_mcp_config(endpoint, mcp_token))
                .transpose()?;
            // The person's instruction layers and rein core (ADR-242) ride the
            // CLI's appended system prompt. Memory never does: the CLI freezes
            // that prompt per conversation, so notes go with the messages
            // (ADR-243). It is read from a 0600 file that lives as long as the
            // session, never from argv, where `ps` could read it. A file that
            // cannot be written starts Claude without it; the session answers
            // `false` from `instruction_channel_applied` and the daemon sends the
            // block with the first message instead.
            let instructions = prepare_session_instructions(
                &compose_session_instructions(
                    spec.stable_instructions
                        .as_ref()
                        .map(|stable| stable.text.as_str()),
                ),
                None,
            );
            let settings = if spec.foreign {
                transcript::config_home(&spec).and_then(|config| language_servers::left_out(&config))
            } else {
                None
            };
            Ok::<_, HarnessError>((spec, mcp_config, instructions, settings))
        }).await??;
        // The snapshot switch (ADR-243) goes only to a CLI that knows it, and
        // only with an appended file: without one, the conversation would
        // lose rein core entirely instead of replaying its recorded prompt.
        // The daemon then sends the changed instructions in the next message.
        let snapshot_off = keep_snapshot_off(&mut spec, &install.version, instructions.is_some());

        let mut command = program.command();
        command
            .arg("-p")
            .args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                // The CLI echoes each prompt as it takes it up, which is how a
                // turn of rein's is told from one Claude starts by itself
                // (ADR-078).
                "--replay-user-messages",
            ])
            .current_dir(&spec.workspace)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        command.args(session_args(
            &spec,
            mcp_config.as_ref().map(|config| config.path()),
            instructions.as_ref().map(|file| file.path()),
        ));
        if let Some(settings) = settings {
            command.arg("--settings").arg(settings);
        }

        for key in SCRUBBED_ENV {
            command.env_remove(key);
        }
        for (key, value) in &spec.env_overrides {
            if !REIN_ONLY_ENV.contains(&key.as_str()) {
                command.env(key, value);
            }
        }
        command.env("CLAUDE_CODE_ENTRYPOINT", "rein");
        if let Some((key, value)) = resume_env(&spec, |name| std::env::var_os(name).is_some()) {
            command.env(key, value);
        }
        // Last: the administrator's value wins over the session's own.
        program.apply_env(&mut command);

        let mut child = crate::agent_process::on_worker(self.kind(), move || {
            crate::agent_process::spawn(command)
        })
        .await?
        .map_err(|error| HarnessError::Spawn {
            harness: self.kind(),
            message: format!("failed to spawn {}: {error}", install.path.display()),
        })?;
        let pid = child.id().ok_or_else(|| HarnessError::Spawn {
            harness: self.kind(),
            message: "claude exited before it reported a process id".into(),
        })?;

        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            signal_group(pid, GroupSignal::Kill);
            return Err(HarnessError::Spawn {
                harness: self.kind(),
                message: "claude was spawned without piped stdio".into(),
            });
        };

        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (stdin_tx, stdin_rx) = mpsc::channel(STDIN_CHANNEL_CAPACITY);
        let shared = Arc::new(Mutex::new(SharedState::new()));
        let stderr_ring = StderrRing::hiding(program.hidden_values());
        let shutting_down = Arc::new(AtomicBool::new(false));
        let deliberate_shutdown = Arc::new(AtomicBool::new(false));
        let interrupt_requested = Arc::new(AtomicBool::new(false));

        let close = SessionClose {
            pid,
            shutting_down: shutting_down.clone(),
        };
        let stdout_seen = Arc::new(AtomicBool::new(false));
        spawn_stdout_reader(
            crate::worker_lines::Lines::protocol(stdout, child.workload()),
            self.cost_parser(&spec),
            self.cost_anchors.clone(),
            shared.clone(),
            interrupt_requested.clone(),
            events_tx.clone(),
            stdin_tx.downgrade(),
            close.clone(),
            stdout_seen.clone(),
        );
        let stderr_drained = spawn_stderr_reader(stderr, stderr_ring.clone());
        let completion = Some(events_tx.downgrade());
        // The writer only reports through the stream; it does not keep it
        // open. The stream then ends once stdout closes and the process is
        // reaped, so the daemon settles a turn whose CLI is gone.
        let writer = spawn_stdin_writer(stdin, stdin_rx, events_tx.downgrade(), close);
        let supervisor = spawn_supervisor(
            child,
            Exited {
                stderr: stderr_ring.clone(),
                stderr_drained,
                stdout_seen,
            },
            deliberate_shutdown.clone(),
            events_tx,
        );

        Ok(Box::new(ClaudeCodeSession {
            native_steer: crate::opencode::parse_semver(&install.version)
                .is_some_and(|v| v >= (2, 1, 352)),
            completion,
            kind: self.kind(),
            stdin_tx: Some(stdin_tx),
            events_rx: Some(events_rx),
            supervisor: Some(supervisor),
            writer: Some(writer),
            pid,
            shutting_down,
            deliberate_shutdown,
            interrupt_requested,
            stop_gate: Arc::default(),
            stderr: stderr_ring,
            shared,
            mcp_config,
            instructions,
            snapshot_off,
            first_attachments: spec.attachments,
            first_send: true,
            remembers_grants: false,
            closed: false,
            control_seq: 0,
            fixed_permission_mode: spec.env_overrides.contains_key(ENV_PERMISSION_MODE),
            thread_mode: permission_mode(&spec.env_overrides, spec.runtime_mode),
            restore_plan: false,
            restored_mode: None,
        }))
    }
}

/// The session returned by [`ClaudeCodeHarness`].
pub struct ClaudeCodeSession {
    native_steer: bool,
    completion: Option<mpsc::WeakSender<HarnessEvent>>,
    kind: HarnessKind,
    stdin_tx: Option<mpsc::Sender<Vec<u8>>>,
    events_rx: Option<mpsc::Receiver<HarnessEvent>>,
    // The tasks are detached on purpose: the supervisor must outlive a dropped
    // session so it can reap the child after `Drop` signals it.
    supervisor: Option<tokio::task::JoinHandle<()>>,
    writer: Option<tokio::task::JoinHandle<()>>,
    pid: u32,
    shutting_down: Arc<AtomicBool>,
    deliberate_shutdown: Arc<AtomicBool>,
    interrupt_requested: Arc<AtomicBool>,
    stop_gate: Arc<StopGate>,
    stderr: StderrRing,
    shared: Arc<Mutex<SharedState>>,
    mcp_config: Option<tempfile::NamedTempFile>,
    /// The appended system prompt rein wrote for this session, kept until the
    /// session ends so the CLI can read it whenever it renders the prompt.
    instructions: Option<tempfile::NamedTempFile>,
    /// Started with `--system-prompt-snapshot off` (ADR-243).
    snapshot_off: bool,
    first_attachments: Vec<AttachmentRef>,
    first_send: bool,
    /// Whether the person allowed something for the rest of this session.
    remembers_grants: bool,
    closed: bool,
    control_seq: u64,
    /// The mode is pinned by an explicit environment override, so the thread
    /// control cannot change it.
    fixed_permission_mode: bool,
    /// The CLI permission mode the thread asks for. Claude can leave it by
    /// itself (`EnterPlanMode`, an approved plan); a plan approval and the
    /// next prompt put it back (ADR-156).
    thread_mode: Option<String>,
    // A plan approval can succeed without any subsequent status frame.
    // Restore explicitly on the next prompt even if the parser still
    // remembers Plan, and report only a confirmed restore.
    restore_plan: bool,
    restored_mode: Option<RuntimeMode>,
}

/// A permission prompt waiting for the person.
#[derive(Clone, Debug)]
struct PendingPermission {
    /// The tool that asks.
    tool: String,
    /// The input an approval sends back.
    input: serde_json::Value,
    /// What "Allow for this session" remembers, when it was offered.
    grant: Option<grant::SessionGrant>,
}

/// State the session exposes from the parser running on the stdout task.
#[derive(Debug)]
struct SharedState {
    admission: crate::admission::Admission,
    prompt_open: bool,
    session_id: Option<String>,
    model: Option<String>,
    tools: Vec<String>,
    state: AgentState,
    last_turn: Option<TurnReport>,
    touched_paths: Vec<String>,
    /// Control requests waiting for the CLI's `control_response`.
    ///
    /// The stdout task resolves one on the parsed frame; a request that is
    /// never answered times out in [`ClaudeCodeSession::send_control_request`].
    pending_controls: HashMap<String, tokio::sync::oneshot::Sender<ControlReply>>,
    /// The uuid of the most recent assistant message the CLI emitted.
    ///
    /// Claude Code names every message; the last one before a prompt is one
    /// kind of boundary a truncating resume keeps.
    last_assistant_uuid: Option<String>,
    /// The last entry in the provider's conversation chain that rein can name.
    ///
    /// A truncating resume keeps the named entry and everything before it, so
    /// this is the boundary the next prompt advances from. It is the tagged
    /// uuid of the prompt just sent until an assistant message replaces it: a
    /// kept turn that wrote no reply (stopped, or failed first) is still the
    /// last chain entry, and an assistant-only boundary would silently drop it
    /// from the provider while the thread still shows it.
    last_chain_uuid: Option<String>,
    /// The last kept chain entry before the prompt last written.
    ///
    /// Claude Code's truncating resume keeps the named entry and everything
    /// before it, so the boundary is the last chain entry that stays: the
    /// assistant reply that preceded the removed prompt, or that prompt itself
    /// when its turn wrote no reply. Kept here, not on the session, so a
    /// prompt Claude never ran can be taken back out of it (ADR-214).
    prompt_boundary: Option<String>,
    /// Whether the stdout reader has ended, so no reply can ever arrive.
    ///
    /// Set and read under the same lock as `pending_controls`: a request that
    /// arrives after the CLI is gone fails at once instead of waiting out its
    /// timeout.
    control_closed: bool,
    /// How many prompts rein has written, so the stdout task can tell its
    /// parser a turn of rein's is open before that turn's output arrives.
    prompts_sent: u64,
    /// Permission prompts waiting for the person, by request id.
    pending_permissions: HashMap<String, PendingPermission>,
    /// Prompts rein answered since the stdout task last looked, so its parser
    /// can mark the asking subagent as working again.
    answered_permissions: Vec<String>,
    /// A permission mode rein switched the CLI to, for the parser.
    permission_mode: Option<String>,
    /// The CLI's permission mode as the parser last knew it.
    cli_mode: Option<String>,
    /// The CLI's last `api_retry` in the running turn.
    api_retry: Option<ApiRetry>,
    /// The workflows the CLI reported, by task id, ended ones included.
    workflows: std::collections::BTreeMap<String, crate::NativeWorkflow>,
    /// Tagged prompts rein wrote that Claude has not started (ADR-214),
    /// oldest first.
    unstarted_prompts: std::collections::VecDeque<UnstartedPrompt>,
}

/// A tagged prompt rein wrote that Claude has not started yet (ADR-214).
#[derive(Clone, Debug, PartialEq, Eq)]
struct UnstartedPrompt {
    /// The uuid the prompt was written with.
    uuid: String,
    /// The chain head before this prompt was written: the boundary again
    /// if Claude never runs it, or the write fails.
    prior_chain: Option<String>,
    /// Whether Claude echoed the prompt, which opens its turn.
    echoed: bool,
}

impl SharedState {
    /// Takes a prompt Claude never ran (or that was never written) back out
    /// of the conversation chain, so no later boundary names it (ADR-214).
    ///
    /// A uuid Claude skipped either names an older transcript entry, so a
    /// resume cut there would drop the turns after it, or names nothing.
    fn forget_prompt(&mut self, dropped: &UnstartedPrompt) {
        let uuid = Some(dropped.uuid.as_str());
        if self.last_chain_uuid.as_deref() == uuid {
            self.last_chain_uuid = dropped.prior_chain.clone();
        }
        if self.prompt_boundary.as_deref() == uuid {
            self.prompt_boundary = dropped.prior_chain.clone();
        }
        for later in &mut self.unstarted_prompts {
            if later.prior_chain.as_deref() == uuid {
                later.prior_chain = dropped.prior_chain.clone();
            }
        }
    }

    /// Undoes the bookkeeping for a prompt whose write failed.
    fn unwritten(&mut self, uuid: &str) {
        if let Some(at) = self.unstarted_prompts.iter().position(|p| p.uuid == uuid) {
            let dropped = self.unstarted_prompts.remove(at).expect("in range");
            self.forget_prompt(&dropped);
        }
    }

    fn new() -> Self {
        Self {
            admission: Default::default(),
            prompt_open: false,
            session_id: None,
            model: None,
            tools: Vec::new(),
            state: AgentState::Idle,
            last_turn: None,
            touched_paths: Vec::new(),
            pending_controls: HashMap::new(),
            last_assistant_uuid: None,
            last_chain_uuid: None,
            prompt_boundary: None,
            control_closed: false,
            prompts_sent: 0,
            pending_permissions: HashMap::new(),
            answered_permissions: Vec::new(),
            permission_mode: None,
            cli_mode: None,
            api_retry: None,
            workflows: std::collections::BTreeMap::new(),
            unstarted_prompts: std::collections::VecDeque::new(),
        }
    }
}

impl ClaudeCodeSession {
    /// The harness-native session id, for `--resume` after a daemon restart.
    pub fn session_id(&self) -> Option<String> {
        lock(&self.shared).session_id.clone()
    }

    /// The model reported by the init frame.
    pub fn model(&self) -> Option<String> {
        lock(&self.shared).model.clone()
    }

    /// The tool inventory reported by the init frame.
    pub fn tools(&self) -> Vec<String> {
        lock(&self.shared).tools.clone()
    }

    /// The current agent-state hint derived from tool names.
    pub fn agent_state(&self) -> AgentState {
        lock(&self.shared).state
    }

    /// The most recent completed turn's fine-grained accounting.
    pub fn last_turn(&self) -> Option<TurnReport> {
        lock(&self.shared).last_turn.clone()
    }

    /// Paths touched by `Edit`/`Write`/`MultiEdit` in this session.
    pub fn touched_paths(&self) -> Vec<String> {
        lock(&self.shared).touched_paths.clone()
    }

    /// The CLI's last `api_retry` in the running turn: it is retrying a
    /// failed API request. Data for a stall watchdog; `None` once the turn's
    /// result arrived.
    pub fn last_api_retry(&self) -> Option<ApiRetry> {
        lock(&self.shared).api_retry.clone()
    }

    /// The tail of the child's stderr, for error surfaces.
    pub fn stderr_tail(&self) -> String {
        self.stderr.snapshot()
    }

    /// The child's process id (also its process-group id on Unix).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    async fn write_frame(&mut self, frame: Vec<u8>) -> Result<(), HarnessError> {
        let Some(sender) = &self.stdin_tx else {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "claude stdin is closed".into(),
            });
        };
        // stream-json input is newline-delimited; a frame without a newline is
        // buffered by the CLI and the turn appears to hang.
        sender.send(frame).await.map_err(|_| HarnessError::NotSent {
            harness: self.kind,
            message: "claude writer task has exited".into(),
        })
    }

    fn mark_state(&self, state: AgentState) {
        lock(&self.shared).state = state;
    }

    fn next_request_id(&mut self) -> String {
        self.control_seq = self.control_seq.wrapping_add(1);
        format!("rein-{}", self.control_seq)
    }

    /// Sends one `control_request` and waits for the CLI's answer.
    ///
    /// Claude Code replies with a `control_response` carrying the same
    /// `request_id`: a `success` means the CLI applied the switch, an `error`
    /// carries its own refusal message (for example a model the provider does
    /// not know). Reporting a setting the CLI refused would put a value in the
    /// thread summary the next turn never uses, so the refusal is returned as
    /// [`HarnessError::Unsupported`] and a CLI that does not answer in
    /// [`CONTROL_TIMEOUT`] is a transport failure.
    async fn send_control_request(
        &mut self,
        request: serde_json::Value,
    ) -> Result<(), HarnessError> {
        self.control_request_body(request).await.map(drop)
    }

    /// [`Self::send_control_request`], returning the body a success carried
    /// (`Value::Null` when it had none).
    async fn control_request_body(
        &mut self,
        request: serde_json::Value,
    ) -> Result<serde_json::Value, HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        let request_id = self.next_request_id();
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        {
            let mut state = lock(&self.shared);
            if state.control_closed {
                // The CLI's stdout already ended, so nothing will ever answer.
                // Failing here is the same answer every other waiting request
                // gets when the reader notices the end.
                return Err(HarnessError::Transport {
                    harness: self.kind,
                    message: "claude closed before answering a control request".into(),
                });
            }
            state.pending_controls.insert(request_id.clone(), reply_tx);
        }
        let frame = json!({
            "type": "control_request",
            "request_id": request_id,
            "request": request,
        });
        let bytes = match encode_frame(&frame) {
            Ok(bytes) => bytes,
            Err(error) => {
                lock(&self.shared).pending_controls.remove(&request_id);
                return Err(error);
            }
        };
        if let Err(error) = self.write_frame(bytes).await {
            lock(&self.shared).pending_controls.remove(&request_id);
            return Err(error);
        }

        let reply = match tokio::time::timeout(CONTROL_TIMEOUT, reply_rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => {
                return Err(HarnessError::Transport {
                    harness: self.kind,
                    message: "claude closed before answering a control request".into(),
                });
            }
            Err(_) => {
                lock(&self.shared).pending_controls.remove(&request_id);
                return Err(HarnessError::Transport {
                    harness: self.kind,
                    message: format!(
                        "claude did not answer a control request within {}s",
                        CONTROL_TIMEOUT.as_secs()
                    ),
                });
            }
        };
        match reply.error {
            None => Ok(reply.body.unwrap_or(serde_json::Value::Null)),
            Some(message) => Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: message,
            }),
        }
    }

    /// The effort the live process runs, as `get_settings` reports it in
    /// `applied.effort` (Claude Code 2.1.353). `None` when the CLI does not
    /// answer the request or names no applied effort.
    async fn applied_effort(&mut self) -> Option<String> {
        let body = self
            .control_request_body(json!({ "subtype": "get_settings" }))
            .await
            .ok()?;
        body.get("applied")?
            .get("effort")?
            .as_str()
            .map(str::to_owned)
    }
}

impl ClaudeCodeSession {
    /// Writes one prompt, tagging the user frame with the turn's prompt id.
    /// The mode an approved plan hands back to: the thread's own, unless
    /// that is plan mode or the CLI's `default`, which it goes to by itself.
    fn mode_after_plan(&self) -> Option<String> {
        self.thread_mode
            .clone()
            .filter(|mode| mode != "plan" && mode != "default")
    }

    /// Puts the thread's own mode back when Claude left it by itself: an
    /// `EnterPlanMode` the person never chose, or a plan approved while the
    /// thread is in plan mode. Only plan mode is undone, as T3 Code does, so
    /// a mode the person's own settings chose is left alone.
    async fn restore_thread_mode(&mut self) {
        let Some(wanted) = self.thread_mode.clone() else {
            return;
        };
        if !self.restore_plan {
            let Some(current) = lock(&self.shared).cli_mode.clone() else {
                return;
            };
            if (current == "plan") == (wanted == "plan") {
                return;
            }
        }
        match self
            .send_control_request(json!({
                "subtype": "set_permission_mode",
                "mode": wanted,
            }))
            .await
        {
            Ok(()) => {
                let mut shared = lock(&self.shared);
                shared.permission_mode = Some(wanted.clone());
                if self.restore_plan {
                    self.restored_mode = Some(RuntimeMode::Plan);
                    self.restore_plan = false;
                }
                shared.cli_mode = Some(wanted);
            }
            Err(error) => {
                tracing::warn!(
                    target: "rein_harness::claude",
                    %error,
                    "could not put the thread's permission mode back"
                );
            }
        }
    }

    async fn send_with_prompt(
        &mut self,
        input: UserInput,
        prompt_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        self.stop_gate.prepare(&self.interrupt_requested);
        self.restore_thread_mode().await;

        let mut attachments = input.attachments;
        if self.first_send {
            attachments.extend(self.first_attachments.iter().cloned());
        }

        // A tag asks for a uuid a rewind can name. Each write gets a fresh
        // one: a prompt written again onto its resumed conversation under a
        // uuid the transcript holds would be skipped (ADR-214).
        let prompt_uuid = prompt_id
            .filter(|id| !id.trim().is_empty())
            .map(|_| fresh_message_uuid());
        let frame = user_frame(input.text, attachments, prompt_uuid.clone()).await?;
        // After the last wait before the write: a Stop during any of them
        // must keep the prompt from Claude.
        let (stop_gate, stopped) = (self.stop_gate.clone(), self.interrupt_requested.clone());
        let kind = self.kind;
        stop_gate
            .write(&stopped, self.write_prompt(frame, prompt_uuid))
            .await
            .unwrap_or_else(|| {
                Err(HarnessError::NotSent {
                    harness: kind,
                    message: "stopped before sending the prompt".into(),
                })
            })
    }

    /// Records a prompt and queues its frame.
    async fn write_prompt(
        &mut self,
        frame: Vec<u8>,
        prompt_uuid: Option<String>,
    ) -> Result<(), HarnessError> {
        self.first_send = false;
        // The last kept chain entry is the boundary a truncating resume cuts
        // at. It is the previous turn's assistant reply, or the previous prompt
        // itself when that turn wrote none: cutting at an assistant-only
        // boundary would drop that kept prompt from the provider.
        {
            let mut state = lock(&self.shared);
            state.prompt_boundary = state.last_chain_uuid.clone();
            if let Some(uuid) = &prompt_uuid {
                let prior_chain = state.last_chain_uuid.replace(uuid.clone());
                if state.unstarted_prompts.len() >= MAX_UNSTARTED_PROMPTS {
                    state.unstarted_prompts.pop_front();
                }
                state.unstarted_prompts.push_back(UnstartedPrompt {
                    uuid: uuid.clone(),
                    prior_chain,
                    echoed: false,
                });
            }
            // Counted before the write: the reply can be on stdout before
            // the write returns, and it must not read as a turn Claude
            // started by itself.
            state.prompt_open = true;
            state.prompts_sent = state.prompts_sent.wrapping_add(1);
        }
        if let Err(error) = self.write_frame(frame).await {
            // Never written, so Claude can say nothing about it, and the
            // chain still ends where it did.
            if let Some(uuid) = &prompt_uuid {
                lock(&self.shared).unwritten(uuid);
            }
            return Err(error);
        }
        self.mark_state(AgentState::Thinking);
        Ok(())
    }
}

#[async_trait]
impl HarnessSession for ClaudeCodeSession {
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

    // Claude takes a `priority: "next"` command only at a tool boundary or
    // after the running turn's `result`, which can be minutes away. The write
    // returns as soon as stdin took the frame; the reader answers it later
    // with a `SteerReceipt` and holds a completed `result` until then
    // (ADR-183).
    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<crate::SteerWrite, HarnessError> {
        if !self.native_steer || input.text.trim_start().starts_with('/') {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "steering a running turn".into(),
            });
        }
        let id = fresh_message_uuid();
        let bytes = user_frame(input.text, input.attachments, Some(id.clone())).await?;
        let mut frame: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| HarnessError::Protocol {
                harness: self.kind,
                message: e.to_string(),
            })?;
        frame["priority"] = json!("next");
        let bytes = encode_frame(&frame)?;
        {
            let mut state = lock(&self.shared);
            if !state.prompt_open || self.interrupt_requested.load(Ordering::SeqCst) {
                return Err(HarnessError::NotSent {
                    harness: self.kind,
                    message: "Claude already ended the turn".into(),
                });
            }
            state.admission.begin(id.clone(), steer_id.to_owned());
        }
        let (stop_gate, stopped) = (self.stop_gate.clone(), self.interrupt_requested.clone());
        let kind = self.kind;
        let written = stop_gate
            .write(&stopped, self.write_frame(bytes))
            .await
            .unwrap_or_else(|| {
                Err(HarnessError::NotSent {
                    harness: kind,
                    message: "stopped before sending the steer".into(),
                })
            });
        match written {
            Ok(()) => Ok(crate::SteerWrite::Pending),
            Err(error) => {
                let held = {
                    let mut state = lock(&self.shared);
                    let held = state.admission.withdraw(&id);
                    if held.is_some() {
                        state.prompt_open = false;
                    }
                    held
                };
                if let Some(event) = held
                    && let Some(tx) = self.completion.as_ref().and_then(|tx| tx.upgrade())
                {
                    let _ = tx.send(event).await;
                }
                Err(error)
            }
        }
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn instruction_channel_applied(&self) -> bool {
        self.instructions.is_some()
    }

    fn system_prompt_snapshot_off(&self) -> bool {
        self.snapshot_off
    }

    fn compacts_on_overflow(&self) -> bool {
        // `/compact` in a stream-json prompt compacts in place (VT-10).
        true
    }

    fn kind(&self) -> HarnessKind {
        self.kind
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        self.send_with_prompt(input, None).await
    }

    async fn send_tagged(
        &mut self,
        input: UserInput,
        prompt_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        self.send_with_prompt(input, prompt_id).await
    }

    fn provider_turn(&self) -> crate::ProviderTurn {
        crate::ProviderTurn {
            last_message_id: lock(&self.shared).prompt_boundary.clone(),
            ..crate::ProviderTurn::default()
        }
    }

    fn interrupt_handle(&self) -> Option<crate::InterruptHandle> {
        let kind = self.kind;
        let sender = self.stdin_tx.as_ref()?.downgrade();
        let interrupt_requested = self.interrupt_requested.clone();
        let stop_gate = self.stop_gate.clone();
        let shared = self.shared.clone();
        let completion = self.completion.clone();
        Some(crate::InterruptHandle::new(move || {
            let interrupt_requested = interrupt_requested.clone();
            let stop_gate = stop_gate.clone();
            let sender = sender.upgrade();
            let shared = shared.clone();
            let completion = completion.as_ref().and_then(|tx| tx.upgrade());
            async move {
                // Sent to Claude either way: it can be running a turn it
                // began by itself while rein's prompt is prepared.
                stop_gate.stop(&interrupt_requested);
                // The turn already ended and only a steer kept its result.
                // A Stop drops what Claude has not read yet (T3 marks it
                // cancelled), so the held result settles the turn now
                // instead of waiting for an answer the interrupt prevents.
                let released = {
                    let mut state = lock(&shared);
                    if state.admission.holds() {
                        state.prompt_open = false;
                        state.admission.close()
                    } else {
                        Vec::new()
                    }
                };
                if let Some(tx) = completion {
                    for event in released {
                        let _ = tx.send(event).await;
                    }
                }
                let frame = json!({"type":"control_request","request_id":format!("rein-stop-{}",rand::random::<u64>()),"request":{"subtype":"interrupt"}});
                let bytes = encode_frame(&frame)?;
                let Some(sender) = sender else { return Ok(()) };
                sender
                    .send(bytes)
                    .await
                    .map_err(|_| HarnessError::Transport {
                        harness: kind,
                        message: "Claude interrupt writer closed".into(),
                    })
            }
        }))
    }

    fn approval_mode(&self, id: &str, decision: ApprovalDecision) -> Option<RuntimeMode> {
        if decision != ApprovalDecision::Approve
            || lock(&self.shared).pending_permissions.get(id)?.tool != protocol::EXIT_PLAN_TOOL
        {
            return None;
        }
        Some(match self.mode_after_plan().as_deref() {
            None | Some("manual") => RuntimeMode::ApprovalRequired,
            Some("acceptEdits") => RuntimeMode::AutoAcceptEdits,
            _ => RuntimeMode::FullAccess,
        })
    }

    fn take_restored_mode(&mut self) -> Option<RuntimeMode> {
        self.restored_mode.take()
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        let Some(PendingPermission { tool, input, grant }) = lock(&self.shared)
            .pending_permissions
            .get(approval_id)
            .cloned()
        else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!(
                    "answering approval {approval_id}: Claude is not waiting for it any more"
                ),
            });
        };
        if tool == protocol::EXIT_PLAN_TOOL
            && decision == ApprovalDecision::Approve
            && self.thread_mode.as_deref() == Some("plan")
        {
            self.restore_plan = true;
        }
        let restore = self.mode_after_plan();
        let remember = grant
            .filter(|_| decision == ApprovalDecision::Approve)
            .filter(|_| option_id == Some(ALLOW_SESSION_OPTION))
            .map(|grant| grant.updates);
        // Set before the write: a lost reply may still have reached Claude.
        self.remembers_grants |= remember.is_some();
        let frame = permission_answer(
            approval_id,
            decision,
            &Ask {
                tool: &tool,
                input,
                answer: option_id,
                restore_mode: restore.as_deref(),
                remember,
            },
        );
        self.write_frame(encode_frame(&frame)?).await?;
        let mut shared = lock(&self.shared);
        shared.pending_permissions.remove(approval_id);
        shared.answered_permissions.push(approval_id.to_owned());
        Ok(())
    }

    async fn stop_native_subagent(&mut self, task_id: &str) -> Result<(), HarnessError> {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "stopping a subagent without an id".into(),
            });
        }
        // Probed against 2.1.346: the CLI kills the task, withdraws its open
        // prompts and reports it `stopped` in a `task_notification`.
        self.send_control_request(json!({
            "subtype": "stop_task",
            "task_id": task_id,
        }))
        .await
    }

    fn native_workflows(&self) -> Option<Vec<crate::NativeWorkflow>> {
        Some(lock(&self.shared).workflows.values().cloned().collect())
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        match self.events_rx.take() {
            Some(receiver) => ReceiverStream::new(receiver).boxed(),
            None => futures::stream::empty().boxed(),
        }
    }

    fn session_id(&self) -> Option<String> {
        ClaudeCodeSession::session_id(self)
    }

    fn agent_state(&self) -> AgentState {
        ClaudeCodeSession::agent_state(self)
    }

    fn last_turn(&self) -> Option<TurnReport> {
        ClaudeCodeSession::last_turn(self)
    }

    fn touched_paths(&self) -> Vec<String> {
        ClaudeCodeSession::touched_paths(self)
    }

    fn stderr_tail(&self) -> String {
        ClaudeCodeSession::stderr_tail(self)
    }

    async fn set_runtime_mode(&mut self, mode: RuntimeMode) -> Result<(), HarnessError> {
        if self.fixed_permission_mode {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!(
                    "changing the permission mode; {ENV_PERMISSION_MODE} pins it for this thread"
                ),
            });
        }
        self.send_control_request(json!({
            "subtype": "set_permission_mode",
            "mode": mode_for_runtime(mode),
        }))
        .await?;
        lock(&self.shared).permission_mode = Some(mode_for_runtime(mode).to_owned());
        self.thread_mode = Some(mode_for_runtime(mode).to_owned());
        self.restore_plan = false;
        // Claude keeps its remembered permissions in plan mode, and would
        // change files without asking. A fresh session has none.
        if mode == RuntimeMode::Plan && self.remembers_grants {
            return Err(HarnessError::Deferred {
                harness: self.kind,
                feature: "plan mode without this session's remembered permissions".into(),
            });
        }
        Ok(())
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "an empty model".into(),
            });
        }
        // `default` is the CLI's own alias and really switches back to the
        // model the CLI would pick (verified against 2.1.329: the reply names
        // the resulting model). Skipping the request would leave the live
        // session on the old model while the summary claimed the default.
        self.send_control_request(json!({
            "subtype": "set_model",
            "model": model,
        }))
        .await
    }

    /// Applies a reasoning effort to the live process (ADR-228).
    ///
    /// Effort used to be only the launch flag `--effort`, so every change
    /// replaced the process and ended the background agents, commands and
    /// Monitors running inside it. Claude Code takes it in place with the
    /// `apply_flag_settings` control request (`settings.effortLevel`, checked
    /// against 2.1.353), as T3 Code does through the SDK (t3code #19341).
    ///
    /// The CLI answers `success` even for a value it ignores (2.1.353 does so
    /// for an effort it does not know), so the change counts as applied only
    /// once `get_settings` reports it in `applied.effort`. Anything else (a
    /// refusal, no answer, a CLI without the request or without an `applied`
    /// block, a different effort reported) has the next session apply it.
    ///
    /// Clearing the effort is not sent in place either: on 2.1.353
    /// `effortLevel: null` sets the live process to `medium`, which need not
    /// be what a session started without `--effort` runs, so a fresh session
    /// applies it.
    async fn set_reasoning_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        let Some(effort) = effort.map(str::trim).filter(|effort| !effort.is_empty()) else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "clearing the reasoning effort on a live session".into(),
            });
        };
        let deferred = HarnessError::Deferred {
            harness: self.kind,
            feature: format!("reasoning effort `{effort}`"),
        };
        if let Err(error) = self
            .send_control_request(json!({
                "subtype": "apply_flag_settings",
                "settings": { "effortLevel": effort },
            }))
            .await
        {
            tracing::debug!(
                target: "rein_harness::claude",
                %error,
                "the live process did not take the effort; the next session applies it"
            );
            return Err(deferred);
        }
        match self.applied_effort().await {
            Some(applied) if applied == effort => Ok(()),
            applied => {
                tracing::debug!(
                    target: "rein_harness::claude",
                    ?applied,
                    wanted = effort,
                    "the live process does not report the effort; the next session applies it"
                );
                Err(deferred)
            }
        }
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.deliberate_shutdown.store(true, Ordering::SeqCst);
        self.shutting_down.store(true, Ordering::SeqCst);

        // Closing the stdin channel ends the writer task, which drops the
        // child's stdin and lets Claude Code exit between turns.
        self.stdin_tx.take();
        signal_group(self.pid, GroupSignal::Terminate);

        if let Some(mut supervisor) = self.supervisor.take() {
            match tokio::time::timeout(SHUTDOWN_GRACE, &mut supervisor).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(target: "rein_harness::claude", %error, "claude supervisor task failed");
                }
                Err(_) => {
                    signal_group(self.pid, GroupSignal::Kill);
                    match tokio::time::timeout(KILL_GRACE, &mut supervisor).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(target: "rein_harness::claude", %error, "claude supervisor task failed after kill");
                        }
                        Err(_) => supervisor.abort(),
                    }
                }
            }
        }
        if let Some(writer) = self.writer.take() {
            writer.abort();
        }
        // Dropping the temp file removes the MCP config from disk.
        self.mcp_config.take();
        Ok(())
    }
}

impl Drop for ClaudeCodeSession {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // Best effort: never leave an orphaned claude (ADR-021). The detached
        // supervisor reaps the child, so no zombie remains.
        self.deliberate_shutdown.store(true, Ordering::SeqCst);
        self.shutting_down.store(true, Ordering::SeqCst);
        signal_group(self.pid, GroupSignal::Kill);
    }
}

/// A broken pipe or unreadable stream ends the session. Tag the report so
/// the daemon merges it with EOF and any concurrent prompt failure.
#[derive(Clone)]
struct SessionClose {
    /// The CLI's process (group) id.
    pid: u32,
    /// The first pipe failure stops further writes. The supervisor can
    /// still report the exit status and stderr behind that failure.
    shutting_down: Arc<AtomicBool>,
}

impl SessionClose {
    async fn answer_controls(
        &self,
        stdin: &mpsc::WeakSender<Vec<u8>>,
        answers: Vec<serde_json::Value>,
        events_tx: &mpsc::Sender<HarnessEvent>,
        events: &mut Vec<HarnessEvent>,
    ) -> bool {
        for answer in answers {
            if !send_auto_answer(stdin, &answer).await {
                for event in events.drain(..) {
                    let _ = events_tx.send(event).await;
                }
                self.fail(events_tx, TransportCloseKind::Write,
                    "Could not send a control reply to Claude before the connection closed or timed out.".into()).await;
                return false;
            }
        }
        true
    }

    async fn fail(
        &self,
        events: &mpsc::Sender<HarnessEvent>,
        kind: TransportCloseKind,
        message: String,
    ) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        signal_group(self.pid, GroupSignal::Kill);
        let _ = events
            .send(HarnessEvent::TransportClosed {
                kind,
                message,
                retryable: false,
                reset_at: None,
            })
            .await;
    }
}

/// Wait for room without holding the session lock. If the CLI fills both
/// pipes without reading, the bounded wait breaks the deadlock.
async fn send_auto_answer(stdin: &mpsc::WeakSender<Vec<u8>>, answer: &serde_json::Value) -> bool {
    let (Some(sender), Ok(bytes)) = (stdin.upgrade(), encode_frame(answer)) else {
        return false;
    };
    sender.send_timeout(bytes, CONTROL_TIMEOUT).await.is_ok()
}

#[allow(clippy::too_many_arguments)]
fn spawn_stdout_reader(
    mut lines: crate::worker_lines::Lines<tokio::process::ChildStdout>,
    mut parser: ClaudeStreamParser,
    cost_anchors: cost::CostAnchors,
    shared: Arc<Mutex<SharedState>>,
    interrupt_requested: Arc<AtomicBool>,
    events_tx: mpsc::Sender<HarnessEvent>,
    stdin: mpsc::WeakSender<Vec<u8>>,
    close: SessionClose,
    stdout_seen: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut cost_anchor = parser.cost_anchor();
        let mut prompts_seen = 0u64;
        let mut carry = InterruptCarry::default();
        let mut reinterrupts = 0u64;
        'read: loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => {
                    if !line.trim().is_empty() {
                        stdout_seen.store(true, Ordering::SeqCst);
                    }
                    line
                }
                Ok(None) => break 'read,
                Err(error) => {
                    close
                        .fail(
                            &events_tx,
                            TransportCloseKind::Read,
                            format!("failed reading claude stdout: {error}"),
                        )
                        .await;
                    break 'read;
                }
            };

            let (prompts_sent, answered, mode) = {
                let mut state = lock(&shared);
                (
                    state.prompts_sent,
                    std::mem::take(&mut state.answered_permissions),
                    state.permission_mode.take(),
                )
            };
            if prompts_sent != prompts_seen {
                prompts_seen = prompts_sent;
                parser.note_prompt_sent();
            }
            if let Some(mode) = mode {
                parser.set_permission_mode(&mode);
            }
            // A subagent rein answered for is working again.
            let mut answered_events = Vec::new();
            for request_id in answered {
                answered_events.extend(parser.permission_answered(&request_id));
            }
            if let Some(uuid) = replayed_uuid(&line)
                && let Some(live) = lock(&shared).admission.steer_live(&uuid)
            {
                parser.mark_steer_echo(live);
            }
            let echoes_before = parser.prompt_turns_started();
            let mut events = answered_events;
            events.extend(parser.push_line(&line));
            if parser.stray_lines_in_a_row() >= STRAY_LINE_LIMIT {
                tracing::warn!(
                    target: "rein_harness::claude",
                    lines = STRAY_LINE_LIMIT,
                    "Claude stopped speaking its protocol; ending the session"
                );
                for event in events {
                    let _ = events_tx.send(event).await;
                }
                close.fail(&events_tx, TransportCloseKind::Read, format!(
                    "Claude wrote {STRAY_LINE_LIMIT} lines in a row that are not its protocol, so rein ended the session. Something on this computer may print to Claude's output (a shell wrapper or shim)."
                )).await;
                break 'read;
            }
            // A prompt Claude marks done without starting never runs: its turn
            // fails now instead of waiting out the silence watchdog (ADR-214).
            // Its uuid leaves the conversation chain, so no later boundary
            // names an entry Claude skipped.
            let not_run = {
                let mut state = lock(&shared);
                let dropped = prompt_not_run(&line, &mut state.unstarted_prompts);
                if let Some(dropped) = &dropped {
                    state.forget_prompt(dropped);
                }
                dropped
            };
            if let Some(dropped) = not_run {
                tracing::warn!(
                    target: "rein_harness::claude",
                    "Claude completed a prompt without starting a turn for it"
                );
                // A pending Stop settles the turn as stopped below; it needs
                // no "send it again" error beside it.
                events.extend(
                    parser
                        .prompt_not_run(dropped.echoed, interrupt_requested.load(Ordering::SeqCst)),
                );
            }
            if !close
                .answer_controls(&stdin, parser.take_auto_answers(), &events_tx, &mut events)
                .await
            {
                break 'read;
            }
            let prompt_turn_started = parser.prompt_turns_started() > echoes_before;
            // A Stop that landed on a turn Claude started by itself, while a
            // prompt of rein's waited behind it, was meant for that prompt:
            // send it again as the prompt's turn starts.
            if carry.on_prompt_turn(prompt_turn_started)
                && let Some(sender) = stdin.upgrade()
            {
                reinterrupts += 1;
                let frame = json!({
                    "type": "control_request",
                    "request_id": format!("rein-carried-interrupt-{reinterrupts}"),
                    "request": { "subtype": "interrupt" }
                });
                if let Ok(bytes) = encode_frame(&frame) {
                    let _ = sender.try_send(bytes);
                }
            }
            // A control reply is not a turn event; it answers the request that
            // is waiting in `send_control_request`.
            if let Some(reply) = parse_control_response(&line)
                && let Some(sender) = lock(&shared).pending_controls.remove(&reply.request_id)
            {
                let _ = sender.send(reply);
            }
            {
                let mut state = lock(&shared);
                // Keep what an approval sends back; a withdrawn prompt can no
                // longer be answered.
                for event in &events {
                    match event {
                        HarnessEvent::ApprovalRequested { approval_id, .. } => {
                            if let Some((tool, input)) = parser.permission_request(approval_id) {
                                let pending = PendingPermission {
                                    tool: tool.to_owned(),
                                    input: input.clone(),
                                    grant: parser.session_grant(approval_id).cloned(),
                                };
                                state
                                    .pending_permissions
                                    .insert(approval_id.clone(), pending);
                            }
                        }
                        HarnessEvent::ApprovalWithdrawn { approval_id } => {
                            state.pending_permissions.remove(approval_id);
                        }
                        _ => {}
                    }
                }
                state.cli_mode = parser.permission_mode().map(str::to_string);
                state.session_id = parser.session_id().map(str::to_string);
                // A result moved the session's cost total: the next process
                // that resumes this session counts from here.
                if parser.cost_anchor() != cost_anchor {
                    cost_anchor = parser.cost_anchor();
                    if let (Some(session_id), Some(anchor)) = (parser.session_id(), cost_anchor) {
                        cost_anchors.set(session_id, anchor);
                    }
                }
                state.model = parser.model().map(str::to_string);
                state.tools = parser.tools().to_vec();
                state.state = parser.agent_state();
                // Append-only: copied only when a path was added.
                if state.touched_paths.len() != parser.touched_paths().len() {
                    state.touched_paths = parser.touched_paths().to_vec();
                }
                state.last_turn = parser.last_turn().cloned();
                if state.api_retry.as_ref() != parser.last_api_retry() {
                    state.api_retry = parser.last_api_retry().cloned();
                }
                if state.workflows != *parser.workflows() {
                    state.workflows = parser.workflows().clone();
                }
                let assistant = parser.last_assistant_uuid().map(str::to_string);
                if assistant != state.last_assistant_uuid {
                    state.last_assistant_uuid = assistant.clone();
                    // A new assistant message is the newest chain entry. When
                    // the parser has none, the prompt just sent stays the
                    // boundary instead of falling back to an older reply.
                    if assistant.is_some() {
                        state.last_chain_uuid = assistant;
                    }
                }
            }

            carry.on_events(&mut events, &interrupt_requested, parser.queued_prompts());
            {
                let mut state = lock(&shared);
                let receipts: Vec<(String, bool)> = state
                    .admission
                    .pending_ids()
                    .filter_map(|id| steer_receipt(&line, id).map(|read| (id.to_owned(), read)))
                    .collect();
                // A steer Claude starts after the held `result` continues
                // rein's turn; its output is not a turn Claude began itself.
                if receipts.iter().any(|(_, read)| *read) && !parser.turn_open() {
                    parser.continue_for_steer();
                }
                state.admission.observe(receipts, &mut events);
                if events
                    .iter()
                    .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
                {
                    state.prompt_open = false;
                }
            }

            for event in events {
                if events_tx.send(event).await.is_err() {
                    // Nobody is left to carry these events, but the control
                    // waiters still need the end reported.
                    break 'read;
                }
            }
        }

        // The CLI is gone (stdout ended or the read failed): every control
        // request still waiting can never be answered. Dropping their senders
        // fails them all at once instead of leaving each to its timeout.
        let unread = {
            let mut state = lock(&shared);
            state.control_closed = true;
            state.pending_controls.clear();
            state.admission.close()
        };
        // The CLI is gone, and the steers it never read with it: each goes
        // back to the queue front, and a result one held settles the turn.
        for event in unread {
            let _ = events_tx.send(event).await;
        }
    })
}

/// What happens to a Stop when a turn's result arrives.
///
/// The CLI reports an interrupted turn as an error result; the person's Stop
/// wins on the wire, so that result is reported as interrupted and the Stop is
/// spent. One case keeps it: a turn Claude started by itself ended while a
/// prompt of rein's waited behind it in the CLI. The daemon's Stop was for
/// that prompt's turn (the turn it shows), so the Stop stays armed for that
/// turn's result and the interrupt is sent again as that turn starts.
#[derive(Debug, Default)]
struct InterruptCarry {
    /// The Stop was carried past a provider turn; interrupt the next turn of
    /// rein's when it starts.
    pending: bool,
}

impl InterruptCarry {
    /// Applies a requested Stop to the results among `events`.
    fn on_events(
        &mut self,
        events: &mut [HarnessEvent],
        interrupt_requested: &AtomicBool,
        queued_prompts: u32,
    ) {
        if !interrupt_requested.load(Ordering::SeqCst) {
            return;
        }
        for event in events.iter_mut() {
            match event {
                HarnessEvent::ProviderTurnCompleted { status, .. } if queued_prompts > 0 => {
                    // Interrupted, but the Stop belongs to the prompt behind it.
                    *status = TurnStatus::Interrupted;
                    self.pending = true;
                }
                HarnessEvent::TurnCompleted { status, .. }
                | HarnessEvent::ProviderTurnCompleted { status, .. } => {
                    *status = TurnStatus::Interrupted;
                    interrupt_requested.store(false, Ordering::SeqCst);
                    self.pending = false;
                }
                _ => {}
            }
        }
    }

    /// Whether to send the carried interrupt now: a turn of rein's started.
    fn on_prompt_turn(&mut self, started: bool) -> bool {
        started && std::mem::take(&mut self.pending)
    }
}

/// The uuid of a replayed user frame, the echo Claude writes as it takes a
/// prompt or a steer up.
fn replayed_uuid(line: &str) -> Option<String> {
    if !line.contains("\"isReplay\"") {
        return None;
    }
    let frame: serde_json::Value = serde_json::from_str(line).ok()?;
    (frame["type"] == "user" && frame["isReplay"] == true)
        .then(|| frame["uuid"].as_str().map(str::to_owned))
        .flatten()
}

/// Reads one stdout line for the lifecycle of rein's unstarted prompts.
///
/// `started` (or `cancelled`, `discarded`, `refused`, or a `result` naming
/// the prompt) settles what Claude did with it. `completed` for a prompt still
/// in the list means Claude finished it without running a turn: Claude Code
/// 2.1.353 does this for a prompt whose uuid its transcript already holds,
/// writing only the echo and that `completed`; t3code saw it without the
/// echo. Returns that prompt then. The echo alone proves nothing, since it
/// comes in that case too, but it is noted: it opened the prompt's turn.
fn prompt_not_run(
    line: &str,
    unstarted: &mut std::collections::VecDeque<UnstartedPrompt>,
) -> Option<UnstartedPrompt> {
    if !unstarted
        .iter()
        .any(|prompt| line.contains(prompt.uuid.as_str()))
    {
        return None;
    }
    let frame = serde_json::from_str::<serde_json::Value>(line).ok()?;
    match frame["type"].as_str() {
        Some("command_lifecycle") => {
            let at = frame["command_uuid"]
                .as_str()
                .and_then(|id| unstarted.iter().position(|known| known.uuid == id))?;
            match frame["state"].as_str() {
                Some("completed") => unstarted.remove(at),
                Some("started" | "cancelled" | "discarded" | "refused") => {
                    unstarted.remove(at);
                    None
                }
                _ => None,
            }
        }
        Some("user") if frame["isReplay"] == true => {
            if let Some(prompt) = unstarted
                .iter_mut()
                .find(|prompt| frame["uuid"] == prompt.uuid.as_str())
            {
                prompt.echoed = true;
            }
            None
        }
        Some("result") => {
            unstarted.retain(|prompt| {
                let id = prompt.uuid.as_str();
                frame["user_message_uuid"] != id
                    && !frame["user_message_uuids"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|value| value == id))
            });
            None
        }
        _ => None,
    }
}

// A command can complete without ever being started. Only its own
// lifecycle or echo identifies the prompt. An unrelated init does not.
fn steer_receipt(line: &str, id: &str) -> Option<bool> {
    if !line.contains(id) {
        return None;
    }
    let frame: serde_json::Value = serde_json::from_str(line).ok()?;
    match frame["type"].as_str()? {
        "command_lifecycle" if frame["command_uuid"] == id => match frame["state"].as_str()? {
            "started" => Some(true),
            "cancelled" | "discarded" | "refused" => Some(false),
            _ => None,
        },
        "user" if frame["uuid"] == id && frame["isReplay"] == true => Some(true),
        "result"
            if frame["user_message_uuid"] == id
                || frame["user_message_uuids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|value| value == id)) =>
        {
            Some(true)
        }
        _ => None,
    }
}

fn spawn_stderr_reader(
    stderr: tokio::process::ChildStderr,
    ring: StderrRing,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = crate::worker_lines::Lines::stderr(stderr);
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => ring.push(&line),
                Ok(None) => break,
                Err(error) => {
                    ring.push(&format!("failed reading claude stderr: {error}"));
                    break;
                }
            }
        }
    })
}

fn spawn_stdin_writer(
    mut stdin: tokio::process::ChildStdin,
    mut frames: mpsc::Receiver<Vec<u8>>,
    events_tx: mpsc::WeakSender<HarnessEvent>,
    close: SessionClose,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            let write = async {
                stdin.write_all(&frame).await?;
                stdin.flush().await
            };
            if let Err(error) = write.await {
                if let Some(events) = events_tx.upgrade() {
                    close
                        .fail(
                            &events,
                            TransportCloseKind::Write,
                            format!("failed writing to claude stdin: {error}"),
                        )
                        .await;
                }
                break;
            }
        }
        // Dropping `stdin` sends EOF, which is how a clean shutdown starts.
    })
}

/// What the supervisor reads once the CLI has exited.
struct Exited {
    /// The CLI's stderr tail.
    stderr: StderrRing,
    /// The stderr reader, which ends once the pipe is drained.
    stderr_drained: tokio::task::JoinHandle<()>,
    /// Whether the CLI wrote anything on stdout.
    stdout_seen: Arc<AtomicBool>,
}

/// How long an exit report waits for the CLI's stderr to drain. A process the
/// CLI left behind can hold the pipe open, so the wait is bounded.
const STDERR_DRAIN_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Claude Code's answer to a `--resume` whose conversation is gone, on stderr
/// and as the first entry of a result's `errors[]` (t3code #37610).
pub(crate) const CONVERSATION_NOT_FOUND: &str = "No conversation found with session ID";

fn spawn_supervisor(
    mut child: crate::agent_process::Child,
    exited: Exited,
    deliberate_shutdown: Arc<AtomicBool>,
    events_tx: mpsc::Sender<HarnessEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let status = child.wait().await;
        let Exited {
            stderr,
            stderr_drained,
            stdout_seen,
        } = exited;
        if !deliberate_shutdown.load(Ordering::SeqCst) {
            if matches!(&status, Ok(status) if !status.success()) {
                // The reason is on stderr, which can still be in the pipe.
                let _ = tokio::time::timeout(STDERR_DRAIN_WAIT, stderr_drained).await;
            }
            let event = match &status {
                Ok(status) if !status.success() => {
                    let tail = stderr.snapshot();
                    // A dead `--resume` exits before the CLI says anything on
                    // stdout, naming the session on stderr. Only that exact
                    // answer, before any output, means the conversation is
                    // gone (ADR-200); the daemon then continues the turn on a
                    // fresh session with the thread's history.
                    if !stdout_seen.load(Ordering::SeqCst) && tail.contains(CONVERSATION_NOT_FOUND)
                    {
                        let _ = events_tx
                            .send(HarnessEvent::ResumeGone {
                                message: tail.clone(),
                            })
                            .await;
                    }
                    let message = if tail.is_empty() {
                        format!("claude exited with {status}")
                    } else {
                        format!("claude exited with {status}: {tail}")
                    };
                    Some(HarnessEvent::TransportClosed {
                        kind: TransportCloseKind::Exit,
                        reset_at: None,
                        message,
                        retryable: false,
                    })
                }
                Err(error) => Some(HarnessEvent::TransportClosed {
                    kind: TransportCloseKind::Exit,
                    reset_at: None,
                    message: format!("failed to wait for claude: {error}"),
                    retryable: false,
                }),
                _ => None,
            };
            if let Some(event) = event {
                let _ = events_tx.send(event).await;
            }
        }
        // Dropping the last sender ends the event stream.
    })
}

/// Builds the stream-json user frame for one turn.
///
/// Images become native `base64` blocks (with the absolute path also stated in
/// the prompt text, so the model can refer to the file); every other
/// attachment is delivered as a path reference, which is the matrix in
/// ADR-008. A large image is fitted for its block, and one that is unreadable
/// or in a format Claude does not take degrades to the path reference rather
/// than failing this turn and every later one (ADR-253). Blocking when there
/// are images: it decodes them.
pub fn build_user_frame(
    text: &str,
    attachments: &[AttachmentRef],
    prompt_id: Option<&str>,
) -> Result<Vec<u8>, HarnessError> {
    let mut blocks = Vec::new();
    let mut path_lines = Vec::new();
    let mut native_blocks = Vec::new();
    let mut images = crate::attachments::ImageBudget::default();

    for attachment in attachments {
        if let Some(image) = images.take(attachment) {
            native_blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": image.media_type,
                    "data": base64::engine::general_purpose::STANDARD.encode(&image.bytes),
                }
            }));
        }
        path_lines.push(crate::attachments::path_line(attachment));
    }

    let mut full_text = text.to_string();
    if !path_lines.is_empty() {
        if !full_text.is_empty() {
            full_text.push('\n');
        }
        full_text.push_str(&path_lines.join("\n"));
    }
    if !full_text.is_empty() {
        blocks.push(json!({"type": "text", "text": full_text}));
    }
    blocks.extend(native_blocks);

    let mut frame = json!({
        "type": "user",
        "message": { "role": "user", "content": blocks }
    });
    // Claude Code records this as the user message's uuid. A later
    // `--resume-session-at` names it to drop that turn and everything after.
    if let Some(prompt_id) = prompt_id.filter(|id| !id.trim().is_empty()) {
        frame["uuid"] = json!(prompt_id);
    }
    encode_frame(&frame)
}

/// [`build_user_frame`], off the async workers while it reads images.
async fn user_frame(
    text: String,
    attachments: Vec<AttachmentRef>,
    prompt_id: Option<String>,
) -> Result<Vec<u8>, HarnessError> {
    crate::attachments::build_off_thread(HarnessKind::ClaudeCode, attachments, move |attachments| {
        build_user_frame(&text, attachments, prompt_id.as_deref())
    })
    .await
}

/// Encodes one stream-json frame, including its trailing newline.
fn encode_frame(frame: &serde_json::Value) -> Result<Vec<u8>, HarnessError> {
    let mut bytes = serde_json::to_vec(frame).map_err(|error| HarnessError::Protocol {
        harness: HarnessKind::ClaudeCode,
        message: format!("failed to encode a stream-json frame: {error}"),
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The `control_response` that answers one `can_use_tool` prompt.
///
/// An approval sends the tool input back unchanged; a denial tells the agent
/// (or the subagent) the person refused, so it carries on without the tool;
/// a cancel also stops the turn.
/// One unanswered prompt and the person's answer to it.
struct Ask<'a> {
    /// The tool that asks.
    tool: &'a str,
    /// Its input, sent back with an approval.
    input: serde_json::Value,
    /// The answer the card sent: a question's answers, or the feedback for
    /// a plan the person wants reworked.
    answer: Option<&'a str>,
    /// The mode an approved plan hands back to, when it is not the CLI's
    /// own choice (`default`).
    restore_mode: Option<&'a str>,
    /// The rules Claude keeps for the session with an approval (ADR-253).
    remember: Option<Vec<serde_json::Value>>,
}

fn permission_answer(
    request_id: &str,
    decision: ApprovalDecision,
    ask: &Ask<'_>,
) -> serde_json::Value {
    let input = if ask.input.is_object() {
        ask.input.clone()
    } else {
        json!({})
    };
    let feedback = ask.answer.map(str::trim).filter(|text| !text.is_empty());
    let response = match (decision, ask.tool) {
        (ApprovalDecision::Approve, protocol::ASK_TOOL) => match question_answers(&input, feedback)
        {
            Some(answers) => {
                let mut input = input;
                input["answers"] = answers;
                json!({ "behavior": "allow", "updatedInput": input })
            }
            None => json!({
                "behavior": "deny",
                "message": "The person closed the question without answering. Continue without their answer, or ask again more simply.",
            }),
        },
        (ApprovalDecision::Deny, protocol::ASK_TOOL) => json!({
            "behavior": "deny",
            "message": "The person chose not to answer. Continue without their answer, or ask again more simply.",
        }),
        (ApprovalDecision::Approve, protocol::EXIT_PLAN_TOOL) => match ask.restore_mode {
            Some(mode) => json!({
                "behavior": "allow",
                "updatedInput": input,
                "updatedPermissions": [
                    { "type": "setMode", "mode": mode, "destination": "session" }
                ],
            }),
            None => json!({ "behavior": "allow", "updatedInput": input }),
        },
        (ApprovalDecision::Deny, protocol::EXIT_PLAN_TOOL) => json!({
            "behavior": "deny",
            "message": match feedback {
                Some(feedback) => format!(
                    "The person wants to keep planning. Revise the plan with their feedback and present it again with ExitPlanMode. Their feedback: {feedback}"
                ),
                None => "The person wants to keep planning. Ask what to change, or revise the plan and present it again with ExitPlanMode.".to_owned(),
            },
        }),
        (ApprovalDecision::Approve, _) => {
            let mut response = json!({ "behavior": "allow", "updatedInput": input });
            if let Some(rules) = &ask.remember {
                response["updatedPermissions"] = json!(rules);
            }
            response
        }
        (ApprovalDecision::Deny, _) => json!({
            "behavior": "deny",
            "message": "The person denied this tool call. Do not retry it; continue without it or ask them.",
        }),
        (ApprovalDecision::Cancel, _) => json!({
            "behavior": "deny",
            "message": "The person stopped this turn.",
            "interrupt": true,
        }),
    };
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        },
    })
}

/// The `answers` map `AskUserQuestion` takes back: each question's text to
/// the person's answer. The card sends a JSON object from each question's id
/// to its answer (an array for a multiple choice, joined as Claude Code joins
/// it); plain text answers every question. A picked suggestion is named by
/// its id (`q1.o1`) and becomes Claude's own label, as a suggestion's label
/// may be masked on the card; anything else (the person's own words, or a
/// label an older card sent) goes as it is. `None` when nothing was
/// answered.
fn question_answers(input: &serde_json::Value, answer: Option<&str>) -> Option<serde_json::Value> {
    let answer = answer?;
    // The card names each question by its place (`q1`, `q2`); Claude reads
    // the answer back under the question's own text. Only the adapter maps
    // one to the other, so the text never travels as an id.
    let questions = protocol::ask_questions_keyed(input);
    // A button names its suggestion by id; Claude gets the suggestion.
    let answer = match questions.as_slice() {
        [(_, only)] => protocol::picked_option(only, answer).unwrap_or(answer),
        _ => answer,
    };
    let mut answers = serde_json::Map::new();
    match serde_json::from_str::<serde_json::Value>(answer) {
        Ok(serde_json::Value::Object(given)) => {
            for (key, question) in &questions {
                // Claude's label for a suggestion the card names by id.
                let label = |part: &str| {
                    let part = part.trim();
                    protocol::picked_option(question, part)
                        .unwrap_or(part)
                        .to_owned()
                };
                let text = match given.get(&question.id) {
                    Some(serde_json::Value::String(text)) => label(text),
                    Some(serde_json::Value::Array(parts)) => parts
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(label)
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(", "),
                    _ => String::new(),
                };
                if !text.is_empty() {
                    answers.insert(key.clone(), json!(text));
                }
            }
        }
        _ => {
            for (key, _) in &questions {
                answers.insert(key.clone(), json!(answer));
            }
        }
    }
    (!answers.is_empty()).then_some(serde_json::Value::Object(answers))
}

/// The optional CLI arguments one thread's Claude Code session is started with.
///
/// Kept separate from the spawn so a test can prove the real flag each thread
/// setting turns into.
fn session_args(
    spec: &SessionSpec,
    mcp_config: Option<&Path>,
    instructions: Option<&Path>,
) -> Vec<String> {
    let mut args = Vec::new();
    if !spec.model.trim().is_empty() && spec.model != "default" {
        args.push("--model".into());
        args.push(spec.model.trim().to_string());
    }
    if let Some(effort) = spec
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    {
        args.push("--effort".into());
        args.push(effort.to_string());
    }
    if let Some(resume_id) = spec.resume_id.as_deref().filter(|id| !id.is_empty()) {
        args.push("--resume".into());
        args.push(resume_id.to_string());
        if spec.native_fork {
            // Claude Code copies the saved conversation into a new session
            // instead of continuing the one the source still owns.
            args.push("--fork-session".into());
        }
    }
    // The CLI's truncating resume names the last kept chain entry, which may be
    // a prompt whose turn wrote no assistant message. It is only valid with
    // `--resume`, in print mode (which every rein session runs in).
    if let Some(SessionRewind::ResumeAtMessage { message }) = spec.rewind.as_ref()
        && spec.resume_id.as_deref().is_some_and(|id| !id.is_empty())
    {
        args.push("--resume-session-at".into());
        args.push(message.clone());
    }
    if let Some(file) = instructions {
        args.push("--append-system-prompt-file".into());
        args.push(file.display().to_string());
    }
    // Both together (VT-1): the appended file replaces the recorded prompt,
    // and the dynamic sections move into the first user message.
    if spec
        .env_overrides
        .contains_key(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF)
    {
        args.push("--system-prompt-snapshot".into());
        args.push("off".into());
        args.push("--exclude-dynamic-system-prompt-sections".into());
    }
    if let Some(config) = mcp_config {
        args.push("--mcp-config".into());
        args.push(config.display().to_string());
    }
    // Without the flag Claude Code adds the project's `.mcp.json`.
    if mcp_config.is_some() || spec.foreign {
        args.push("--strict-mcp-config".into());
    }
    // The project's settings, hooks, permission rules, plugins, skills,
    // commands, agents and `CLAUDE.md` are its `project` and `local` sources:
    // `-p` asks nobody whether to trust them, so a stranger's stay out
    // (ADR-266). A CLI too old for the flag refuses to start.
    if spec.foreign {
        args.push("--setting-sources".into());
        args.push("user".into());
    }
    if let Some(mode) = permission_mode(&spec.env_overrides, spec.runtime_mode) {
        args.push("--permission-mode".into());
        args.push(mode);
    }
    // The project's other folders (ADR-278). `--add-dir` takes every argument
    // up to the next flag, so more flags must follow.
    args.extend(crate::extra_dirs::claude_args(&spec.env_overrides));
    args.push("--permission-prompt-tool".into());
    args.push(prompt_tool(&spec.env_overrides));
    // The CLI predicts the next prompt after each turn and writes it as a
    // `prompt_suggestion` frame (ADR-143). The spec only carries the gate on a
    // CLI that knows the flag.
    if spec.prompt_suggestions.is_some() {
        args.push("--prompt-suggestions".into());
    }
    args
}

/// The permission-prompt handler for a session: rein's stdio answers, unless
/// the environment names another one.
fn prompt_tool(env: &BTreeMap<String, String>) -> String {
    env.get(ENV_PERMISSION_PROMPT_TOOL)
        .map(|tool| tool.trim())
        .filter(|tool| !tool.is_empty())
        .unwrap_or(STDIO_PROMPT_TOOL)
        .to_owned()
}

fn permission_mode(env: &BTreeMap<String, String>, runtime_mode: RuntimeMode) -> Option<String> {
    let requested = match env.get(ENV_PERMISSION_MODE) {
        Some(requested) => requested,
        None => return Some(mode_for_runtime(runtime_mode).to_string()),
    };
    PERMISSION_MODES
        .iter()
        .find(|mode| mode.eq_ignore_ascii_case(requested.trim()))
        .map(|mode| (*mode).to_string())
}

/// The Claude `--permission-mode` value for a thread's autonomy setting.
fn mode_for_runtime(runtime_mode: RuntimeMode) -> &'static str {
    match runtime_mode {
        RuntimeMode::ApprovalRequired => "default",
        RuntimeMode::AutoAcceptEdits => "acceptEdits",
        RuntimeMode::Plan => "plan",
        RuntimeMode::FullAccess => "bypassPermissions",
    }
}

/// The appended system prompt: the daemon's instruction block (the
/// person's layers, then rein core, which carries the display guidance).
/// Never a memory note (ADR-243). A session started without a block (a
/// daemon without layers) gets the display guidance alone, as before
/// ADR-242.
fn compose_session_instructions(stable: Option<&str>) -> String {
    stable
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(rein_protocol::AGENT_DISPLAY_INSTRUCTIONS)
        .to_owned()
}

/// The session's instructions file, or `None` (logged) when it could not be
/// written: the session then starts without memory instead of failing.
fn prepare_session_instructions(text: &str, dir: Option<&Path>) -> Option<tempfile::NamedTempFile> {
    match write_session_instructions(text, dir) {
        Ok(file) => Some(file),
        Err(error) => {
            tracing::warn!(%error, "Claude Code starts without rein's instructions file");
            None
        }
    }
}

/// Writes the session's appended system prompt to a `0600` temp file, in
/// `dir` or the system temp folder.
fn write_session_instructions(
    text: &str,
    dir: Option<&Path>,
) -> Result<tempfile::NamedTempFile, HarnessError> {
    use std::io::Write as _;

    let mut builder = tempfile::Builder::new();
    builder.prefix("rein-claude-instructions-").suffix(".md");
    let created = match dir {
        Some(dir) => builder.tempfile_in(dir),
        None => builder.tempfile(),
    };
    let mut file = created.map_err(|error| HarnessError::Spawn {
        harness: HarnessKind::ClaudeCode,
        message: format!("failed to create the session instructions file: {error}"),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| HarnessError::Spawn {
                harness: HarnessKind::ClaudeCode,
                message: format!("failed to restrict the session instructions file: {error}"),
            })?;
    }
    file.as_file_mut()
        .write_all(text.as_bytes())
        .and_then(|()| file.as_file_mut().flush())
        .map_err(|error| HarnessError::Spawn {
            harness: HarnessKind::ClaudeCode,
            message: format!("failed to write the session instructions: {error}"),
        })?;
    Ok(file)
}

fn write_mcp_config(
    endpoint: &str,
    token: Option<&str>,
) -> Result<tempfile::NamedTempFile, HarnessError> {
    use std::io::Write as _;

    let mut server = json!({
        "type": "http",
        "url": endpoint,
        "timeout": MCP_TIMEOUT_MS,
    });
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        server["headers"] = json!({ "Authorization": format!("Bearer {token}") });
    }
    let body = json!({ "mcpServers": { "rein": server } });

    // The sweep covers both the private directory and the fallback.
    let mut file = private_files::create_config_in(&std::env::temp_dir()).map_err(|error| {
        HarnessError::Spawn {
            harness: HarnessKind::ClaudeCode,
            message: format!("failed to create the MCP config temp file: {error}"),
        }
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| HarnessError::Spawn {
                harness: HarnessKind::ClaudeCode,
                message: format!("failed to restrict the MCP config file: {error}"),
            })?;
    }

    serde_json::to_writer(file.as_file_mut(), &body).map_err(|error| HarnessError::Spawn {
        harness: HarnessKind::ClaudeCode,
        message: format!("failed to write the MCP config: {error}"),
    })?;
    file.as_file_mut()
        .flush()
        .map_err(|error| HarnessError::Spawn {
            harness: HarnessKind::ClaudeCode,
            message: format!("failed to flush the MCP config: {error}"),
        })?;
    Ok(file)
}

/// Detects a `claude` installation on this host.
///
/// Search order: every `PATH` entry, then where Claude's own installer puts
/// it (`~/.local/bin`, `%USERPROFILE%\.local\bin` on Windows), then the common
/// per-user install locations (`~/.local/bin`, `~/.claude/local`, `~/.npm-global/bin`,
/// `~/.bun/bin`, and on Windows `%APPDATA%\npm`). The first candidate that
/// answers `claude --version` wins; a binary that cannot report a version is
/// treated as broken rather than usable.
pub fn detect_claude() -> Option<HarnessInstall> {
    detect_claude_install().install()
}

/// Like [`detect_claude`], telling a CLI that did not answer `--version` in time
/// from one that is not there.
pub fn detect_claude_install() -> crate::Detection {
    probe_claude_install(crate::versions::VERSION_TIMEOUT).detection
}

/// Like [`detect_claude_install`] with `timeout` per candidate, also naming the candidates
/// that timed out. A session start uses it with its longer budget.
pub fn probe_claude_install(timeout: std::time::Duration) -> crate::versions::Probed {
    let candidates = candidate_dirs().into_iter().flat_map(|directory| {
        candidate_names()
            .into_iter()
            .map(move |name| directory.join(name))
    });
    crate::versions::probe_first(candidates, |path| probe_version(path, timeout))
}

fn candidate_dirs() -> Vec<PathBuf> {
    crate::versions::install_search_dirs(
        HarnessKind::ClaudeCode,
        &[
            ".local/bin",
            ".claude/local",
            ".npm-global/bin",
            ".bun/bin",
            "bin",
        ],
    )
}

fn candidate_names() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["claude.exe", "claude.cmd", "claude.bat", "claude"]
    } else {
        vec!["claude"]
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

fn parse_version(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?.trim();
    for token in line.split_whitespace() {
        let token = token.trim_start_matches('v');
        if !token.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let version: String = token
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
        let version = version.trim_end_matches(['.', '-']);
        if !version.is_empty() {
            return Some(version.to_string());
        }
    }
    None
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_stop_on_a_provider_turn_with_a_prompt_behind_it_carries_to_that_prompt() {
        let requested = AtomicBool::new(true);
        let mut carry = InterruptCarry::default();
        let mut events = vec![HarnessEvent::ProviderTurnCompleted {
            status: TurnStatus::Failed,
            usage: rein_protocol::Usage::default(),
        }];
        carry.on_events(&mut events, &requested, 1);
        assert!(matches!(
            events[0],
            HarnessEvent::ProviderTurnCompleted {
                status: TurnStatus::Interrupted,
                ..
            }
        ));
        assert!(requested.load(Ordering::SeqCst), "the Stop stays armed");
        assert!(!carry.on_prompt_turn(false));
        assert!(
            carry.on_prompt_turn(true),
            "sent again as the prompt's turn starts"
        );
        assert!(!carry.on_prompt_turn(true), "once");

        let mut events = vec![HarnessEvent::TurnCompleted {
            status: TurnStatus::Failed,
            usage: rein_protocol::Usage::default(),
        }];
        carry.on_events(&mut events, &requested, 0);
        assert!(matches!(
            events[0],
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Interrupted,
                ..
            }
        ));
        assert!(
            !requested.load(Ordering::SeqCst),
            "spent on the prompt's result"
        );
    }

    #[test]
    fn a_stop_on_a_lone_provider_turn_is_spent_there() {
        let requested = AtomicBool::new(true);
        let mut carry = InterruptCarry::default();
        let mut events = vec![HarnessEvent::ProviderTurnCompleted {
            status: TurnStatus::Failed,
            usage: rein_protocol::Usage::default(),
        }];
        carry.on_events(&mut events, &requested, 0);
        assert!(!requested.load(Ordering::SeqCst));
        assert!(!carry.on_prompt_turn(true));
    }

    #[test]
    fn no_stop_leaves_results_alone() {
        let requested = AtomicBool::new(false);
        let mut carry = InterruptCarry::default();
        let mut events = vec![HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: rein_protocol::Usage::default(),
        }];
        carry.on_events(&mut events, &requested, 0);
        assert!(matches!(
            events[0],
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                ..
            }
        ));
    }
    use super::*;
    use rein_protocol::AttachmentId;

    #[test]
    fn parses_the_cli_version_banner() {
        assert_eq!(
            parse_version("2.1.323 (Claude Code)").as_deref(),
            Some("2.1.323")
        );
        assert_eq!(parse_version("v1.2.3\n").as_deref(), Some("1.2.3"));
        assert_eq!(parse_version("\n\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn probes_an_executable_and_reads_its_version() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("claude");
        crate::test_scripts::write_script(&path, "#!/bin/sh\necho '2.1.323 (Claude Code)'\n");
        assert_eq!(
            probe_version(&path, crate::versions::VERSION_TIMEOUT),
            Ok(Some("2.1.323".to_owned()))
        );
    }

    #[test]
    fn user_frames_use_stream_json_content_blocks() {
        let frame = build_user_frame("hello", &[], None).expect("frame");
        let value: serde_json::Value = serde_json::from_slice(&frame).expect("json");
        assert_eq!(value["type"], "user");
        assert_eq!(value["message"]["role"], "user");
        assert_eq!(value["message"]["content"][0]["type"], "text");
        assert_eq!(value["message"]["content"][0]["text"], "hello");
    }

    #[test]
    fn image_attachments_become_native_base64_blocks() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("shot.png");
        image::GrayImage::new(1, 1).save(&path).expect("write");
        let bytes = std::fs::read(&path).expect("read");
        let attachment = AttachmentRef {
            id: AttachmentId::from_content(&bytes),
            path,
            media_type: "image/png".into(),
        };
        let frame = build_user_frame("look", &[attachment], None).expect("frame");
        let value: serde_json::Value = serde_json::from_slice(&frame).expect("json");
        let blocks = value["message"]["content"].as_array().expect("blocks");
        assert_eq!(blocks[0]["type"], "text");
        assert!(
            blocks[0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("[Attached image \"shot.png\" is saved at:"))
        );
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(
            blocks[1]["source"]["data"],
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        );
    }

    #[test]
    fn an_image_claude_cannot_read_is_a_path_reference() {
        let directory = tempfile::tempdir().expect("tempdir");
        let attachments: Vec<AttachmentRef> = [
            ("photo.heic", "image/heif", b"ftypheic".as_slice()),
            ("logo.svg", "image/svg+xml", b"<svg/>".as_slice()),
            ("broken.png", "image/png", b"\x89PNG".as_slice()),
        ]
        .into_iter()
        .map(|(name, media_type, bytes)| {
            let path = directory.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            AttachmentRef {
                id: AttachmentId::from_content(bytes),
                path,
                media_type: media_type.into(),
            }
        })
        .collect();
        let frame = build_user_frame("look", &attachments, None).expect("frame");
        let value: serde_json::Value = serde_json::from_slice(&frame).expect("json");
        let blocks = value["message"]["content"].as_array().expect("blocks");
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        let text = blocks[0]["text"].as_str().expect("text");
        for name in ["photo.heic", "logo.svg", "broken.png"] {
            assert!(text.contains(name), "{text}");
        }
    }

    #[test]
    fn non_image_attachments_are_path_references() {
        let attachment = AttachmentRef {
            id: AttachmentId::from_content(b"csv"),
            path: PathBuf::from("/tmp/report.csv"),
            media_type: "text/csv".into(),
        };
        let frame = build_user_frame("summarise", &[attachment], None).expect("frame");
        let value: serde_json::Value = serde_json::from_slice(&frame).expect("json");
        let blocks = value["message"]["content"].as_array().expect("blocks");
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0]["text"].as_str().is_some_and(|text| {
            text.contains("[Attached file \"report.csv\" is saved at: /tmp/report.csv]")
        }));
    }

    #[test]
    fn permission_modes_are_validated() {
        let mut env = BTreeMap::new();
        env.insert(ENV_PERMISSION_MODE.into(), "acceptedits".into());
        assert_eq!(
            permission_mode(&env, RuntimeMode::ApprovalRequired).as_deref(),
            Some("acceptEdits")
        );
        env.insert(ENV_PERMISSION_MODE.into(), "definitely-not-a-mode".into());
        assert_eq!(permission_mode(&env, RuntimeMode::ApprovalRequired), None);
    }

    #[test]
    fn runtime_modes_map_to_claude_permission_modes() {
        let env = BTreeMap::new();
        assert_eq!(
            permission_mode(&env, RuntimeMode::ApprovalRequired).as_deref(),
            Some("default")
        );
        assert_eq!(
            permission_mode(&env, RuntimeMode::AutoAcceptEdits).as_deref(),
            Some("acceptEdits")
        );
        assert_eq!(
            permission_mode(&env, RuntimeMode::FullAccess).as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            permission_mode(&env, RuntimeMode::Plan).as_deref(),
            Some("plan")
        );
    }

    /// A stranger's code (ADR-266): on a first start, a resume and a fork, the
    /// project's settings and MCP servers stay out, and the person's stay.
    /// Everything else, and every other thread, is as before.
    #[test]
    fn a_strangers_project_configures_nothing() {
        let config = Path::new("/tmp/rein-mcp.json");
        for (resume, fork) in [(None, false), (Some("s1"), false), (Some("s1"), true)] {
            for mcp in [Some(config), None] {
                let mut spec = spec(Path::new("/tmp"));
                spec.resume_id = resume.map(str::to_owned);
                spec.native_fork = fork;
                let own = session_args(&spec, mcp, None);
                assert!(!own.iter().any(|arg| arg == "--setting-sources"), "{own:?}");
                let strict = own.iter().filter(|arg| *arg == "--strict-mcp-config");
                assert_eq!(strict.count(), usize::from(mcp.is_some()));

                spec.foreign = true;
                let mut held = session_args(&spec, mcp, None);
                let at = held.iter().position(|arg| arg == "--setting-sources");
                let at = at.expect("the project's sources are left out");
                assert_eq!(held[at + 1], "user");
                assert!(held.iter().any(|arg| arg == "--strict-mcp-config"));
                held.drain(at..at + 2);
                if mcp.is_none() {
                    held.retain(|arg| arg != "--strict-mcp-config");
                }
                assert_eq!(held, own);
            }
        }
    }

    fn spec(workspace: &Path) -> SessionSpec {
        SessionSpec {
            foreign: false,
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: workspace.to_path_buf(),
            model: "claude-sonnet-5-5".into(),
            runtime_mode: RuntimeMode::Plan,
            reasoning_effort: Some("xhigh".into()),
            fast: false,
            resume_id: Some("sess-1".into()),
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: None,
            rewind: None,
        }
    }

    #[test]
    fn an_instructions_file_that_cannot_be_written_starts_without_it() {
        let missing = tempfile::tempdir().unwrap().path().join("gone");
        assert!(prepare_session_instructions("<rein_core>x</rein_core>", Some(&missing)).is_none());
        let session_args = session_args(&spec(Path::new("/tmp")), None, None);
        assert!(
            !session_args
                .iter()
                .any(|arg| arg.starts_with("--append-system-prompt"))
        );
    }

    #[test]
    fn display_guidance_rides_alone_without_a_block() {
        let alone = compose_session_instructions(None);
        assert_eq!(alone, rein_protocol::AGENT_DISPLAY_INSTRUCTIONS);
        assert_eq!(compose_session_instructions(Some("  ")), alone);
    }

    #[test]
    fn the_append_file_holds_the_instruction_block_and_never_memory() {
        let block = "<rein_instructions scope=\"global\">\nAnswer briefly.\n</rein_instructions>\n\
                     <rein_instructions scope=\"project\" name=\"rein\" inherit_global=\"true\">\n\
                     Use pnpm.\n</rein_instructions>\n<rein_core>\nrules\n</rein_core>";
        let text = compose_session_instructions(Some(block));
        let file = write_session_instructions(&text, None).expect("file");
        let written = std::fs::read_to_string(file.path()).unwrap();
        let global = written.find("Answer briefly.").unwrap();
        let project = written.find("Use pnpm.").unwrap();
        let core = written.find("<rein_core>").unwrap();
        assert!(global < project && project < core, "{written}");
        assert!(written.ends_with("</rein_core>"));
        assert!(!written.contains("<rein_memory"));
        assert!(!written.contains(rein_protocol::AGENT_DISPLAY_INSTRUCTIONS));
    }

    #[test]
    fn snapshot_off_passes_both_flags_and_only_on_a_cli_that_knows_them() {
        assert!(!snapshot_off_supported("2.1.266"));
        assert!(snapshot_off_supported("2.1.267"));
        assert!(snapshot_off_supported("2.1.353"));
        assert!(!snapshot_off_supported("unknown"));
        let mut spec = spec(Path::new("/tmp"));
        // Kept only on a new CLI with an appended file to run on.
        let asked = |spec: &mut SessionSpec| {
            spec.env_overrides
                .insert(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF.into(), "1".into());
        };
        asked(&mut spec);
        assert!(!keep_snapshot_off(&mut spec, "2.1.353", false));
        assert!(
            !spec
                .env_overrides
                .contains_key(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF)
        );
        asked(&mut spec);
        assert!(!keep_snapshot_off(&mut spec, "2.1.266", true));
        asked(&mut spec);
        assert!(keep_snapshot_off(&mut spec, "2.1.353", true));
        spec.env_overrides.remove(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF);
        let plain = session_args(&spec, None, None);
        assert!(
            !plain
                .iter()
                .any(|arg| arg.starts_with("--system-prompt-snapshot"))
        );
        spec.env_overrides
            .insert(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF.into(), "1".into());
        let args = session_args(&spec, None, None);
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--system-prompt-snapshot" && pair[1] == "off"),
            "{args:?}"
        );
        assert!(args.contains(&"--exclude-dynamic-system-prompt-sections".to_owned()));
        // rein's own switch never reaches the CLI's environment.
        assert!(REIN_ONLY_ENV.contains(&ENV_SYSTEM_PROMPT_SNAPSHOT_OFF));
    }

    #[test]
    fn session_instructions_go_through_a_private_file_not_argv() {
        let text = "<rein_core>\nUse pnpm\n</rein_core>";
        let file = write_session_instructions(text, None).expect("file");
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let args = session_args(&spec(Path::new("/tmp")), None, Some(file.path()));
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--append-system-prompt-file"
                    && pair[1] == file.path().display().to_string()
            }),
            "{args:?}"
        );
        assert!(
            args.iter().all(|arg| !arg.contains("Use pnpm")),
            "the instruction text reached argv: {args:?}"
        );
        assert!(
            !session_args(&spec(Path::new("/tmp")), None, None)
                .iter()
                .any(|arg| arg.starts_with("--append-system-prompt"))
        );
    }

    #[test]
    fn a_truncating_resume_names_the_first_removed_message() {
        let mut spec = spec(Path::new("/tmp"));
        spec.rewind = Some(SessionRewind::ResumeAtMessage {
            message: "11111111-1111-4111-8111-111111111111".into(),
        });
        let args = session_args(&spec, None, None);
        assert!(
            args.windows(2)
                .any(|pair| { pair[0] == "--resume" && pair[1] == "sess-1" }),
            "the session is resumed: {args:?}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--resume-session-at"
                    && pair[1] == "11111111-1111-4111-8111-111111111111"
            }),
            "the truncating boundary is passed: {args:?}"
        );
    }

    #[test]
    fn a_user_frame_carries_the_prompt_id_as_its_uuid() {
        let frame = build_user_frame(
            "edit this",
            &[],
            Some("11111111-1111-4111-8111-111111111111"),
        )
        .expect("frame");
        let value: serde_json::Value =
            serde_json::from_slice(&frame[..frame.len() - 1]).expect("json");
        assert_eq!(value["uuid"], "11111111-1111-4111-8111-111111111111");
        assert_eq!(value["message"]["content"][0]["text"], "edit this");
    }

    #[test]
    fn claude_advertises_a_native_rewind_and_refuses_a_codex_boundary() {
        let harness = ClaudeCodeHarness::new();
        assert_eq!(harness.rewind_method(), RewindMethod::Native);
        let error =
            match tokio::runtime::Runtime::new()
                .expect("runtime")
                .block_on(harness.start_session({
                    let mut spec = spec(Path::new("/tmp"));
                    spec.rewind = Some(SessionRewind::BeforeTurn {
                        turn: "turn-b".into(),
                    });
                    spec
                })) {
                Ok(_) => panic!("a turn boundary is not a message boundary"),
                Err(error) => error,
            };
        assert!(matches!(
            error,
            crate::HarnessError::Unsupported {
                harness: HarnessKind::ClaudeCode,
                ..
            }
        ));
    }

    #[test]
    fn a_thread_starts_claude_with_its_model_effort_and_plan_mode() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let args = session_args(&spec(workspace.path()), None, None);
        let pair = |flag: &str| {
            args.iter()
                .position(|arg| arg == flag)
                .and_then(|index| args.get(index + 1))
                .map(String::as_str)
        };
        assert_eq!(pair("--model"), Some("claude-sonnet-5-5"));
        assert_eq!(pair("--effort"), Some("xhigh"));
        assert_eq!(pair("--permission-mode"), Some("plan"));
        assert_eq!(pair("--resume"), Some("sess-1"));
        assert!(
            !args.iter().any(|arg| arg == "--fork-session"),
            "an ordinary resume continues the session in place"
        );
    }

    #[test]
    fn a_native_fork_asks_claude_to_copy_the_session() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut spec = spec(workspace.path());
        spec.native_fork = true;
        let args = session_args(&spec, None, None);
        assert_eq!(
            args.iter().position(|arg| arg == "--resume"),
            Some(
                args.iter()
                    .position(|arg| arg == "--fork-session")
                    .expect("the fork flag")
                    - 2
            ),
            "--fork-session belongs directly after --resume <id>: {args:?}"
        );
        assert!(args.iter().any(|arg| arg == "--fork-session"));
    }

    #[test]
    fn a_fork_flag_without_a_session_adds_nothing() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut spec = spec(workspace.path());
        spec.resume_id = None;
        spec.native_fork = true;
        let args = session_args(&spec, None, None);
        assert!(!args.iter().any(|arg| arg == "--fork-session"));
        assert!(!args.iter().any(|arg| arg == "--resume"));
    }

    #[test]
    fn a_default_model_and_effort_add_no_empty_flags() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut spec = spec(workspace.path());
        spec.model = "default".into();
        spec.reasoning_effort = None;
        let args = session_args(&spec, None, None);
        assert!(!args.iter().any(|arg| arg == "--model"));
        assert!(!args.iter().any(|arg| arg == "--effort"));
    }

    #[test]
    fn a_suggestion_gate_turns_on_prompt_suggestions() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut spec = spec(workspace.path());
        assert!(
            !session_args(&spec, None, None)
                .iter()
                .any(|arg| arg == "--prompt-suggestions")
        );
        spec.prompt_suggestions = Some(crate::PromptSuggestions::always());
        assert!(
            session_args(&spec, None, None)
                .iter()
                .any(|arg| arg == "--prompt-suggestions")
        );
    }

    /// The arguments a fake CLI of `version` was started with.
    #[cfg(unix)]
    async fn started_args(version: &str, gate: Option<crate::PromptSuggestions>) -> Vec<String> {
        let workspace = tempfile::tempdir().expect("tempdir");
        let log = workspace.path().join("args.log");
        let path = workspace.path().join("claude");
        crate::test_scripts::write_script(
            &path,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$REIN_TEST_ARGS_LOG\"\nwhile IFS= read -r line; do :; done\n",
        );
        let harness = ClaudeCodeHarness::with_install(HarnessInstall {
            path,
            version: version.into(),
        });
        let mut spec = spec(workspace.path());
        spec.prompt_suggestions = gate;
        spec.env_overrides
            .insert("REIN_TEST_ARGS_LOG".into(), log.display().to_string());
        let mut session = harness.start_session(spec).await.expect("start session");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let args = loop {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            if text.contains("stream-json") || std::time::Instant::now() > deadline {
                break text;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        session.shutdown().await.expect("shutdown");
        args.lines().map(str::to_owned).collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_cli_new_enough_is_started_with_prompt_suggestions() {
        let gate = || Some(crate::PromptSuggestions::always());
        let new = started_args(crate::prompt_suggestions::MIN_CLAUDE_VERSION, gate()).await;
        assert!(
            new.iter().any(|arg| arg == "--prompt-suggestions"),
            "{new:?}"
        );
        // An older CLI would refuse the unknown flag and never start.
        let old = started_args("2.1.329", gate()).await;
        assert!(old.iter().any(|arg| arg == "stream-json"), "{old:?}");
        assert!(
            !old.iter().any(|arg| arg == "--prompt-suggestions"),
            "{old:?}"
        );
        // The setting off (no gate) never adds it.
        let off = started_args(crate::prompt_suggestions::MIN_CLAUDE_VERSION, None).await;
        assert!(
            !off.iter().any(|arg| arg == "--prompt-suggestions"),
            "{off:?}"
        );
        // Nor does a closed gate (an account near its limit) on a CLI that
        // has the flag.
        let closed = started_args(
            crate::prompt_suggestions::MIN_CLAUDE_VERSION,
            Some(crate::PromptSuggestions::never()),
        )
        .await;
        assert!(closed.iter().any(|arg| arg == "stream-json"), "{closed:?}");
        assert!(
            !closed.iter().any(|arg| arg == "--prompt-suggestions"),
            "{closed:?}"
        );
    }

    /// A fake CLI that logs every frame it receives and answers a control
    /// request with `reply`.
    #[cfg(unix)]
    fn fake_cli(directory: &Path, reply: &str) -> (HarnessInstall, PathBuf) {
        let log = directory.join("control.log");
        let path = directory.join("claude");
        let script = format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$REIN_TEST_CONTROL_LOG"
  case "$line" in
    *'"type":"control_request"'*)
      rid=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
{r}
      ;;
  esac
done
"#,
            r = reply
        );
        crate::test_scripts::write_script(&path, &script);
        (
            HarnessInstall {
                path,
                version: "2.1.329".into(),
            },
            log,
        )
    }

    #[cfg(unix)]
    fn control_log(log: &Path) -> Vec<serde_json::Value> {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|value: &serde_json::Value| value["type"] == "control_request")
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_model_switch_is_an_error_with_the_cli_message() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (install, log) = fake_cli(
            workspace.path(),
            "      printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"%s\",\"error\":\"API error: 400 unknown provider for model nope \\u00b7 model not changed\",\"error_code\":\"check_rejected\"}}\\n' \"$rid\"",
        );
        let harness = ClaudeCodeHarness::with_install(install);
        let mut spec = spec(workspace.path());
        spec.env_overrides
            .insert("REIN_TEST_CONTROL_LOG".into(), log.display().to_string());
        let mut session = harness.start_session(spec).await.expect("start session");

        let error = session
            .set_model("nope")
            .await
            .expect_err("a refused switch is not success");
        match error {
            HarnessError::Unsupported { feature, .. } => {
                assert!(
                    feature.contains("model not changed"),
                    "the CLI's own message is reported: {feature}"
                );
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
        let requests = control_log(&log);
        assert_eq!(requests.len(), 1, "the switch was really sent");
        assert_eq!(requests[0]["request"]["subtype"], "set_model");
        assert_eq!(requests[0]["request"]["model"], "nope");
        session.shutdown().await.expect("shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_that_exits_mid_request_fails_the_control_at_once() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // The fake logs the request and exits without answering it.
        let (install, log) = fake_cli(workspace.path(), "      exit 0");
        let harness = ClaudeCodeHarness::with_install(install);
        let mut spec = spec(workspace.path());
        spec.env_overrides
            .insert("REIN_TEST_CONTROL_LOG".into(), log.display().to_string());
        let mut session = harness.start_session(spec).await.expect("start session");

        let error =
            tokio::time::timeout(std::time::Duration::from_secs(2), session.set_model("m2"))
                .await
                .expect("the request must not wait out its 10s timeout")
                .expect_err("a CLI that exited cannot apply the switch");
        match error {
            HarnessError::Transport { message, .. } => assert!(
                message.contains("closed before answering"),
                "the failure explains the exit: {message}"
            ),
            other => panic!("expected Transport, got {other:?}"),
        }
        assert_eq!(control_log(&log).len(), 1, "the switch was really sent");
        session.shutdown().await.expect("shutdown");
    }

    /// A fake CLI reply that answers `get_settings` with `settings` and any
    /// other control request with an empty success.
    #[cfg(unix)]
    fn effort_reply(settings: &str) -> String {
        format!(
            r#"      case "$line" in
        *get_settings*) printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{settings}}}}}\n' "$rid" ;;
        *) printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{}}}}}}\n' "$rid" ;;
      esac"#
        )
    }

    /// Starts a session on a fake CLI answering every control request with
    /// `reply`, and returns it with its control log.
    #[cfg(unix)]
    async fn effort_session(
        workspace: &Path,
        reply: &str,
    ) -> (Box<dyn crate::HarnessSession>, PathBuf) {
        let (install, log) = fake_cli(workspace, reply);
        let harness = ClaudeCodeHarness::with_install(install);
        let mut spec = spec(workspace);
        spec.env_overrides
            .insert("REIN_TEST_CONTROL_LOG".into(), log.display().to_string());
        (
            harness.start_session(spec).await.expect("start session"),
            log,
        )
    }

    /// Claude answers `success` to a `stop_task` before the task is known to
    /// have ended (2.1.358 does so even for an id it never had): only the
    /// stream's own report ends the workflow here.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stopped_workflow_ends_when_claude_reports_it() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // The model switch stands in for the turn that starts the workflow.
        let reply = r#"      case "$line" in
        *set_model*) printf '{"type":"system","subtype":"task_started","task_id":"w1","tool_use_id":"toolu_W","task_type":"local_workflow","description":"review changes"}\n' ;;
        *set_permission_mode*) printf '{"type":"system","subtype":"task_notification","task_id":"w1","status":"stopped"}\n' ;;
      esac
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{}}}\n' "$rid""#;
        let (mut session, log) = effort_session(workspace.path(), reply).await;
        assert_eq!(session.native_workflows(), Some(Vec::new()));
        session.set_model("m2").await.expect("switch");
        let running = crate::NativeWorkflow {
            task_id: "w1".into(),
            tool_call_id: Some("toolu_W".into()),
            label: Some("review changes".into()),
            status: rein_protocol::NativeSubagentStatus::Running,
        };
        assert_eq!(session.native_workflows(), Some(vec![running.clone()]));

        session.stop_native_subagent("w1").await.expect("accepted");
        assert_eq!(
            session.native_workflows(),
            Some(vec![running.clone()]),
            "an accepted request is not a stopped workflow"
        );
        session
            .set_runtime_mode(RuntimeMode::ApprovalRequired)
            .await
            .expect("the session still answers");
        assert_eq!(
            session.native_workflows(),
            Some(vec![crate::NativeWorkflow {
                status: rein_protocol::NativeSubagentStatus::Stopped,
                ..running
            }])
        );
        let requests = control_log(&log);
        assert_eq!(requests[1]["request"]["subtype"], "stop_task");
        assert_eq!(requests[1]["request"]["task_id"], "w1");
        assert!(
            requests
                .iter()
                .all(|request| request["request"]["subtype"] != "interrupt"),
            "the conversation is not interrupted: {requests:?}"
        );
        session.shutdown().await.expect("shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_effort_change_is_applied_to_the_live_process() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (mut session, log) = effort_session(
            workspace.path(),
            &effort_reply(r#"{"applied":{"model":"claude-opus-5-5","effort":"xhigh"}}"#),
        )
        .await;
        session
            .set_reasoning_effort(Some("xhigh"))
            .await
            .expect("the live process takes the effort");
        let requests = control_log(&log);
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[0]["request"]["subtype"], "apply_flag_settings");
        assert_eq!(requests[0]["request"]["settings"]["effortLevel"], "xhigh");
        assert_eq!(requests[1]["request"]["subtype"], "get_settings");

        // Clearing the effort needs a fresh process; nothing is sent.
        let error = session
            .set_reasoning_effort(None)
            .await
            .expect_err("clearing is not applied in place");
        assert!(
            matches!(error, HarnessError::Unsupported { .. }),
            "{error:?}"
        );
        assert_eq!(control_log(&log).len(), 2);
        session.shutdown().await.expect("shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_older_cli_without_flag_settings_defers_the_effort_to_the_next_session() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (mut session, log) = effort_session(
            workspace.path(),
            "      printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"%s\",\"error\":\"Unsupported control request subtype: apply_flag_settings\"}}\\n' \"$rid\"",
        )
        .await;
        let error = session
            .set_reasoning_effort(Some("high"))
            .await
            .expect_err("the CLI refused it");
        assert!(
            matches!(error, HarnessError::Deferred { .. }),
            "a fresh session can still apply it: {error:?}"
        );
        assert_eq!(control_log(&log).len(), 1);
        session.shutdown().await.expect("shutdown");
    }

    /// Claude Code 2.1.353 answers `success` to an effort it ignores (an
    /// unknown value, say), and an older CLI may report no `applied` block:
    /// either way the change waits for the next session instead of being
    /// recorded as live.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_effort_the_live_process_does_not_report_is_deferred() {
        for settings in [
            r#"{"applied":{"model":"claude-opus-5-5","effort":"high"}}"#,
            "{}",
        ] {
            let workspace = tempfile::tempdir().expect("tempdir");
            let (mut session, log) =
                effort_session(workspace.path(), &effort_reply(settings)).await;
            let error = session
                .set_reasoning_effort(Some("xhigh"))
                .await
                .expect_err("the process does not report the effort");
            assert!(
                matches!(error, HarnessError::Deferred { .. }),
                "a fresh session applies it: {error:?}"
            );
            assert_eq!(control_log(&log).len(), 2);
            session.shutdown().await.expect("shutdown");
        }
    }

    /// A CLI that has already exited leaves a closed writer. The send is a
    /// definite pre-write failure, not an uncertain transport loss.
    fn closed_session() -> ClaudeCodeSession {
        ClaudeCodeSession {
            native_steer: false,
            completion: None,
            kind: HarnessKind::ClaudeCode,
            stdin_tx: None,
            events_rx: None,
            supervisor: None,
            writer: None,
            pid: 0,
            shutting_down: Arc::new(AtomicBool::new(false)),
            deliberate_shutdown: Arc::new(AtomicBool::new(false)),
            interrupt_requested: Arc::new(AtomicBool::new(false)),
            stop_gate: Arc::default(),
            stderr: StderrRing::new(),
            shared: Arc::new(Mutex::new(SharedState::new())),
            mcp_config: None,
            instructions: None,
            snapshot_off: false,
            first_attachments: Vec::new(),
            first_send: false,
            remembers_grants: false,
            closed: false,
            control_seq: 0,
            fixed_permission_mode: false,
            thread_mode: None,
            restore_plan: false,
            restored_mode: None,
        }
    }

    #[tokio::test]
    async fn approving_a_plan_exits_until_the_next_confirmed_restore() {
        let mut session = closed_session();
        let (tx, mut rx) = mpsc::channel(4);
        session.stdin_tx = Some(tx);
        session.thread_mode = Some("plan".into());
        let shared = session.shared.clone();
        lock(&shared).pending_permissions.insert(
            "p".into(),
            PendingPermission {
                tool: protocol::EXIT_PLAN_TOOL.into(),
                input: json!({"plan":"go"}),
                grant: None,
            },
        );
        assert_eq!(session.approval_mode("p", ApprovalDecision::Deny), None);
        assert_eq!(
            session.approval_mode("p", ApprovalDecision::Approve),
            Some(RuntimeMode::ApprovalRequired)
        );
        session
            .respond_approval("p", ApprovalDecision::Approve, None)
            .await
            .unwrap();
        rx.recv().await.unwrap();
        // Even without a status report, keep showing the wider mode until
        // the CLI actually confirms the restore.
        for failed in [true, false] {
            let answer = async {
                let frame: serde_json::Value =
                    serde_json::from_slice(&rx.recv().await.unwrap()).unwrap();
                assert_eq!(frame["request"]["mode"], "plan");
                let request_id = frame["request_id"].as_str().unwrap().to_owned();
                lock(&shared)
                    .pending_controls
                    .remove(&request_id)
                    .unwrap()
                    .send(ControlReply {
                        request_id,
                        error: failed.then(|| "refused".into()),
                        body: None,
                    })
                    .unwrap();
            };
            tokio::join!(session.restore_thread_mode(), answer);
            assert_eq!(
                session.take_restored_mode(),
                (!failed).then_some(RuntimeMode::Plan)
            );
            assert_eq!(session.take_restored_mode(), None);
        }
    }

    #[tokio::test]
    async fn a_closed_writer_is_a_definite_pre_write_failure() {
        let mut session = closed_session();
        let error = session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect_err("the writer is gone");
        assert!(
            matches!(error, HarnessError::NotSent { .. }),
            "a frame the writer never accepted is not an uncertain transport failure: {error:?}"
        );
        session.shutdown().await.expect("shutdown");
    }

    /// A Stop while the prompt's images are read keeps it from Claude, and
    /// the start attachments stay for the next prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_while_attachments_are_prepared_writes_no_prompt() {
        let dir = tempfile::tempdir().expect("tempdir");
        let slow = dir.path().join("photo.png");
        crate::test_scripts::hold_reader(&slow);
        let (stdin_tx, mut stdin) = mpsc::channel(8);
        let mut session = closed_session();
        session.stdin_tx = Some(stdin_tx);
        session.first_send = true;
        let stop = session.interrupt_handle().expect("a handle");
        let mut send = session.send(UserInput {
            text: "hello".into(),
            attachments: vec![AttachmentRef {
                id: "blob-1".to_string().into(),
                path: slow.clone(),
                media_type: "image/png".into(),
            }],
        });
        assert!(futures::poll!(send.as_mut()).is_pending());
        stop.interrupt().await.expect("stop");
        let release = crate::test_scripts::let_go(&slow);
        let error = send.await.expect_err("stopped before the write");
        assert!(matches!(error, HarnessError::NotSent { .. }), "{error:?}");
        release.join().expect("release");
        assert!(session.first_send);
        assert!(!lock(&session.shared).prompt_open);
        let frame = stdin.try_recv().expect("the interrupt");
        assert!(String::from_utf8_lossy(&frame).contains("interrupt"));
        assert!(stdin.try_recv().is_err(), "no prompt was written");
        session.shutdown().await.expect("shutdown");
    }

    /// A Claude 2.1.352 session over `script`, with its first prompt sent and
    /// one steer written. The steer returns as soon as stdin took it.
    #[cfg(unix)]
    async fn steered_claude(
        workspace: &std::path::Path,
        script: &str,
    ) -> (
        Box<dyn HarnessSession>,
        futures::stream::BoxStream<'static, HarnessEvent>,
    ) {
        let path = workspace.join("claude");
        crate::test_scripts::write_script(&path, script);
        let harness = ClaudeCodeHarness::with_install(HarnessInstall {
            path,
            version: "2.1.352".into(),
        });
        let mut session = harness.start_session(spec(workspace)).await.unwrap();
        let events = session.events();
        session
            .send(UserInput {
                text: "first".into(),
                attachments: vec![],
            })
            .await
            .unwrap();
        let written = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            session.steer_tagged(
                UserInput {
                    text: "second".into(),
                    attachments: vec![],
                },
                "qm_steer",
            ),
        )
        .await
        .expect("the steer returns without waiting for its receipt")
        .unwrap();
        assert_eq!(written, crate::SteerWrite::Pending);
        (session, events)
    }

    /// Every event up to and including the first completion.
    #[cfg(unix)]
    async fn until_completion(
        events: &mut futures::stream::BoxStream<'static, HarnessEvent>,
    ) -> Vec<HarnessEvent> {
        use futures::StreamExt;
        let mut seen = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(event) = events.next().await {
                let done = matches!(event, HarnessEvent::TurnCompleted { .. });
                seen.push(event);
                if done {
                    return;
                }
            }
            panic!("the stream ended before a completion: {seen:?}");
        })
        .await
        .unwrap_or_else(|_| panic!("no completion"));
        seen
    }

    #[cfg(unix)]
    fn steer_receipt_event(accepted: bool) -> HarnessEvent {
        HarnessEvent::SteerReceipt {
            steer_id: "qm_steer".into(),
            accepted,
        }
    }

    // The fixture's frames are reduced from a Claude Code 2.1.352
    // --replay-user-messages capture with a local model: the first prompt's
    // result arrives before the steer's command starts. Here that start comes
    // only once the test says so, long after any fixed wait would have given
    // up, and the steer still continues the same turn.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_steer_started_long_after_the_result_continues_the_same_turn() {
        let workspace = tempfile::tempdir().unwrap();
        let gate = workspace.path().join("go");
        let script = format!(
            r#"#!/bin/sh
read -r first
printf '%s\n' '{{"type":"user","isReplay":true,"uuid":"889e6a93-d458-4205-8c57-69a5b374647d","message":{{"role":"user","content":"first"}}}}'
read -r second
id=$(printf '%s' "$second" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
printf '%s\n' '{{"type":"assistant","message":{{"model":"claude","content":[{{"type":"text","text":"first answer "}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"first","usage":{{"input_tokens":3,"output_tokens":1}},"user_message_uuids":["889e6a93-d458-4205-8c57-69a5b374647d"]}}'
while [ ! -f '{gate}' ]; do sleep 0.05; done
printf '{{"type":"command_lifecycle","state":"started","command_uuid":"%s"}}\n' "$id"
printf '{{"type":"user","isReplay":true,"uuid":"%s","message":{{"role":"user","content":"second"}}}}\n' "$id"
printf '%s\n' '{{"type":"assistant","message":{{"model":"claude","content":[{{"type":"text","text":"second answer"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"second answer","usage":{{"input_tokens":4,"output_tokens":2}}}}'
read -r more
"#,
            gate = gate.display()
        );
        let (mut session, mut events) = steered_claude(workspace.path(), &script).await;
        // Past the old 8 s receipt budget: nothing gives up on the steer.
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(30)).await;
        tokio::time::resume();
        std::fs::write(&gate, b"").unwrap();
        let seen = until_completion(&mut events).await;
        let text: String = seen
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            text.contains("first answer") && text.contains("second answer"),
            "{text}"
        );
        let receipt = seen
            .iter()
            .position(|event| *event == steer_receipt_event(true))
            .expect("the steer is accepted");
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, HarnessEvent::ProviderTurnStarted)),
            "the steer's output is rein's turn, not one Claude began itself: {seen:?}"
        );
        let Some(HarnessEvent::TurnCompleted { status, usage }) = seen.last() else {
            unreachable!()
        };
        assert!(receipt < seen.len() - 1);
        assert_eq!(*status, TurnStatus::Completed);
        assert_eq!(usage.input_tokens, 7, "the held result's usage is kept");
        session.shutdown().await.unwrap();
    }

    // An approval Claude raises while a steer waits is answered at once: the
    // steer holds no lock, and the receipt comes only after the answer.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_approval_raised_while_a_steer_waits_is_answered_at_once() {
        let workspace = tempfile::tempdir().unwrap();
        let script = r#"#!/bin/sh
read -r first
printf '%s\n' '{"type":"user","isReplay":true,"uuid":"889e6a93-d458-4205-8c57-69a5b374647d","message":{"role":"user","content":"first"}}'
read -r second
id=$(printf '%s' "$second" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
printf '%s\n' '{"type":"control_request","request_id":"req-2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls","description":"List"},"tool_use_id":"toolu_B"}}'
read -r answer
printf '{"type":"command_lifecycle","state":"started","command_uuid":"%s"}\n' "$id"
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"done"}'
read -r more
"#;
        let (mut session, mut events) = steered_claude(workspace.path(), script).await;
        use futures::StreamExt;
        let approval_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::ApprovalRequested { approval_id, .. } = event {
                    return approval_id;
                }
            }
            panic!("no approval");
        })
        .await
        .unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            session.respond_approval(&approval_id, ApprovalDecision::Approve, None),
        )
        .await
        .expect("the answer does not wait behind the steer")
        .unwrap();
        let seen = until_completion(&mut events).await;
        assert!(seen.contains(&steer_receipt_event(true)), "{seen:?}");
        session.shutdown().await.unwrap();
    }

    // A Stop while the steer is unread declines it, ahead of the interrupted
    // end, so the daemon puts it back at the queue front.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_declines_an_unread_steer_before_the_interrupted_end() {
        let workspace = tempfile::tempdir().unwrap();
        let script = r#"#!/bin/sh
read -r first
printf '%s\n' '{"type":"user","isReplay":true,"uuid":"889e6a93-d458-4205-8c57-69a5b374647d","message":{"role":"user","content":"first"}}'
read -r second
read -r stop
printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"interrupted","num_turns":1}'
read -r more
"#;
        let (mut session, mut events) = steered_claude(workspace.path(), script).await;
        session.interrupt().await.unwrap();
        let seen = until_completion(&mut events).await;
        let declined = seen
            .iter()
            .position(|event| *event == steer_receipt_event(false))
            .expect("the steer is declined");
        assert_eq!(declined, seen.len() - 2, "{seen:?}");
        assert!(matches!(
            seen.last(),
            Some(HarnessEvent::TurnCompleted {
                status: TurnStatus::Interrupted,
                ..
            })
        ));
        session.shutdown().await.unwrap();
    }

    /// A Claude 2.1.352 session over `script`, with one prompt written under
    /// `tag`.
    #[cfg(unix)]
    async fn tagged_claude(
        workspace: &std::path::Path,
        script: &str,
        tag: &str,
    ) -> (
        Box<dyn HarnessSession>,
        futures::stream::BoxStream<'static, HarnessEvent>,
    ) {
        let path = workspace.join("claude");
        crate::test_scripts::write_script(&path, script);
        let harness = ClaudeCodeHarness::with_install(HarnessInstall {
            path,
            version: "2.1.352".into(),
        });
        let mut session = harness.start_session(spec(workspace)).await.unwrap();
        let events = session.events();
        session
            .send_tagged(
                UserInput {
                    text: "first".into(),
                    attachments: vec![],
                },
                Some(tag),
            )
            .await
            .unwrap();
        (session, events)
    }

    // A prompt written again under the same tag (a requeued turn delivered
    // onto the resumed conversation) must not reuse a uuid the transcript may
    // already hold: Claude Code 2.1.353 answers such a prompt with only its
    // echo and a `completed` lifecycle, and never runs it (ADR-214). The
    // boundary a rewind records is the uuid that was really written.
    #[cfg(unix)]
    #[tokio::test]
    async fn every_write_of_a_tagged_prompt_carries_a_fresh_uuid() {
        let workspace = tempfile::tempdir().unwrap();
        let written = workspace.path().join("written");
        let script = format!(
            r#"#!/bin/sh
read -r first
printf '%s\n' "$first" >> '{written}'
read -r second
printf '%s\n' "$second" >> '{written}'
read -r more
"#,
            written = written.display()
        );
        let tag = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let (mut session, _events) = tagged_claude(workspace.path(), &script, tag).await;
        session
            .send_tagged(
                UserInput {
                    text: "first".into(),
                    attachments: vec![],
                },
                Some(tag),
            )
            .await
            .unwrap();
        let uuids = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let text = std::fs::read_to_string(&written).unwrap_or_default();
                let uuids: Vec<String> = text
                    .lines()
                    .map(|line| {
                        let frame: serde_json::Value = serde_json::from_str(line).unwrap();
                        frame["uuid"].as_str().expect("a uuid").to_owned()
                    })
                    .collect();
                if uuids.len() == 2 {
                    return uuids;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("both prompts were written");
        assert_ne!(uuids[0], uuids[1], "each write has its own uuid");
        for uuid in &uuids {
            assert_eq!(uuid.len(), 36, "a plain uuid: {uuid}");
            assert_eq!(uuid.matches('-').count(), 4, "a plain uuid: {uuid}");
        }
        assert_eq!(
            session.provider_turn().last_message_id.as_deref(),
            Some(uuids[0].as_str()),
            "the boundary names the uuid the first write really carried"
        );
        session.shutdown().await.unwrap();
    }

    // Captured from Claude Code 2.1.353 resuming a session with a prompt whose
    // uuid the transcript already held: the echo and a `completed` lifecycle,
    // with no `queued`, `started`, `init` or `result`. t3code saw the same
    // answer without the echo. Either way the turn fails at once instead of
    // waiting out the silence watchdog (ADR-214).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_claude_completes_without_starting_fails_its_turn() {
        for echo in [true, false] {
            let workspace = tempfile::tempdir().unwrap();
            let echo_line = if echo {
                r#"printf '{"type":"user","isReplay":true,"uuid":"%s","message":{"role":"user","content":[{"type":"text","text":"first"}]}}\n' "$id""#
            } else {
                ""
            };
            let script = format!(
                r#"#!/bin/sh
read -r first
id=$(printf '%s' "$first" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
{echo_line}
printf '{{"type":"command_lifecycle","state":"completed","command_uuid":"%s"}}\n' "$id"
read -r more
"#
            );
            let (mut session, mut events) = tagged_claude(
                workspace.path(),
                &script,
                "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
            )
            .await;
            let seen = until_completion(&mut events).await;
            assert!(
                seen.iter().any(|event| matches!(
                    event,
                    HarnessEvent::Error { message, .. } if message == PROMPT_NOT_RUN_MESSAGE
                )),
                "echo {echo}: {seen:?}"
            );
            assert!(
                matches!(
                    seen.last(),
                    Some(HarnessEvent::TurnCompleted {
                        status: TurnStatus::Failed,
                        ..
                    })
                ),
                "echo {echo}: {seen:?}"
            );
            session.shutdown().await.unwrap();
        }
    }

    /// The sed line a test script uses to read the uuid a frame carries.
    #[cfg(unix)]
    const UUID_OF: &str = r#"sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p'"#;

    // The lifecycle of a prompt Claude ran ends with `completed` after the
    // turn's result (Claude Code 2.1.353, slash commands included). That is
    // no drop: each turn completes once, as it ran. Either `started` or a
    // result naming the prompt settles it, each on its own; a trailing
    // `completed` then reports no failure (the second turn would see it).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_claude_ran_settles_once_without_a_failure() {
        let variants = [
            ("started, unnamed result", true, ""),
            (
                "named result, no started",
                false,
                r#","user_message_uuid":"%s""#,
            ),
            (
                "batched result, no started",
                false,
                r#","user_message_uuids":["other","%s"]"#,
            ),
        ];
        for (name, started, named) in variants {
            let workspace = tempfile::tempdir().unwrap();
            let started_line = if started {
                r#"printf '{"type":"command_lifecycle","state":"started","command_uuid":"%s"}\n' "$id""#
            } else {
                ""
            };
            // The result names the prompt as many times as `named` has `%s`.
            let ids = " \"$id\"".repeat(named.matches("%s").count());
            let script = format!(
                r#"#!/bin/sh
turn() {{
  read -r line
  id=$(printf '%s' "$line" | {UUID_OF})
  printf '{{"type":"command_lifecycle","state":"queued","command_uuid":"%s"}}\n' "$id"
  {started_line}
  printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-x","tools":[]}}'
  printf '{{"type":"user","isReplay":true,"uuid":"%s","message":{{"role":"user","content":[{{"type":"text","text":"go"}}]}}}}\n' "$id"
  printf '%s\n' '{{"type":"assistant","uuid":"reply","message":{{"role":"assistant","model":"claude-x","content":[{{"type":"text","text":"ok"}}]}}}}'
  printf '{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"ok"{named}}}\n'{ids}
  printf '{{"type":"command_lifecycle","state":"completed","command_uuid":"%s"}}\n' "$id"
}}
turn
turn
read -r more
"#
            );
            let (mut session, mut events) = tagged_claude(
                workspace.path(),
                &script,
                "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
            )
            .await;
            let first = until_completion(&mut events).await;
            session
                .send_tagged(
                    UserInput {
                        text: "second".into(),
                        attachments: vec![],
                    },
                    Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c"),
                )
                .await
                .unwrap();
            let second = until_completion(&mut events).await;
            for seen in [&first, &second] {
                assert!(
                    !seen
                        .iter()
                        .any(|event| matches!(event, HarnessEvent::Error { .. })),
                    "{name}: {seen:?}"
                );
                assert!(
                    matches!(
                        seen.last(),
                        Some(HarnessEvent::TurnCompleted {
                            status: TurnStatus::Completed,
                            ..
                        })
                    ),
                    "{name}: {seen:?}"
                );
            }
            session.shutdown().await.unwrap();
        }
    }

    // Each frame Claude can write about one of rein's prompts, read on its
    // own (ADR-214): only `completed` with nothing settling the prompt first
    // is a prompt Claude never ran.
    #[test]
    fn prompt_not_run_reads_each_lifecycle() {
        const ID: &str = "0199a1b2-0000-7000-8000-000000000001";
        let lifecycle = |state: &str| {
            format!(r#"{{"type":"command_lifecycle","state":"{state}","command_uuid":"{ID}"}}"#)
        };
        let echo = format!(
            r#"{{"type":"user","isReplay":true,"uuid":"{ID}","message":{{"role":"user","content":[]}}}}"#
        );
        let named =
            format!(r#"{{"type":"result","subtype":"success","user_message_uuid":"{ID}"}}"#);
        let batched = format!(
            r#"{{"type":"result","subtype":"success","user_message_uuids":["other","{ID}"]}}"#
        );
        let unnamed = r#"{"type":"result","subtype":"success"}"#.to_owned();
        let other = r#"{"type":"command_lifecycle","state":"completed","command_uuid":"0199a1b2-0000-7000-8000-000000000002"}"#.to_owned();
        let completed = lifecycle("completed");
        // (case, lines, what the last line reports: None, or Some(echoed)).
        let cases: Vec<(&str, Vec<String>, Option<bool>)> = vec![
            ("completed alone", vec![completed.clone()], Some(false)),
            (
                "echo, completed",
                vec![echo.clone(), completed.clone()],
                Some(true),
            ),
            (
                "queued, completed",
                vec![lifecycle("queued"), completed.clone()],
                Some(false),
            ),
            (
                "unnamed result, completed",
                vec![unnamed, completed.clone()],
                Some(false),
            ),
            (
                "started, completed",
                vec![lifecycle("started"), completed.clone()],
                None,
            ),
            (
                "cancelled, completed",
                vec![lifecycle("cancelled"), completed.clone()],
                None,
            ),
            (
                "discarded, completed",
                vec![lifecycle("discarded"), completed.clone()],
                None,
            ),
            (
                "refused, completed",
                vec![lifecycle("refused"), completed.clone()],
                None,
            ),
            (
                "named result, completed",
                vec![named, completed.clone()],
                None,
            ),
            (
                "batched result, completed",
                vec![batched, completed.clone()],
                None,
            ),
            ("another prompt's completed", vec![other], None),
            ("not json", vec![format!("{ID} completed")], None),
        ];
        for (case, lines, expected) in cases {
            let mut unstarted = std::collections::VecDeque::from([UnstartedPrompt {
                uuid: ID.to_owned(),
                prior_chain: Some("reply-a".into()),
                echoed: false,
            }]);
            let (last, before) = lines.split_last().expect("a line");
            for line in before {
                assert_eq!(prompt_not_run(line, &mut unstarted), None, "{case}: {line}");
            }
            let got = prompt_not_run(last, &mut unstarted);
            assert_eq!(got.as_ref().map(|prompt| prompt.echoed), expected, "{case}");
            if let Some(prompt) = got {
                assert_eq!(prompt.uuid, ID, "{case}");
                assert_eq!(prompt.prior_chain.as_deref(), Some("reply-a"), "{case}");
            }
            let settled = !matches!(case, "another prompt's completed" | "not json");
            assert_eq!(unstarted.is_empty(), settled, "{case}: {unstarted:?}");
        }
    }

    // A prompt taken out of the chain hands its place back: the chain head,
    // the boundary, and any prompt written after it that recorded it.
    #[test]
    fn a_forgotten_prompt_hands_back_its_place_in_the_chain() {
        let mut state = SharedState::new();
        let b = UnstartedPrompt {
            uuid: "uuid-b".into(),
            prior_chain: Some("reply-a".into()),
            echoed: true,
        };
        state.unstarted_prompts.push_back(UnstartedPrompt {
            uuid: "uuid-c".into(),
            prior_chain: Some("uuid-b".into()),
            echoed: false,
        });
        state.last_chain_uuid = Some("uuid-c".into());
        state.prompt_boundary = Some("uuid-b".into());
        state.forget_prompt(&b);
        assert_eq!(state.last_chain_uuid.as_deref(), Some("uuid-c"));
        assert_eq!(state.prompt_boundary.as_deref(), Some("reply-a"));
        assert_eq!(
            state.unstarted_prompts[0].prior_chain.as_deref(),
            Some("reply-a")
        );

        state.last_chain_uuid = Some("uuid-b".into());
        state.forget_prompt(&b);
        assert_eq!(state.last_chain_uuid.as_deref(), Some("reply-a"));
    }

    // A write that fails leaves nothing behind: no unstarted prompt, and the
    // chain still ends at the entry before it.
    #[tokio::test]
    async fn a_failed_write_leaves_the_chain_where_it_was() {
        let mut session = closed_session();
        lock(&session.shared).last_chain_uuid = Some("reply-a".into());
        session
            .send_tagged(
                UserInput {
                    text: "hello".into(),
                    attachments: Vec::new(),
                },
                Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"),
            )
            .await
            .expect_err("the writer is gone");
        {
            let state = lock(&session.shared);
            assert!(state.unstarted_prompts.is_empty(), "{state:?}");
            assert_eq!(state.last_chain_uuid.as_deref(), Some("reply-a"));
        }
        session.shutdown().await.expect("shutdown");
    }

    // A CLI that writes no lifecycle frames never settles a prompt, so the
    // list keeps only the newest sixteen; an evicted prompt's `completed`
    // is not read as a drop.
    #[tokio::test]
    async fn rein_remembers_at_most_sixteen_unstarted_prompts() {
        let mut session = closed_session();
        let (tx, mut rx) = mpsc::channel(64);
        session.stdin_tx = Some(tx);
        for n in 0..=MAX_UNSTARTED_PROMPTS {
            session
                .send_tagged(
                    UserInput {
                        text: format!("prompt {n}"),
                        attachments: Vec::new(),
                    },
                    Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"),
                )
                .await
                .expect("written");
        }
        let mut written = Vec::new();
        while let Ok(bytes) = rx.try_recv() {
            let frame: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            written.push(frame["uuid"].as_str().unwrap().to_owned());
        }
        assert_eq!(written.len(), MAX_UNSTARTED_PROMPTS + 1);
        {
            let mut state = lock(&session.shared);
            let kept: Vec<&str> = state
                .unstarted_prompts
                .iter()
                .map(|prompt| prompt.uuid.as_str())
                .collect();
            assert_eq!(
                kept,
                written[1..].iter().map(String::as_str).collect::<Vec<_>>()
            );
            let evicted = format!(
                r#"{{"type":"command_lifecycle","state":"completed","command_uuid":"{}"}}"#,
                written[0]
            );
            assert_eq!(prompt_not_run(&evicted, &mut state.unstarted_prompts), None);
            assert_eq!(state.unstarted_prompts.len(), MAX_UNSTARTED_PROMPTS);
        }
        session.shutdown().await.expect("shutdown");
    }

    /// A script for a prompt Claude echoes and completes without running.
    #[cfg(unix)]
    fn skipped_prompt_lines() -> String {
        format!(
            r#"read -r line
id=$(printf '%s' "$line" | {UUID_OF})
printf '{{"type":"user","isReplay":true,"uuid":"%s","message":{{"role":"user","content":[{{"type":"text","text":"go"}}]}}}}\n' "$id"
printf '{{"type":"command_lifecycle","state":"completed","command_uuid":"%s"}}\n' "$id"
"#
        )
    }

    /// A script for a prompt Claude runs: `reply` is its assistant uuid, and
    /// the result takes 1234 ms and brings the session's cost to
    /// `total_cost_usd` (Claude reports a running total).
    #[cfg(unix)]
    fn paid_turn_lines(reply: &str, total_cost_usd: f64) -> String {
        format!(
            r#"read -r line
id=$(printf '%s' "$line" | {UUID_OF})
printf '{{"type":"command_lifecycle","state":"started","command_uuid":"%s"}}\n' "$id"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-x","tools":[]}}'
printf '{{"type":"user","isReplay":true,"uuid":"%s","message":{{"role":"user","content":[{{"type":"text","text":"go"}}]}}}}\n' "$id"
printf '%s\n' '{{"type":"assistant","uuid":"{reply}","message":{{"role":"assistant","model":"claude-x","content":[{{"type":"text","text":"ok"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"duration_ms":1234,"duration_api_ms":1000,"num_turns":1,"total_cost_usd":{total_cost_usd},"result":"ok","usage":{{"input_tokens":10,"output_tokens":5}}}}'
printf '{{"type":"command_lifecycle","state":"completed","command_uuid":"%s"}}\n' "$id"
"#
        )
    }

    // A → B (skipped) → C: B's uuid names an older transcript entry or
    // nothing, so C's boundary must not be it. C keeps A's reply; with no
    // entry before B, C has no native boundary (ADR-214).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_claude_never_ran_leaves_the_chain_where_it_was() {
        for with_a in [true, false] {
            let workspace = tempfile::tempdir().unwrap();
            let a = if with_a {
                paid_turn_lines("reply-a", 0.25)
            } else {
                String::new()
            };
            let script = format!(
                "#!/bin/sh\n{a}{skipped}read -r c\nread -r more\n",
                skipped = skipped_prompt_lines()
            );
            let (mut session, mut events) = tagged_claude(
                workspace.path(),
                &script,
                "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
            )
            .await;
            if with_a {
                until_completion(&mut events).await;
                session
                    .send_tagged(
                        UserInput {
                            text: "B".into(),
                            attachments: vec![],
                        },
                        Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c"),
                    )
                    .await
                    .unwrap();
            }
            let b = until_completion(&mut events).await;
            assert!(
                matches!(
                    b.last(),
                    Some(HarnessEvent::TurnCompleted {
                        status: TurnStatus::Failed,
                        ..
                    })
                ),
                "with A {with_a}: {b:?}"
            );
            session
                .send_tagged(
                    UserInput {
                        text: "C".into(),
                        attachments: vec![],
                    },
                    Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5d"),
                )
                .await
                .unwrap();
            assert_eq!(
                session.provider_turn().last_message_id.as_deref(),
                with_a.then_some("reply-a"),
                "with A {with_a}: C's boundary keeps A's reply and never names B"
            );
            session.shutdown().await.unwrap();
        }
    }

    // A skipped prompt cost nothing: its turn report must not repeat the
    // previous paid turn's cost and duration, which the daemon would add to
    // the thread again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_claude_never_ran_reports_no_cost_of_its_own() {
        let workspace = tempfile::tempdir().unwrap();
        let script = format!(
            "#!/bin/sh\n{a}{a2}{skipped}read -r more\n",
            a = paid_turn_lines("reply-a", 0.25),
            a2 = paid_turn_lines("reply-a2", 0.75),
            skipped = skipped_prompt_lines()
        );
        let (mut session, mut events) = tagged_claude(
            workspace.path(),
            &script,
            "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
        )
        .await;
        until_completion(&mut events).await;
        session
            .send_tagged(
                UserInput {
                    text: "A2".into(),
                    attachments: vec![],
                },
                Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5e"),
            )
            .await
            .unwrap();
        until_completion(&mut events).await;
        let paid = session.last_turn().expect("A2's report");
        assert_eq!((paid.cost_micros, paid.duration_ms), (500_000, 1234));
        session
            .send_tagged(
                UserInput {
                    text: "B".into(),
                    attachments: vec![],
                },
                Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c"),
            )
            .await
            .unwrap();
        until_completion(&mut events).await;
        let skipped = session.last_turn().expect("B's report");
        assert_eq!(
            (skipped.cost_micros, skipped.duration_ms, skipped.is_error),
            (0, 0, true),
            "{skipped:?}"
        );
        session.shutdown().await.unwrap();
    }

    // Stop pressed while Claude drops the prompt: the turn settles as
    // stopped, with no "send it again" error beside it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_on_a_prompt_claude_never_ran_settles_as_stopped() {
        let workspace = tempfile::tempdir().unwrap();
        let script = format!(
            r#"#!/bin/sh
read -r line
id=$(printf '%s' "$line" | {UUID_OF})
printf '{{"type":"user","isReplay":true,"uuid":"%s","message":{{"role":"user","content":[{{"type":"text","text":"go"}}]}}}}\n' "$id"
read -r stop
printf '{{"type":"command_lifecycle","state":"completed","command_uuid":"%s"}}\n' "$id"
read -r more
"#
        );
        let (mut session, mut events) = tagged_claude(
            workspace.path(),
            &script,
            "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
        )
        .await;
        session
            .interrupt_handle()
            .expect("a handle")
            .interrupt()
            .await
            .expect("stop written");
        let seen = until_completion(&mut events).await;
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, HarnessEvent::Error { .. })),
            "{seen:?}"
        );
        assert!(
            matches!(
                seen.last(),
                Some(HarnessEvent::TurnCompleted {
                    status: TurnStatus::Interrupted,
                    ..
                })
            ),
            "{seen:?}"
        );
        session.shutdown().await.unwrap();
    }

    // Claude runs a turn of its own; rein's prompt B, written behind it, is
    // completed without an echo or a start. B no longer waits, so a Stop on
    // Claude's turn is spent there and never carried onto the next prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_claude_never_ran_behind_its_own_turn_carries_no_stop() {
        use futures::StreamExt;
        let workspace = tempfile::tempdir().unwrap();
        let after = workspace.path().join("after");
        let script = format!(
            r#"#!/bin/sh
{a}printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-x","tools":[]}}'
printf '%s\n' '{{"type":"assistant","uuid":"own-1","message":{{"role":"assistant","model":"claude-x","content":[{{"type":"text","text":"working"}}]}}}}'
read -r line
id=$(printf '%s' "$line" | {UUID_OF})
printf '{{"type":"command_lifecycle","state":"completed","command_uuid":"%s"}}\n' "$id"
read -r stop
printf '%s\n' '{{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"total_cost_usd":0,"usage":{{"input_tokens":1,"output_tokens":0}}}}'
{c}while IFS= read -r line; do printf '%s\n' "$line" >> '{after}'; done
"#,
            a = paid_turn_lines("reply-a", 0.25),
            c = paid_turn_lines("reply-c", 0.25),
            after = after.display()
        );
        let (mut session, mut events) = tagged_claude(
            workspace.path(),
            &script,
            "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
        )
        .await;
        until_completion(&mut events).await;
        let send = |text: &str, tag: Option<&'static str>| {
            (
                UserInput {
                    text: text.into(),
                    attachments: vec![],
                },
                tag,
            )
        };
        let (input, tag) = send("B", Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c"));
        session.send_tagged(input, tag).await.unwrap();
        let b = until_completion(&mut events).await;
        assert!(
            matches!(
                b.last(),
                Some(HarnessEvent::TurnCompleted {
                    status: TurnStatus::Failed,
                    ..
                })
            ),
            "{b:?}"
        );
        session
            .interrupt_handle()
            .expect("a handle")
            .interrupt()
            .await
            .expect("stop written");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(event) = events.next().await {
                if matches!(event, HarnessEvent::ProviderTurnCompleted { .. }) {
                    return;
                }
            }
            panic!("the stream ended before Claude's turn did");
        })
        .await
        .expect("Claude's own turn ends");
        let (input, tag) = send("C", Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5d"));
        session.send_tagged(input, tag).await.unwrap();
        let c = until_completion(&mut events).await;
        assert!(
            matches!(
                c.last(),
                Some(HarnessEvent::TurnCompleted {
                    status: TurnStatus::Completed,
                    ..
                })
            ),
            "{c:?}"
        );
        // Anything carried onto C was written before this marker.
        let (input, tag) = send("sentinel", None);
        session.send_tagged(input, tag).await.unwrap();
        let written = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let text = std::fs::read_to_string(&after).unwrap_or_default();
                if text.contains("sentinel") {
                    return text;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the marker reached Claude");
        assert!(
            !written.contains("interrupt"),
            "no Stop was carried onto C: {written}"
        );
        session.shutdown().await.unwrap();
    }

    // Claude cancels a command it never started: the steer is declined and
    // the result it held settles the turn.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_command_declines_the_steer_and_releases_the_result() {
        let workspace = tempfile::tempdir().unwrap();
        let script = r#"#!/bin/sh
read -r first
printf '%s\n' '{"type":"user","isReplay":true,"uuid":"889e6a93-d458-4205-8c57-69a5b374647d","message":{"role":"user","content":"first"}}'
read -r second
id=$(printf '%s' "$second" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"first"}'
printf '{"type":"command_lifecycle","state":"cancelled","command_uuid":"%s"}\n' "$id"
read -r more
"#;
        let (mut session, mut events) = steered_claude(workspace.path(), script).await;
        let seen = until_completion(&mut events).await;
        assert_eq!(seen[seen.len() - 2], steer_receipt_event(false), "{seen:?}");
        assert!(matches!(
            seen.last(),
            Some(HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                ..
            })
        ));
        session.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn old_claude_refuses_native_input_without_lifecycle_receipts() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (install, log) = fake_cli(workspace.path(), "      :");
        let harness = ClaudeCodeHarness::with_install(install);
        let mut spec = spec(workspace.path());
        spec.env_overrides
            .insert("REIN_TEST_CONTROL_LOG".into(), log.display().to_string());
        let mut session = harness.start_session(spec).await.expect("start session");

        let error = session
            .steer(UserInput {
                text: "go left".into(),
                attachments: Vec::new(),
            })
            .await
            .expect_err("claude does not take a mid-turn steer");
        match error {
            HarnessError::Unsupported { feature, .. } => {
                assert!(feature.contains("steering a running turn"), "{feature}");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
        assert!(
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .all(|frame| frame["type"] != "user"),
            "a refused steer writes no user frame"
        );
        session.shutdown().await.expect("shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_default_model_switch_is_really_sent_to_the_cli() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (install, log) = fake_cli(
            workspace.path(),
            "      printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"%s\",\"response\":{\"model\":\"claude-opus-5-5\"}}}\\n' \"$rid\"",
        );
        let harness = ClaudeCodeHarness::with_install(install);
        let mut spec = spec(workspace.path());
        spec.env_overrides
            .insert("REIN_TEST_CONTROL_LOG".into(), log.display().to_string());
        let mut session = harness.start_session(spec).await.expect("start session");

        session
            .set_model("default")
            .await
            .expect("the CLI's default is a real switch");
        let requests = control_log(&log);
        assert_eq!(requests.len(), 1, "default was not treated as a no-op");
        assert_eq!(requests[0]["request"]["subtype"], "set_model");
        assert_eq!(requests[0]["request"]["model"], "default");
        session.shutdown().await.expect("shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_kept_boundary_is_the_reply_before_the_removed_prompt() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let path = workspace.path().join("claude");
        // Each prompt it reads gets one assistant reply with its own uuid. The
        // adapter must keep the reply A produced as B's boundary, not whatever
        // reply arrived later.
        let script = r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n + 1))
      printf '{"type":"assistant","uuid":"reply-%s","message":{"role":"assistant","model":"claude-x","content":[{"type":"text","text":"ok"}]}}\n' "$n"
      printf '{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1}}\n'
      ;;
  esac
done
"#;
        crate::test_scripts::write_script(&path, script);
        let harness = ClaudeCodeHarness::with_install(HarnessInstall {
            path,
            version: "2.1.329".into(),
        });
        let mut session = harness
            .start_session(spec(workspace.path()))
            .await
            .expect("start session");
        let mut events = session.events();
        session
            .send_tagged(
                UserInput {
                    text: "A".into(),
                    attachments: Vec::new(),
                },
                Some("turn-a"),
            )
            .await
            .expect("send A");
        wait_for_completion(&mut events).await;
        session
            .send_tagged(
                UserInput {
                    text: "B".into(),
                    attachments: Vec::new(),
                },
                Some("turn-b"),
            )
            .await
            .expect("send B");
        // B's own reply has been parsed by the time its turn completes.
        wait_for_completion(&mut events).await;
        assert_eq!(
            session.provider_turn().last_message_id.as_deref(),
            Some("reply-1"),
            "B's boundary is A's reply, never the one B produced"
        );
        session.shutdown().await.expect("shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_kept_turn_that_wrote_no_reply_is_the_next_boundary() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let path = workspace.path().join("claude");
        // A's prompt gets an assistant reply; B's prompt fails before writing
        // any assistant frame; C's prompt gets nothing yet. C's boundary must
        // be B's tagged prompt itself, not A's reply: cutting at A's reply
        // would drop B from the provider while the thread still shows it. B's
        // prompt is named by the uuid it was written with, never its tag
        // (ADR-214).
        let written_b = workspace.path().join("written-b");
        let script = format!(
            r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n + 1))
      if [ "$n" -eq 1 ]; then
        printf '{{"type":"assistant","uuid":"reply-1","message":{{"role":"assistant","model":"claude-x","content":[{{"type":"text","text":"ok"}}]}}}}\n'
        printf '{{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"total_cost_usd":0,"usage":{{"input_tokens":1,"output_tokens":1}}}}\n'
      elif [ "$n" -eq 2 ]; then
        printf '%s' "$line" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p' > '{written_b}'
        printf '{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"stopped before any reply","duration_ms":1,"duration_api_ms":1,"num_turns":1,"total_cost_usd":0,"usage":{{"input_tokens":1,"output_tokens":0}}}}\n'
      fi
      ;;
  esac
done
"#,
            written_b = written_b.display()
        );
        crate::test_scripts::write_script(&path, &script);
        let harness = ClaudeCodeHarness::with_install(HarnessInstall {
            path,
            version: "2.1.329".into(),
        });
        let mut session = harness
            .start_session(spec(workspace.path()))
            .await
            .expect("start session");
        let mut events = session.events();
        session
            .send_tagged(
                UserInput {
                    text: "A".into(),
                    attachments: Vec::new(),
                },
                Some("turn-a"),
            )
            .await
            .expect("send A");
        wait_for_completion(&mut events).await;
        session
            .send_tagged(
                UserInput {
                    text: "B".into(),
                    attachments: Vec::new(),
                },
                Some("turn-b"),
            )
            .await
            .expect("send B");
        wait_for_completion(&mut events).await;
        session
            .send_tagged(
                UserInput {
                    text: "C".into(),
                    attachments: Vec::new(),
                },
                Some("turn-c"),
            )
            .await
            .expect("send C");
        let b_uuid = std::fs::read_to_string(&written_b).expect("B was written");
        let b_uuid = b_uuid.trim();
        assert_ne!(b_uuid, "turn-b", "B is written under its own uuid");
        assert_eq!(
            session.provider_turn().last_message_id.as_deref(),
            Some(b_uuid),
            "C's boundary must keep B, whose turn wrote no reply"
        );
        session.shutdown().await.expect("shutdown");
    }

    /// Consumes one turn from a test session's event stream.
    #[cfg(unix)]
    async fn wait_for_completion(events: &mut futures::stream::BoxStream<'static, HarnessEvent>) {
        use futures::StreamExt as _;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(event) = events.next().await {
                if matches!(event, HarnessEvent::TurnCompleted { .. }) {
                    return;
                }
            }
            panic!("the session ended before a turn completed");
        })
        .await
        .expect("the turn completed");
    }

    #[test]
    fn every_session_answers_prompts_over_stdio_with_every_tool_on() {
        let args = session_args(&spec(Path::new("/tmp")), None, None);
        let pair = |flag: &str| {
            args.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1].clone())
        };
        assert_eq!(pair("--permission-prompt-tool").as_deref(), Some("stdio"));
        // AskUserQuestion and the plan tools are answered now (ADR-156).
        assert!(!args.iter().any(|arg| arg == "--disallowedTools"));
    }

    #[test]
    fn a_named_prompt_tool_replaces_stdio() {
        let mut spec = spec(Path::new("/tmp"));
        spec.env_overrides.insert(
            ENV_PERMISSION_PROMPT_TOOL.into(),
            "mcp__rein__approval_prompt".into(),
        );
        let args = session_args(&spec, None, None);
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--permission-prompt-tool"
                    && pair[1] == "mcp__rein__approval_prompt")
        );
        assert!(!args.iter().any(|arg| arg == "--disallowedTools"));
    }

    fn ask<'a>(tool: &'a str, input: serde_json::Value, answer: Option<&'a str>) -> Ask<'a> {
        Ask {
            tool,
            input,
            answer,
            restore_mode: None,
            remember: None,
        }
    }

    #[test]
    fn permission_answers_match_the_sdk_shape() {
        let input = json!({ "file_path": "/w/a", "content": "x" });
        let approve = permission_answer(
            "r1",
            ApprovalDecision::Approve,
            &ask("Write", input.clone(), None),
        );
        assert_eq!(approve["type"], "control_response");
        assert_eq!(approve["response"]["subtype"], "success");
        assert_eq!(approve["response"]["request_id"], "r1");
        assert_eq!(approve["response"]["response"]["behavior"], "allow");
        assert_eq!(approve["response"]["response"]["updatedInput"], input);
        assert!(
            approve["response"]["response"]
                .get("updatedPermissions")
                .is_none(),
            "a plain approval is for this call only"
        );
        let rules = vec![json!({ "type": "addRules", "destination": "session" })];
        let remembered = permission_answer(
            "r1",
            ApprovalDecision::Approve,
            &Ask {
                remember: Some(rules.clone()),
                ..ask("Write", input.clone(), None)
            },
        );
        assert_eq!(
            remembered["response"]["response"]["updatedPermissions"],
            json!(rules)
        );
        let deny = permission_answer(
            "r1",
            ApprovalDecision::Deny,
            &ask("Write", input.clone(), None),
        );
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert!(deny["response"]["response"].get("interrupt").is_none());
        let cancel = permission_answer("r1", ApprovalDecision::Cancel, &ask("Write", input, None));
        assert_eq!(cancel["response"]["response"]["interrupt"], true);
    }

    fn two_questions() -> serde_json::Value {
        json!({ "questions": [
            { "question": "Color?", "options": [{ "label": "red" }, { "label": "blue" }] },
            { "question": "Name?", "options": [{ "label": "a.txt" }], "multiSelect": true }
        ]})
    }

    #[test]
    fn a_question_is_answered_in_the_input_claude_reads_back() {
        // One answer for every question: a button or the person's own words.
        let answer = permission_answer(
            "q",
            ApprovalDecision::Approve,
            &ask("AskUserQuestion", two_questions(), Some("green, but dark")),
        );
        let response = &answer["response"]["response"];
        assert_eq!(response["behavior"], "allow");
        assert_eq!(
            response["updatedInput"]["questions"],
            two_questions()["questions"]
        );
        assert_eq!(
            response["updatedInput"]["answers"],
            json!({ "Color?": "green, but dark", "Name?": "green, but dark" })
        );

        // An answer per question, a multiple choice joined as Claude joins it.
        // The card names the questions by place; Claude gets its own keys.
        let per_question = r#"{"q1":"blue","q2":["a.txt","b.txt"]}"#;
        let answer = permission_answer(
            "q",
            ApprovalDecision::Approve,
            &ask("AskUserQuestion", two_questions(), Some(per_question)),
        );
        assert_eq!(
            answer["response"]["response"]["updatedInput"]["answers"],
            json!({ "Color?": "blue", "Name?": "a.txt, b.txt" })
        );

        // Nothing answered, or declined: Claude carries on without it.
        for (decision, answer) in [
            (ApprovalDecision::Approve, None),
            (ApprovalDecision::Approve, Some("  ")),
            (ApprovalDecision::Deny, None),
        ] {
            let reply = permission_answer(
                "q",
                decision,
                &ask("AskUserQuestion", two_questions(), answer),
            );
            assert_eq!(reply["response"]["response"]["behavior"], "deny");
        }
    }

    #[test]
    fn a_question_holding_a_secret_is_answered_under_its_own_text() {
        // The card only ever saw `q1`; Claude still gets its own key back.
        let input = json!({ "questions": [
            { "question": "Use the key sk-live-123 for the upload?", "options": [{ "label": "yes" }] }
        ]});
        let answer = permission_answer(
            "q",
            ApprovalDecision::Approve,
            &ask("AskUserQuestion", input, Some(r#"{"q1":"yes"}"#)),
        );
        assert_eq!(
            answer["response"]["response"]["updatedInput"]["answers"],
            json!({ "Use the key sk-live-123 for the upload?": "yes" })
        );
        // A button is named by its place too, and answers with its text.
        let input = json!({ "questions": [
            { "question": "Which key?", "options": [{ "label": "sk-live-123" }, { "label": "none" }] }
        ]});
        let answer = permission_answer(
            "q",
            ApprovalDecision::Approve,
            &ask("AskUserQuestion", input, Some("q1.o1")),
        );
        assert_eq!(
            answer["response"]["response"]["updatedInput"]["answers"],
            json!({ "Which key?": "sk-live-123" })
        );
    }

    /// Opus P2 r5: the card names a picked suggestion by its id, so a label
    /// masked on the card still reaches Claude as its own text, for a single
    /// and a multiple choice. Older cards keep working: a label, the
    /// person's own words, and a bare button id.
    #[test]
    fn a_masked_suggestion_is_answered_by_its_id() {
        let input = json!({ "questions": [
            { "question": "Which key?", "options": [{ "label": "sk-live-123" }, { "label": "none" }] },
            { "question": "Which files?", "multiSelect": true,
              "options": [{ "label": "a-sk-live-123.txt" }, { "label": "b.txt" }] }
        ]});
        // The ids the card is given.
        let questions = protocol::ask_questions_keyed(&input);
        let ids: Vec<Vec<Option<String>>> = questions
            .iter()
            .map(|(_, question)| {
                question
                    .options
                    .iter()
                    .map(|option| option.id.clone())
                    .collect()
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                vec![Some("q1.o1".to_owned()), Some("q1.o2".to_owned())],
                vec![Some("q2.o1".to_owned()), Some("q2.o2".to_owned())],
            ]
        );
        let answers = |option_id: &str| {
            permission_answer(
                "q",
                ApprovalDecision::Approve,
                &ask("AskUserQuestion", input.clone(), Some(option_id)),
            )["response"]["response"]["updatedInput"]["answers"]
                .clone()
        };
        // Picked by id, with the person's own words alongside in a multiple
        // choice.
        assert_eq!(
            answers(r#"{"q1":"q1.o1","q2":["q2.o1","q2.o2","c.txt"]}"#),
            json!({ "Which key?": "sk-live-123", "Which files?": "a-sk-live-123.txt, b.txt, c.txt" })
        );
        // An older card's labels and the person's own words go as they are.
        assert_eq!(
            answers(r#"{"q1":"none","q2":["b.txt"]}"#),
            json!({ "Which key?": "none", "Which files?": "b.txt" })
        );
        assert_eq!(
            answers(r#"{"q1":"[redacted]","q2":"my own"}"#),
            json!({ "Which key?": "[redacted]", "Which files?": "my own" })
        );
        // Another question's id names nothing here.
        assert_eq!(
            answers(r#"{"q1":"q2.o1","q2":"q2.o2"}"#),
            json!({ "Which key?": "q2.o1", "Which files?": "b.txt" })
        );
        // Plain text answers every question.
        assert_eq!(
            answers("later"),
            json!({ "Which key?": "later", "Which files?": "later" })
        );
    }

    #[test]
    fn an_approved_plan_hands_back_the_threads_mode() {
        let plan = json!({ "plan": "# Plan" });
        let mut answer = ask("ExitPlanMode", plan.clone(), None);
        let plain = permission_answer("p", ApprovalDecision::Approve, &answer);
        assert_eq!(plain["response"]["response"]["behavior"], "allow");
        assert!(
            plain["response"]["response"]
                .get("updatedPermissions")
                .is_none()
        );

        answer.restore_mode = Some("acceptEdits");
        let restored = permission_answer("p", ApprovalDecision::Approve, &answer);
        assert_eq!(
            restored["response"]["response"]["updatedPermissions"],
            json!([{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }])
        );
        assert_eq!(restored["response"]["response"]["updatedInput"], plan);
    }

    #[test]
    fn keep_planning_carries_the_persons_feedback() {
        let reply = permission_answer(
            "p",
            ApprovalDecision::Deny,
            &ask(
                "ExitPlanMode",
                json!({ "plan": "# Plan" }),
                Some("also mention the size"),
            ),
        );
        let response = &reply["response"]["response"];
        assert_eq!(response["behavior"], "deny");
        assert!(
            response["message"]
                .as_str()
                .is_some_and(|message| message.contains("keep planning")
                    && message.ends_with("also mention the size"))
        );
        assert!(
            response.get("interrupt").is_none(),
            "Claude keeps working on the plan"
        );
    }
}
