//! A child process speaking MCP over stdin/stdout.
//!
//! MCP's stdio transport is newline-delimited JSON-RPC: one complete message
//! per line, no framing header. The child gets the resolved environment and
//! working directory, its stderr is drained (a full stderr pipe would deadlock
//! a chatty server), and every outstanding request fails when the child exits
//! so a caller never waits for a response that can no longer arrive. A child
//! that exited marks the connection closed, and the manager starts a new one.
//!
//! The server is often not the child itself: `npx` starts `node`, `uvx`
//! starts `python`, `docker run` a container. So the child gets a tree of
//! its own (ADR-224), and stopping the server ends the whole tree:
//!
//! - **Unix:** the child leads a new process group. A stop sends the group
//!   SIGTERM, waits up to [`STOP_GRACE`] for the child, then sends SIGKILL
//!   to whatever is left. A container is not in the tree: a `docker run`
//!   CLI stops it only if it exits within the grace; otherwise the CLI is
//!   killed and the container keeps running under `dockerd`.
//!   The child also carries a random `REIN_AGENT_LAUNCH` marker and is
//!   written in the daemon's agent ledger (ADR-202) when one is installed
//!   ([`set_process_ledger`]), so a daemon that starts after a crash ends a
//!   server the crashed one left running.
//! - **Windows:** the child starts inside a job object that ends every
//!   process in it when the job is closed: on a stop, or when the daemon
//!   exits for any reason.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio::task::JoinHandle;

use super::{
    AbandonGuard, CANCELLED_REASON, ConnectedUpstream, Upstream, UpstreamError, UpstreamEvent,
    UpstreamLimits, cancelled_params, discover, initialize_params, spawn_detached,
};
use crate::jsonrpc::{self, Incoming};
use crate::types::ServerCapabilities;

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, UpstreamError>>>>>;

/// How long a stopped server's tree has to exit on SIGTERM before what is
/// left of it is killed (Unix).
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// Where the daemon writes down each stdio server it starts, so the next
/// daemon can end the ones a crash left running (ADR-202, ADR-224; Unix).
/// The daemon's agent ledger implements it.
pub trait ProcessLedger: Send + Sync {
    /// Records `pid`, the leader of its own process group, launched with the
    /// environment marker `marker`. Returns a key for
    /// [`ProcessLedger::remove`], or `None` when nothing was recorded.
    fn record(&self, pid: u32, marker: &str) -> Option<u64>;
    /// Forgets a server once its tree has been ended.
    fn remove(&self, key: u64);
}

static LEDGER: std::sync::OnceLock<Arc<dyn ProcessLedger>> = std::sync::OnceLock::new();

/// Installs the process-wide ledger stdio servers are recorded in. Returns
/// `false` when one was already installed (the first stays).
pub fn set_process_ledger(ledger: Arc<dyn ProcessLedger>) -> bool {
    LEDGER.set(ledger).is_ok()
}

/// One server's ledger entry: removed when it is dropped.
#[cfg_attr(not(unix), allow(dead_code))]
struct LedgerEntry {
    ledger: Arc<dyn ProcessLedger>,
    key: u64,
}

impl Drop for LedgerEntry {
    fn drop(&mut self) {
        self.ledger.remove(self.key);
    }
}

