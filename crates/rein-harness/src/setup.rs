//! Installing harness CLIs and signing them in from the app (ADR-116).
//!
//! Each vendor's own installer and each CLI's own sign-in, driven by the
//! daemon so the Welcome page can show them:
//!
//! - **Install** runs the vendor's documented install script for this
//!   platform through `sh -c` (or PowerShell on Windows). None of them needs
//!   `sudo`, and stdin is closed, so a script that asked for a password would
//!   fail rather than wait. The exact command is shown before it runs.
//! - **Claude Code** signs in with its unmodified `claude auth login`. When
//!   the person's browser is on this computer, a one-line `BROWSER` helper
//!   records the link the CLI wanted to open (so nothing opens until the
//!   person presses Open) and the CLI's own localhost callback finishes the
//!   sign-in. Otherwise the CLI prints claude.ai's code-page link and the code
//!   that page shows is written to the CLI's stdin.
//! - **Codex** signs in through its `app-server`'s `account/login/start`:
//!   the browser flow on this computer, the device-code flow from anywhere
//!   else.
//! - **Antigravity** and **OpenCode** only sign in interactively; the page
//!   shows the command to run in a terminal.
//!
//! rein never reads, stores or forwards a harness's credentials. Success is
//! the CLI's own exit status and its own answer to "am I signed in".

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use rein_protocol::{HarnessKind, HarnessOutputStream, HarnessSignInMethod, HarnessSignInPrompt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::ChildStdout;
use tokio::sync::mpsc;

use crate::managed_program::HarnessProgram;
use crate::models::{ProbeChild, probe_dir, spawn_tree, stderr_summary};
use crate::versions::{UpdateLine, run_version};

/// How long a sign-in may wait for the person before it is stopped.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long a CLI may take to say whether it is signed in.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(15);

/// How long an install may run before it is stopped.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Longest output line passed on; the rest is cut.
const MAX_LINE: usize = 2_000;

/// Longest code accepted from the person.
const MAX_CODE: usize = 4_096;

/// Longest link accepted from a CLI.
const MAX_URL: usize = 16_384;

/// How long a printed Claude link waits for the browser helper's link, which
/// needs no code, before it is shown instead.
const CAPTURE_GRACE: Duration = Duration::from_secs(2);

/// Which installer script family a platform uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// macOS and Linux: `curl … | sh`.
    Posix,
    /// Windows: PowerShell's `irm … | iex`.
    Windows,
}

impl Platform {
    /// The platform this build runs on.
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }
}

/// A vendor install command and how the daemon runs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallCommand {
    /// The command as a person would type it; shown verbatim.
    pub display: String,
    /// The shell that runs it.
    pub program: String,
    /// The shell's arguments, ending with `display`.
    pub args: Vec<String>,
}

