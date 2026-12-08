//! Native model detection.
//!
//! Every harness CLI can list the models its account may run, each in its own
//! dialect:
//!
//! - Claude Code answers an SDK `initialize` control request with `models`;
//! - Codex's `app-server` answers `model/list` (paged by `nextCursor`);
//! - OpenCode prints one `provider/model` per line from `opencode models`;
//! - Antigravity's ACP `session/new` reply carries `models.availableModels`.
//!
//! A probe is a short-lived child in its own process group. It has a hard
//! deadline, and the group is killed when the probe finishes, fails, times out
//! or is dropped. Its stderr is kept (bounded) so a failure can say why, with
//! anything that looks like a credential redacted.
//!
//! rein never hard-codes a model, and no list carries a "Default" placeholder
//! entry. Instead the one concrete model the harness itself would run is
//! marked `is_default`, so the picker can start on it: the model Claude Code's
//! `default` alias resolves to, Codex's configured `model` (else its
//! `isDefault`), OpenCode's configured `model`, an ACP session's
//! `currentModelId`. A configured model the list does not name is added, so
//! the mark always points at a listed entry. When the CLI says nothing, no
//! entry is marked and the picker starts on the first one.
//!
//! The adapters still accept a blank or `default` model id (a thread created
//! before this, or by an older client) and pass no model for it.
//!
//! Where the CLI says which reasoning efforts a model takes (Claude Code's
//! `supportedEffortLevels`, Codex's `supportedReasoningEfforts`), the model
//! carries them, so the effort control follows the model rather than a table.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rein_protocol::{HarnessKind, HarnessModel};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout};
use tokio::task::JoinHandle;

use crate::HarnessError;
#[cfg(unix)]
use crate::claude_code::process::{GroupSignal, signal_group};

/// How long a fast probe (Claude Code, Codex, OpenCode) may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the Antigravity probe may take; opening an ACP session is slow.
pub const SLOW_PROBE_TIMEOUT: Duration = Duration::from_secs(45);

/// Upper bound on Codex `model/list` pages, so a looping cursor cannot hang.
const MAX_CODEX_PAGES: usize = 20;

/// How much of a probe's stderr is kept: only its tail is ever shown.
const STDERR_KEEP: usize = 4096;

/// How long a failed probe waits for the rest of its stderr.
const STDERR_GRACE: Duration = Duration::from_millis(250);

/// Ends a child's whole tree when dropped, unless it exited normally first.
///
/// The tree is the child's process group on Unix and its kill-on-close job
/// object on Windows ([`crate::process_job`]); `taskkill /T` walks the tree
/// only while the leader is alive, so a leader killed first left its
/// children running.
pub(crate) struct TreeGuard {
    pid: Option<u32>,
    #[cfg(windows)]
    job: Option<crate::process_job::Job>,
}

impl TreeGuard {
    /// The child exited by itself: leave anything it started on purpose.
    pub(crate) fn exited(&mut self) {
        self.pid = None;
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            job.release();
        }
    }

    /// Ends the tree now.
    pub(crate) fn kill(&mut self) {
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            job.terminate();
            self.pid = None;
        }
        if let Some(pid) = self.pid.take() {
            kill_tree(pid);
        }
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Spawns `command` as the root of a tree [`TreeGuard`] can end: the leader
/// of its own process group (Unix), or inside a new kill-on-close job object
/// with no console window (Windows). The child is also killed when dropped.
pub(crate) fn spawn_tree(
    #[cfg_attr(windows, allow(unused_mut))] mut command: std::process::Command,
) -> std::io::Result<(Child, TreeGuard)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // No console window flashes up on every model refresh.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let (child, job) = crate::process_job::spawn_in_job(
            true,
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            &mut |flags| {
                command.creation_flags(flags);
                command.spawn()
            },
            &|child: &Child| Some((child.raw_handle()?, child.id()?)),
            &mut |child: &mut Child| {
                let _ = child.start_kill();
            },
        )?;
        let pid = child.id();
        Ok((child, TreeGuard { pid, job }))
    }
    #[cfg(not(windows))]
    {
        let child = spawn_retrying(|| command.spawn())?;
        let pid = child.id();
        Ok((child, TreeGuard { pid }))
    }
}

/// How often [`spawn_retrying`] tries again, and its first pause (doubled
/// each time: 10 + 20 + 40 + 80 ms at most, on a failing start only).
#[cfg(not(windows))]
const SPAWN_RETRIES: u32 = 4;
#[cfg(not(windows))]
const SPAWN_RETRY_PAUSE: Duration = Duration::from_millis(10);

/// Runs `spawn`, trying again a few times when it fails for a moment.
///
/// Two start errors pass on their own. `ETXTBSY`: the program file is still
/// open for writing somewhere, which happens just after a CLI was written
/// (an installer or self-update, or a test's stand-in) when another thread
/// of this process forked in between and its child has not reached `exec`
/// yet. `EAGAIN`: `fork` hit a process limit on a busy machine. Either one
/// used to end a sign-in with "could not be started".
#[cfg(not(windows))]
fn spawn_retrying<T>(mut spawn: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut pause = SPAWN_RETRY_PAUSE;
    let mut attempt = 0;
    loop {
        match spawn() {
            Err(error)
                if attempt < SPAWN_RETRIES
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::ExecutableFileBusy | std::io::ErrorKind::WouldBlock
                    ) =>
            {
                attempt += 1;
                tracing::debug!(%error, attempt, "starting a CLI failed for a moment; trying again");
                // A short, bounded pause on a start that is failing anyway.
                std::thread::sleep(pause);
                pause *= 2;
            }
            result => return result,
        }
    }
}

/// A probe child that is killed, with its process group, when dropped.
pub(crate) struct ProbeChild {
    child: Child,
    tree: TreeGuard,
    stderr: Arc<Mutex<String>>,
    stderr_reader: Option<JoinHandle<()>>,
}

impl ProbeChild {
    /// Spawns `program args` in its own process group with piped stdio.
    pub(crate) fn spawn(
        program: &Path,
        args: &[&str],
        scrubbed: &[&str],
        env: &[(&str, &str)],
    ) -> std::io::Result<Self> {
        let mut command = command_for(program);
        command
            .args(args)
            .current_dir(probe_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in scrubbed {
            command.env_remove(key);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        let (mut child, tree) = spawn_tree(command)?;
        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_reader = child.stderr.take().map(|pipe| {
            let buffer = Arc::clone(&stderr);
            tokio::spawn(keep_tail(BufReader::new(pipe), buffer))
        });
        Ok(Self {
            child,
            tree,
            stderr,
            stderr_reader,
        })
    }

    /// The stderr read so far, after a short wait for the rest of it.
    pub(crate) async fn stderr(&mut self) -> String {
        if let Some(reader) = self.stderr_reader.as_mut() {
            if tokio::time::timeout(STDERR_GRACE, reader).await.is_ok() {
                self.stderr_reader = None;
            }
        }
        self.stderr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// `error`, with a short redacted tail of the CLI's stderr appended.
    pub(crate) async fn describe(&mut self, error: HarnessError) -> HarnessError {
        let stderr = self.stderr().await;
        with_stderr(error, &stderr)
    }

    pub(crate) fn take_stdout(&mut self) -> Option<Lines<BufReader<ChildStdout>>> {
        self.child
            .stdout
            .take()
            .map(|stdout| BufReader::new(stdout).lines())
    }

    /// Takes the child's stdin, for a caller that writes to it while it
    /// waits for the child to exit.
    pub(crate) fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.child.stdin.take()
    }

    /// Waits for the child to exit.
    pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    pub(crate) async fn write_line(&mut self, value: &Value) -> std::io::Result<()> {
        let stdin = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::other("stdin is closed"))?;
        let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
        line.push(b'\n');
        stdin.write_all(&line).await?;
        stdin.flush().await
    }
}

impl Drop for ProbeChild {
    fn drop(&mut self) {
        // The tree first, while the leader still holds it together.
        self.tree.kill();
        let _ = self.child.start_kill();
        if let Some(reader) = self.stderr_reader.take() {
            reader.abort();
        }
    }
}

/// Reads `pipe` to the end, keeping only its last [`STDERR_KEEP`] bytes.
async fn keep_tail(mut pipe: impl AsyncBufRead + Unpin, buffer: Arc<Mutex<String>>) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match pipe.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let mut kept = buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        kept.push_str(&String::from_utf8_lossy(&line));
        if kept.len() > STDERR_KEEP {
            let cut = kept.len() - STDERR_KEEP;
            let cut = (cut..kept.len())
                .find(|index| kept.is_char_boundary(*index))
                .unwrap_or(kept.len());
            kept.drain(..cut);
        }
    }
}