/// Spawns a stdio server, performs the MCP handshake and discovers its tools.
pub async fn connect(
    name: &str,
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
    limits: &UpstreamLimits,
    events: broadcast::Sender<UpstreamEvent>,
) -> Result<ConnectedUpstream, UpstreamError> {
    let mut process = Command::new(command);
    process
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    for (key, value) in env {
        process.env(key, value);
    }
    let start_error = |error: std::io::Error| {
        UpstreamError::Transport(format!("could not start `{command}`: {error}"))
    };
    #[cfg(unix)]
    let marker = {
        // A process group of its own, whose id is the child's pid.
        process.process_group(0);
        // Every process the server starts inherits the marker, so one that
        // leaves the group can still be found after a crash (ADR-202).
        let marker = format!("{:032x}", rand::random::<u128>());
        process.env(rein_resources::launch::ENV, &marker);
        marker
    };
    #[cfg(windows)]
    let (mut child, job) = {
        // No console window for each server the daemon starts.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        rein_resources::process_job::spawn_in_job(
            true,
            CREATE_NO_WINDOW,
            &mut |flags| {
                process.creation_flags(flags);
                process.spawn()
            },
            &|child: &Child| Some((child.raw_handle()?, child.id()?)),
            &mut |child: &mut Child| {
                let _ = child.start_kill();
            },
        )
        .map_err(start_error)?
    };
    #[cfg(not(windows))]
    let mut child = process.spawn().map_err(start_error)?;
    #[cfg(unix)]
    let group = child
        .id()
        .and_then(|pid| libc::pid_t::try_from(pid).ok())
        .filter(|pid| *pid > 1);
    #[cfg(unix)]
    let ledger = LEDGER.get().and_then(|ledger| {
        let key = ledger.record(child.id()?, &marker)?;
        Some(LedgerEntry {
            ledger: Arc::clone(ledger),
            key,
        })
    });
    #[cfg(not(unix))]
    let ledger: Option<LedgerEntry> = None;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| UpstreamError::Transport("the child process has no stdin pipe".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| UpstreamError::Transport("the child process has no stdout pipe".into()))?;
    let stderr = child.stderr.take();

    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let stdin = Arc::new(Mutex::new(stdin));
    let reader = tokio::spawn(read_stdout(
        stdout,
        Arc::clone(&pending),
        Arc::clone(&closed),
        Arc::clone(&stdin),
        name.to_owned(),
        events,
    ));
    if let Some(stderr) = stderr {
        // 1Password values in the environment stay scrubbed from what the
        // child prints for as long as the reader runs (ADR-151).
        let held = crate::references::live_values().hold_present(env.values());
        tokio::spawn(read_stderr(stderr, name.to_owned(), held));
    }

    let upstream = Arc::new_cyclic(|this| StdioUpstream {
        this: this.clone(),
        name: name.to_owned(),
        child: Mutex::new(Some(child)),
        #[cfg(unix)]
        group,
        #[cfg(windows)]
        job,
        ledger: std::sync::Mutex::new(ledger),
        stdin,
        pending,
        next_id: AtomicI64::new(1),
        closed,
        reader: Mutex::new(Some(reader)),
        server_info: std::sync::OnceLock::new(),
        capabilities: std::sync::OnceLock::new(),
        instructions: std::sync::OnceLock::new(),
    });

    let initialize = upstream
        .request("initialize", initialize_params(), limits.request_timeout)
        .await?;
    let capabilities =
        ServerCapabilities::from_json(initialize.get("capabilities").unwrap_or(&Value::Null));
    let _ = upstream.capabilities.set(capabilities);
    let _ = upstream.server_info.set(
        initialize
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
    let _ = upstream.instructions.set(
        initialize
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
    upstream
        .notify("notifications/initialized", Value::Null)
        .await?;

    discover(upstream, limits).await
}

/// A live child process.
struct StdioUpstream {
    /// This connection, for the best-effort cancel a dropped call sends.
    this: Weak<Self>,
    name: String,
    child: Mutex<Option<Child>>,
    /// The child's own process group (its pid), not reaped until the child
    /// is: the id cannot name another group while this is set.
    #[cfg(unix)]
    group: Option<libc::pid_t>,
    /// The job holding the child and everything it starts; closing it ends
    /// them all.
    #[cfg(windows)]
    job: Option<rein_resources::process_job::Job>,
    /// The ledger record, dropped once the tree is ended.
    ledger: std::sync::Mutex<Option<LedgerEntry>>,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
    next_id: AtomicI64,
    /// Set when the child's stdout ends (it exited) or on shutdown.
    closed: Arc<AtomicBool>,
    reader: Mutex<Option<JoinHandle<()>>>,
    server_info: std::sync::OnceLock<Option<String>>,
    capabilities: std::sync::OnceLock<ServerCapabilities>,
    instructions: std::sync::OnceLock<Option<String>>,
}

fn empty_capabilities() -> &'static ServerCapabilities {
    static EMPTY: std::sync::OnceLock<ServerCapabilities> = std::sync::OnceLock::new();
    EMPTY.get_or_init(ServerCapabilities::default)
}