/// The vendor's own install command for `kind` on `platform`, as each vendor
/// documents it. `None` when there is none.
pub fn install_command(kind: HarnessKind, platform: Platform) -> Option<InstallCommand> {
    let display = match (kind, platform) {
        (HarnessKind::ClaudeCode, Platform::Posix) => {
            "curl -fsSL https://claude.ai/install.sh | bash"
        }
        (HarnessKind::ClaudeCode, Platform::Windows) => "irm https://claude.ai/install.ps1 | iex",
        // CODEX_NON_INTERACTIVE skips the script's "Start Codex now?" prompt.
        (HarnessKind::Codex, Platform::Posix) => {
            "curl -fsSL https://chatgpt.com/codex/install.sh | CODEX_NON_INTERACTIVE=1 sh"
        }
        (HarnessKind::Codex, Platform::Windows) => {
            "$env:CODEX_NON_INTERACTIVE='1'; irm https://chatgpt.com/codex/install.ps1 | iex"
        }
        (HarnessKind::Antigravity, Platform::Posix) => {
            "curl -fsSL https://antigravity.google/cli/install.sh | bash"
        }
        (HarnessKind::Antigravity, Platform::Windows) => {
            "irm https://antigravity.google/cli/install.ps1 | iex"
        }
        (HarnessKind::Opencode, Platform::Posix) => "curl -fsSL https://opencode.ai/install | bash",
        (HarnessKind::Opencode, Platform::Windows) => "npm install -g opencode-ai",
        (HarnessKind::Acp, _) => return None,
    }
    .to_owned();
    let (program, mut args) = match platform {
        Platform::Posix => ("sh", vec!["-c".to_owned()]),
        Platform::Windows => (
            "powershell",
            [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
    };
    args.push(display.clone());
    Some(InstallCommand {
        display,
        program: program.to_owned(),
        args,
    })
}

/// How `kind` signs in.
pub fn sign_in_method(kind: HarnessKind) -> HarnessSignInMethod {
    match kind {
        HarnessKind::ClaudeCode | HarnessKind::Codex => HarnessSignInMethod::InApp,
        HarnessKind::Antigravity => HarnessSignInMethod::Terminal {
            command: "agy".into(),
        },
        HarnessKind::Opencode => HarnessSignInMethod::Terminal {
            command: "opencode auth login".into(),
        },
        HarnessKind::Acp => HarnessSignInMethod::Terminal {
            command: String::new(),
        },
    }
}

/// `text` without terminal escape sequences or control characters, with a
/// carriage-return-redrawn line reduced to what was drawn last.
pub fn strip_ansi(text: &str) -> String {
    let text = text
        .rsplit('\r')
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                // CSI: parameters, then one final byte in @..~.
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// A line cut to [`MAX_LINE`] characters.
fn clip(line: String) -> String {
    if line.chars().count() <= MAX_LINE {
        return line;
    }
    let mut clipped: String = line.chars().take(MAX_LINE).collect();
    clipped.push('…');
    clipped
}

/// Whether `url` is an `https` link with no credentials to a host that is
/// `domains` or under one of them.
fn https_link(url: &str, domains: &[&str]) -> Option<String> {
    let text = url.trim();
    if text.len() > MAX_URL || text.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = reqwest::Url::parse(text).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    domains
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        .then(|| text.to_owned())
}

/// Hosts Claude Code's sign-in pages live on.
const CLAUDE_HOSTS: &[&str] = &["claude.ai", "claude.com", "anthropic.com"];

/// Hosts Codex's sign-in pages live on.
const CODEX_HOSTS: &[&str] = &["openai.com", "chatgpt.com"];

/// The first Claude sign-in link in a line Claude Code printed.
pub fn claude_sign_in_url(line: &str) -> Option<String> {
    line.split_whitespace()
        .filter(|word| word.starts_with("https://"))
        .find_map(|word| https_link(word, CLAUDE_HOSTS))
}

/// Reads `claude auth status --json`: `Some(loggedIn)`, or `None` when the
/// answer is not that document (an older CLI without `auth status`).
pub fn parse_claude_auth_status(stdout: &str) -> Option<bool> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    value.get("loggedIn").and_then(Value::as_bool)
}

/// Reads `codex login status`: it exits 0 when signed in and says "Not logged
/// in" when not. Anything else is not an answer.
pub fn parse_codex_login_status(code: Option<i32>, stdout: &str, stderr: &str) -> Option<bool> {
    if code == Some(0) {
        return Some(true);
    }
    let said = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    said.contains("not logged in").then_some(false)
}

/// Runs a short CLI command off the runtime and returns its output.
async fn run_quick(program: &HarnessProgram, args: &[&str]) -> Option<std::process::Output> {
    let mut command = program.command();
    command.args(args).current_dir(probe_dir());
    tokio::task::spawn_blocking(move || run_version(command, STATUS_TIMEOUT).ok())
        .await
        .ok()
        .flatten()
}

/// Whether the CLI `program` starts says it is signed in. `None` when it
/// cannot say (no such command, a timeout, a harness that has no way to ask).
pub async fn signed_in(kind: HarnessKind, program: impl Into<HarnessProgram>) -> Option<bool> {
    let program: &HarnessProgram = &program.into();
    match kind {
        HarnessKind::ClaudeCode => {
            let output = run_quick(program, &["auth", "status", "--json"]).await?;
            parse_claude_auth_status(&String::from_utf8_lossy(&output.stdout))
        }
        HarnessKind::Codex => {
            let output = run_quick(program, &["login", "status"]).await?;
            parse_codex_login_status(
                output.status.code(),
                &String::from_utf8_lossy(&output.stdout),
                &String::from_utf8_lossy(&output.stderr),
            )
        }
        HarnessKind::Antigravity | HarnessKind::Opencode | HarnessKind::Acp => None,
    }
}

/// Runs an install command, reporting each output line. Returns its exit
/// code. Dropping the future (a cancel) kills the command with everything it
/// started.
pub async fn run_install(
    command: &InstallCommand,
    on_line: &(dyn Fn(UpdateLine) + Send + Sync),
) -> Result<i32, String> {
    let mut process = std::process::Command::new(&command.program);
    process
        .args(&command.args)
        .current_dir(probe_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, mut guard) =
        spawn_tree(process).map_err(|_| format!("{} could not be started.", command.program))?;
    let mut stdout = child.stdout.take().map(|out| BufReader::new(out).lines());
    let mut stderr = child.stderr.take().map(|err| BufReader::new(err).lines());
    let send = |stream, text: String| {
        let text = clip(strip_ansi(&text));
        if !text.trim().is_empty() {
            on_line(UpdateLine { stream, text });
        }
    };
    while stdout.is_some() || stderr.is_some() {
        tokio::select! {
            line = async { stdout.as_mut().expect("guarded").next_line().await }, if stdout.is_some() => {
                match line {
                    Ok(Some(text)) => send(HarnessOutputStream::Stdout, text),
                    _ => stdout = None,
                }
            }
            line = async { stderr.as_mut().expect("guarded").next_line().await }, if stderr.is_some() => {
                match line {
                    Ok(Some(text)) => send(HarnessOutputStream::Stderr, text),
                    _ => stderr = None,
                }
            }
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|_| "rein lost track of the installer.".to_owned())?;
    guard.exited();
    Ok(status.code().unwrap_or(-1))
}

/// Something a running sign-in reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInUpdate {
    /// A line the CLI printed.
    Output(UpdateLine),
    /// The link (and code) to show.
    Prompt(HarnessSignInPrompt),
}

/// Why a sign-in failed, split by who may read it.
///
/// A CLI's own words can quote a sign-in link or a device code, which is
/// enough to finish that sign-in with someone else's account. So rein's
/// sentence and the CLI's words never share a string: `message` is shown on
/// every device, `detail` only where the sign-in's output is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInFailure {
    /// rein's own sentence for the person; never contains CLI output.
    pub message: String,
    /// The tail of what the CLI said (its stderr, or its answer), redacted
    /// and cut short. Only for those who may see the sign-in's output.
    pub detail: Option<String>,
}

impl SignInFailure {
    /// A failure with the CLI's last words attached.
    fn with_detail(message: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            message: message.into(),
            detail,
        }
    }
}