/// Appends a stderr summary to a spawn, transport or protocol error.
pub(crate) fn with_stderr(error: HarnessError, stderr: &str) -> HarnessError {
    let Some(summary) = stderr_summary(stderr) else {
        return error;
    };
    match error {
        HarnessError::Spawn { harness, message } => HarnessError::Spawn {
            harness,
            message: format!("{message} ({summary})"),
        },
        HarnessError::Transport { harness, message } => HarnessError::Transport {
            harness,
            message: format!("{message} ({summary})"),
        },
        HarnessError::Protocol { harness, message } => HarnessError::Protocol {
            harness,
            message: format!("{message} ({summary})"),
        },
        other => other,
    }
}

/// At most this many stderr lines are shown.
const SUMMARY_LINES: usize = 2;

/// Each shown stderr line is cut to this many characters.
const SUMMARY_LINE_CHARS: usize = 200;

/// The last couple of non-empty stderr lines, colour codes stripped, each
/// cut short and with anything that looks like a credential redacted.
pub fn stderr_summary(stderr: &str) -> Option<String> {
    let mut lines: Vec<String> = stderr
        .lines()
        .rev()
        .map(|line| strip_ansi(line).trim().to_owned())
        .filter(|line| !line.is_empty())
        .take(SUMMARY_LINES)
        .map(|line| {
            let line = redact(&line);
            match line.char_indices().nth(SUMMARY_LINE_CHARS) {
                Some((cut, _)) => format!("{}…", &line[..cut]),
                None => line,
            }
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    lines.reverse();
    Some(lines.join(" | "))
}

/// Replaces anything that looks like a secret with `[redacted]`: the value
/// of a `key=`/`token=`-style pair or after `Bearer`, a known key prefix, or
/// any long run of letters and digits.
fn redact(line: &str) -> String {
    const SECRET_NAMES: &[&str] = &["key", "token", "secret", "password", "auth", "bearer"];
    const SECRET_PREFIXES: &[&str] = &["sk-", "ghp_", "gho_", "github_pat_", "xox", "AIza"];
    let mut redact_next = false;
    line.split(' ')
        .map(|word| {
            if std::mem::take(&mut redact_next) && !word.is_empty() {
                return "[redacted]".to_owned();
            }
            let lower = word.to_ascii_lowercase();
            let core = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            if lower.trim_end_matches(':') == "bearer" {
                redact_next = true;
                return word.to_owned();
            }
            if let Some((name, value)) = word.split_once(['=', ':'])
                && !value.is_empty()
                && SECRET_NAMES
                    .iter()
                    .any(|secret| name.to_ascii_lowercase().contains(secret))
            {
                let separator = &word[name.len()..=name.len()];
                return format!("{name}{separator}[redacted]");
            }
            if SECRET_NAMES
                .iter()
                .any(|secret| lower.trim_end_matches(':') == *secret)
                && word.ends_with(':')
            {
                redact_next = true;
                return word.to_owned();
            }
            let looks_random = core.len() >= 24
                && core.chars().any(|c| c.is_ascii_digit())
                && core.chars().any(|c| c.is_ascii_alphabetic());
            if looks_random
                || SECRET_PREFIXES
                    .iter()
                    .any(|prefix| core.starts_with(prefix) && core.len() >= 12)
            {
                return word.replace(core, "[redacted]");
            }
            word.to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Kills the probe's whole process group.
#[cfg(unix)]
pub(crate) fn kill_tree(pid: u32) {
    signal_group(pid, GroupSignal::Kill);
}

/// Kills the probe's process tree without blocking: the fallback for a child
/// that could not be put in a job (see [`TreeGuard`]).
///
/// `Drop` runs on an async worker, so `taskkill` is started and not waited
/// for (dropping a `std::process::Child` neither kills nor blocks on it), and
/// with `CREATE_NO_WINDOW` so no console flashes up on every model refresh.
#[cfg(windows)]
pub(crate) fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn kill_tree(_pid: u32) {}

/// The command that runs a harness CLI found at `program`. Every spawn of
/// one goes through here: probes, sign-ins and sessions.
///
/// On Windows the CLI is often a `.cmd` shim (npm, Antigravity), which only
/// `cmd.exe` can run. The standard library already does that (Rust 1.77.2
/// and later): for a `.cmd`/`.bat` program it starts
/// `cmd.exe /e:ON /v:OFF /d /c "…"` with the whole line quoted for `cmd`, and
/// refuses an argument it cannot pass through safely. An earlier hand-built
/// `cmd /C <path> <args>` broke on a path with spaces next to a quoted or
/// empty argument (Antigravity always passes `-p ""`): with more than two
/// quotes on the line, `cmd` strips the first and the last.
pub(crate) fn command_for(program: &Path) -> std::process::Command {
    std::process::Command::new(program)
}

/// Where probes run: the home directory, so no project config is picked up
/// from wherever the daemon was started, falling back to the temp directory.
pub(crate) fn probe_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// Runs `probe` under `deadline`, turning a timeout into a transport error.
pub(crate) async fn with_deadline<F, T>(
    harness: HarnessKind,
    deadline: Duration,
    probe: F,
) -> Result<T, HarnessError>
where
    F: std::future::Future<Output = Result<T, HarnessError>>,
{
    match tokio::time::timeout(deadline, probe).await {
        Ok(result) => result,
        Err(_) => Err(HarnessError::Transport {
            harness,
            message: format!(
                "the CLI did not list its models within {}s",
                deadline.as_secs()
            ),
        }),
    }
}

pub(crate) fn spawn_error(
    harness: HarnessKind,
    program: &Path,
    error: std::io::Error,
) -> HarnessError {
    HarnessError::Spawn {
        harness,
        message: format!("failed to run {}: {error}", program.display()),
    }
}

pub(crate) fn transport(harness: HarnessKind, message: impl Into<String>) -> HarnessError {
    HarnessError::Transport {
        harness,
        message: message.into(),
    }
}

pub(crate) fn protocol(harness: HarnessKind, message: impl Into<String>) -> HarnessError {
    HarnessError::Protocol {
        harness,
        message: message.into(),
    }
}

/// Reads the next JSON line, skipping blank and non-JSON lines.
async fn next_json(
    harness: HarnessKind,
    lines: &mut Lines<BufReader<ChildStdout>>,
) -> Result<Value, HarnessError> {
    loop {
        let line = lines
            .next_line()
            .await
            .map_err(|error| transport(harness, format!("could not read the CLI: {error}")))?
            .ok_or_else(|| transport(harness, "the CLI exited before it listed its models"))?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            return Ok(value);
        }
    }
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

const CLAUDE_REQUEST_ID: &str = "rein-models";

/// `claude -p` flags shared by every model probe.
pub(crate) const CLAUDE_PROBE_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
];

/// Keeps a probe from running the person's customizations.
///
/// A plain `claude -p` session fires the user's `SessionStart` hooks (and
/// loads plugins and MCP servers) before it answers `initialize`, so every
/// model refresh would run them. `--safe-mode` (Claude Code 2.1.3xx) turns
/// off hooks, plugins, MCP servers, CLAUDE.md and the like while auth and
/// model selection work normally; checked on 2.1.332, the model list is
/// identical with and without it and no hook runs. `--bare` would also skip
/// hooks, but it never reads OAuth or the keychain, so a signed-in account
/// would list nothing. `--no-session-persistence` keeps the throwaway
/// session out of `claude --resume`.
pub(crate) const CLAUDE_SAFE_MODE: &str = "--safe-mode";

/// Flags an older Claude Code may not know; the probe drops one only when
/// the CLI names it in an unknown-option error.
const CLAUDE_OPTIONAL_FLAGS: &[&str] = &[CLAUDE_SAFE_MODE, "--no-session-persistence"];

/// Lists Claude Code's models through the SDK `initialize` control request.
///
/// A CLI too old for `--safe-mode` (or `--no-session-persistence`) exits
/// with an unknown-option error; only then does the probe retry without
/// that flag. Any other early exit is reported with the CLI's stderr, never
/// retried: a retry without `--safe-mode` would run the person's hooks.
pub(crate) async fn probe_claude(
    program: &Path,
    scrubbed: &[&str],
) -> Result<Vec<HarnessModel>, HarnessError> {
    // Read once, before the CLI runs: what the person configured outranks the
    // alias's own pick (see `parse_claude_initialize_with`).
    probe_claude_with(program, scrubbed, claude_configured_model()).await
}

/// [`probe_claude`] with the configured model supplied, so tests never read
/// this machine's environment or settings.
async fn probe_claude_with(
    program: &Path,
    scrubbed: &[&str],
    configured: Option<String>,
) -> Result<Vec<HarnessModel>, HarnessError> {
    let harness = HarnessKind::ClaudeCode;
    with_deadline(harness, PROBE_TIMEOUT, async {
        let mut args: Vec<&str> = CLAUDE_PROBE_ARGS.to_vec();
        args.push(CLAUDE_SAFE_MODE);
        loop {
            let parse = |value: &Value| {
                parse_claude_initialize_with(value, CLAUDE_REQUEST_ID, configured.as_deref())
            };
            match claude_initialize(program, scrubbed, &args, parse).await {
                Err(ProbeFailure::ExitedEarly { stderr }) => {
                    if !drop_rejected_flag(&mut args, &stderr) {
                        return Err(with_stderr(
                            transport(harness, "the CLI exited before it listed its models"),
                            &stderr,
                        ));
                    }
                }
                Err(ProbeFailure::Failed(error)) => return Err(error),
                Ok(models) => return Ok(models),
            }
        }
    })
    .await
}

/// Drops the optional probe flag an older Claude Code rejected, from its
/// unknown-option error. `false` when the exit was about anything else, which
/// is never retried: a retry without `--safe-mode` would run the person's
/// hooks.
pub(crate) fn drop_rejected_flag(args: &mut Vec<&str>, stderr: &str) -> bool {
    let rejected = rejected_option(stderr).and_then(|flag| {
        CLAUDE_OPTIONAL_FLAGS
            .iter()
            .copied()
            .find(|known| *known == flag && args.contains(known))
    });
    let Some(flag) = rejected else {
        return false;
    };
    tracing::debug!(flag, "claude rejected a probe flag; probing without it");
    args.retain(|arg| *arg != flag);
    true
}

/// The option a CLI rejected, from an `unknown option '--flag'` error
/// (Commander's wording, which Claude Code uses).
pub fn rejected_option(stderr: &str) -> Option<&str> {
    let lower = stderr.to_ascii_lowercase();
    let at = lower.find("unknown option")? + "unknown option".len();
    let rest = stderr[at..]
        .trim_start()
        .trim_start_matches(['\'', '"', '`']);
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(rest.len());
    Some(&rest[..end]).filter(|flag| flag.starts_with("--"))
}

/// Why one Claude probe attempt failed.
enum ProbeFailure {
    /// The CLI closed stdout without answering; its stderr says why.
    ExitedEarly { stderr: String },
    /// Any other failure, already described.
    Failed(HarnessError),
}

/// Lists Claude Code's built-in commands from the same `initialize` reply.
///
/// Run with `--safe-mode` like the model probe, so no hook, plugin or MCP
/// server starts; the person's own skills and command files are read from
/// disk instead (see [`crate::commands`]).
pub(crate) async fn probe_claude_commands(
    program: &Path,
    scrubbed: &[&str],
) -> Result<Vec<rein_protocol::HarnessCommand>, HarnessError> {
    let harness = HarnessKind::ClaudeCode;
    with_deadline(harness, PROBE_TIMEOUT, async {
        let mut args: Vec<&str> = CLAUDE_PROBE_ARGS.to_vec();
        args.push(CLAUDE_SAFE_MODE);
        let parse = |value: &Value| parse_claude_initialize_commands(value, CLAUDE_REQUEST_ID);
        loop {
            match claude_initialize(program, scrubbed, &args, parse).await {
                Err(ProbeFailure::ExitedEarly { stderr }) => {
                    if !drop_rejected_flag(&mut args, &stderr) {
                        return Err(with_stderr(
                            transport(harness, "the CLI exited before it listed its commands"),
                            &stderr,
                        ));
                    }
                }
                Err(ProbeFailure::Failed(error)) => return Err(error),
                Ok(commands) => return Ok(commands),
            }
        }
    })
    .await
}

async fn claude_initialize<T>(
    program: &Path,
    scrubbed: &[&str],
    args: &[&str],
    parse: impl Fn(&Value) -> Option<Result<T, String>>,
) -> Result<T, ProbeFailure> {
    let harness = HarnessKind::ClaudeCode;
    let mut child = ProbeChild::spawn(
        program,
        args,
        scrubbed,
        &[("CLAUDE_CODE_ENTRYPOINT", "rein")],
    )
    .map_err(|error| ProbeFailure::Failed(spawn_error(harness, program, error)))?;
    match claude_exchange(&mut child, parse).await {
        Ok(models) => Ok(models),
        Err(None) => Err(ProbeFailure::ExitedEarly {
            stderr: child.stderr().await,
        }),
        Err(Some(error)) => Err(ProbeFailure::Failed(child.describe(error).await)),
    }
}

/// Sends `initialize` and reads its reply. `Err(None)` is an early exit.
async fn claude_exchange<T>(
    child: &mut ProbeChild,
    parse: impl Fn(&Value) -> Option<Result<T, String>>,
) -> Result<T, Option<HarnessError>> {
    let harness = HarnessKind::ClaudeCode;
    let mut lines = child
        .take_stdout()
        .ok_or_else(|| Some(transport(harness, "the CLI has no stdout")))?;
    // A CLI that rejects a flag may exit before reading stdin; that is
    // an early exit, not a write failure.
    let written = child
        .write_line(&json!({
            "type": "control_request",
            "request_id": CLAUDE_REQUEST_ID,
            "request": {"subtype": "initialize"},
        }))
        .await;
    loop {
        let line = lines.next_line().await.map_err(|error| {
            Some(transport(
                harness,
                format!("could not read the CLI: {error}"),
            ))
        })?;
        let Some(line) = line else {
            return Err(None);
        };
        if let Err(error) = &written {
            return Err(Some(transport(
                harness,
                format!("could not write to the CLI: {error}"),
            )));
        }
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if let Some(result) = parse(&value) {
            return result.map_err(|message| Some(protocol(harness, message)));
        }
    }
}

/// Reads the model list from Claude Code's `initialize` control response,
/// with nothing configured; see [`parse_claude_initialize_with`].
pub fn parse_claude_initialize(
    value: &Value,
    request_id: &str,
) -> Option<Result<Vec<HarnessModel>, String>> {
    parse_claude_initialize_with(value, request_id, None)
}

/// The answer to our `initialize` request, from one line of Claude Code's
/// output: `None` for any other line, the CLI's error when it refused, else
/// the `response` object. The model list and the command list each read their
/// own part of it, so a reply missing one still yields the other.
fn claude_initialize_reply<'a>(
    value: &'a Value,
    request_id: &str,
) -> Option<Result<&'a Value, String>> {
    if value.get("type").and_then(Value::as_str) != Some("control_response") {
        return None;
    }
    let response = value.get("response")?;
    if response.get("request_id").and_then(Value::as_str) != Some(request_id) {
        return None;
    }
    if response.get("subtype").and_then(Value::as_str) == Some("error") {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the initialize request failed");
        return Some(Err(message.to_owned()));
    }
    Some(Ok(response))
}

/// Claude Code's built-in commands from one line of its output, read apart
/// from the model list: a reply that names no models still lists them.
fn parse_claude_initialize_commands(
    value: &Value,
    request_id: &str,
) -> Option<Result<Vec<rein_protocol::HarnessCommand>, String>> {
    let reply = claude_initialize_reply(value, request_id)?;
    Some(reply.map(|_| crate::commands::parse_claude_commands(value)))
}

/// Reads the model list from Claude Code's `initialize` control response.
///
/// Returns `None` for any other line. Claude Code's `default` entry is an
/// alias, not a model, so it is dropped and one concrete entry is marked
/// `is_default` instead: `configured` (the model the person set, see
/// [`claude_configured_model`]) when there is one, else the entry the alias
/// resolves to. The alias's `resolvedModel` is Claude Code's built-in pick:
/// checked on 2.1.333, neither `ANTHROPIC_MODEL` nor a settings `model` moves
/// it. A configured model the list does not name is added. A model set only
/// in a project's settings cannot be seen from here; a draft the person did
/// not touch sends no model, so Claude Code still applies it.
pub fn parse_claude_initialize_with(
    value: &Value,
    request_id: &str,
    configured: Option<&str>,
) -> Option<Result<Vec<HarnessModel>, String>> {
    let response = match claude_initialize_reply(value, request_id)? {
        Ok(response) => response,
        Err(message) => return Some(Err(message)),
    };
    let Some(models) = response
        .get("response")
        .and_then(|inner| inner.get("models"))
        .and_then(Value::as_array)
    else {
        return Some(Err("the initialize reply carried no model list".into()));
    };
    // `clean` drops the alias (a placeholder id) along with duplicates.
    let listed = clean(models.iter().filter_map(|entry| {
        let id = text(entry, "value")?;
        Some(HarnessModel {
            id,
            display_name: text(entry, "displayName"),
            description: text(entry, "description"),
            is_default: false,
            efforts: claude_efforts(entry),
            effort_unsupported: claude_effort_unsupported(entry),
            default_effort: None,
        })
    }));
    // The concrete entry a model name means: named by its id, or by the full
    // model its own short alias resolves to.
    let entry_for = |wanted: &str| {
        models.iter().find_map(|entry| {
            let id = text(entry, "value").filter(|id| !is_default_placeholder(id))?;
            (id.eq_ignore_ascii_case(wanted)
                || text(entry, "resolvedModel")
                    .is_some_and(|full| full.eq_ignore_ascii_case(wanted)))
            .then_some(id)
        })
    };
    let resolves_to = match configured
        .map(str::trim)
        .filter(|model| !is_default_placeholder(model))
    {
        // Listed under its alias, or added as the person spelled it.
        Some(model) => Some(entry_for(model).unwrap_or_else(|| model.to_owned())),
        None => models
            .iter()
            .find(|entry| text(entry, "value").is_some_and(|id| is_default_placeholder(&id)))
            .and_then(|alias| text(alias, "resolvedModel"))
            .and_then(|resolved| entry_for(&resolved)),
    };
    Some(Ok(mark_default(listed, resolves_to.as_deref())))
}

/// The model the person configured for Claude Code outside a session flag:
/// `ANTHROPIC_MODEL`, else the `model` in their user settings
/// (`<CLAUDE_CONFIG_DIR or ~/.claude>/settings.json`), as Claude Code ranks
/// them (`--model` > `ANTHROPIC_MODEL` > settings).
fn claude_configured_model() -> Option<String> {
    let settings = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .and_then(|home| {
            crate::homes::harness_home(HarnessKind::ClaudeCode, Path::new(&home))
                .ok()
                .flatten()
        })
        .and_then(|dir| std::fs::read(dir.join("settings.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    claude_model_setting(
        std::env::var("ANTHROPIC_MODEL").ok().as_deref(),
        settings.as_ref(),
    )
}

/// [`claude_configured_model`] from its sources: the environment variable
/// first, then the settings' `model`; a blank or `default` value is unset.
pub fn claude_model_setting(env: Option<&str>, settings: Option<&Value>) -> Option<String> {
    env.map(str::to_owned)
        .filter(|model| !is_default_placeholder(model))
        .or_else(|| settings.and_then(|settings| text(settings, "model")))
        .map(|model| model.trim().to_owned())
        .filter(|model| !is_default_placeholder(model))
}

/// The effort levels one Claude Code model entry reports.
///
/// An entry that says it has no effort control (`supportsEffort: false`)
/// offers none, whatever else it lists.
fn claude_efforts(entry: &Value) -> Vec<String> {
    if claude_effort_unsupported(entry) {
        return Vec::new();
    }
    strings(entry.get("supportedEffortLevels"))
}

/// Whether one Claude Code model entry says it has no effort control.
fn claude_effort_unsupported(entry: &Value) -> bool {
    entry.get("supportsEffort").and_then(Value::as_bool) == Some(false)
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

/// Lists Codex's models through `app-server`'s `model/list`.
///
/// `model/list` marks Codex's built-in default with `isDefault` even when the
/// person's `config.toml` sets another `model` (checked on codex-cli 0.172),
/// so the probe also asks the app-server's `config/read` for the configured
/// model and marks that one instead. The config read is best effort and
/// short ([`CODEX_CONFIG_TIMEOUT`]): if it fails or is slow, the list keeps
/// `model/list`'s own `isDefault` mark.
pub(crate) async fn probe_codex(
    program: &Path,
    scrubbed: &[&str],
) -> Result<Vec<HarnessModel>, HarnessError> {
    let harness = HarnessKind::Codex;
    with_deadline(harness, PROBE_TIMEOUT, async {
        let mut child = ProbeChild::spawn(program, &["app-server"], scrubbed, &[])
            .map_err(|error| spawn_error(harness, program, error))?;
        match codex_exchange(&mut child).await {
            Ok(models) => Ok(models),
            Err(error) => Err(child.describe(error).await),
        }
    })
    .await
}

/// Initializes the app-server, pages through `model/list` and reads the
/// configured model.
async fn codex_exchange(child: &mut ProbeChild) -> Result<Vec<HarnessModel>, HarnessError> {
    let harness = HarnessKind::Codex;
    let mut lines = child
        .take_stdout()
        .ok_or_else(|| transport(harness, "the CLI has no stdout"))?;
    let write_error =
        |error: std::io::Error| transport(harness, format!("could not write: {error}"));

    child
        .write_line(&json!({
            "method": "initialize",
            "id": 0,
            "params": {"clientInfo": {"name": "rein", "version": env!("CARGO_PKG_VERSION")}},
        }))
        .await
        .map_err(write_error)?;
    codex_result(harness, &mut lines, 0).await?;
    child
        .write_line(&json!({"method": "initialized"}))
        .await
        .map_err(write_error)?;

    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 1..=MAX_CODEX_PAGES {
        let mut params = json!({});
        if let Some(cursor) = &cursor {
            params["cursor"] = Value::String(cursor.clone());
        }
        let id = page as u64;
        child
            .write_line(&json!({"method": "model/list", "id": id, "params": params}))
            .await
            .map_err(write_error)?;
        let result = codex_result(harness, &mut lines, id).await?;
        let (entries, next) = parse_codex_models(&result);
        models.extend(entries);
        match next {
            Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
            _ => break,
        }
    }
    let models = clean(models);
    let config_id = MAX_CODEX_PAGES as u64 + 1;
    let config = tokio::time::timeout(CODEX_CONFIG_TIMEOUT, async {
        child
            .write_line(&json!({"method": "config/read", "id": config_id, "params": {}}))
            .await
            .map_err(write_error)?;
        codex_result(harness, &mut lines, config_id).await
    })
    .await;
    let (resolves_to, configured_effort) = match config {
        Ok(Ok(result)) => (
            codex_resolved_model(&models, &result),
            codex_config_effort(&result),
        ),
        Ok(Err(error)) => {
            tracing::debug!(%error, "codex config/read failed; keeping model/list's default");
            (None, None)
        }
        Err(_) => {
            tracing::debug!("codex config/read timed out; keeping model/list's default");
            (None, None)
        }
    };
    let models = match resolves_to {
        Some(model) => mark_default(models, Some(&model)),
        None => models,
    };
    Ok(with_configured_effort(models, configured_effort.as_deref()))
}

/// How long the best-effort Codex `config/read` may take.
const CODEX_CONFIG_TIMEOUT: Duration = Duration::from_secs(3);

/// Waits for the JSON-RPC response with `id`, skipping notifications.
pub(crate) async fn codex_result(
    harness: HarnessKind,
    lines: &mut Lines<BufReader<ChildStdout>>,
    id: u64,
) -> Result<Value, HarnessError> {
    loop {
        let value = next_json(harness, lines).await?;
        if value.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the request failed");
            return Err(protocol(harness, message.to_owned()));
        }
        return Ok(value.get("result").cloned().unwrap_or(Value::Null));
    }
}

/// Reads one `model/list` page: visible models and the next cursor.
///
/// `hidden` models are skipped; `isDefault` marks the CLI's own default.
pub fn parse_codex_models(result: &Value) -> (Vec<HarnessModel>, Option<String>) {
    let models = result
        .get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter(|entry| entry.get("hidden").and_then(Value::as_bool) != Some(true))
                .filter_map(|entry| {
                    let id = text(entry, "model").or_else(|| text(entry, "id"))?;
                    Some(HarnessModel {
                        id,
                        display_name: text(entry, "displayName"),
                        description: text(entry, "description"),
                        is_default: entry.get("isDefault").and_then(Value::as_bool) == Some(true),
                        default_effort: text(entry, "defaultReasoningEffort"),
                        efforts: codex_efforts(entry),
                        effort_unsupported: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let next = text(result, "nextCursor");
    (models, next)
}

/// The reasoning efforts one Codex `model/list` entry supports, in order.
///
/// Each entry is `{reasoningEffort, description}`; a bare string is read too.
fn codex_efforts(entry: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    entry
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|effort| {
            effort
                .as_str()
                .map(str::to_owned)
                .or_else(|| text(effort, "reasoningEffort"))
        })
        .map(|effort| effort.trim().to_owned())
        .filter(|effort| !effort.is_empty() && seen.insert(effort.clone()))
        .collect()
}

/// The `model` the person configured for Codex, from `config/read`.
pub fn codex_config_model(result: &Value) -> Option<String> {
    result
        .get("config")
        .and_then(|config| text(config, "model"))
        .filter(|model| !is_default_placeholder(model))
}

/// The `model_reasoning_effort` the person configured for Codex, from
/// `config/read`.
pub fn codex_config_effort(result: &Value) -> Option<String> {
    result
        .get("config")
        .and_then(|config| text(config, "model_reasoning_effort"))
}

/// Codex runs a configured `model_reasoning_effort` for any model that takes
/// it when a turn names no level, so that is each such model's default level
/// rather than the one `model/list` reports.
pub fn with_configured_effort(
    mut models: Vec<HarnessModel>,
    configured: Option<&str>,
) -> Vec<HarnessModel> {
    let Some(effort) = configured
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    else {
        return models;
    };
    for model in &mut models {
        if let Some(level) = model
            .efforts
            .iter()
            .find(|level| level.eq_ignore_ascii_case(effort))
        {
            model.default_effort = Some(level.clone());
        }
    }
    models
}

/// What Codex runs with no `--model`, given a successful `config/read`:
/// the configured `model`, else the list's own `isDefault` entry.
pub fn codex_resolved_model(models: &[HarnessModel], config: &Value) -> Option<String> {
    codex_config_model(config).or_else(|| {
        models
            .iter()
            .find(|model| model.is_default)
            .map(|model| model.id.clone())
    })
}

// ---------------------------------------------------------------------------
// OpenCode
// ---------------------------------------------------------------------------

/// Lists OpenCode's models with `opencode models`.
///
/// `opencode models` has no default marker, so `opencode debug config` runs
/// alongside it and the configured `model` is marked. The config read is best
/// effort: if it fails, is slow or sets no model, nothing is marked.
pub(crate) async fn probe_opencode(
    program: &Path,
    scrubbed: &[&str],
) -> Result<Vec<HarnessModel>, HarnessError> {
    let harness = HarnessKind::Opencode;
    with_deadline(harness, PROBE_TIMEOUT, async {
        let (listed, configured) = tokio::join!(
            opencode_output(harness, program, &["models"], scrubbed),
            tokio::time::timeout(
                OPENCODE_CONFIG_TIMEOUT,
                opencode_output(harness, program, &["debug", "config"], scrubbed),
            ),
        );
        let (output, status, stderr) = listed?;
        let models = parse_opencode_models(&output);
        if !status.success() && models.is_empty() {
            return Err(with_stderr(
                protocol(harness, format!("`opencode models` exited with {status}")),
                &stderr,
            ));
        }
        let configured = match configured {
            Ok(Ok((output, status, _))) if status.success() => opencode_config_model(&output),
            _ => None,
        };
        Ok(mark_default(models, configured.as_deref()))
    })
    .await
}

/// How long the best-effort `opencode debug config` read may take.
const OPENCODE_CONFIG_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs one `opencode` subcommand to completion and returns its stdout,
/// exit status and stderr.
async fn opencode_output(
    harness: HarnessKind,
    program: &Path,
    args: &[&str],
    scrubbed: &[&str],
) -> Result<(String, std::process::ExitStatus, String), HarnessError> {
    let mut child = ProbeChild::spawn(program, args, scrubbed, &[])
        .map_err(|error| spawn_error(harness, program, error))?;
    // Nothing is written; closing stdin keeps a prompt from waiting.
    drop(child.child.stdin.take());
    let mut lines = child
        .take_stdout()
        .ok_or_else(|| transport(harness, "the CLI has no stdout"))?;
    let mut output = String::new();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| transport(harness, format!("could not read the CLI: {error}")))?
    {
        output.push_str(&line);
        output.push('\n');
    }
    let status = child
        .child
        .wait()
        .await
        .map_err(|error| transport(harness, format!("could not wait for the CLI: {error}")))?;
    let stderr = child.stderr().await;
    Ok((output, status, stderr))
}

/// The `model` OpenCode is configured to use, from `opencode debug config`.
///
/// The output is a JSON array of config sources in load order; a later
/// source overrides an earlier one, so the last `model` wins.
pub fn opencode_config_model(output: &str) -> Option<String> {
    let start = output.find('[')?;
    let sources: Value = serde_json::from_str(output[start..].trim()).ok()?;
    sources
        .as_array()?
        .iter()
        .filter_map(|source| source.get("info").and_then(|info| text(info, "model")))
        .next_back()
}

/// Reads `opencode models` output: one `provider/model` per line.
///
/// Anything that is not a single `provider/model` token (banners, colour
/// codes, warnings) is ignored.
pub fn parse_opencode_models(output: &str) -> Vec<HarnessModel> {
    let models = output.lines().filter_map(|line| {
        let line = strip_ansi(line);
        let line = line.trim();
        let (provider, model) = line.split_once('/')?;
        if provider.is_empty()
            || model.is_empty()
            || line.chars().any(char::is_whitespace)
            || !provider
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return None;
        }
        Some(HarnessModel {
            id: line.to_owned(),
            display_name: None,
            description: None,
            is_default: false,
            efforts: Vec::new(),
            effort_unsupported: false,
            default_effort: None,
        })
    });
    clean(models)
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(character);
    }
    out
}

// ---------------------------------------------------------------------------
// Antigravity (ACP)
// ---------------------------------------------------------------------------

/// Turns an ACP session's model list into harness models.
///
/// The session's `currentModelId` (the model a new session starts on) is
/// marked `is_default`.
pub fn acp_models(models: &[crate::acp::AcpModel], current: Option<&str>) -> Vec<HarnessModel> {
    let listed = clean(models.iter().map(|model| HarnessModel {
        id: model.model_id.clone(),
        display_name: Some(model.name.clone()).filter(|name| !name.trim().is_empty()),
        description: model.description.clone(),
        is_default: false,
        efforts: Vec::new(),
        effort_unsupported: false,
        default_effort: None,
    }));
    mark_default(listed, current)
}

/// A configured ACP agent's list, from the models its last probe advertised.
///
/// The model the probe's session opened on (`current_model`) is marked
/// `is_default`. `efforts` are the thinking levels that session offered and
/// `current_effort` the one it opened on. They describe that model only, so
/// they go on it alone; the agent said nothing about the other models'
/// levels. An agent whose probe named no current model (or one probed by an
/// older daemon) has no entry marked, so its levels wait for a session.
pub fn agent_models(
    models: &[rein_protocol::AcpAgentModel],
    efforts: &[String],
    current_model: Option<&str>,
    current_effort: Option<&str>,
) -> Vec<HarnessModel> {
    let listed = clean(models.iter().map(|model| HarnessModel {
        id: model.id.clone(),
        display_name: Some(model.name.clone()).filter(|name| !name.trim().is_empty()),
        description: None,
        is_default: false,
        efforts: Vec::new(),
        effort_unsupported: false,
        default_effort: None,
    }));
    let mut models = mark_default(listed, current_model);
    if let Some(current) = models.iter_mut().find(|model| model.is_default) {
        current.efforts = efforts
            .iter()
            .map(|effort| effort.trim())
            .filter(|effort| !effort.is_empty())
            .map(str::to_owned)
            .collect();
        current.default_effort = current_effort
            .map(str::trim)
            .filter(|effort| current.efforts.iter().any(|level| level == effort))
            .map(str::to_owned);
    }
    models
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Marks `resolves_to`, the model the harness runs when none is named, as the
/// list's only `is_default` entry.
///
/// A model the list does not name (a configured model the CLI does not
/// advertise) is added first, so the picker can start on it. With nothing
/// named, no entry is marked and the picker starts on the first one.
pub fn mark_default(mut models: Vec<HarnessModel>, resolves_to: Option<&str>) -> Vec<HarnessModel> {
    for model in &mut models {
        model.is_default = false;
    }
    let Some(id) = resolves_to
        .map(str::trim)
        .filter(|id| !is_default_placeholder(id))
    else {
        return models;
    };
    match models.iter_mut().find(|model| model.id == id) {
        Some(model) => model.is_default = true,
        None => models.insert(
            0,
            HarnessModel {
                id: id.to_owned(),
                display_name: None,
                description: None,
                is_default: true,
                efforts: Vec::new(),
                effort_unsupported: false,
                default_effort: None,
            },
        ),
    }
    models
}

/// Whether a model id is a placeholder for "the CLI's own default": blank, or
/// the `default` alias a thread made by an older client may carry. Every
/// adapter passes no model for one.
pub fn is_default_placeholder(id: &str) -> bool {
    let id = id.trim();
    id.is_empty() || id.eq_ignore_ascii_case("default")
}

/// Drops placeholders and duplicates, keeping the source order, and keeps at
/// most one `is_default` mark (the first).
fn clean(models: impl IntoIterator<Item = HarnessModel>) -> Vec<HarnessModel> {
    let mut seen = HashSet::new();
    let mut marked = false;
    models
        .into_iter()
        .filter(|model| !is_default_placeholder(&model.id))
        .filter(|model| seen.insert(model.id.clone()))
        .map(|mut model| {
            model.is_default = model.is_default && !std::mem::replace(&mut marked, true);
            model
        })
        .collect()
}

/// A JSON array of strings, trimmed, without blanks or repeats.
fn strings(value: Option<&Value>) -> Vec<String> {
    let mut seen = HashSet::new();
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|item| !item.is_empty() && seen.insert((*item).to_owned()))
        .map(str::to_owned)
        .collect()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CLI still open for writing (a forked child of another thread holds
    /// the writer's descriptor until it reaches `exec`) cannot be started
    /// for a moment; the start waits that out instead of failing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_that_is_briefly_busy_still_starts() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("dir");
        let cli = dir.path().join("cli");
        let mut writer = std::fs::File::create(&cli).expect("create");
        writer.write_all(b"#!/bin/sh\nexit 0\n").expect("write");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        // While the writer is open, exec gives "Text file busy".
        let busy = std::process::Command::new(&cli)
            .status()
            .expect_err("busy while open for writing");
        assert_eq!(busy.kind(), std::io::ErrorKind::ExecutableFileBusy);
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            drop(writer);
        });
        let (mut child, _tree) =
            spawn_tree(std::process::Command::new(&cli)).expect("started once the writer closed");
        assert!(child.wait().await.expect("exit").success());
        closer.join().expect("closer");
    }

    #[cfg(unix)]
    #[test]
    fn a_start_that_keeps_failing_gives_up_with_its_error() {
        let mut tries = 0;
        let result: std::io::Result<()> = spawn_retrying(|| {
            tries += 1;
            Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
        });
        assert_eq!(
            result.expect_err("gave up").kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(tries, SPAWN_RETRIES + 1);
        let mut tries = 0;
        let result: std::io::Result<()> = spawn_retrying(|| {
            tries += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        });
        assert_eq!(
            result.expect_err("not found").kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(tries, 1, "a missing CLI is not tried again");
    }

    /// A `.cmd` shim in a folder with a space in its name, as npm puts one
    /// under `C:\Users\First Last\AppData\Roaming\npm`, that echoes its
    /// first two arguments.
    #[cfg(windows)]
    fn windows_cmd_shim() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let folder = dir.path().join("First Last");
        std::fs::create_dir(&folder).expect("folder");
        let shim = folder.join("agent.cmd");
        std::fs::write(&shim, "@echo off\r\necho [%~1] [%~2]\r\n").expect("shim");
        (dir, shim)
    }

    #[cfg(windows)]
    #[test]
    fn windows_cmd_shim_gets_its_arguments_through_a_path_with_spaces() {
        let (_dir, shim) = windows_cmd_shim();
        let output = command_for(&shim)
            .args(["a b", ""])
            .output()
            .expect("the shim runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(stdout.trim(), "[a b] []");
    }

    fn claude_reply(models: Value) -> Value {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "r1",
                "response": {"models": models}
            }
        })
    }

    #[test]
    fn claude_commands_are_read_from_a_reply_without_models() {
        let reply = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "r1",
                "response": {"commands": [
                    {"name": "compact", "description": "Clear history but keep a summary"}
                ]}
            }
        });
        // The model list is missing, which the model probe reports as such...
        assert!(matches!(
            parse_claude_initialize(&reply, "r1"),
            Some(Err(_))
        ));
        // ...but the command list is still read.
        let commands = parse_claude_initialize_commands(&reply, "r1")
            .expect("our reply")
            .expect("commands");
        let names: Vec<&str> = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(names, ["compact"]);
        // Other lines and a refusal keep their meaning.
        assert!(parse_claude_initialize_commands(&reply, "other").is_none());
        let refused = json!({
            "type": "control_response",
            "response": {"subtype": "error", "request_id": "r1", "error": "nope"}
        });
        assert_eq!(
            parse_claude_initialize_commands(&refused, "r1"),
            Some(Err("nope".to_owned()))
        );
    }

    fn defaults(models: &[HarnessModel]) -> Vec<&str> {
        models
            .iter()
            .filter(|model| model.is_default)
            .map(|model| model.id.as_str())
            .collect()
    }

    #[test]
    fn claude_drops_its_default_alias_and_marks_the_model_it_resolves_to() {
        let value = claude_reply(json!([
            {"value": "default", "resolvedModel": "claude-sonnet-5-5",
             "displayName": "Default (recommended)", "description": "Use your settings"},
            {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus",
             "description": "Opus 5.5"},
            {"value": "sonnet", "resolvedModel": "claude-sonnet-5-5", "displayName": "Sonnet"},
            {"value": "sonnet", "displayName": "Duplicate"}
        ]));
        let models = parse_claude_initialize(&value, "r1")
            .expect("matched")
            .expect("models");
        assert_eq!(
            labels(&models),
            [
                ("opus", Some("Opus"), false),
                ("sonnet", Some("Sonnet"), true)
            ]
        );
        assert_eq!(models[0].description.as_deref(), Some("Opus 5.5"));

        // The alias may name the concrete id itself.
        let value = claude_reply(json!([
            {"value": "default", "resolvedModel": "opus"},
            {"value": "opus"}, {"value": "sonnet"}
        ]));
        let models = parse_claude_initialize(&value, "r1")
            .expect("matched")
            .expect("models");
        assert_eq!(defaults(&models), ["opus"]);
    }

    #[test]
    fn a_configured_claude_model_outranks_the_alias_pick() {
        // As Claude Code 2.1.333 answers whatever is configured: the alias
        // always resolves to its built-in pick.
        let reply = || {
            claude_reply(json!([
                {"value": "default", "resolvedModel": "claude-opus-5-5"},
                {"value": "opus", "resolvedModel": "claude-opus-5-5"},
                {"value": "haiku", "resolvedModel": "claude-haiku-5-5"}
            ]))
        };
        let marked = |configured: Option<&str>| {
            let models = parse_claude_initialize_with(&reply(), "r1", configured)
                .expect("matched")
                .expect("models");
            (
                models
                    .iter()
                    .map(|model| model.id.clone())
                    .collect::<Vec<_>>(),
                defaults(&models)
                    .iter()
                    .map(|id| (*id).to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        // Settings or ANTHROPIC_MODEL naming an alias, or a full model id.
        assert_eq!(marked(Some("haiku")).1, ["haiku"]);
        assert_eq!(marked(Some("claude-haiku-5-5")).1, ["haiku"]);
        assert_eq!(marked(Some(" HAIKU ")).1, ["haiku"]);
        // Nothing configured (or `default`): the alias's own pick.
        assert_eq!(marked(None).1, ["opus"]);
        assert_eq!(marked(Some("default")).1, ["opus"]);
        // A configured model the list does not name is added, as spelled.
        let (ids, marks) = marked(Some("opusplan"));
        assert_eq!(ids, ["opusplan", "opus", "haiku"]);
        assert_eq!(marks, ["opusplan"]);
    }

    #[test]
    fn claude_ranks_the_environment_over_settings() {
        let settings = json!({"model": "sonnet", "theme": "dark"});
        assert_eq!(
            claude_model_setting(Some("haiku"), Some(&settings)).as_deref(),
            Some("haiku")
        );
        assert_eq!(
            claude_model_setting(None, Some(&settings)).as_deref(),
            Some("sonnet")
        );
        // A blank or `default` variable leaves the settings in charge.
        assert_eq!(
            claude_model_setting(Some(" "), Some(&settings)).as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            claude_model_setting(Some("default"), Some(&settings)).as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            claude_model_setting(None, Some(&json!({"model": "default"}))),
            None
        );
        assert_eq!(claude_model_setting(None, None), None);
    }

    #[test]
    fn claude_without_a_resolvable_alias_marks_nothing() {
        for models in [
            json!([{"value": "opus"}, {"value": "sonnet"}]),
            json!([{"value": "default"}, {"value": "opus"}]),
            json!([{"value": "default", "resolvedModel": "unlisted"}, {"value": "opus"}]),
        ] {
            let models = parse_claude_initialize(&claude_reply(models), "r1")
                .expect("matched")
                .expect("models");
            assert!(defaults(&models).is_empty());
            assert!(models.iter().all(|model| model.id != "default"));
        }
    }

    #[test]
    fn claude_ignores_other_lines_and_reports_errors() {
        assert!(parse_claude_initialize(&json!({"type": "system"}), "r1").is_none());
        let other = json!({"type": "control_response", "response": {"request_id": "r2"}});
        assert!(parse_claude_initialize(&other, "r1").is_none());
        let failed = json!({"type": "control_response",
            "response": {"subtype": "error", "request_id": "r1", "error": "nope"}});
        assert_eq!(
            parse_claude_initialize(&failed, "r1").expect("matched"),
            Err("nope".into())
        );
    }

    #[test]
    fn codex_skips_hidden_models_and_marks_its_default() {
        let result = json!({
            "data": [
                {"id": "gpt-6.2-sol", "model": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol",
                 "description": "Fast", "hidden": false, "isDefault": true},
                {"id": "secret", "model": "secret", "hidden": true},
                {"id": "gpt-6.2-astra", "model": "gpt-6.2-astra", "isDefault": false}
            ],
            "nextCursor": "page-2"
        });
        let (models, next) = parse_codex_models(&result);
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["gpt-6.2-sol", "gpt-6.2-astra"]);
        assert_eq!(models[0].display_name.as_deref(), Some("GPT-6.2-Sol"));
        assert_eq!(defaults(&models), ["gpt-6.2-sol"]);
        assert_eq!(next.as_deref(), Some("page-2"));
        let (_, next) = parse_codex_models(&json!({"data": []}));
        assert!(next.is_none());
    }

    fn labels(models: &[HarnessModel]) -> Vec<(&str, Option<&str>, bool)> {
        models
            .iter()
            .map(|model| {
                (
                    model.id.as_str(),
                    model.display_name.as_deref(),
                    model.is_default,
                )
            })
            .collect()
    }

    #[test]
    fn codex_marks_the_configured_model_as_its_default() {
        let (listed, _) = parse_codex_models(&json!({"data": [
            {"model": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol", "isDefault": true,
             "defaultReasoningEffort": "medium"},
            {"model": "gpt-6.1-terra", "isDefault": false}
        ]}));
        assert_eq!(listed[0].default_effort.as_deref(), Some("medium"));
        assert_eq!(listed[1].default_effort, None);
        let marked = |config: Value| {
            let resolves_to = codex_resolved_model(&listed, &config);
            mark_default(listed.clone(), resolves_to.as_deref())
        };

        // Configured: that model is the default, not model/list's pick.
        let models = marked(json!({"config": {"model": "gpt-6.1-terra"}, "origins": {}}));
        assert_eq!(
            labels(&models),
            [
                ("gpt-6.2-sol", Some("GPT-6.2-Sol"), false),
                ("gpt-6.1-terra", None, true),
            ]
        );

        // Unset: Codex runs its own `isDefault` pick.
        let models = marked(json!({"config": {"model": null}}));
        assert_eq!(defaults(&models), ["gpt-6.2-sol"]);

        // Configured but not listed: added first, so it can be chosen.
        let models = marked(json!({"config": {"model": "my-local-model"}}));
        assert_eq!(
            labels(&models),
            [
                ("my-local-model", None, true),
                ("gpt-6.2-sol", Some("GPT-6.2-Sol"), false),
                ("gpt-6.1-terra", None, false),
            ]
        );
    }

    #[test]
    fn a_configured_codex_effort_is_each_models_default_level() {
        let (listed, _) = parse_codex_models(&json!({"data": [
            {"model": "m1", "isDefault": true, "defaultReasoningEffort": "low",
             "supportedReasoningEfforts": ["low", "medium", "high"]},
            {"model": "m2", "defaultReasoningEffort": "medium",
             "supportedReasoningEfforts": ["low", "medium"]}
        ]}));
        let config = json!({"config": {"model": null, "model_reasoning_effort": "high"}});
        assert_eq!(codex_config_effort(&config).as_deref(), Some("high"));
        let models =
            with_configured_effort(listed.clone(), codex_config_effort(&config).as_deref());
        // config.toml beats model/list for a model that takes the level...
        assert_eq!(models[0].default_effort.as_deref(), Some("high"));
        // ...and a model that does not keeps its own.
        assert_eq!(models[1].default_effort.as_deref(), Some("medium"));
        // Unset: model/list's own defaults stand.
        let unset = json!({"config": {"model_reasoning_effort": null}});
        assert_eq!(codex_config_effort(&unset), None);
        assert_eq!(with_configured_effort(listed.clone(), None), listed);
    }

    #[test]
    fn each_model_carries_the_effort_levels_its_cli_reports() {
        let value = claude_reply(json!([
            {"value": "default", "displayName": "Default (recommended)",
             "supportsEffort": true, "supportedEffortLevels": ["low", "high", "low", " "]},
            {"value": "big", "supportsEffort": true, "supportedEffortLevels": ["low", "max"]},
            {"value": "plain", "supportsEffort": false, "supportedEffortLevels": ["low"]},
            {"value": "unsaid"}
        ]));
        let models = parse_claude_initialize(&value, "r1")
            .expect("matched")
            .expect("models");
        let efforts: Vec<(&str, Vec<&str>)> = models
            .iter()
            .map(|model| {
                (
                    model.id.as_str(),
                    model.efforts.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            efforts,
            [
                ("big", vec!["low", "max"]),
                ("plain", vec![]),
                ("unsaid", vec![]),
            ]
        );
        // Only the model that said it has no effort control is marked: one
        // that said nothing about it keeps the harness's own levels.
        let unsupported: Vec<&str> = models
            .iter()
            .filter(|model| model.effort_unsupported)
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(unsupported, ["plain"]);

        // A false answer is not written, so older readers see the old shape.
        let encoded = serde_json::to_value(&models[1]).expect("encode");
        assert_eq!(encoded["effort_unsupported"], true);
        let encoded = serde_json::to_value(&models[0]).expect("encode");
        assert!(encoded.get("effort_unsupported").is_none());
        assert!(encoded.get("default_effort").is_none());

        let (listed, _) = parse_codex_models(&json!({"data": [
            {"model": "m1", "isDefault": true, "supportedReasoningEfforts": [
                {"reasoningEffort": "low", "description": "Fast"},
                {"reasoningEffort": "ultra"}
            ]},
            {"model": "m2", "supportedReasoningEfforts": ["medium"]},
            {"model": "m3"}
        ]}));
        assert_eq!(listed[0].efforts, ["low", "ultra"]);
        assert_eq!(listed[1].efforts, ["medium"]);
        assert!(listed[2].efforts.is_empty());
    }

    #[test]
    fn a_configured_agent_marks_the_model_its_session_opened_on() {
        let advertised = [
            rein_protocol::AcpAgentModel {
                id: "one".into(),
                name: "One".into(),
            },
            rein_protocol::AcpAgentModel {
                id: "default".into(),
                name: "Default".into(),
            },
            rein_protocol::AcpAgentModel {
                id: "two".into(),
                name: " ".into(),
            },
        ];
        let efforts = ["low".to_owned(), " ".to_owned(), "high".to_owned()];
        let models = agent_models(&advertised, &efforts, Some("two"), Some("high"));
        assert_eq!(
            labels(&models),
            [("one", Some("One"), false), ("two", None, true)]
        );
        // The probe's levels describe the model its session opened on only.
        assert!(models[0].efforts.is_empty());
        assert_eq!(models[1].efforts, ["low", "high"]);
        assert_eq!(models[1].default_effort.as_deref(), Some("high"));

        // A level the session did not offer is no default.
        let models = agent_models(&advertised, &efforts, Some("two"), Some("max"));
        assert_eq!(models[1].default_effort, None);

        // A probe that named no model marks none, and its levels wait for a
        // session.
        let models = agent_models(&advertised, &efforts, None, None);
        assert!(defaults(&models).is_empty());
        assert!(models.iter().all(|model| model.efforts.is_empty()));
    }

    #[test]
    fn marking_a_default_with_nothing_known_marks_nothing() {
        let models = mark_default(parse_opencode_models("a/one\nb/two\n"), None);
        assert_eq!(
            labels(&models),
            [("a/one", None, false), ("b/two", None, false)]
        );
        let models = mark_default(parse_opencode_models("a/one\nb/two\n"), Some("b/two"));
        assert_eq!(defaults(&models), ["b/two"]);
        let models = mark_default(parse_opencode_models("a/one\n"), Some("default"));
        assert!(defaults(&models).is_empty());
    }

    #[test]
    fn opencode_reads_one_provider_model_per_line() {
        let output = "\u{1b}[2mwarning: something\u{1b}[0m\n\
                      cliproxy/deepseek-v4.1-flash\n\
                      \n\
                      opencode-go/claude-haiku-5-5\n\
                      not a model line\n\
                      cliproxy/deepseek-v4.1-flash\n";
        let ids: Vec<String> = parse_opencode_models(output)
            .into_iter()
            .map(|model| model.id)
            .collect();
        assert_eq!(
            ids,
            [
                "cliproxy/deepseek-v4.1-flash",
                "opencode-go/claude-haiku-5-5"
            ]
        );
    }

    #[test]
    fn acp_models_keep_names_drop_placeholders_and_mark_the_current_model() {
        let listed = [
            crate::acp::AcpModel {
                model_id: "gemini-3-pro".into(),
                name: "Gemini 3 Pro".into(),
                description: None,
            },
            crate::acp::AcpModel {
                model_id: "default".into(),
                name: "Default".into(),
                description: None,
            },
            crate::acp::AcpModel {
                model_id: "gemini-3-flash".into(),
                name: "Gemini 3 Flash".into(),
                description: None,
            },
        ];
        let models = acp_models(&listed, Some("gemini-3-flash"));
        assert_eq!(
            labels(&models),
            [
                ("gemini-3-pro", Some("Gemini 3 Pro"), false),
                ("gemini-3-flash", Some("Gemini 3 Flash"), true),
            ]
        );
        let unknown = acp_models(&listed, None);
        assert!(defaults(&unknown).is_empty());
    }

    #[test]
    fn opencode_takes_the_last_configured_model() {
        let output = r#"[
            {"type": "document", "path": "/home/u/.config/opencode/opencode.json",
             "info": {"model": "cliproxy/glm-5.3-flash", "providers": {}}},
            {"type": "directory", "path": "/home/u/.config/opencode"},
            {"type": "document", "path": "/work/opencode.json",
             "info": {"model": "opencode-go/claude-haiku-5-5"}}
        ]"#;
        assert_eq!(
            opencode_config_model(output).as_deref(),
            Some("opencode-go/claude-haiku-5-5")
        );
        let unset = r#"[{"type": "document", "path": "/x", "info": {"providers": {}}}]"#;
        assert_eq!(opencode_config_model(unset), None);
        assert_eq!(opencode_config_model("not json"), None);
    }

    #[test]
    fn at_most_one_model_is_marked_default() {
        let model = |id: &str| HarnessModel {
            id: id.into(),
            display_name: None,
            description: None,
            is_default: true,
            efforts: Vec::new(),
            effort_unsupported: false,
            default_effort: None,
        };
        let models = clean([model("a"), model("b")]);
        assert_eq!(defaults(&models), ["a"]);
    }

    #[test]
    fn a_stderr_summary_is_short_and_carries_no_secrets() {
        let stderr = "starting\n\n\u{1b}[31mAuthorization: Bearer abcDEF123456ghiJKL789012mno\u{1b}[0m\n\
                      error: request failed api_key=sk-live-1234567890abcdef token: hunter2hunter2 \
                      using ANTHROPIC_API_KEY sk-ant-api03-ZZZZZZZZZZZZ\n";
        let summary = stderr_summary(stderr).expect("summary");
        assert!(
            !summary.contains("starting"),
            "only the last two lines: {summary}"
        );
        for secret in ["abcDEF123456", "sk-live", "hunter2", "sk-ant"] {
            assert!(!summary.contains(secret), "{secret} leaked: {summary}");
        }
        assert!(
            summary.contains("Authorization: Bearer [redacted]"),
            "{summary}"
        );
        assert!(summary.contains("api_key=[redacted]"), "{summary}");
        assert!(summary.contains("error: request failed"), "{summary}");

        let long = "x".repeat(1000);
        let summary = stderr_summary(&long).expect("summary");
        assert!(summary.chars().count() <= SUMMARY_LINE_CHARS + 1);
        assert_eq!(stderr_summary(" \n\n"), None);
        // Ordinary words, versions and paths survive.
        assert_eq!(
            stderr_summary("error: unknown option '--safe-mode' in /usr/bin/claude 2.1.3")
                .as_deref(),
            Some("error: unknown option '--safe-mode' in /usr/bin/claude 2.1.3")
        );
    }

    #[test]
    fn only_an_unknown_option_error_names_a_rejected_flag() {
        assert_eq!(
            rejected_option("error: unknown option '--safe-mode'\n"),
            Some("--safe-mode")
        );
        assert_eq!(
            rejected_option("Error: Unknown option \"--no-session-persistence\". Did you mean"),
            Some("--no-session-persistence")
        );
        assert_eq!(rejected_option("Error: not logged in"), None);
        assert_eq!(rejected_option("unknown option"), None);
    }

    /// A fake `claude` that logs each run's arguments to `runs` and then
    /// runs `body`.
    #[cfg(unix)]
    fn fake_claude(dir: &Path, body: &str) -> PathBuf {
        fake_cli(dir, "claude", body)
    }

    #[cfg(unix)]
    fn fake_cli(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let runs = dir.join("runs");
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", runs.display()),
        )
        .expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[cfg(unix)]
    fn runs(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("runs"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_is_not_retried_without_safe_mode_after_any_other_exit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = fake_claude(
            dir.path(),
            "echo 'Error: settings.json is invalid (token=abc123secretabc123secret)' >&2\nexit 1",
        );
        let error = probe_claude_with(&program, &[], None)
            .await
            .expect_err("fails");
        let message = error.to_string();
        assert!(message.contains("settings.json is invalid"), "{message}");
        assert!(!message.contains("abc123secret"), "{message}");
        let runs = runs(dir.path());
        assert_eq!(runs.len(), 1, "never retried: {runs:?}");
        assert!(runs[0].contains("--safe-mode"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_drops_only_the_flag_an_older_cli_rejects() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = fake_claude(
            dir.path(),
            r#"case "$*" in *--safe-mode*) echo "error: unknown option '--safe-mode'" >&2; exit 1;; esac
read line
echo '{"type":"control_response","response":{"subtype":"success","request_id":"rein-models","response":{"models":[{"value":"m1"}]}}}'"#,
        );
        let models = probe_claude_with(&program, &[], None)
            .await
            .expect("models");
        assert_eq!(models[0].id, "m1");
        let runs = runs(dir.path());
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!(!runs[1].contains("--safe-mode"));
        assert!(runs[1].contains("--no-session-persistence"));
    }

    /// A Codex app-server that lists two models, then answers `config/read`
    /// with `config_reply` (a shell line; `sleep` for never).
    #[cfg(unix)]
    fn fake_codex(dir: &Path, config_reply: &str) -> PathBuf {
        let config_id = MAX_CODEX_PAGES + 1;
        let config_reply = config_reply.replace("ID", &config_id.to_string());
        fake_cli(
            dir,
            "codex",
            &format!(
                r#"read init
echo '{{"id":0,"result":{{}}}}'
read initialized
read list
echo '{{"id":1,"result":{{"data":[{{"model":"m1","isDefault":true}},{{"model":"m2"}}]}}}}'
read config
{config_reply}"#
            ),
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_or_failed_codex_config_read_keeps_the_list() {
        // A failed or slow config read keeps model/list's own default.
        for (reply, default) in [
            ("sleep 30", "m1"),
            (r#"echo '{"id":ID,"error":{"message":"no config"}}'"#, "m1"),
            (
                r#"echo '{"id":ID,"result":{"config":{"model":"m2"}}}'"#,
                "m2",
            ),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let program = fake_codex(dir.path(), reply);
            let started = std::time::Instant::now();
            let models = probe_codex(&program, &[]).await.expect("models");
            assert!(
                started.elapsed() < CODEX_CONFIG_TIMEOUT + Duration::from_secs(2),
                "{reply}: took {:?}",
                started.elapsed()
            );
            let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
            assert_eq!(ids, ["m1", "m2"], "{reply}");
            assert_eq!(defaults(&models), [default], "{reply}");
        }
    }

    #[tokio::test]
    async fn a_probe_that_overruns_its_deadline_is_a_transport_error() {
        let result = with_deadline(
            HarnessKind::Codex,
            Duration::from_millis(10),
            std::future::pending::<Result<Vec<HarnessModel>, HarnessError>>(),
        )
        .await;
        assert!(matches!(result, Err(HarnessError::Transport { .. })));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropping_a_probe_kills_its_child() {
        let child = ProbeChild::spawn(Path::new("sleep"), &["30"], &[], &[]).expect("spawn");
        let pid = child.child.id().expect("pid");
        drop(child);
        // A killed child is gone or a zombie awaiting tokio's orphan reaper.
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return,
                Ok(stat) => {
                    let state = stat
                        .rsplit(')')
                        .next()
                        .and_then(|rest| rest.trim().chars().next());
                    if state == Some('Z') {
                        return;
                    }
                }
            }
        }
        panic!("the probe child survived its drop");
    }
}