impl StdioUpstream {
    async fn write_value(&self, value: &Value) -> Result<(), UpstreamError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(UpstreamError::Transport(format!(
                "\"{}\" is not running",
                self.name
            )));
        }
        let mut line = serde_json::to_string(value)
            .map_err(|error| UpstreamError::Protocol(error.to_string()))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        let written = match stdin.write_all(line.as_bytes()).await {
            Ok(()) => stdin.flush().await.map_err(|error| {
                UpstreamError::Transport(format!("could not flush the child's stdin: {error}"))
            }),
            Err(error) => Err(UpstreamError::Transport(format!(
                "could not write to the child: {error}"
            ))),
        };
        if written.is_err() {
            // A child that no longer reads its input (it exited) can never
            // answer: the manager replaces it.
            self.closed.store(true, Ordering::SeqCst);
        }
        written
    }

    /// Stops waiting for request `id` and, unless it was the handshake, asks
    /// the server to stop working on it.
    async fn cancel(&self, id: i64, reason: &str, notify: bool) {
        self.pending.lock().await.remove(&id);
        if notify && !self.closed.load(Ordering::SeqCst) {
            let _ = self
                .write_value(&jsonrpc::notification(
                    "notifications/cancelled",
                    cancelled_params(id, reason),
                ))
                .await;
        }
    }

    /// Ends the child's whole tree and reaps the child.
    async fn end_tree(&self, child: &mut Child) {
        #[cfg(unix)]
        if let Some(group) = self.group {
            // SAFETY: killpg takes integer ids. The group is the child's own
            // and the child is not reaped yet (an exited one stays a zombie
            // until the wait below), so the id names no other group.
            unsafe {
                libc::killpg(group, libc::SIGTERM);
                libc::killpg(group, libc::SIGCONT);
            }
            let deadline = tokio::time::Instant::now() + STOP_GRACE;
            while !leader_exited(group) && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // SAFETY: as above; still not reaped.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    /// A guard that cancels request `id` if its caller stops waiting.
    fn abandon_guard(&self, id: i64, notify: bool) -> AbandonGuard {
        let this = self.this.clone();
        AbandonGuard::new(move || {
            spawn_detached(async move {
                if let Some(this) = this.upgrade() {
                    this.cancel(id, CANCELLED_REASON, notify).await;
                }
            });
        })
    }
}

impl Drop for StdioUpstream {
    fn drop(&mut self) {
        // Dropped without a shutdown: `kill_on_drop` reaches only the child,
        // so the rest of its group is killed here, before it is reaped.
        #[cfg(unix)]
        if let (Some(group), Some(_)) = (self.group, self.child.get_mut().as_ref()) {
            // SAFETY: the child is not reaped yet (see `end_tree`).
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
    }
}

/// Whether the child `pid` has exited, leaving it unreaped.
#[cfg(unix)]
fn leader_exited(pid: libc::pid_t) -> bool {
    let Ok(id) = libc::id_t::try_from(pid) else {
        return true;
    };
    // SAFETY: a zeroed siginfo_t is a valid out-parameter; WNOWAIT leaves the
    // child waitable, WNOHANG returns at once.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let found = libc::waitid(
            libc::P_PID,
            id,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        // An error (no such child) also ends the wait.
        found != 0 || info.si_pid() != 0
    }
}

#[async_trait]
impl Upstream for StdioUpstream {
    fn server_info(&self) -> Option<&str> {
        self.server_info.get().and_then(|info| info.as_deref())
    }

    fn capabilities(&self) -> &ServerCapabilities {
        self.capabilities
            .get()
            .unwrap_or_else(|| empty_capabilities())
    }

    fn instructions(&self) -> Option<&str> {
        self.instructions.get().and_then(|text| text.as_deref())
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, UpstreamError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        // MCP: the handshake is never cancelled.
        let notify = method != "initialize";
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(id, sender);
        // Dropped before its answer (a Stop, the hub's deadline): the waiter
        // leaves the pending map and the server is told to stop.
        let guard = self.abandon_guard(id, notify);
        if let Err(error) = self
            .write_value(&jsonrpc::request(id, method, params))
            .await
        {
            guard.disarm();
            self.pending.lock().await.remove(&id);
            return Err(error);
        }
        let outcome = tokio::time::timeout(timeout, receiver).await;
        guard.disarm();
        match outcome {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(UpstreamError::Transport(format!(
                "\"{}\" closed before answering",
                self.name
            ))),
            Err(_) => {
                self.cancel(id, "timeout", notify).await;
                Err(UpstreamError::Timeout)
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
        self.write_value(&jsonrpc::notification(method, params))
            .await
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
        if let Some(mut child) = self.child.lock().await.take() {
            self.end_tree(&mut child).await;
        }
        // Forgotten only once its tree is gone.
        drop(
            self.ledger
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
        fail_pending(&self.pending, "the server was stopped").await;
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

async fn fail_pending(pending: &Pending, reason: &str) {
    let mut pending = pending.lock().await;
    for (_, sender) in pending.drain() {
        let _ = sender.send(Err(UpstreamError::Transport(reason.to_owned())));
    }
}

async fn read_stdout(
    stdout: tokio::process::ChildStdout,
    pending: Pending,
    closed: Arc<AtomicBool>,
    stdin: Arc<Mutex<ChildStdin>>,
    name: String,
    events: broadcast::Sender<UpstreamEvent>,
) {
    let mut reader = BufReader::new(stdout);
    let mut buffer = Vec::new();
    loop {
        match super::read_bounded_line(&mut reader, &mut buffer, super::MAX_MESSAGE_BYTES).await {
            Ok(super::BoundedLine::TooLong) => {
                // Not buffered: a request waiting for it times out as usual.
                tracing::warn!(
                    server = %name,
                    max = super::MAX_MESSAGE_BYTES,
                    "dropped a message from the child that was too large"
                );
            }
            Ok(super::BoundedLine::Line) => {
                let line = String::from_utf8_lossy(&buffer);
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    tracing::debug!(server = %name, "ignoring a non-JSON line from the child");
                    continue;
                };
                match jsonrpc::parse_message(value) {
                    Ok(Incoming::Response { id, result, error }) => {
                        let Some(numeric) = jsonrpc::numeric_id(&id) else {
                            continue;
                        };
                        let Some(sender) = pending.lock().await.remove(&numeric) else {
                            continue;
                        };
                        let outcome = match (result, error) {
                            (_, Some(error)) => Err(UpstreamError::Rpc(error)),
                            (Some(result), None) => Ok(result),
                            (None, None) => Err(UpstreamError::Protocol(
                                "a response carried neither result nor error".into(),
                            )),
                        };
                        let _ = sender.send(outcome);
                    }
                    Ok(Incoming::Notification { method, .. }) => {
                        emit_list_changed(&events, &name, &method);
                    }
                    Ok(Incoming::Request { id, .. }) => {
                        // The hub does not advertise sampling/roots, so answer
                        // with a clear method-not-found instead of hanging.
                        let error = jsonrpc::RpcErrorObject::new(
                            jsonrpc::METHOD_NOT_FOUND,
                            "this client does not serve server-initiated requests",
                        );
                        let mut line = error.response(id).to_string();
                        line.push('\n');
                        let _ = stdin.lock().await.write_all(line.as_bytes()).await;
                    }
                    Err(error) => {
                        let error = stderr_line(error.to_string().as_bytes());
                        tracing::debug!(server = %name, %error, "ignoring malformed child message");
                    }
                }
            }
            Ok(super::BoundedLine::End) => break,
            Err(error) => {
                tracing::debug!(server = %name, %error, "child stdout read failed");
                break;
            }
        }
    }
    // The child is gone (or closed its stdout, which leaves it unusable):
    // nothing written to it can be answered. The manager sees this and
    // starts a new server instead of handing this one out.
    closed.store(true, Ordering::SeqCst);
    tracing::info!(server = %name, "an MCP server's output ended");
    fail_pending(&pending, &format!("\"{name}\" exited")).await;
}

fn emit_list_changed(events: &broadcast::Sender<UpstreamEvent>, name: &str, method: &str) {
    let event = match method {
        "notifications/tools/list_changed" => Some(UpstreamEvent::ToolsChanged {
            server: name.to_owned(),
        }),
        "notifications/resources/list_changed" => Some(UpstreamEvent::ResourcesChanged {
            server: name.to_owned(),
        }),
        "notifications/prompts/list_changed" => Some(UpstreamEvent::PromptsChanged {
            server: name.to_owned(),
        }),
        _ => None,
    };
    if let Some(event) = event {
        let _ = events.send(event);
    }
}

/// One stderr line as it is logged: never a held 1Password value.
fn stderr_line(line: &[u8]) -> String {
    let line = String::from_utf8_lossy(line);
    crate::references::live_values().redact(&line).into_owned()
}

async fn read_stderr(
    stderr: tokio::process::ChildStderr,
    name: String,
    _held: Option<crate::references::LiveGuard>,
) {
    // Only logged, so a line is capped far lower than a message.
    let mut reader = BufReader::new(stderr);
    let mut buffer = Vec::new();
    loop {
        match super::read_bounded_line(&mut reader, &mut buffer, 16 * 1024).await {
            Ok(super::BoundedLine::Line) => {
                tracing::debug!(server = %name, "mcp stderr: {}", stderr_line(&buffer));
            }
            Ok(super::BoundedLine::TooLong) => {
                tracing::debug!(server = %name, "mcp stderr: (a line too long to log)");
            }
            Ok(super::BoundedLine::End) | Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-151: a server that prints its 1Password value on stderr never
    /// puts it in a log line, for as long as the reader holds it.
    #[test]
    fn stderr_lines_lose_held_1password_values() {
        let secret = ["opv", &"Lp3".repeat(8)].concat();
        let env = BTreeMap::from([("TOKEN".to_owned(), secret.clone())]);
        let guard = crate::references::live_values()
            .hold(vec![zeroize::Zeroizing::new(secret.clone())])
            .expect("held");
        // The reader holds the value again from the child's environment ...
        let held = crate::references::live_values().hold_present(env.values());
        assert!(held.is_some());
        drop(guard);
        let line = format!("auth failed for {secret}");
        assert_eq!(stderr_line(line.as_bytes()), "auth failed for [redacted]");
        // ... and lets it go when it stops.
        drop(held);
        assert_eq!(stderr_line(line.as_bytes()), line);
    }
}