impl From<String> for SignInFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            detail: None,
        }
    }
}

impl From<&str> for SignInFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

/// Runs `kind`'s own sign-in until it finishes. Updates go to `updates`; a
/// code the person pasted arrives on `codes`. Dropping the future (a cancel)
/// stops the CLI.
pub async fn sign_in(
    kind: HarnessKind,
    program: impl Into<HarnessProgram>,
    same_machine: bool,
    updates: mpsc::UnboundedSender<SignInUpdate>,
    codes: mpsc::UnboundedReceiver<String>,
) -> Result<(), SignInFailure> {
    let program: &HarnessProgram = &program.into();
    let flow = async {
        match kind {
            HarnessKind::ClaudeCode => claude_sign_in(program, same_machine, updates, codes).await,
            HarnessKind::Codex => codex_sign_in(program, same_machine, updates).await,
            HarnessKind::Antigravity | HarnessKind::Opencode | HarnessKind::Acp => {
                Err("This agent signs in from a terminal on the computer.".into())
            }
        }
    };
    tokio::time::timeout(SIGN_IN_TIMEOUT, flow)
        .await
        .unwrap_or_else(|_| Err("Sign-in timed out. Start it again.".into()))
}

/// A `BROWSER` helper that records the link a CLI wanted to open.
struct BrowserCapture {
    dir: tempfile::TempDir,
}

impl BrowserCapture {
    #[cfg(unix)]
    fn new() -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("rein-sign-in-")
            .tempdir()
            .ok()?;
        let quote =
            |path: PathBuf| format!("'{}'", path.display().to_string().replace('\'', r"'\''"));
        let partial = quote(dir.path().join("url.partial"));
        let done = quote(dir.path().join("url"));
        let script =
            format!("#!/bin/sh\nprintf '%s\\n' \"$1\" > {partial} && mv {partial} {done}\n");
        let helper = dir.path().join("browser");
        std::fs::write(&helper, script).ok()?;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).ok()?;
        Some(Self { dir })
    }

    #[cfg(not(unix))]
    fn new() -> Option<Self> {
        None
    }

    fn helper(&self) -> PathBuf {
        self.dir.path().join("browser")
    }

    fn captured(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.dir.path().join("url")).ok()?;
        https_link(text.trim(), CLAUDE_HOSTS)
    }
}

/// Whether a pasted code is one the CLI could take.
fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= MAX_CODE && !code.chars().any(char::is_whitespace)
}

async fn claude_sign_in(
    program: &HarnessProgram,
    same_machine: bool,
    updates: mpsc::UnboundedSender<SignInUpdate>,
    mut codes: mpsc::UnboundedReceiver<String>,
) -> Result<(), SignInFailure> {
    let capture = if same_machine {
        BrowserCapture::new()
    } else {
        None
    };
    let helper = capture
        .as_ref()
        .map(|capture| capture.helper().display().to_string());
    let mut env: Vec<(&str, &str)> = Vec::new();
    match helper.as_deref() {
        Some(helper) => env.push(("BROWSER", helper)),
        // `BROWSER=true` makes the CLI only print its link. Windows has no
        // `true`; there the CLI may open the browser itself, as it always has.
        None if cfg!(unix) => env.push(("BROWSER", "true")),
        None => {}
    }
    let mut child = ProbeChild::spawn(program, &["auth", "login", "--claudeai"], &[], &env)
        .map_err(|_| "Claude Code could not be started.".to_owned())?;
    let mut lines = child
        .take_stdout()
        .ok_or_else(|| "Claude Code could not be started.".to_owned())?;
    let mut stdin = child.take_stdin();
    let mut stdout_open = true;
    let mut codes_open = true;
    let mut printed: Option<(String, tokio::time::Instant)> = None;
    let mut prompted = false;
    let mut accepts_code = false;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let status = loop {
        tokio::select! {
            line = lines.next_line(), if stdout_open => match line {
                Ok(Some(line)) => {
                    let text = clip(strip_ansi(&line));
                    if printed.is_none()
                        && let Some(url) = claude_sign_in_url(&text)
                    {
                        printed = Some((url, tokio::time::Instant::now()));
                    }
                    if !text.trim().is_empty() {
                        let _ = updates.send(SignInUpdate::Output(UpdateLine {
                            stream: HarnessOutputStream::Stdout,
                            text,
                        }));
                    }
                }
                _ => stdout_open = false,
            },
            code = codes.recv(), if codes_open => match code {
                Some(code) => {
                    let code = code.trim().to_owned();
                    if accepts_code && valid_code(&code)
                        && let Some(stdin) = stdin.as_mut()
                    {
                        // Never logged: it is a one-time sign-in code.
                        let _ = stdin.write_all(format!("{code}\n").as_bytes()).await;
                        let _ = stdin.flush().await;
                    }
                }
                None => codes_open = false,
            },
            status = child.wait() => break status,
            _ = tick.tick(), if !prompted => {
                let captured = capture.as_ref().and_then(BrowserCapture::captured);
                let prompt = match (captured, &printed) {
                    (Some(url), _) => Some((url, false)),
                    (None, Some((url, at)))
                        if capture.is_none() || at.elapsed() >= CAPTURE_GRACE =>
                    {
                        Some((url.clone(), true))
                    }
                    _ => None,
                };
                if let Some((url, code)) = prompt {
                    prompted = true;
                    accepts_code = code;
                    let _ = updates.send(SignInUpdate::Prompt(HarnessSignInPrompt {
                        url,
                        user_code: None,
                        accepts_code: code,
                    }));
                }
            }
        }
    };
    drop(stdin);
    let status = status.map_err(|_| "rein lost track of Claude Code's sign-in.".to_owned())?;
    if !status.success() {
        // What the CLI said goes in `detail`, never the sentence: it can be a
        // vendor link or a device code printed just before it gave up.
        let stderr = child.stderr().await;
        return Err(SignInFailure::with_detail(
            "Claude Code could not finish signing in. Start sign-in again.",
            stderr_summary(&stderr),
        ));
    }
    match signed_in(HarnessKind::ClaudeCode, program).await {
        Some(false) => {
            Err("Claude Code did not report a signed-in account. Start sign-in again.".into())
        }
        _ => Ok(()),
    }
}

/// Reads the next JSON line from the app-server, `None` once it closed.
async fn next_value(lines: &mut Lines<BufReader<ChildStdout>>) -> Option<Value> {
    read_value(lines).await.ok()
}

/// Reads the next JSON line from the app-server; an error says whether its
/// output closed or could not be read.
async fn read_value(lines: &mut Lines<BufReader<ChildStdout>>) -> std::io::Result<Value> {
    loop {
        let Some(line) = lines.next_line().await? else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "it exited before answering",
            ));
        };
        if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
            return Ok(value);
        }
    }
}

/// The step at which a Codex app-server failed to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexStart {
    /// Starting the process.
    Spawn,
    /// Sending `initialize`.
    Initialize,
    /// Reading the answer to `initialize`.
    Handshake,
    /// Sending `initialized`.
    Initialized,
}

impl CodexStart {
    fn describe(self) -> &'static str {
        match self {
            Self::Spawn => "starting `codex app-server`",
            Self::Initialize => "sending initialize",
            Self::Handshake => "waiting for its answer to initialize",
            Self::Initialized => "sending initialized",
        }
    }
}

/// "Codex could not be started", with the step and rein's own error (an
/// I/O error, never Codex's words) in the sentence, and what Codex said (its
/// answer, then the tail of its stderr) in the detail. Also logged.
fn codex_not_started(
    stage: CodexStart,
    error: &dyn std::fmt::Display,
    said: Option<&str>,
    stderr: &str,
) -> SignInFailure {
    let message = format!(
        "Codex could not be started ({}: {error}).",
        stage.describe()
    );
    tracing::warn!(stage = stage.describe(), %error, "Codex app-server did not start");
    let detail = [said.and_then(stderr_summary), stderr_summary(stderr)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    SignInFailure::with_detail(message, (!detail.is_empty()).then(|| detail.join(" | ")))
}

/// Codex's words when ChatGPT refuses device-code sign-in for an account.
fn device_code_refused(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("device code login is not enabled")
        || message.contains("device code request failed with status 403")
        || message.contains("device code request failed with status 404")
}

/// The sentence for a failed Codex sign-in. The CLI's own words are matched,
/// never shown: they can quote a provider reply.
fn codex_failure(message: Option<&str>) -> String {
    if message.is_some_and(device_code_refused) {
        "ChatGPT refused device-code sign-in. Turn on device code sign-in for Codex in ChatGPT's security settings, or sign in on the computer itself.".to_owned()
    } else {
        "Codex could not finish ChatGPT sign-in. Start sign-in again.".to_owned()
    }
}

/// Reads `account/login/start`'s answer: the link, an optional device code,
/// and the login id.
pub fn parse_codex_login_start(result: &Value) -> Option<(String, Option<String>, String)> {
    let login_id = result.get("loginId")?.as_str()?.to_owned();
    match result.get("type")?.as_str()? {
        "chatgpt" => {
            let url = https_link(result.get("authUrl")?.as_str()?, CODEX_HOSTS)?;
            Some((url, None, login_id))
        }
        "chatgptDeviceCode" => {
            let url = https_link(result.get("verificationUrl")?.as_str()?, CODEX_HOSTS)?;
            let code = result.get("userCode")?.as_str()?.trim().to_owned();
            (!code.is_empty() && code.len() <= 256).then_some((url, Some(code), login_id))
        }
        _ => None,
    }
}

/// Whether an `account/login/completed` notification ends the login
/// `login_id`. Its `loginId` is optional in Codex's schema; this app-server
/// started exactly one login, so a completion that names none is that one.
fn completion_is_ours(params: &Value, login_id: &str) -> bool {
    match params.get("loginId") {
        None | Some(Value::Null) => true,
        Some(id) => id.as_str() == Some(login_id),
    }
}

async fn codex_sign_in(
    program: &HarnessProgram,
    same_machine: bool,
    updates: mpsc::UnboundedSender<SignInUpdate>,
) -> Result<(), SignInFailure> {
    let stopped = || "Codex stopped before sign-in finished. Start sign-in again.".to_owned();
    let mut child = ProbeChild::spawn(program, &["app-server"], &[], &[])
        .map_err(|error| codex_not_started(CodexStart::Spawn, &error, None, ""))?;
    let Some(mut lines) = child.take_stdout() else {
        return Err(codex_not_started(
            CodexStart::Spawn,
            &"its output was not piped",
            None,
            "",
        ));
    };
    let initialize = json!({
        "method": "initialize",
        "id": 0,
        "params": {"clientInfo": {"name": "rein", "version": env!("CARGO_PKG_VERSION")}},
    });
    if let Err(error) = child.write_line(&initialize).await {
        let stderr = child.stderr().await;
        return Err(codex_not_started(
            CodexStart::Initialize,
            &error,
            None,
            &stderr,
        ));
    }
    loop {
        let value = match read_value(&mut lines).await {
            Ok(value) => value,
            Err(error) => {
                let stderr = child.stderr().await;
                return Err(codex_not_started(
                    CodexStart::Handshake,
                    &error,
                    None,
                    &stderr,
                ));
            }
        };
        if value.get("id").and_then(Value::as_u64) == Some(0) {
            if let Some(error) = value.get("error") {
                let said = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("an error");
                let stderr = child.stderr().await;
                return Err(codex_not_started(
                    CodexStart::Handshake,
                    &"it answered with an error",
                    Some(said),
                    &stderr,
                ));
            }
            break;
        }
    }
    if let Err(error) = child.write_line(&json!({"method": "initialized"})).await {
        let stderr = child.stderr().await;
        return Err(codex_not_started(
            CodexStart::Initialized,
            &error,
            None,
            &stderr,
        ));
    }
    let kind = if same_machine {
        "chatgpt"
    } else {
        "chatgptDeviceCode"
    };
    child
        .write_line(&json!({"method": "account/login/start", "id": 1, "params": {"type": kind}}))
        .await
        .map_err(|_| stopped())?;
    // Codex may report completion before its start answer is read.
    let mut completions: Vec<Value> = Vec::new();
    let started = loop {
        let value = next_value(&mut lines).await.ok_or_else(stopped)?;
        if value.get("method").and_then(Value::as_str) == Some("account/login/completed") {
            completions.push(value.get("params").cloned().unwrap_or(Value::Null));
            continue;
        }
        if value.get("id").and_then(Value::as_u64) != Some(1) {
            continue;
        }
        if let Some(error) = value.get("error") {
            let said = error.get("message").and_then(Value::as_str);
            return Err(SignInFailure::with_detail(
                codex_failure(said),
                said.and_then(stderr_summary),
            ));
        }
        break value.get("result").cloned().unwrap_or(Value::Null);
    };
    let (url, user_code, login_id) = parse_codex_login_start(&started)
        .ok_or_else(|| "Codex returned a sign-in link rein could not use.".to_owned())?;
    let _ = updates.send(SignInUpdate::Prompt(HarnessSignInPrompt {
        url,
        user_code,
        accepts_code: false,
    }));
    let is_ours = |params: &Value| completion_is_ours(params, &login_id);
    let completed = match completions.into_iter().find(|params| is_ours(params)) {
        Some(params) => params,
        None => loop {
            let value = next_value(&mut lines).await.ok_or_else(stopped)?;
            if value.get("method").and_then(Value::as_str) == Some("account/login/completed") {
                let params = value.get("params").cloned().unwrap_or(Value::Null);
                if is_ours(&params) {
                    break params;
                }
            }
        },
    };
    if completed.get("success").and_then(Value::as_bool) != Some(true) {
        let said = completed.get("error").and_then(Value::as_str);
        return Err(SignInFailure::with_detail(
            codex_failure(said),
            said.and_then(stderr_summary),
        ));
    }
    child
        .write_line(&json!({"method": "account/read", "id": 2, "params": {"refreshToken": false}}))
        .await
        .map_err(|_| stopped())?;
    loop {
        let value = next_value(&mut lines).await.ok_or_else(stopped)?;
        if value.get("id").and_then(Value::as_u64) != Some(2) {
            continue;
        }
        let account = value
            .get("result")
            .and_then(|result| result.get("account"))
            .filter(|account| account.is_object());
        return match account {
            Some(_) => Ok(()),
            None => Err("Codex did not report a signed-in account. Start sign-in again.".into()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes an executable stand-in CLI called `name` into `dir`.
    ///
    /// Through [`crate::test_scripts::write_script`], never `std::fs::write`:
    /// a script this process had open for writing while another test thread
    /// forked can fail to start with `ETXTBSY` ("Text file busy"), which the
    /// sign-in reported as "Codex could not be started" under load.
    #[cfg(unix)]
    fn fake_cli(dir: &tempfile::TempDir, name: &str, script: &str) -> PathBuf {
        let cli = dir.path().join(name);
        crate::test_scripts::write_script(&cli, script);
        cli
    }

    #[test]
    fn every_built_in_harness_has_an_installer_on_both_platforms() {
        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Antigravity,
            HarnessKind::Opencode,
        ] {
            for platform in [Platform::Posix, Platform::Windows] {
                let command = install_command(kind, platform).expect("an installer");
                assert_eq!(command.args.last(), Some(&command.display));
                assert!(
                    !command.display.contains("sudo"),
                    "no installer may ask for sudo: {}",
                    command.display
                );
            }
        }
        assert!(install_command(HarnessKind::Acp, Platform::Posix).is_none());
        let posix = install_command(HarnessKind::ClaudeCode, Platform::Posix).expect("claude");
        assert_eq!(posix.program, "sh");
        assert_eq!(posix.args[0], "-c");
        let windows = install_command(HarnessKind::Codex, Platform::Windows).expect("codex");
        assert_eq!(windows.program, "powershell");
        assert!(windows.args.contains(&"-NonInteractive".to_owned()));
    }

    #[test]
    fn claude_and_codex_sign_in_in_app_and_the_others_in_a_terminal() {
        assert_eq!(
            sign_in_method(HarnessKind::ClaudeCode),
            HarnessSignInMethod::InApp
        );
        assert_eq!(
            sign_in_method(HarnessKind::Codex),
            HarnessSignInMethod::InApp
        );
        assert!(matches!(
            sign_in_method(HarnessKind::Opencode),
            HarnessSignInMethod::Terminal { command } if command == "opencode auth login"
        ));
    }

    #[test]
    fn escape_sequences_and_redraws_are_removed() {
        assert_eq!(strip_ansi("\u{1b}[1;32mDone\u{1b}[0m"), "Done");
        assert_eq!(strip_ansi("10%\r50%\r100%"), "100%");
        assert_eq!(
            strip_ansi("\u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{7}"),
            "link"
        );
        assert_eq!(strip_ansi("a\tb\u{7}"), "a\tb");
    }

    #[test]
    fn only_https_claude_links_are_taken() {
        assert_eq!(
            claude_sign_in_url("Open https://claude.ai/oauth/authorize?code=true&x=1 to sign in"),
            Some("https://claude.ai/oauth/authorize?code=true&x=1".into())
        );
        assert_eq!(
            claude_sign_in_url("https://console.anthropic.com/oauth"),
            Some("https://console.anthropic.com/oauth".into())
        );
        assert_eq!(claude_sign_in_url("http://claude.ai/oauth"), None);
        assert_eq!(claude_sign_in_url("https://claude.ai.evil.example/x"), None);
        assert_eq!(claude_sign_in_url("https://user:pw@claude.ai/x"), None);
        assert_eq!(claude_sign_in_url("no link here"), None);
    }

    #[test]
    fn claude_auth_status_is_read_from_its_json() {
        assert_eq!(parse_claude_auth_status(r#"{"loggedIn":true}"#), Some(true));
        assert_eq!(
            parse_claude_auth_status("{\"loggedIn\": false, \"x\": 1}\n"),
            Some(false)
        );
        assert_eq!(parse_claude_auth_status("error: unknown command"), None);
    }

    #[test]
    fn codex_login_status_is_read_from_its_exit_and_words() {
        assert_eq!(
            parse_codex_login_status(Some(0), "Logged in using ChatGPT", ""),
            Some(true)
        );
        assert_eq!(
            parse_codex_login_status(Some(1), "", "Not logged in"),
            Some(false)
        );
        assert_eq!(parse_codex_login_status(Some(2), "", "boom"), None);
        assert_eq!(parse_codex_login_status(None, "", ""), None);
    }

    #[test]
    fn codex_login_start_answers_are_parsed_and_checked() {
        let browser = json!({"type": "chatgpt", "loginId": "l1", "authUrl": "https://auth.openai.com/oauth/authorize?x=1"});
        assert_eq!(
            parse_codex_login_start(&browser),
            Some((
                "https://auth.openai.com/oauth/authorize?x=1".into(),
                None,
                "l1".into()
            ))
        );
        let device = json!({"type": "chatgptDeviceCode", "loginId": "l2", "verificationUrl": "https://auth.openai.com/codex/device", "userCode": " ABCD-1234 "});
        assert_eq!(
            parse_codex_login_start(&device),
            Some((
                "https://auth.openai.com/codex/device".into(),
                Some("ABCD-1234".into()),
                "l2".into()
            ))
        );
        let elsewhere =
            json!({"type": "chatgpt", "loginId": "l3", "authUrl": "https://evil.example/x"});
        assert_eq!(parse_codex_login_start(&elsewhere), None);
        let no_code = json!({"type": "chatgptDeviceCode", "loginId": "l4", "verificationUrl": "https://auth.openai.com/codex/device", "userCode": ""});
        assert_eq!(parse_codex_login_start(&no_code), None);
    }

    #[test]
    fn a_codex_completion_without_a_login_id_is_ours() {
        assert!(completion_is_ours(
            &json!({"loginId": "L", "success": true}),
            "L"
        ));
        assert!(completion_is_ours(&json!({"success": true}), "L"));
        assert!(completion_is_ours(
            &json!({"loginId": null, "success": true}),
            "L"
        ));
        assert!(!completion_is_ours(
            &json!({"loginId": "other", "success": true}),
            "L"
        ));
    }

    #[test]
    fn a_refused_device_code_gets_its_own_sentence() {
        assert!(
            codex_failure(Some("Device code login is not enabled for this workspace"))
                .contains("security settings")
        );
        assert!(codex_failure(Some("something else")).starts_with("Codex could not finish"));
        assert!(codex_failure(None).starts_with("Codex could not finish"));
    }

    #[test]
    fn pasted_codes_are_checked() {
        assert!(valid_code("abc#def"));
        assert!(!valid_code(""));
        assert!(!valid_code("two words"));
        assert!(!valid_code(&"x".repeat(MAX_CODE + 1)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_install_streams_its_output_and_exit_code() {
        let command = InstallCommand {
            display: "echo one; echo two >&2; exit 3".into(),
            program: "sh".into(),
            args: vec![
                "-c".into(),
                "printf '\\033[32mone\\033[0m\\n'; echo two >&2; exit 3".into(),
            ],
        };
        let lines = std::sync::Mutex::new(Vec::new());
        let code = run_install(&command, &|line| lines.lock().unwrap().push(line))
            .await
            .expect("ran");
        assert_eq!(code, 3);
        let lines = lines.into_inner().unwrap();
        assert!(lines.contains(&UpdateLine {
            stream: HarnessOutputStream::Stdout,
            text: "one".into()
        }));
        assert!(lines.contains(&UpdateLine {
            stream: HarnessOutputStream::Stderr,
            text: "two".into()
        }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_install_kills_what_it_started() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; wait", marker.display());
        let command = InstallCommand {
            display: script.clone(),
            program: "sh".into(),
            args: vec!["-c".into(), script],
        };
        let run = tokio::time::timeout(Duration::from_millis(500), run_install(&command, &|_| {}));
        assert!(run.await.is_err(), "the install should still be running");
        let pid: i32 = std::fs::read_to_string(&marker)
            .expect("the script wrote its child's pid")
            .trim()
            .parse()
            .expect("a pid");
        // The group kill lands at once; give the kernel a moment to reap.
        for _ in 0..50 {
            // SAFETY: signal 0 only checks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the installer's child outlived the cancel");
    }

    /// Whether `pid` is gone, waiting up to a second for the kernel.
    #[cfg(unix)]
    async fn gone(pid: i32) -> bool {
        for _ in 0..50 {
            // SAFETY: signal 0 only checks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_sign_in_kills_what_the_cli_started() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("pid");
        let cli = fake_cli(
            &dir,
            "claude",
            &format!(
                "#!/bin/sh\nsleep 30 & echo $! > '{}'\nwait\n",
                marker.display()
            ),
        );
        let (updates, _seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        let run = tokio::time::timeout(
            Duration::from_millis(500),
            sign_in(HarnessKind::ClaudeCode, &cli, false, updates, received),
        );
        if let Ok(ended) = run.await {
            panic!("the sign-in should still be running, but it ended: {ended:?}");
        }
        let pid: i32 = std::fs::read_to_string(&marker)
            .expect("the CLI wrote its child's pid")
            .trim()
            .parse()
            .expect("a pid");
        assert!(gone(pid).await, "the CLI's child outlived the cancel");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_sign_in_shows_the_printed_link_and_passes_the_pasted_code() {
        let dir = tempfile::tempdir().expect("dir");
        let got = dir.path().join("got");
        // A stand-in `claude`: `auth login` prints its link and reads the code;
        // `auth status --json` says it is signed in once a code arrived.
        let cli = fake_cli(
            &dir,
            "claude",
            &format!(
                "#!/bin/sh\nif [ \"$2\" = status ]; then if [ -f '{got}' ]; then echo '{{\"loggedIn\":true}}'; else echo '{{\"loggedIn\":false}}'; fi; exit 0; fi\n\
                 echo 'Browser did not open? Use the url below to sign in:'\n\
                 echo 'https://claude.ai/oauth/authorize?code=true'\n\
                 read code\nprintf '%s' \"$code\" > '{got}'\n",
                got = got.display()
            ),
        );
        let (updates, mut seen) = mpsc::unbounded_channel();
        let (codes, received) = mpsc::unbounded_channel();
        let run = tokio::spawn({
            let cli = cli.clone();
            async move { sign_in(HarnessKind::ClaudeCode, &cli, false, updates, received).await }
        });
        let prompt = loop {
            match seen.recv().await.expect("an update") {
                SignInUpdate::Prompt(prompt) => break prompt,
                SignInUpdate::Output(_) => {}
            }
        };
        assert_eq!(prompt.url, "https://claude.ai/oauth/authorize?code=true");
        assert!(prompt.accepts_code);
        codes.send("abc123#state".into()).expect("send");
        run.await.expect("joined").expect("signed in");
        assert_eq!(std::fs::read_to_string(&got).expect("code"), "abc123#state");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn on_this_computer_claude_gets_the_link_it_wanted_to_open_and_no_code() {
        let dir = tempfile::tempdir().expect("dir");
        let go = dir.path().join("go");
        // The stand-in "opens the browser" through $BROWSER, prints the code
        // page link too, and finishes once the test says the callback came.
        let cli = fake_cli(
            &dir,
            "claude",
            &format!(
                "#!/bin/sh\nif [ \"$2\" = status ]; then echo '{{\"loggedIn\":true}}'; exit 0; fi\n\
                 \"$BROWSER\" 'https://claude.ai/oauth/authorize?redirect_uri=http://localhost:5555/callback'\n\
                 echo 'https://claude.ai/oauth/authorize?code=true'\n\
                 while [ ! -f '{go}' ]; do sleep 0.05; done\n",
                go = go.display()
            ),
        );
        let (updates, mut seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        let run = tokio::spawn({
            let cli = cli.clone();
            async move { sign_in(HarnessKind::ClaudeCode, &cli, true, updates, received).await }
        });
        let prompt = loop {
            match seen.recv().await.expect("an update") {
                SignInUpdate::Prompt(prompt) => break prompt,
                SignInUpdate::Output(_) => {}
            }
        };
        assert!(prompt.url.contains("localhost"), "{}", prompt.url);
        assert!(!prompt.accepts_code);
        std::fs::write(&go, "").expect("go");
        run.await.expect("joined").expect("signed in");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_that_fails_to_start_says_where_and_why() {
        let dir = tempfile::tempdir().expect("dir");
        let missing = dir.path().join("codex");
        let (updates, _seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        let failure = sign_in(HarnessKind::Codex, &missing, true, updates, received)
            .await
            .expect_err("nothing to start");
        let error = &failure.message;
        assert!(error.contains("starting `codex app-server`"), "{error}");
        assert!(error.contains("No such file"), "{error}");

        // One that starts, reads `initialize`, complains and exits without
        // answering.
        let cli = fake_cli(
            &dir,
            "codex-exits",
            "#!/bin/sh\nread line\necho 'config is broken' >&2\nexit 3\n",
        );
        let (updates, _seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        let failure = sign_in(HarnessKind::Codex, &cli, true, updates, received)
            .await
            .expect_err("it exited");
        let error = &failure.message;
        assert!(
            error.contains("waiting for its answer to initialize"),
            "{error}"
        );
        assert!(error.contains("exited before answering"), "{error}");
        // Codex's own words are the detail, never the sentence.
        assert!(!error.contains("config is broken"), "{error}");
        assert_eq!(failure.detail.as_deref(), Some("config is broken"));
    }

    /// A CLI that prints a sign-in link or a short device code to stderr and
    /// then gives up: rein's sentence, which every device sees, carries none
    /// of it; the detail, which only admins see, carries all of it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_sign_in_keeps_what_the_cli_said_out_of_its_sentence() {
        let dir = tempfile::tempdir().expect("dir");
        // Built at runtime: a code shaped like a real one is never a literal.
        let code = ["QW", "ER-", "7531"].concat();
        // No digits in the link, so `redact` keeps it as it is.
        let link = "https://vendor.example/activate";
        let cli = fake_cli(
            &dir,
            "claude",
            &format!(
                "#!/bin/sh\nif [ \"$2\" = status ]; then echo '{{\"loggedIn\":false}}'; exit 0; fi\n\
                 echo 'Visit {link}' >&2\n\
                 echo 'and enter {code}, then try again' >&2\nexit 1\n"
            ),
        );
        let (updates, _seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        let failure = tokio::time::timeout(
            Duration::from_secs(10),
            sign_in(HarnessKind::ClaudeCode, &cli, false, updates, received),
        )
        .await
        .expect("the sign-in ended")
        .expect_err("the CLI exited 1");
        assert_eq!(
            failure.message,
            "Claude Code could not finish signing in. Start sign-in again."
        );
        let detail = failure.detail.expect("what the CLI said");
        assert!(detail.contains(link), "{detail}");
        assert!(detail.contains(&code), "{detail}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_sign_in_finishes_on_a_completion_that_names_no_login() {
        let dir = tempfile::tempdir().expect("dir");
        // Like the stand-in below, but `account/login/completed` carries no
        // `loginId`, which Codex's schema allows.
        let cli = fake_cli(
            &dir,
            "codex",
            "#!/bin/sh\nwhile read line; do\n\
             case \"$line\" in\n\
             *'\"id\":0'*) echo '{\"id\":0,\"result\":{}}';;\n\
             *'account/login/start'*) echo '{\"id\":1,\"result\":{\"type\":\"chatgpt\",\"loginId\":\"L\",\"authUrl\":\"https://auth.openai.com/oauth/authorize\"}}'; \
             echo '{\"method\":\"account/login/completed\",\"params\":{\"success\":true}}';;\n\
             *'account/read'*) echo '{\"id\":2,\"result\":{\"account\":{\"type\":\"chatgpt\"}}}';;\n\
             esac\ndone\n",
        );
        let (updates, _seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        tokio::time::timeout(
            Duration::from_secs(10),
            sign_in(HarnessKind::Codex, &cli, true, updates, received),
        )
        .await
        .expect("the sign-in finished rather than waiting for ever")
        .expect("signed in");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_sign_in_shows_the_device_code_and_confirms_the_account() {
        let dir = tempfile::tempdir().expect("dir");
        // A stand-in `codex app-server` that answers by request id.
        let cli = fake_cli(
            &dir,
            "codex",
            "#!/bin/sh\nwhile read line; do\n\
             case \"$line\" in\n\
             *'\"id\":0'*) echo '{\"id\":0,\"result\":{}}';;\n\
             *'account/login/start'*) echo '{\"id\":1,\"result\":{\"type\":\"chatgptDeviceCode\",\"loginId\":\"L\",\"verificationUrl\":\"https://auth.openai.com/codex/device\",\"userCode\":\"WXYZ-9876\"}}'; \
             echo '{\"method\":\"account/login/completed\",\"params\":{\"loginId\":\"L\",\"success\":true}}';;\n\
             *'account/read'*) echo '{\"id\":2,\"result\":{\"account\":{\"type\":\"chatgpt\"}}}';;\n\
             esac\ndone\n",
        );
        let (updates, mut seen) = mpsc::unbounded_channel();
        let (_codes, received) = mpsc::unbounded_channel();
        tokio::time::timeout(
            Duration::from_secs(10),
            sign_in(HarnessKind::Codex, &cli, false, updates, received),
        )
        .await
        .expect("the sign-in finished rather than waiting for ever")
        .expect("signed in");
        let Some(SignInUpdate::Prompt(prompt)) = seen.recv().await else {
            panic!("a prompt first");
        };
        assert_eq!(prompt.user_code.as_deref(), Some("WXYZ-9876"));
        assert_eq!(prompt.url, "https://auth.openai.com/codex/device");
        assert!(!prompt.accepts_code);
    }
}
