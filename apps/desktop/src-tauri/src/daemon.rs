//! Local daemon lifecycle (ADR-001, ADR-019).
//!
//! The shell owns exactly one process decision: if no daemon of this user
//! answers on this computer, start the bundled `reind` sidecar. It reads
//! the access token from that same binary (`reind token`) and never logs it.
//! A daemon it cannot tell is this user's own is never used and never gets the
//! token ([`ownership`], ADR-261); the sidecar then runs on another port.
//! WSL distributions are listed as additional hosts; a daemon inside one is
//! started on demand by `daemon_endpoints(activate: Some(distro))`.
//!
//! The sidecar is supervised (ADR-220): when it exits on its own after it
//! started (a crash, an out-of-memory kill, a stop from Activity Monitor) the
//! shell starts it again, backing off within a streak of failed starts and
//! capping starts per window ([`SpawnAttempts`]). An exit that cannot be fixed
//! by starting again (data written by a newer rein) stops the starts and is
//! reported to the view instead (`rein://daemon-state`).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager, Webview};
use tauri_plugin_shell::ShellExt;
use tauri_plugin_shell::process::{CommandChild, CommandEvent};

use crate::diagnostics;
use crate::leftovers;
use crate::lifecycle::{
    self, AfterExit, DaemonFailure, ExitMark, NotStarted, Quitting, RestartGuard, Settle,
    SpawnAttempts, SpawnGate,
};
use crate::ownership::{self, Claim, DEFAULT_PORT};
use crate::platform;
use crate::shutdown::{self, StopOutcome, StopReport, StopTarget, UpdateStopError};
use crate::takeover::{self, Takeover};

const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const START_POLL_STEPS_MS: [u64; 4] = [15, 30, 50, 100];

/// How long the supervisor waits after an exit before it starts the daemon
/// again: a quit or a logout that is ending the daemon first gets to say so.
const RESTART_DELAY: Duration = Duration::from_millis(500);

/// Only a start without a saved answer waits for the shell's first try.
/// Allow its own deadline plus a little time to finish the read.
const LOGIN_ENV_WAIT: Duration =
    rein_shell_env::DEFAULT_TIMEOUT.saturating_add(Duration::from_millis(500));

/// The page the window opens on, until the daemon's address is known
/// (`apps/ui/public/starting.html`; the window's `url` in `tauri.conf.json`).
pub const STARTING_PAGE: &str = "/starting.html";

/// How long the window waits for its start page before it shows anyway.
const START_PAGE_WAIT: Duration = Duration::from_secs(2);

/// The view's event for the local daemon's state (ADR-220).
pub const EVENT_DAEMON_STATE: &str = "rein://daemon-state";

/// One daemon host the desktop shell can connect to.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonEndpoint {
    /// `local` or `wsl`.
    pub kind: EndpointKind,
    /// Human label for host pickers.
    pub host_label: String,
    /// The WebSocket URL the UI connects to.
    pub ws_url: String,
    /// The host's local access token; empty when it could not be read.
    pub token: String,
    /// Whether the daemon answered while this list was assembled.
    pub online: bool,
    /// The WSL distribution, when this is a WSL host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
}

/// Where a daemon runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointKind {
    /// This Windows/macOS/Linux machine, via the bundled sidecar.
    Local,
    /// A WSL2 distribution on this Windows machine.
    #[cfg(windows)]
    Wsl,
}

/// Process and token state owned by the shell.
#[derive(Default)]
pub struct DaemonState {
    sidecar: Mutex<Option<Sidecar>>,
    /// Admits a launch and settles it into `sidecar`; a stop waits there,
    /// bounded, before it looks (`lifecycle`).
    spawn_gate: SpawnGate,
    spawn_attempts: Mutex<SpawnAttempts>,
    local_token: Mutex<Option<String>>,
    /// The journal id of the daemon this shell runs (`reind journal-id`),
    /// once read: what tells it apart from any other daemon (ADR-142).
    local_journal: Mutex<Option<String>>,
    /// Set once this launch has looked at a daemon it did not start
    /// (`takeover`, ADR-099).
    takeover_checked: AtomicBool,
    /// Woken when the bundled sidecar announces `ToShell::Ready` on its
    /// control channel or exits (ADR-178).
    ready_notify: Arc<tokio::sync::Notify>,
    /// Bound port announced by the latest `ToShell::Ready` from our sidecar.
    ready_port: Mutex<Option<u16>>,
    /// Held while a supervisor task is starting the sidecar again; one at a
    /// time (ADR-220).
    restarting: RestartGuard,
    /// Why the local daemon cannot run, once an exit said so.
    failure: Mutex<Option<DaemonFailure>>,
    /// The login shell's variables for the sidecar (ADR-220).
    login_env: Arc<LoginEnv>,
    /// The loopback port this user's daemon was last found or started on; 0
    /// before that ([`DaemonState::port`]).
    local_port: AtomicU16,
    /// Holds one permit once the start page has loaded.
    start_page: tokio::sync::Notify,
}

/// The file in the app's data folder that keeps the login shell's last answer
/// (`rein_shell_env::save`).
const LOGIN_ENV_FILE: &str = "login-env";

/// The person's login-shell environment, read once in the background
/// (`rein_shell_env`), for the sidecar and so for every agent it runs.
///
/// A matching saved answer lets the daemon start while the shell refreshes
/// it. Otherwise only the retry after a timeout runs in the background.
#[derive(Default)]
struct LoginEnv {
    started: AtomicBool,
    /// Finished with the first answer and updated when the refresh arrives.
    vars: rein_shell_env::Pending,
    /// One chance to apply a refresh, after the sidecar answers.
    refresh: Mutex<Option<Vec<(String, String)>>>,
}

#[derive(Debug, PartialEq, Eq)]
struct LateAnswer {
    vars: Vec<(String, String)>,
    /// Whether the first answer warrants replacing an idle daemon.
    changed: bool,
}

#[derive(PartialEq, Eq)]
enum PathEntry<'a> {
    Directory(&'a str),
    Fnm,
}

/// fnm gives each shell a new symlink. Its name can change without
/// changing where Node appears in the search order. A dangling link
/// contributes nothing. Keep the actual paths for launches.
fn stable_path(path: &str) -> impl Iterator<Item = PathEntry<'_>> {
    path.split(':').filter_map(|entry| {
        let mut parts = entry.trim_end_matches('/').rsplit('/');
        if parts.next() == Some("bin")
            && parts.next().is_some_and(|id| !id.is_empty())
            && parts.next() == Some("fnm_multishells")
        {
            std::path::Path::new(entry)
                .is_dir()
                .then_some(PathEntry::Fnm)
        } else {
            Some(PathEntry::Directory(entry))
        }
    })
}

fn agent_socket_exists(path: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    std::path::Path::new(path).exists()
}

fn login_env_changed(used: &[(String, String)], fresh: &[(String, String)]) -> bool {
    fn value<'a>(vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
        vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    // rein-shell-env captures in allow-list order. Session, terminal and
    // window identifiers, SHLVL and SSH_AGENT_PID never reach us.
    let other = |(key, _): &&(String, String)| !matches!(key.as_str(), "PATH" | "SSH_AUTH_SOCK");
    if used.iter().filter(other).ne(fresh.iter().filter(other)) {
        return true;
    }
    let old_path = value(used, "PATH");
    let new_path = value(fresh, "PATH");
    if old_path != new_path {
        // An omitted override means the child inherits the desktop's PATH.
        let inherited = std::env::var("PATH").unwrap_or_default();
        if stable_path(old_path.unwrap_or(&inherited))
            .ne(stable_path(new_path.unwrap_or(&inherited)))
        {
            return true;
        }
    }
    // Keep an existing agent. A new name that has no socket cannot
    // repair a missing one and may change on every shell invocation.
    let socket = value(used, "SSH_AUTH_SOCK");
    let replacement = value(fresh, "SSH_AUTH_SOCK");
    socket != replacement
        && !socket.is_some_and(agent_socket_exists)
        && replacement.is_none_or(agent_socket_exists)
}

/// AppImage mount points are private to one run. Clean older saved answers
/// too, before merging with this launch's environment.
fn strip_mounts(vars: &mut Vec<(String, String)>, appdir: Option<&std::path::Path>) {
    let mounted = |entry: &str| {
        entry.starts_with("/tmp/.mount_")
            || appdir.is_some_and(|dir| {
                dir.is_absolute() && std::path::Path::new(entry).starts_with(dir)
            })
    };
    vars.retain_mut(|(name, value)| {
        // Only search lists split at colons. A socket or a certificate
        // filename may itself contain one.
        if !matches!(name.as_str(), "PATH" | "GOPATH" | "SSL_CERT_DIR") {
            return !mounted(value);
        }
        *value = value
            .split(':')
            .filter(|entry| !entry.is_empty() && !mounted(entry))
            .collect::<Vec<_>>()
            .join(":");
        !value.is_empty()
    });
}

/// Publish the first usable environment before doing any background work.
fn read_login_env(
    file: Option<&std::path::Path>,
    shell: Option<&std::path::Path>,
    ask: impl Fn(Duration) -> Result<Vec<(String, String)>, rein_shell_env::CaptureError>,
    first: impl FnOnce(Vec<(String, String)>),
) -> Option<LateAnswer> {
    use rein_shell_env::{CaptureError, DEFAULT_TIMEOUT, RETRY_TIMEOUT};

    let kept = file.zip(shell);
    let clean = |mut vars: Vec<(String, String)>| {
        if cfg!(target_os = "linux") {
            let appdir = std::env::var_os("APPDIR").map(std::path::PathBuf::from);
            strip_mounts(&mut vars, appdir.as_deref());
        }
        vars
    };
    let capture = |timeout| {
        let captured = clean(ask(timeout)?);
        if let Some((file, shell)) = kept
            && let Err(error) = rein_shell_env::save(file, shell, &captured)
        {
            diagnostics::warn(&format!(
                "could not keep the login shell's environment: {error}"
            ));
        }
        Ok::<_, CaptureError>(captured)
    };
    let has_path = |vars: &[(String, String)]| {
        vars.iter()
            .any(|(name, value)| name == "PATH" && !value.is_empty())
    };
    let saved = kept
        .and_then(|(file, shell)| rein_shell_env::load(file, shell))
        .map(clean)
        .filter(|vars| has_path(vars));
    let used = if let Some(saved) = &saved {
        let vars = rein_shell_env::over_own_environment(saved);
        log_login_env("saved login shell environment for reind", &vars);
        vars
    } else {
        match capture(DEFAULT_TIMEOUT) {
            Ok(captured) => {
                let vars = rein_shell_env::over_own_environment(&captured);
                log_login_env("login shell environment for reind", &vars);
                first(vars);
                return None;
            }
            Err(CaptureError::TimedOut) => Vec::new(),
            Err(error) => {
                diagnostics::info(&format!(
                    "reind runs without the login shell's environment: {error}"
                ));
                first(Vec::new());
                return None;
            }
        }
    };
    first(used.clone());
    match capture(RETRY_TIMEOUT) {
        Ok(captured) => {
            // Like save(), never replace a good answer with a partial one.
            if captured.is_empty() || (saved.is_some() && !has_path(&captured)) {
                return None;
            }
            let vars = rein_shell_env::over_own_environment(&captured);
            log_login_env("refreshed login shell environment for reind", &vars);
            Some(LateAnswer {
                changed: login_env_changed(&used, &vars),
                vars,
            })
        }
        Err(error) => {
            diagnostics::warn(&format!(
                "could not refresh the login shell environment: {error}"
            ));
            None
        }
    }
}

/// Names only: values can name private paths.
fn log_login_env(what: &str, vars: &[(String, String)]) {
    let names: Vec<&str> = vars.iter().map(|(name, _)| name.as_str()).collect();
    diagnostics::info(&format!(
        "{what}: {}",
        if names.is_empty() {
            "nothing to add".to_owned()
        } else {
            names.join(", ")
        }
    ));
}

impl LoginEnv {
    /// Asks the login shell, once, on a thread of its own. Windows has no
    /// login shell: nothing to ask.
    fn start(self: &Arc<Self>, app: &AppHandle) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        if cfg!(windows)
            || std::env::var_os(rein_shell_env::OPT_OUT).is_some_and(|value| !value.is_empty())
        {
            self.vars.finish(Vec::new());
            return;
        }
        let this = Arc::clone(self);
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("rein-login-env".to_owned())
            .spawn(move || {
                let file = app
                    .path()
                    .app_data_dir()
                    .ok()
                    .map(|dir| dir.join(LOGIN_ENV_FILE));
                let late = read_login_env(
                    file.as_deref(),
                    rein_shell_env::login_shell().as_deref(),
                    rein_shell_env::ask_login_shell,
                    |vars| this.vars.finish(vars),
                );
                if let Some(late) = late {
                    // Every later start uses it, whatever happens now.
                    this.vars.finish(late.vars.clone());
                    if late.changed {
                        *lock(&this.refresh) = Some(late.vars);
                        check_login_env(&app, false);
                    }
                }
            });
        if let Err(error) = spawned {
            diagnostics::warn(&format!("could not ask the login shell: {error}"));
            self.vars.finish(Vec::new());
        }
    }

    /// Give the shell up to `bound` to answer before entering the gate.
    /// Synchronous: call it off the async workers.
    fn wait(&self, bound: Duration) {
        if self.vars.wait(bound).is_none() {
            diagnostics::info(
                "the login shell is still answering; this reind start goes without it",
            );
        }
    }

    /// Take the latest answer without holding the launch gate for the shell.
    fn current(&self) -> Vec<(String, String)> {
        self.vars.wait(Duration::ZERO).unwrap_or_default()
    }
}

/// What this child actually inherited. The shell may have finished refreshing
/// between the launch taking its copy and the child being registered.
struct SidecarEnv {
    received: Vec<(String, String)>,
    ready: bool,
}

impl SidecarEnv {
    fn needs_restart(&mut self, login: &LoginEnv, answered: bool) -> bool {
        self.ready |= answered;
        self.ready
            && lock(&login.refresh)
                .take()
                .is_some_and(|fresh| login_env_changed(&self.received, &fresh))
    }
}

/// Either the answer or readiness may come first. The second claims the
/// comparison, even when several callers are waiting for the same child.
fn check_login_env(app: &AppHandle, answered: bool) {
    let state = app.state::<DaemonState>();
    let exited = {
        let mut child = lock(&state.sidecar);
        let Some(child) = child.as_mut() else {
            return;
        };
        if !child.env.needs_restart(&state.login_env, answered) {
            return;
        }
        Arc::clone(&child.exited)
    };
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || restart_with_login_env(&app, &exited));
}

/// Only restart the child we checked, and only while idle, including terminals.
/// A busy daemon gets the new environment on its next start.
fn restart_with_login_env(app: &AppHandle, exited: &Arc<AtomicBool>) {
    let state = app.state::<DaemonState>();
    let quitting = app.state::<Quitting>();
    // Recheck the process under the launch gate. Another start may already
    // have replaced it while the worker was being scheduled.
    let stopped = state.spawn_gate.spawn_if_allowed(
        &quitting,
        || {
            let same = lock(&state.sidecar)
                .as_ref()
                .is_some_and(|child| Arc::ptr_eq(&child.exited, exited) && !child.has_exited());
            if !same {
                return false;
            }
            let port = state.port();
            if !matches!(
                probe_health(port, TAKEOVER_HEALTH_TIMEOUT),
                HealthProbe::Healthy(health) if health.is_idle()
            ) {
                diagnostics::info(
                    "reind is busy or unavailable; its next start has the login shell's environment",
                );
                return false;
            }
            if !quitting.may_spawn_sidecar() || state.port() != port {
                return false;
            }
            diagnostics::info("starting reind again with the login shell's environment");
            let deadline = Instant::now() + shutdown::QUIT_STOP_BUDGET;
            state.stop_registered(deadline, &|| state.port_answers());
            state.allow_respawn();
            true
        },
        |stopped, settle| stopped && settle == Settle::Keep,
    );
    if stopped == Some(true) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            ensure_local(&app).await;
        });
    }
}

/// The local daemon's state, as the view's `rein://daemon-state` event and
/// `daemon_state` command carry it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatePayload {
    /// Why it cannot run, or `None` while nothing is known to be wrong.
    pub failure: Option<DaemonFailure>,
    /// The data folder, when something in it is what is wrong and the person
    /// has to look there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// The daemon process this shell spawned.
struct Sidecar {
    env: SidecarEnv,
    child: Option<CommandChild>,
    /// Signalled directly on Unix; Windows goes through the job and handle.
    #[cfg_attr(not(unix), allow(dead_code))]
    pid: u32,
    /// Set by the output drain when the process reports that it exited, and
    /// by a forced kill once it has seen the exit. Never set on a guess.
    exited: Arc<AtomicBool>,
    /// Watches the process itself: Windows has no signal-0 probe.
    #[cfg(windows)]
    handle: Option<leftovers::ProcessHandle>,
}

impl Sidecar {
    /// Kills the process group (POSIX) or job object (Windows) on its own
    /// thread. `CommandChild::kill` waits for the exit, which must never hold
    /// up a quit; the stop polls [`StopTarget::has_exited`] instead. Only a
    /// kill that saw the exit marks the sidecar exited.
    fn kill_in_background(&mut self, report_failure: bool) {
        let Some(child) = self.child.take() else {
            return;
        };
        let exited = self.exited.clone();
        let spawned = std::thread::Builder::new()
            .name("reind-kill".to_owned())
            .spawn(move || match child.kill() {
                Ok(()) => exited.store(true, Ordering::SeqCst),
                Err(error) if report_failure => {
                    diagnostics::warn(&format!("could not stop the reind sidecar: {error}"));
                }
                Err(_) => {}
            });
        if let Err(error) = spawned {
            diagnostics::warn(&format!("could not stop the reind sidecar: {error}"));
        }
    }
}

impl StopTarget for Sidecar {
    #[cfg(unix)]
    fn request_stop(&mut self) -> bool {
        // Spawned with `set_process_group(true)`, so the pid leads a group
        // that also holds the harness processes the daemon started. The
        // daemon's `ShutdownSignal` handles SIGTERM and ends them cleanly.
        if !self.has_exited() {
            shutdown::signal_tree(self.pid, libc::SIGTERM);
        }
        true
    }

    #[cfg(not(unix))]
    fn request_stop(&mut self) -> bool {
        // Windows has no signal the GUI shell can send to a console-less
        // child, and the daemon has no shutdown route; terminate its job.
        false
    }

    fn has_exited(&self) -> bool {
        if self.exited.load(Ordering::SeqCst) {
            return true;
        }
        #[cfg(unix)]
        {
            !shutdown::pid_alive(self.pid)
        }
        #[cfg(windows)]
        {
            self.handle
                .as_ref()
                .is_some_and(leftovers::ProcessHandle::has_exited)
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    fn force_stop(&mut self, deadline: Instant) {
        // Harnesses that started process groups of their own are outside
        // the daemon's group; end them while the parent chain still leads
        // to the daemon. Its graceful shutdown would have ended them itself.
        #[cfg(unix)]
        if !self.has_exited() {
            shutdown::kill_descendants(self.pid, deadline);
        }
        if self.child.is_some() {
            self.kill_in_background(true);
            return;
        }
        // A second stop after a kill that did not take: no child handle is
        // left, so end the process directly.
        if self.has_exited() {
            return;
        }
        #[cfg(unix)]
        shutdown::signal_tree(self.pid, libc::SIGKILL);
        #[cfg(windows)]
        if let Some(Err(error)) = self
            .handle
            .as_ref()
            .map(leftovers::ProcessHandle::terminate)
        {
            diagnostics::warn(&format!("could not stop the reind sidecar: {error}"));
        }
    }

    fn sweep(&mut self) {
        // After a clean exit this only reaches group or job members left
        // behind; the leader is already gone, so the kill's wait is instant.
        self.kill_in_background(false);
    }
}

/// A probe short enough to poll with: a stop must not spend its budget
/// waiting on one slow health check.
const STOP_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

impl DaemonState {
    /// The loopback port this user's daemon is on, as far as this shell
    /// knows: the usual one until it found or started one elsewhere.
    fn port(&self) -> u16 {
        match self.local_port.load(Ordering::SeqCst) {
            0 => DEFAULT_PORT,
            port => port,
        }
    }

    fn set_port(&self, port: u16) {
        self.local_port.store(port, Ordering::SeqCst);
    }

    fn port_answers(&self) -> bool {
        answers_within(self.port(), STOP_PROBE_TIMEOUT)
    }

    /// The port of this user's own daemon, verified now ([`ownership`]),
    /// among those where `answers` says something does. `None` when none
    /// runs, whatever else holds the usual port. Synchronous.
    fn own_port(&self, answers: impl Fn(u16) -> bool) -> Option<u16> {
        self.own_port_in(&ownership::data_dirs(), answers)
    }

    /// [`DaemonState::own_port`] with the daemon's data in one of `dirs`.
    fn own_port_in(
        &self,
        dirs: &[std::path::PathBuf],
        answers: impl Fn(u16) -> bool,
    ) -> Option<u16> {
        let port = ownership::own_port(
            ownership::claim(dirs),
            &[self.port(), DEFAULT_PORT],
            answers,
            ownership::listener_is_own,
        )?;
        self.set_port(port);
        Some(port)
    }

    /// How many turns run on the daemon this shell started: 0 when it runs
    /// none, or its daemon does not answer within `timeout`.
    pub fn sidecar_turns(&self, timeout: Duration) -> u64 {
        let running = lock(&self.sidecar)
            .as_ref()
            .is_some_and(|sidecar| !sidecar.has_exited());
        if !running {
            return 0;
        }
        match probe_health(self.port(), timeout) {
            HealthProbe::Healthy(health) => health.active_turns,
            HealthProbe::NotListening | HealthProbe::ConnectedSilent => 0,
        }
    }

    /// The window's start page has loaded and can be shown.
    pub fn start_page_loaded(&self) {
        self.start_page.notify_one();
    }

    /// Stops the daemon this shell started, if any, and waits until
    /// `deadline` for it to exit and for the loopback port to stop answering.
    ///
    /// SIGTERM first (Unix), so the daemon closes harness sessions and
    /// terminals; forced only when the time runs out. A daemon that was
    /// already answering at startup was not started by us and is left alone.
    /// Both a normal quit (`RunEvent::Exit`) and an update install use this.
    /// A sidecar that did not exit stays in the state, so a later stop can
    /// still reach it.
    pub fn stop_and_wait(&self, deadline: Instant) -> Option<StopReport> {
        self.stop_sidecar(deadline, &|| self.port_answers())
    }

    /// [`DaemonState::stop_and_wait`], waiting on `port_answers` for the port.
    fn stop_sidecar(
        &self,
        deadline: Instant,
        port_answers: &dyn Fn() -> bool,
    ) -> Option<StopReport> {
        // The caller set the quit or handoff state first; a spawn admitted
        // before that registers before this looks, and none starts after.
        // One still starting at the deadline stops its own process when it
        // finishes; a quit stops what is registered and goes on.
        if !self.spawn_gate.close(deadline) {
            diagnostics::warn("reind was still starting when the quit began");
        }
        self.stop_registered(deadline, port_answers)
    }

    /// Stops the sidecar in `sidecar`, without passing the spawn gate.
    fn stop_registered(
        &self,
        deadline: Instant,
        port_answers: &dyn Fn() -> bool,
    ) -> Option<StopReport> {
        let mut sidecar = lock(&self.sidecar).take()?;
        let report =
            shutdown::stop_and_wait(&mut sidecar, port_answers, deadline, shutdown::STOP_POLL);
        log_stop("the bundled reind sidecar", report);
        if report.outcome == StopOutcome::StillRunning {
            lock(&self.sidecar).get_or_insert(sidecar);
        }
        Some(report)
    }

    /// Stops every local daemon the installer would trip over, before an
    /// update is installed, and verifies it, all within `deadline`.
    ///
    /// That is the sidecar this shell spawned and, in addition, any process
    /// running this install's bundled `reind` binary: a leftover from a crash
    /// or from an update that failed before this fix. On Windows the
    /// installer cannot replace a running `reind.exe`, and anywhere the
    /// relaunched app would connect to that old version. A daemon from
    /// somewhere else (installed with cargo, a system service, a WSL
    /// distribution) is not part of this install and stays up (see
    /// `leftovers` for exactly what is matched).
    ///
    /// `Ok` only when the exit is verified; the installer must not run
    /// otherwise.
    pub fn stop_for_update(&self, deadline: Instant) -> Result<(), UpdateStopError> {
        let mut ops = LiveUpdateStop {
            state: self,
            identity: leftovers::bundled_sidecar_path()
                .map(|binary| leftovers::Identity::for_binary(&binary)),
        };
        let stopped = shutdown::stop_for_update(&mut ops, deadline, shutdown::STOP_POLL)?;
        if stopped.lock_unverified {
            diagnostics::warn(
                "could not probe whether reind's binary is still in use (no write access \
                 to the install directory); installing on the process checks alone",
            );
        }
        if !stopped.port_released {
            // Not this install's daemon: everything running the bundled
            // binary is verified gone. The installer can proceed.
            diagnostics::warn(
                "a daemon still answers on the local port after stopping reind; \
                 it is not this install's sidecar and is left running",
            );
        }
        Ok(())
    }

    /// Lets the next `ensure_local` spawn the sidecar again, after an update
    /// install that failed stopped it.
    pub fn allow_respawn(&self) {
        lock(&self.spawn_attempts).reset();
    }

    /// What the view's `daemon_state` command answers.
    pub fn payload(&self) -> DaemonStatePayload {
        let failure = *lock(&self.failure);
        let folder = (failure == Some(DaemonFailure::DamagedData))
            .then(ownership::data_dirs)
            .and_then(|dirs| dirs.into_iter().find(|dir| dir.is_dir()))
            .map(|dir| dir.display().to_string());
        DaemonStatePayload { failure, folder }
    }
}

/// The local daemon's state, for a view that loaded after an event (ADR-220).
#[tauri::command]
pub fn daemon_state(state: tauri::State<'_, DaemonState>) -> DaemonStatePayload {
    state.payload()
}

/// Tells the main view the local daemon's state changed.
fn publish_state(app: &AppHandle) {
    use tauri::Emitter;
    let payload = app.state::<DaemonState>().payload();
    let _ = app.emit_to(
        tauri::EventTarget::webview(crate::main_view::MAIN),
        EVENT_DAEMON_STATE,
        payload,
    );
}

fn log_stop(what: &str, report: StopReport) {
    let how = match report.outcome {
        StopOutcome::Graceful => "stopped",
        StopOutcome::Forced => "force-stopped",
        StopOutcome::StillRunning => "could not stop",
    };
    let port = if report.port_released {
        ""
    } else {
        "; the local port still answers"
    };
    let line = format!("{how} {what}{port}");
    if report.outcome == StopOutcome::StillRunning || !report.port_released {
        diagnostics::warn(&line);
    } else {
        diagnostics::info(&line);
    }
}

/// [`shutdown::UpdateStop`] on the real processes.
struct LiveUpdateStop<'a> {
    state: &'a DaemonState,
    identity: Option<leftovers::Identity>,
}

impl shutdown::UpdateStop for LiveUpdateStop<'_> {
    fn stop_own(&mut self, deadline: Instant) -> Result<Option<StopReport>, UpdateStopError> {
        // A launch admitted before the handoff began may still be creating
        // its process; installing before it settles could leave a fresh
        // reind.exe behind the final scan. Refuse instead (retryable): the
        // launch stops its own process when it finishes.
        if !self.state.spawn_gate.close(deadline) {
            return Err(UpdateStopError::LaunchInFlight);
        }
        // The process only: a daemon from elsewhere that took the port must
        // not use up the time the process checks need. The port is waited
        // on at the end, with what is left.
        Ok(self.state.stop_registered(deadline, &|| false))
    }

    fn find_bundled(&mut self, deadline: Instant) -> Result<Vec<u32>, String> {
        let identity = self
            .identity
            .clone()
            .ok_or_else(|| "the bundled daemon's path is unknown".to_owned())?;
        shutdown::within(deadline, move || identity.find())
            .unwrap_or_else(|| Err("the process list did not answer in time".to_owned()))
    }

    fn stop_bundled(&mut self, pid: u32, deadline: Instant) -> StopOutcome {
        let Some(identity) = self.identity.clone() else {
            return StopOutcome::StillRunning;
        };
        let Some(mut target) = shutdown::PidTarget::new(pid, identity.clone()) else {
            // Not openable or no longer the daemon: gone, unless it still
            // runs the binary (then it could not be opened to stop it).
            return if identity.matches(pid) {
                StopOutcome::StillRunning
            } else {
                StopOutcome::Graceful
            };
        };
        let report = shutdown::stop_and_wait(&mut target, &|| false, deadline, shutdown::STOP_POLL);
        log_stop(&format!("a leftover bundled reind (pid {pid})"), report);
        report.outcome
    }

    fn binary_lock(&mut self) -> leftovers::BinaryLock {
        match &self.identity {
            Some(identity) => leftovers::binary_lock(identity.binary()),
            // Unreachable in practice: without an identity the sweep has
            // already refused.
            None => leftovers::BinaryLock::Unknown,
        }
    }

    fn port_answers(&self) -> bool {
        self.state.port_answers()
    }
}

/// Starts the sidecar again after a failed update install stopped it.
pub async fn restart_after_failed_install(app: &AppHandle) -> bool {
    if crate::wsl::is_wsl_only_active(app) {
        return true;
    }
    app.state::<DaemonState>().allow_respawn();
    ensure_local(app).await
}

/// Builds the local endpoint, starting the sidecar when no daemon of this
/// user answers. The address is this user's daemon's, never another's; the
/// view still asks [`local_connect_endpoint`] before every connection.
///
/// When WSL-only mode is enabled and available (ADR-179), the chosen WSL
/// distribution's `reind` serves as this computer and the Windows sidecar
/// never starts.
pub async fn local_endpoint(app: &AppHandle) -> DaemonEndpoint {
    if let Some(wsl_primary) = crate::wsl::primary_endpoint(app).await {
        return wsl_primary;
    }
    let online = ensure_local(app).await;
    let token = local_token(app).await.unwrap_or_default();
    DaemonEndpoint {
        kind: EndpointKind::Local,
        host_label: platform::hostname(),
        ws_url: ws_url(app.state::<DaemonState>().port()),
        token,
        online,
        distro: None,
    }
}

/// Lists WSL hosts (each on its own dedicated loopback port, ADR-179) and,
/// when `activate` names one, installs/starts its daemon.
pub async fn wsl_endpoints(app: &AppHandle, activate: Option<&str>) -> Vec<DaemonEndpoint> {
    crate::wsl::wsl_endpoints(app, activate).await
}

/// Where the view connects now, and the token for it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalConnection {
    ws_url: String,
    token: String,
}

/// The local daemon's address for one connection the view is about to make.
///
/// Asked before each one, not only at boot: while the daemon is down, any
/// program on this computer can bind its port, and the view's next reconnect
/// would hand it the token. An error when no daemon of this user runs; the
/// view tries again as after any failed connection.
#[tauri::command]
pub async fn local_connect_endpoint(app: AppHandle) -> Result<LocalConnection, String> {
    // The token first, so nothing slow sits between the check and the dial.
    let token = local_token(&app)
        .await
        .ok_or_else(|| "this computer's access token could not be read".to_owned())?;
    let handle = app.clone();
    // Whether it answers is what the connection itself finds out.
    let port = tauri::async_runtime::spawn_blocking(move || {
        handle.state::<DaemonState>().own_port(|_| true)
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| "rein's daemon is not running on this computer".to_owned())?;
    Ok(LocalConnection {
        ws_url: ws_url(port),
        token,
    })
}

/// Loads the UI with the chosen endpoint.
///
/// The window is on its start page until then, and shows as soon as that page
/// has loaded: the login shell, the daemon's start or a WSL distribution's
/// boot can each take seconds (ADR-261).
///
/// The UI is `index.html` served from the shell's origin, loaded with
/// `?daemon=<ws_url>&token=<token>`. The token travels only in the page's query
/// string (the UI's boot contract), never through logs. If the daemon could not
/// be reached or has no token yet, the UI still loads so it can show its own
/// connection state.
pub async fn bootstrap(app: AppHandle) {
    // Overlaps with the takeover checks below; the first start waits for it
    // (at most its own deadline, ADR-220).
    app.state::<DaemonState>().login_env.start(&app);
    let (Some(window), Some(view)) = (
        crate::main_view::window(&app),
        crate::main_view::webview(&app),
    ) else {
        diagnostics::warn("the main window is missing; not loading the UI");
        return;
    };
    // A page that dies meanwhile comes back here, not to the app without its
    // daemon's address.
    if let Some(renderer) = app.try_state::<crate::renderer::RendererState>() {
        renderer.set_boot_url(starting_url(&app, &view));
    }
    let shown = tauri::async_runtime::spawn(show_start_page(app.clone(), window));
    let endpoint = local_endpoint(&app).await;
    let _ = shown.await;
    diagnostics::info(&format!(
        "local daemon {} at {}",
        if endpoint.online {
            "is online"
        } else {
            "is unreachable"
        },
        endpoint.ws_url
    ));

    let url = ui_url(&app, &view, &endpoint);
    // A page whose process dies is reloaded at this URL (ADR-220).
    if let Some(renderer) = app.try_state::<crate::renderer::RendererState>() {
        renderer.set_boot_url(url.clone());
    }
    if let Err(error) = view.navigate(url) {
        diagnostics::warn(&format!(
            "could not load the UI at the daemon endpoint: {error}"
        ));
    }
    crate::wsl::spawn_background_reconcile(app);
}

/// Shows the window once its start page has loaded. Once only: a window the
/// person put away while the daemon started stays away.
async fn show_start_page(app: AppHandle, window: tauri::Window) {
    let state = app.state::<DaemonState>();
    if tokio::time::timeout(START_PAGE_WAIT, state.start_page.notified())
        .await
        .is_err()
    {
        diagnostics::warn("the start page did not load in time; showing the window as it is");
    }
    if let Err(error) = window.show() {
        diagnostics::warn(&format!("could not show the main window: {error}"));
    }
    let _ = window.set_focus();
}

/// Ensures this user's own daemon answers on this computer.
///
/// A sidecar that exits before it answers (a daemon that was still shutting
/// down held the data directory) is started again after a short backoff, a
/// bounded number of times ([`SpawnAttempts`]); past those this caller
/// reports offline and the supervisor keeps trying ([`schedule_restart`]).
async fn ensure_local(app: &AppHandle) -> bool {
    let online = ensure_local_inline(app).await.is_some();
    if !online {
        // This caller stops waiting; the supervisor goes on, more slowly,
        // unless the daemon said starting it again cannot help.
        schedule_restart(app);
    }
    online
}

/// [`ensure_local`] for this caller alone: at most [`lifecycle::INLINE_ATTEMPTS`]
/// starts in a row before it reports offline. `Some` once the daemon
/// answers, with the own-exit count taken just before the check that said
/// so: an exit of the shell's sidecar after it is one the supervisor has not
/// seen ([`RestartGuard::finish_after_ready`]).
async fn ensure_local_inline(app: &AppHandle) -> Option<ExitMark> {
    let daemon = app.state::<DaemonState>();
    let restarting = &daemon.restarting;
    let ready = |mark| {
        check_login_env(app, true);
        Some(mark)
    };
    let mut mark = restarting.mark();
    if take_over_leftovers(app).await {
        return ready(mark);
    }
    loop {
        mark = restarting.mark();
        if own_daemon_answers(app).await {
            return ready(mark);
        }
        let launch = launch_local(app).await?;
        if launch == Launch::Skipped {
            // Nothing was started now. Only a sidecar of ours that is still
            // starting is worth the start timeout; otherwise answer at once
            // (offline), or try again when the next attempt is due.
            let state = app.state::<DaemonState>();
            let own_alive = lock(&state.sidecar)
                .as_ref()
                .is_some_and(|sidecar| !sidecar.has_exited());
            let next = lock(&state.spawn_attempts).after_skipped(own_alive);
            match next {
                NotStarted::Wait => {}
                NotStarted::RetryAt(at) => {
                    tokio::time::sleep_until(at.into()).await;
                    continue;
                }
                NotStarted::Offline => return None,
            }
        }
        mark = restarting.mark();
        match wait_for_start(app, launch).await {
            Start::Healthy => return ready(mark),
            Start::TimedOut => return None,
            Start::Exited => {
                let next = lock(&app.state::<DaemonState>().spawn_attempts).inline_retry_at();
                let Some(next) = next else {
                    diagnostics::warn(
                        "reind exited before it answered; trying again later in the background",
                    );
                    return None;
                };
                diagnostics::info("reind exited before it answered; starting it again");
                tokio::time::sleep_until(next.into()).await;
            }
        }
    }
}

/// Whether this user's own daemon answers now; its port is noted.
async fn own_daemon_answers(app: &AppHandle) -> bool {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        handle.state::<DaemonState>().own_port(is_healthy).is_some()
    })
    .await
    .unwrap_or(false)
}

/// Starts the sidecar again in the background after it exited on its own, or
/// after a caller stopped waiting for it (ADR-220). One supervisor at a time;
/// it waits for [`SpawnAttempts::next_at`] between tries and ends once the
/// daemon answers, the shell quits or hands off to an installer, the WSL
/// daemon serves as this computer, or an exit said starting it cannot help.
fn schedule_restart(app: &AppHandle) {
    let state = app.state::<DaemonState>();
    if lock(&state.spawn_attempts).is_blocked() || !app.state::<Quitting>().may_spawn_sidecar() {
        return;
    }
    if !state.restarting.try_begin() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(RESTART_DELAY).await;
            let state = app.state::<DaemonState>();
            if !app.state::<Quitting>().may_spawn_sidecar() || crate::wsl::is_wsl_only_active(&app)
            {
                break;
            }
            let Some(next) = lock(&state.spawn_attempts).next_at() else {
                break;
            };
            let wait = next.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                diagnostics::info(&format!(
                    "starting reind again in {} s",
                    wait.as_secs_f32().ceil()
                ));
                tokio::time::sleep(wait).await;
                if !app.state::<Quitting>().may_spawn_sidecar() {
                    break;
                }
            }
            if let Some(mark) = ensure_local_inline(&app).await {
                // An exit of the shell's own sidecar after the check that
                // answered found the guard still held and left it to this
                // task: look once more. One it already saw (a start that
                // failed before a launch agent answered) does not count.
                if state.restarting.finish_after_ready(mark) {
                    continue;
                }
                return;
            }
        }
        app.state::<DaemonState>().restarting.end();
    });
}

/// What the shell does once its sidecar exited on its own with `code`.
fn on_sidecar_exit(app: &AppHandle, code: Option<i32>, current: bool) {
    if current {
        // Before any supervisor may begin below (ADR-220).
        app.state::<DaemonState>().restarting.record_exit();
    }
    match lifecycle::after_exit(code) {
        AfterExit::Fail(failure) => {
            let state = app.state::<DaemonState>();
            lock(&state.spawn_attempts).block();
            *lock(&state.failure) = Some(failure);
            diagnostics::warn(match failure {
                DaemonFailure::NewerData => {
                    "reind cannot open its data: a newer rein wrote it. Install that \
                     version (or a newer one) again; not starting reind again"
                }
                DaemonFailure::DamagedData => {
                    "reind cannot open its thread history: events.db is damaged, and is left \
                     as it is. Not starting reind again"
                }
            });
            publish_state(app);
        }
        // Only the sidecar this shell still counts as its own: one a stop
        // took out, or a launch that a stop told to end, stays gone.
        AfterExit::Restart if current => schedule_restart(app),
        AfterExit::Restart => {}
    }
}

/// How long the takeover may read `/healthz`: it lists every thread.
const TAKEOVER_HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// What the one look at startup decided.
struct TakeoverOutcome {
    /// Includes the first observation when a replacement waits.
    deferred: Option<takeover::Replacement>,
    /// This user's own daemon answered and is used for now.
    in_use: bool,
}

/// Once per launch, before the first start: a daemon that runs this
/// install's bundled binary but that this launch did not start is replaced
/// by this app's own, like T3 Code does with a backend an earlier desktop
/// left (ADR-099). Never while turns run: then it waits for them in the
/// background and uses the old daemon meanwhile. Returns whether a daemon
/// that answers is in use.
async fn take_over_leftovers(app: &AppHandle) -> bool {
    if app
        .state::<DaemonState>()
        .takeover_checked
        .swap(true, Ordering::SeqCst)
    {
        return false;
    }
    let handle = app.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || check_takeover(&handle))
        .await
        .ok()
        .unwrap_or(TakeoverOutcome {
            deferred: None,
            in_use: false,
        });
    if let Some(wait) = outcome.deferred {
        let handle = app.clone();
        tauri::async_runtime::spawn(replace_when_idle(handle, wait));
    }
    outcome.in_use
}

/// Decides about this user's daemon when one runs already, and replaces it
/// now when that is the decision. A replacement can wait: for running turns,
/// or for a silent leftover to answer. Somebody else's daemon on the usual
/// port is left alone and never used ([`ownership`]).
fn check_takeover(app: &AppHandle) -> TakeoverOutcome {
    let outcome = |in_use: bool| TakeoverOutcome {
        deferred: None,
        in_use,
    };
    if !app.state::<Quitting>().may_spawn_sidecar() {
        return outcome(false);
    }
    let Some(port) = app.state::<DaemonState>().own_port(|_| true) else {
        return outcome(false);
    };
    let health = match probe_health(port, TAKEOVER_HEALTH_TIMEOUT) {
        HealthProbe::NotListening => return outcome(false),
        HealthProbe::ConnectedSilent => None,
        HealthProbe::Healthy(health) => Some(health),
    };
    let Some(identity) = bundled_identity() else {
        return outcome(health.is_some());
    };
    // Found by executable, so a leftover that does not answer still counts.
    let leftovers = match find_leftovers(app, &identity) {
        Ok(leftovers) => leftovers,
        Err(error) => {
            diagnostics::warn(&format!(
                "could not look for a reind left by an earlier launch ({error}); \
                 using the daemon on the local port as it is"
            ));
            return outcome(health.is_some());
        }
    };
    let version = app.package_info().version.to_string();
    let theirs = health
        .as_ref()
        .and_then(|health| health.version.clone())
        .unwrap_or_else(|| "of an unknown version".to_owned());
    match takeover::decide(health.as_ref(), leftovers.len(), &version) {
        Takeover::Keep if health.is_none() => {
            diagnostics::warn(
                "a daemon holds the local port but does not answer, and it is not this \
                 install's; it is left running",
            );
            outcome(false)
        }
        Takeover::Keep => outcome(true),
        Takeover::Foreign { version: theirs } => {
            diagnostics::warn(&format!(
                "the daemon on the local port is reind {} from another install, not this \
                 app's {version}; it is left running",
                theirs.as_deref().unwrap_or("of an unknown version")
            ));
            outcome(health.is_some())
        }
        Takeover::Replace => {
            diagnostics::info(&format!(
                "replacing reind {theirs} left by an earlier launch with this app's {version}"
            ));
            stop_leftovers(&identity, &leftovers, port);
            outcome(false)
        }
        Takeover::ReplaceWhenIdle { busy: Some(busy) } => {
            diagnostics::info(&format!(
                "reind {theirs} left by an earlier launch has not confirmed it is idle \
                 ({} turn(s), {} install(s), {} terminal(s)); waiting to replace it with {version}",
                busy.active_turns, busy.running_installs, busy.open_terminals
            ));
            TakeoverOutcome {
                deferred: Some(takeover::Replacement::new(Some(&busy), Instant::now())),
                in_use: true,
            }
        }
        Takeover::ReplaceWhenIdle { busy: None } => {
            diagnostics::info(&format!(
                "reind left by an earlier launch holds the local port but does not answer; \
                 it is replaced with this app's {version} if it stays silent"
            ));
            TakeoverOutcome {
                deferred: Some(takeover::Replacement::new(None, Instant::now())),
                in_use: false,
            }
        }
    }
}

/// Waits until the leftover daemon is idle, then replaces it and starts
/// this app's own. Gives up when a quit or an install begins: both stop it.
///
/// Boxed: it ends in [`ensure_local`], which can start it again.
fn replace_when_idle(
    app: AppHandle,
    mut wait: takeover::Replacement,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        loop {
            tokio::time::sleep(takeover::TAKEOVER_IDLE_POLL).await;
            if !app.state::<Quitting>().may_spawn_sidecar() {
                return;
            }
            let handle = app.clone();
            let (health, held) = tauri::async_runtime::spawn_blocking(move || {
                let Some(port) = handle.state::<DaemonState>().own_port(|_| true) else {
                    // Gone, unless it still holds its data folder.
                    let held = ownership::claim(&ownership::data_dirs()) != Claim::Free;
                    return (None, held);
                };
                match probe_health(port, TAKEOVER_HEALTH_TIMEOUT) {
                    HealthProbe::NotListening => (None, false),
                    HealthProbe::ConnectedSilent => (None, true),
                    HealthProbe::Healthy(health) => (Some(health), true),
                }
            })
            .await
            .unwrap_or((None, true));
            if wait.may_replace(health.as_ref(), held, Instant::now()) {
                break;
            }
        }
        let handle = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            if !handle.state::<Quitting>().may_spawn_sidecar() {
                return;
            }
            let Some(identity) = bundled_identity() else {
                return;
            };
            match find_leftovers(&handle, &identity) {
                Ok(leftovers) => {
                    let port = handle.state::<DaemonState>().port();
                    stop_leftovers(&identity, &leftovers, port);
                }
                Err(error) => diagnostics::warn(&format!(
                    "could not look for the earlier launch's reind again ({error}); \
                     leaving it running"
                )),
            }
        })
        .await;
        diagnostics::info(
            "the earlier launch's reind is idle or no longer answers; starting this app's own",
        );
        // The starts the frozen daemon made fail were not this daemon's
        // fault: they must not leave it offline now (ADR-220).
        app.state::<DaemonState>().allow_respawn();
        ensure_local(&app).await;
    })
}

/// This install's bundled daemon, when it is there (not in a dev run that
/// falls back to `reind` on `PATH`).
fn bundled_identity() -> Option<leftovers::Identity> {
    leftovers::bundled_sidecar_path()
        .filter(|binary| binary.exists())
        .map(|binary| leftovers::Identity::for_binary(&binary))
}

/// The processes running this install's bundled binary that this launch did
/// not start; `Err` when the process list could not be read in time, which
/// the caller reports rather than taking for "none".
fn find_leftovers(app: &AppHandle, identity: &leftovers::Identity) -> Result<Vec<u32>, String> {
    let own = lock(&app.state::<DaemonState>().sidecar)
        .as_ref()
        .map(|sidecar| sidecar.pid);
    let deadline = Instant::now() + shutdown::UPDATE_STOP_BUDGET;
    let finder = identity.clone();
    match shutdown::within(deadline, move || finder.find()) {
        Some(Ok(pids)) => Ok(pids.into_iter().filter(|pid| Some(*pid) != own).collect()),
        Some(Err(error)) => Err(error),
        None => Err("the process list did not answer in time".to_owned()),
    }
}

/// Outcome of one TCP + HTTP `/healthz` probe. Distinguishing a refused
/// connect from a silent listener avoids a second `port_held` dial.
enum HealthProbe {
    NotListening,
    ConnectedSilent,
    Healthy(takeover::Health),
}

/// Stops each leftover, gracefully where the platform allows, and waits for
/// their `port` to be free.
fn stop_leftovers(identity: &leftovers::Identity, pids: &[u32], port: u16) {
    let deadline = Instant::now() + shutdown::UPDATE_STOP_BUDGET;
    for &pid in pids {
        let Some(mut target) = shutdown::PidTarget::new(pid, identity.clone()) else {
            continue;
        };
        let report = shutdown::stop_and_wait(&mut target, &|| false, deadline, shutdown::STOP_POLL);
        log_stop(
            &format!("reind left by an earlier launch (pid {pid})"),
            report,
        );
    }
    let port_answers = || answers_within(port, STOP_PROBE_TIMEOUT);
    if !shutdown::wait_for_port_release(&port_answers, deadline, shutdown::STOP_POLL) {
        diagnostics::warn("the local port still answers after stopping the earlier reind");
    }
}

/// What `/healthz` on a loopback port reports, each step bounded by
/// `timeout`, in a single TCP connection.
fn probe_health(port: u16, timeout: Duration) -> HealthProbe {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, timeout) else {
        return HealthProbe::NotListening;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return HealthProbe::ConnectedSilent;
    }
    // The answer is a few hundred bytes; cap it anyway.
    let mut response = Vec::new();
    let _ = stream.take(64 * 1024).read_to_end(&mut response);
    match takeover::parse_health(&String::from_utf8_lossy(&response)) {
        Some(health) => HealthProbe::Healthy(health),
        None => HealthProbe::ConnectedSilent,
    }
}

/// What a launch attempt did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    /// Nothing was started: one of ours is alive, or no attempt is due.
    Skipped,
    Started,
    Failed,
}

/// How waiting for a start ended.
enum Start {
    Healthy,
    /// Our sidecar exited (or did not start) without answering.
    Exited,
    TimedOut,
}

/// Starts the sidecar when an attempt is due. `None` while quitting or
/// handing off to an installer.
///
/// While an update install or a quit is stopping the daemon, a page asking
/// for endpoints must not start it again. The check and the registration are
/// under the gate, so a stop that has begun either sees this sidecar or is
/// seen by it; one that gave up waiting has this launch stop it. Off the
/// async workers: the gate can wait on another launch.
async fn launch_local(app: &AppHandle) -> Option<Launch> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<DaemonState>();
        // Before the gate, so a stop never waits behind a slow login shell;
        // the start below reads the result without waiting (ADR-220).
        state.login_env.start(&handle);
        state.login_env.wait(LOGIN_ENV_WAIT);
        let quitting = handle.state::<Quitting>();
        lifecycle::launch_if_due(
            &state.spawn_gate,
            &quitting,
            &state.spawn_attempts,
            || {
                lock(&state.sidecar)
                    .as_ref()
                    .is_some_and(|sidecar| !sidecar.has_exited())
            },
            // A refresh may have arrived while this caller waited at the gate.
            || spawn_local(&handle, state.login_env.current()),
            |spawned, settle| settle_local(&state, spawned, settle),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Waits for the daemon to announce `ToShell::Ready` on its control channel or
/// to answer as this user's own (older daemons), giving up immediately when
/// our sidecar exits (ADR-178).
async fn wait_for_start(app: &AppHandle, launch: Launch) -> Start {
    if launch == Launch::Failed {
        return Start::Exited;
    }
    let state = app.state::<DaemonState>();
    let notify = Arc::clone(&state.ready_notify);
    let deadline = Instant::now() + START_TIMEOUT;
    let mut poll_step: usize = 0;
    loop {
        // Register the wake-up before checking state so a `Ready` or exit
        // signal arriving in between is never missed.
        let mut notified = std::pin::pin!(notify.notified());
        notified.as_mut().enable();

        if lock(&state.ready_port).is_some() {
            return Start::Healthy;
        }
        let exited = lock(&state.sidecar)
            .as_ref()
            .is_some_and(StopTarget::has_exited);
        if exited {
            return Start::Exited;
        }
        if Instant::now() >= deadline {
            return Start::TimedOut;
        }
        let delay = Duration::from_millis(
            START_POLL_STEPS_MS[poll_step.min(START_POLL_STEPS_MS.len() - 1)],
        );
        poll_step = poll_step.saturating_add(1);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if tokio::time::timeout(delay.min(remaining), notified)
            .await
            .is_err()
            && (lock(&state.ready_port).is_some() || own_daemon_answers(app).await)
        {
            return Start::Healthy;
        }
    }
}

/// Keeps a sidecar that `spawn_local` started, or stops it when a stop gave
/// up waiting for it. Runs under the spawn gate.
fn settle_local(
    state: &DaemonState,
    spawned: Option<Result<Sidecar, String>>,
    settle: Settle,
) -> Launch {
    match (spawned, settle) {
        (None, _) => Launch::Skipped,
        (Some(Err(error)), _) => {
            diagnostics::warn(&format!("could not start reind: {error}"));
            Launch::Failed
        }
        (Some(Ok(sidecar)), Settle::Keep) => {
            lock(&state.sidecar).replace(sidecar);
            diagnostics::info("started the bundled reind sidecar");
            Launch::Started
        }
        (Some(Ok(mut sidecar)), Settle::Stop) => {
            diagnostics::warn("reind finished starting after the stop began; stopping it");
            sidecar.kill_in_background(true);
            Launch::Skipped
        }
    }
}

/// Spawns `reind serve`, preferring the bundled sidecar and falling back to a
/// daemon on `PATH` (a developer or a user who installed `reind` themselves).
///
/// Synchronous, and does not register the child: the caller settles it
/// under the spawn gate.
fn spawn_local(app: &AppHandle, login_env: Vec<(String, String)>) -> Result<Sidecar, String> {
    let state = app.state::<DaemonState>();
    *lock(&state.ready_port) = None;
    let args = serve_args(
        ownership::port_to_bind(ownership::port_is_free),
        ["REIN_BIND", "H4RN_BIND"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty())),
    );
    if args.port != DEFAULT_PORT {
        diagnostics::warn(&format!(
            "port {DEFAULT_PORT} is taken, and not by a daemon of this user that answers; \
             starting reind on port {}",
            args.port
        ));
    }
    state.set_port(args.port);
    let shell = app.shell();
    let sidecar = shell
        .sidecar("reind")
        .map_err(|error| format!("the bundled daemon is unavailable: {error}"))?;

    // The control channel for updates another rein asks for (ADR-095): the
    // daemon reads this shell's lines on stdin and writes its own, prefixed,
    // on stdout. A daemon too old to know the variable ignores it.
    let (control_key, control_value) = crate::control::CONTROL_ENV;
    // `login_env`: PATH, locale, CA and agent-socket variables from the
    // login shell; an app opened from the Dock or a launcher has none of
    // them (ADR-220).
    let (receiver, mut child) = match sidecar
        .args(&args.list)
        .envs(login_env.clone())
        .env(control_key, control_value)
        .set_process_group(true)
        .spawn()
    {
        Ok(spawned) => spawned,
        Err(sidecar_error) => {
            diagnostics::warn(&format!(
                "the bundled sidecar did not start ({sidecar_error}); trying reind on PATH"
            ));
            shell
                .command("reind")
                .args(&args.list)
                .envs(login_env.clone())
                .env(control_key, control_value)
                .set_process_group(true)
                .spawn()
                .or_else(|path_error| {
                    // A 1.x daemon updated in place still runs as `h4rnd`.
                    shell
                        .command(crate::legacy::LEGACY_DAEMON_BINARY)
                        .args(&args.list)
                        .envs(login_env.clone())
                        .env(control_key, control_value)
                        .set_process_group(true)
                        .spawn()
                        .map_err(|_| path_error)
                })
                .map_err(|path_error| {
                    format!("sidecar failed: {sidecar_error}; reind on PATH failed: {path_error}")
                })?
        }
    };

    // The daemon offers this app's updates to other machines only after
    // this hello; it reads stdin from its first moment.
    let hello = crate::control::encode(&crate::remote_updates::hello(app));
    if let Err(error) = child.write(&hello) {
        diagnostics::warn(&format!("could not open reind's control channel: {error}"));
    }
    let exited = Arc::new(AtomicBool::new(false));
    let pid = child.pid();
    tauri::async_runtime::spawn(drain(app.clone(), receiver, exited.clone()));
    Ok(Sidecar {
        env: SidecarEnv {
            received: login_env,
            ready: false,
        },
        child: Some(child),
        pid,
        exited,
        #[cfg(windows)]
        handle: leftovers::ProcessHandle::open(pid, true),
    })
}

/// How `reind` is started.
#[derive(Debug, PartialEq, Eq)]
struct ServeArgs {
    /// The loopback port it is expected on.
    port: u16,
    list: Vec<String>,
}

/// `reind serve` on `port`. The usual port needs no argument, and an address
/// the environment names (`bind_named`) is the person's own choice and stands;
/// the daemon says which port that is once it is ready.
fn serve_args(port: u16, bind_named: bool) -> ServeArgs {
    let mut list = vec!["serve".to_owned()];
    if bind_named {
        return ServeArgs {
            port: DEFAULT_PORT,
            list,
        };
    }
    if port != DEFAULT_PORT {
        list.extend(["--bind".to_owned(), format!("127.0.0.1:{port}")]);
    }
    ServeArgs { port, list }
}

/// Writes one control message to the sidecar's stdin (ADR-095). Dropped when
/// no sidecar of ours runs.
pub fn send_control(app: &AppHandle, message: &crate::control::FromShell) {
    let line = crate::control::encode(message);
    let state = app.state::<DaemonState>();
    let mut sidecar = lock(&state.sidecar);
    let Some(child) = sidecar.as_mut().and_then(|sidecar| sidecar.child.as_mut()) else {
        return;
    };
    if let Err(error) = child.write(&line) {
        diagnostics::warn(&format!(
            "could not write to reind's control channel: {error}"
        ));
    }
}

/// Drains sidecar output so its pipes never fill, and forwards it to the shell
/// log. The daemon never prints access tokens. Control lines go to
/// `remote_updates` instead (ADR-095).
async fn drain(
    app: AppHandle,
    mut receiver: tokio::sync::mpsc::Receiver<CommandEvent>,
    exited: Arc<AtomicBool>,
) {
    while let Some(event) = receiver.recv().await {
        match event {
            CommandEvent::Stdout(line) if crate::control::is_control(&line) => {
                // In order: each line is admitted before the next is read.
                if let Some(message) = crate::control::decode(&line) {
                    match message {
                        crate::control::ToShell::Ready { port, journal_id } => {
                            let state = app.state::<DaemonState>();
                            // Its own word, over its own output.
                            state.set_port(port);
                            *lock(&state.ready_port) = Some(port);
                            if let Some(id) = journal_id.as_deref().and_then(parse_journal_id) {
                                *lock(&state.local_journal) = Some(id);
                            }
                            lock(&state.spawn_attempts).on_ready();
                            let cleared = lock(&state.failure).take().is_some();
                            state.ready_notify.notify_waiters();
                            if cleared {
                                publish_state(&app);
                            }
                        }
                        other => crate::remote_updates::receive(&app, other),
                    }
                }
            }
            CommandEvent::Stdout(line) => {
                diagnostics::info(&format!("reind: {}", String::from_utf8_lossy(&line)));
            }
            CommandEvent::Stderr(line) => {
                diagnostics::info(&format!("reind: {}", String::from_utf8_lossy(&line)));
            }
            CommandEvent::Error(error) => {
                diagnostics::warn(&format!("reind output error: {error}"));
            }
            CommandEvent::Terminated(payload) => {
                diagnostics::info(&format!("bundled reind exited (code {:?})", payload.code));
                let state = app.state::<DaemonState>();
                let current = lock(&state.sidecar)
                    .as_ref()
                    .is_some_and(|sidecar| Arc::ptr_eq(&sidecar.exited, &exited));
                // Before the wake-up: a caller waiting on the start reads
                // whether starting again is allowed.
                if app.state::<Quitting>().may_spawn_sidecar() {
                    on_sidecar_exit(&app, payload.code, current);
                }
                exited.store(true, Ordering::SeqCst);
                state.ready_notify.notify_waiters();
                return;
            }
            _ => {}
        }
    }
    exited.store(true, Ordering::SeqCst);
    app.state::<DaemonState>().ready_notify.notify_waiters();
}

/// How long `reind token` may run. It reads a file; a stop waits on it.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads the local access token directly from `<data_dir>/access_token` when
/// available, falling back to `reind token` only if the file is missing or
/// unreadable, and caches it for the lifetime of the shell (ADR-178).
///
/// Running `reind token` launches the bundled binary, which on Windows locks
/// `reind.exe` like the sidecar does. Reading the file directly avoids a cold
/// subprocess spawn; the fallback still goes through the spawn gate.
async fn local_token(app: &AppHandle) -> Option<String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<DaemonState>();
        if let Some(cached) = lock(&state.local_token).clone() {
            return Some(cached);
        }
        if let Some(token) = read_local_token_file() {
            *lock(&state.local_token) = Some(token.clone());
            return Some(token);
        }
        let quitting = handle.state::<Quitting>();
        lifecycle::cached_or_launch(&state.local_token, &state.spawn_gate, &quitting, || {
            run_token(&handle, Instant::now() + TOKEN_TIMEOUT)
        })
    })
    .await
    .ok()
    .flatten()
}

/// Reads `<data_dir>/access_token` matching `rein-daemon::config::default_data_dir`.
fn read_local_token_file() -> Option<String> {
    if let Some(explicit) = std::env::var_os("REIN_DATA_DIR")
        .or_else(|| std::env::var_os("H4RN_DATA_DIR"))
        .filter(|value| !value.is_empty())
    {
        return read_token_from_dir(std::path::Path::new(&explicit));
    }
    let base = dirs::data_dir()?;
    read_token_from_dir(&base.join("rein")).or_else(|| read_token_from_dir(&base.join("h4rn")))
}

fn read_token_from_dir(dir: &std::path::Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("access_token")).ok()?;
    let token = raw.trim().to_owned();
    (!token.is_empty()).then_some(token)
}

/// Runs `reind token`, the bundled sidecar first, then `reind` (or a 1.x
/// `h4rnd`) on `PATH`,
/// each bounded by `deadline`. Synchronous: it runs under the spawn gate.
fn run_token(app: &AppHandle, deadline: Instant) -> Option<String> {
    let shell = app.shell();
    let read = |command: std::process::Command| {
        let output = shutdown::output_bounded(command, deadline)?;
        let token = String::from_utf8_lossy(&output).trim().to_owned();
        (!token.is_empty()).then_some(token)
    };
    if let Ok(sidecar) = shell.sidecar("reind") {
        if let Some(token) = read(sidecar.args(["token"]).into()) {
            return Some(token);
        }
    }
    read(shell.command("reind").args(["token"]).into()).or_else(|| {
        read(
            shell
                .command(crate::legacy::LEGACY_DAEMON_BINARY)
                .args(["token"])
                .into(),
        )
    })
}

/// The id this computer's own daemon journal was created with, which that
/// daemon's hello reports (ADR-094): the app counts a connection as this
/// computer's own daemon only when its hello names the same id (ADR-142).
/// Read through `reind journal-id` under the spawn gate, like the token, and
/// kept once read; read again when the view met another id (`seen`), as after
/// the daemon's data folder was reset. `None` while there is no journal, or it
/// cannot be read.
pub async fn local_journal_id(app: &AppHandle, seen: Option<String>) -> Option<String> {
    if crate::wsl::is_wsl_only_active(app) {
        return crate::wsl::primary_journal_id(app).await;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<DaemonState>();
        let quitting = handle.state::<Quitting>();
        lifecycle::cached_or_launch_seen(
            &state.local_journal,
            &state.spawn_gate,
            &quitting,
            seen.as_deref(),
            || run_journal_id(&handle, Instant::now() + TOKEN_TIMEOUT),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Runs `reind journal-id`, the bundled sidecar first, then `reind` on
/// `PATH`, each bounded by `deadline`. A 1.x `h4rnd` has no such command.
fn run_journal_id(app: &AppHandle, deadline: Instant) -> Option<String> {
    let shell = app.shell();
    let read = |command: std::process::Command| {
        let output = shutdown::output_bounded(command, deadline)?;
        parse_journal_id(&String::from_utf8_lossy(&output))
    };
    if let Ok(sidecar) = shell.sidecar("reind") {
        if let Some(id) = read(sidecar.args(["journal-id"]).into()) {
            return Some(id);
        }
    }
    read(shell.command("reind").args(["journal-id"]).into())
}

/// The id `reind journal-id` printed, or `None` for anything that is not one.
pub fn parse_journal_id(output: &str) -> Option<String> {
    let id = output.trim();
    let valid = id.starts_with("jrn_")
        && id.len() <= 128
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    valid.then(|| id.to_owned())
}

/// Whether `/healthz` answers on a loopback port. Says nothing about whose
/// daemon it is ([`ownership`]).
///
/// A raw HTTP/1.1 request keeps the shell free of an HTTP client dependency;
/// the daemon's health endpoint is a public, unauthenticated liveness check.
fn is_healthy(port: u16) -> bool {
    answers_within(port, HEALTH_TIMEOUT)
}

/// [`is_healthy`] with each step (connect, write, read) bounded by `timeout`.
fn answers_within(port: u16, timeout: Duration) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }

    let mut buffer = [0_u8; 32];
    match stream.read(&mut buffer) {
        Ok(read) if read > 0 => {
            let head = String::from_utf8_lossy(&buffer[..read]);
            head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
        }
        _ => false,
    }
}

/// Builds `index.html?daemon=<ws_url>&token=<token>[&wsl_primary=<distro>]` on
/// top of the shell's own origin, so the UI keeps loading from `frontendDist`
/// and keeps its CSP.
fn ui_url(app: &AppHandle, view: &Webview, endpoint: &DaemonEndpoint) -> tauri::Url {
    let mut url = base_url(app, view);
    // The root path, not the start page the window is on: the UI's router
    // treats `/` as the inbox and would render a placeholder for
    // `/index.html`. Both the Tauri asset protocol and Vite serve `index.html`
    // at `/`.
    url.set_path("/");
    apply_endpoint_query(&mut url, endpoint);
    url
}

/// The start page on the shell's own origin.
fn starting_url(app: &AppHandle, view: &Webview) -> tauri::Url {
    let mut url = base_url(app, view);
    url.set_path(STARTING_PAGE);
    url.set_query(None);
    url.set_fragment(None);
    url
}

fn apply_endpoint_query(url: &mut tauri::Url, endpoint: &DaemonEndpoint) {
    url.set_query(None);
    url.set_fragment(None);
    let mut query = url.query_pairs_mut();
    query.append_pair("daemon", &endpoint.ws_url);
    if !endpoint.token.is_empty() {
        query.append_pair("token", &endpoint.token);
    }
    if let Some(distro) = endpoint.distro.as_deref().filter(|d| !d.is_empty()) {
        query.append_pair("wsl_primary", distro);
    }
}

fn base_url(app: &AppHandle, view: &Webview) -> tauri::Url {
    if let Ok(url) = view.url() {
        if url.scheme() != "about" {
            return url;
        }
    }
    if let Some(dev_url) = app.config().build.dev_url.clone() {
        return dev_url;
    }
    let origin = if cfg!(windows) || cfg!(target_os = "android") {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    tauri::Url::parse(origin).expect("the shell's own origin is a valid URL")
}

fn ws_url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}/ws")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_urls_point_at_the_daemon_route() {
        assert_eq!(
            ws_url(DaemonState::default().port()),
            "ws://127.0.0.1:47800/ws"
        );
    }

    #[test]
    fn the_sidecar_is_told_its_port_only_when_it_is_another() {
        assert_eq!(serve_args(DEFAULT_PORT, false).list, ["serve"]);
        let moved = serve_args(47900, false);
        assert_eq!(moved.port, 47900);
        assert_eq!(moved.list, ["serve", "--bind", "127.0.0.1:47900"]);
        // `REIN_BIND` is the person's own choice.
        assert_eq!(serve_args(47900, true).list, ["serve"]);
    }

    /// Answers `/healthz` as a daemon does, and keeps what it was sent.
    fn fake_daemon() -> (u16, Arc<Mutex<Vec<u8>>>) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("address").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = [0_u8; 1024];
                let read = stream.read(&mut request).unwrap_or(0);
                lock(&heard).extend_from_slice(&request[..read]);
                let body = "{\"status\":\"ok\",\"version\":\"2.8.1\",\"active_turns\":0}";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (port, seen)
    }

    #[test]
    fn a_healthy_daemon_that_is_not_this_user_s_is_not_used() {
        let (port, seen) = fake_daemon();
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = [dir.path().to_path_buf()];
        std::fs::write(dir.path().join("access_token"), "tok_secret").expect("token");
        let state = DaemonState::default();
        state.set_port(port);
        assert!(is_healthy(port), "it answers like any daemon");
        assert_eq!(state.own_port_in(&dirs, is_healthy), None);

        // What a crashed daemon of this user left names that very port.
        std::fs::write(dir.path().join(".h4rn-daemon.lock"), b"").expect("lock");
        std::fs::write(
            dir.path().join("serving.json"),
            format!("{{\"pid\":{},\"port\":{port}}}", std::process::id()),
        )
        .expect("serving");
        assert_eq!(state.own_port_in(&dirs, is_healthy), None);
        let heard = String::from_utf8_lossy(&lock(&seen)).into_owned();
        assert!(heard.starts_with("GET /healthz"));
        assert!(!heard.contains("tok_secret"));
    }

    #[cfg(unix)]
    #[test]
    fn this_user_s_daemon_is_found_on_the_port_it_names() {
        use std::os::fd::AsRawFd;
        let (port, _) = fake_daemon();
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = [dir.path().to_path_buf()];
        let held = std::fs::File::create(dir.path().join(".h4rn-daemon.lock")).expect("lock");
        // SAFETY: a valid descriptor, as a daemon locks it.
        let locked = unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(locked, 0);
        std::fs::write(
            dir.path().join("serving.json"),
            format!("{{\"pid\":{},\"port\":{port}}}", std::process::id()),
        )
        .expect("serving");
        let state = DaemonState::default();
        assert_eq!(state.own_port_in(&dirs, is_healthy), Some(port));
        assert_eq!(state.port(), port, "and it is the one used from then on");

        // A stop closes the listener while the lock and the file are still
        // there: whoever binds that port next is not ours. Nobody is here.
        let left = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = left.local_addr().expect("address").port();
        drop(left);
        std::fs::write(
            dir.path().join("serving.json"),
            format!("{{\"pid\":{},\"port\":{port}}}", std::process::id()),
        )
        .expect("serving");
        assert_eq!(state.own_port_in(&dirs, |_| true), None);
    }

    #[test]
    fn a_daemon_this_shell_did_not_start_has_no_turns_to_ask_about() {
        let (port, _) = fake_daemon();
        let state = DaemonState::default();
        state.set_port(port);
        assert_eq!(state.sidecar_turns(Duration::from_millis(300)), 0);
    }

    #[test]
    fn only_a_journal_id_is_taken_from_reind_journal_id() {
        assert_eq!(
            parse_journal_id("jrn_0123abcd\n").as_deref(),
            Some("jrn_0123abcd")
        );
        // No journal yet, an older reind's usage text, or anything odd.
        assert_eq!(parse_journal_id(""), None);
        assert_eq!(parse_journal_id("error: unrecognized subcommand"), None);
        assert_eq!(parse_journal_id("jrn_a b"), None);
        assert_eq!(parse_journal_id(&format!("jrn_{}", "a".repeat(200))), None);
    }

    type Vars = Vec<(String, String)>;

    fn path_of(vars: &Vars) -> &str {
        vars.iter()
            .find(|(name, _)| name == "PATH")
            .map_or("", |(_, value)| value)
    }

    /// Runs one login shell session whose tries answer in turn.
    fn login_session(
        file: &std::path::Path,
        answers: Vec<Result<&str, rein_shell_env::CaptureError>>,
    ) -> (Vars, Option<LateAnswer>, Vec<Duration>) {
        let answers = std::cell::RefCell::new(answers.into_iter());
        let asked = std::cell::RefCell::new(Vec::new());
        let mut started_with = None;
        let late = read_login_env(
            Some(file),
            Some(std::path::Path::new("/bin/zsh")),
            |timeout| {
                asked.borrow_mut().push(timeout);
                let answer = answers.borrow_mut().next().expect("asked too often");
                answer.map(|path| vec![("PATH".to_owned(), path.to_owned())])
            },
            |vars| started_with = Some(vars),
        );
        (
            started_with.expect("the daemon is never held back"),
            late,
            asked.into_inner(),
        )
    }

    #[test]
    fn a_refresh_racing_launch_is_checked_once_against_the_environment_actually_used() {
        let old = vec![("GH_CONFIG_DIR".into(), "/old".into())];
        let fresh = vec![("GH_CONFIG_DIR".into(), "/new".into())];
        let login = LoginEnv::default();
        for refresh_first in [false, true] {
            let mut child = SidecarEnv {
                received: old.clone(),
                ready: false,
            };
            if refresh_first {
                *lock(&login.refresh) = Some(fresh.clone());
            }
            assert!(!child.needs_restart(&login, !refresh_first));
            if !refresh_first {
                *lock(&login.refresh) = Some(fresh.clone());
            }
            assert!(child.needs_restart(&login, refresh_first));
            assert!(!child.needs_restart(&login, true));
        }

        // A queued launch waited for the old answer. It must still take the
        // new one if the refresh beat it to the gate. No restart follows.
        login.vars.finish(old);
        login.wait(Duration::ZERO);
        login.vars.finish(fresh.clone());
        *lock(&login.refresh) = Some(fresh);
        let mut child = SidecarEnv {
            received: login.current(),
            ready: false,
        };
        assert!(!child.needs_restart(&login, true));
        assert!(lock(&login.refresh).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_fnm_shell_keeps_the_daemon_and_saves_the_new_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login-env");
        let shell_path = |id| {
            let bin = dir.path().join(format!("fnm_multishells/{id}/bin"));
            std::fs::create_dir_all(&bin).unwrap();
            format!("{}:/rein-test/bin", bin.display())
        };
        let old = shell_path(123);
        let new = shell_path(456);
        login_session(&file, vec![Ok(&old)]);
        let (first, late, _) = login_session(&file, vec![Ok(&new)]);
        let late = late.unwrap();
        assert!(!late.changed);
        assert!(path_of(&late.vars).starts_with(&new));
        let login = LoginEnv::default();
        let mut child = SidecarEnv {
            received: first,
            ready: true,
        };
        *lock(&login.refresh) = Some(late.vars);
        assert!(!child.needs_restart(&login, true));
        let (saved, late, _) = login_session(&file, vec![Ok("/new/tool:/rein-test/bin")]);
        assert!(path_of(&saved).starts_with(&new));
        assert!(late.unwrap().changed);
    }

    #[cfg(unix)]
    #[test]
    fn adding_moving_losing_or_repairing_fnm_changes_the_search_order() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login-env");
        let root = dir.path().join("fnm_multishells");
        let bin = root.join("123/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(dir.path().join("gone"), root.join("456")).unwrap();
        let plain = "/rein-test/bin";
        let working = format!("{}:{plain}", bin.display());
        let moved = format!("{plain}:{}", bin.display());
        let dead = format!("{}/456/bin:{plain}", root.display());
        for (old, new, changed) in [
            (plain, working.as_str(), true),
            (working.as_str(), moved.as_str(), true),
            (working.as_str(), plain, true),
            (dead.as_str(), working.as_str(), true),
            (working.as_str(), dead.as_str(), true),
            (dead.as_str(), plain, false),
        ] {
            login_session(&file, vec![Ok(old)]);
            let (received, late, _) = login_session(&file, vec![Ok(new)]);
            let late = late.unwrap();
            assert_eq!(late.changed, changed, "{old} -> {new}");
            let login = LoginEnv::default();
            *lock(&login.refresh) = Some(late.vars);
            let mut child = SidecarEnv {
                received,
                ready: true,
            };
            assert_eq!(child.needs_restart(&login, true), changed, "{old} -> {new}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_new_agent_socket_only_replaces_a_missing_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old");
        let _agent = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let old = vec![("SSH_AUTH_SOCK".into(), path.to_str().unwrap().to_owned())];
        let next = dir.path().join("new");
        let _next_agent = std::os::unix::net::UnixListener::bind(&next).unwrap();
        let mut new = vec![("SSH_AUTH_SOCK".into(), next.to_str().unwrap().to_owned())];
        assert!(!login_env_changed(&old, &new));
        new.push(("SSL_CERT_FILE".into(), "/new/ca".into()));
        assert!(login_env_changed(&old, &new));
        new.pop();
        std::fs::remove_file(&path).unwrap();
        assert!(login_env_changed(&old, &new));
        assert!(login_env_changed(&[], &new));
        std::fs::write(&path, b"").unwrap();
        assert!(login_env_changed(&old, &new), "the old path is now a file");
        std::fs::remove_file(next).unwrap();
        assert!(!login_env_changed(&old, &new));
        assert!(!login_env_changed(&[], &new));
    }

    #[test]
    fn a_slow_login_shell_is_asked_again_and_its_last_answer_used_meanwhile() {
        use rein_shell_env::CaptureError::{Io, TimedOut};
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("login-env");

        // Slow on the very first launch: nothing kept to start with.
        let (first, late, asked) = login_session(&file, vec![Err(TimedOut), Ok("/rein-test/one")]);
        assert!(first.is_empty());
        let late = late.expect("the second try answered");
        assert!(late.changed);
        assert!(path_of(&late.vars).contains("/rein-test/one"));
        assert_eq!(
            asked,
            [
                rein_shell_env::DEFAULT_TIMEOUT,
                rein_shell_env::RETRY_TIMEOUT
            ]
        );

        // A saved answer skips the short query, even when the refresh fails.
        let (first, late, asked) = login_session(&file, vec![Err(TimedOut)]);
        assert!(path_of(&first).contains("/rein-test/one"));
        assert_eq!(asked, [rein_shell_env::RETRY_TIMEOUT]);
        assert_eq!(late, None);
        let (_, late, _) = login_session(&file, vec![Ok("/rein-test/one")]);
        assert!(!late.expect("answered").changed);

        // The callback has actually run before the first shell query.
        let published = std::cell::Cell::new(false);
        let late = read_login_env(
            Some(&file),
            Some(std::path::Path::new("/bin/zsh")),
            |timeout| {
                assert!(published.get());
                assert_eq!(timeout, rein_shell_env::RETRY_TIMEOUT);
                Ok(vec![("PATH".into(), "/rein-test/two".into())])
            },
            |vars| {
                assert!(path_of(&vars).contains("/rein-test/one"));
                published.set(true);
            },
        );
        assert!(late.expect("new path").changed);
        let (first, _, _) = login_session(&file, vec![Err(TimedOut)]);
        assert!(path_of(&first).contains("/rein-test/two"));

        // A partial refresh must not restart the daemon without its PATH.
        let partial = read_login_env(
            Some(&file),
            Some(std::path::Path::new("/bin/zsh")),
            |_| Ok(vec![("LANG".into(), "C".into())]),
            |vars| assert!(path_of(&vars).contains("/rein-test/two")),
        );
        assert_eq!(partial, None);

        // A different shell waits for its own answer.
        let bash = std::path::Path::new("/bin/bash");
        rein_shell_env::save(&file, bash, &[("PATH".into(), "/other".into())]).unwrap();
        let broken = Err(Io(std::io::Error::other("no such shell")));
        let (first, late, asked) = login_session(&file, vec![broken]);
        assert!(first.is_empty());
        assert_eq!(asked, [rein_shell_env::DEFAULT_TIMEOUT]);
        assert_eq!(late, None);
        let (first, late, asked) = login_session(&file, vec![Ok("/rein-test/three")]);
        assert!(path_of(&first).contains("/rein-test/three"));
        assert_eq!((late, asked.len()), (None, 1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_paths_do_not_survive_a_launch() {
        let mut vars = vec![
            (
                "PATH".into(),
                "/tmp/.mount_old/usr/bin:/run/app:/run/app/bin:/run/apple:/usr/bin".into(),
            ),
            ("SSL_CERT_DIR".into(), "/etc/certs:/run/app/certs".into()),
            ("GOPATH".into(), "/tmp/.mount_old/go:/home/go".into()),
            ("SSH_AUTH_SOCK".into(), "/run/app/agent".into()),
            ("GH_CONFIG_DIR".into(), "/tmp/.mount_old/gh".into()),
            ("NODE_EXTRA_CA_CERTS".into(), "/etc/ca:one.pem".into()),
            ("LANG".into(), "en_GB.UTF-8".into()),
        ];
        strip_mounts(&mut vars, Some(std::path::Path::new("/run/app")));
        assert_eq!(
            vars,
            [
                ("PATH".into(), "/run/apple:/usr/bin".into()),
                ("SSL_CERT_DIR".into(), "/etc/certs".into()),
                ("GOPATH".into(), "/home/go".into()),
                ("NODE_EXTRA_CA_CERTS".into(), "/etc/ca:one.pem".into()),
                ("LANG".into(), "en_GB.UTF-8".into()),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_paths_are_removed_from_both_old_and_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login-env");
        let shell = std::path::Path::new("/bin/zsh");
        let captured = |mount: &str| {
            vec![
                ("PATH".into(), format!("{mount}/bin:/rein-test/one")),
                ("SSL_CERT_FILE".into(), format!("{mount}/ca.crt")),
                ("SSL_CERT_DIR".into(), format!("/etc/certs:{mount}/certs")),
            ]
        };
        rein_shell_env::save(&file, shell, &captured("/tmp/.mount_old")).unwrap();
        let late = read_login_env(
            Some(&file),
            Some(shell),
            |_| Ok(captured("/tmp/.mount_new")),
            |first| {
                assert!(first.iter().all(|(_, v)| !v.contains("/tmp/.mount_old")));
            },
        );
        assert!(!late.unwrap().changed);
        let saved = rein_shell_env::load(&file, shell).unwrap();
        assert_eq!(
            saved,
            [
                ("PATH".into(), "/rein-test/one".into()),
                ("SSL_CERT_DIR".into(), "/etc/certs".into()),
            ]
        );
    }

    #[test]
    fn health_check_rejects_a_closed_port() {
        // Port 9 (discard) is not a daemon; connection refused, not a panic.
        assert!(!is_healthy(9));
        assert!(matches!(
            probe_health(9, Duration::from_millis(50)),
            HealthProbe::NotListening
        ));
    }

    #[test]
    fn read_token_from_dir_reads_and_trims_access_token() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(read_token_from_dir(dir.path()), None);
        std::fs::write(dir.path().join("access_token"), "  tok_abc123 \n").expect("write");
        assert_eq!(
            read_token_from_dir(dir.path()).as_deref(),
            Some("tok_abc123")
        );
        std::fs::write(dir.path().join("access_token"), "   \n").expect("write blank");
        assert_eq!(read_token_from_dir(dir.path()), None);
    }

    #[test]
    fn apply_endpoint_query_carries_wsl_primary_when_present() {
        let mut url = tauri::Url::parse("http://tauri.localhost/").expect("url");
        let wsl_ep = DaemonEndpoint {
            kind: EndpointKind::Local,
            host_label: "Ubuntu (WSL)".into(),
            ws_url: "ws://127.0.0.1:47801/ws".into(),
            token: "tok-wsl".into(),
            online: true,
            distro: Some("Ubuntu".into()),
        };
        apply_endpoint_query(&mut url, &wsl_ep);
        let pairs: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs.get("daemon").map(String::as_str),
            Some("ws://127.0.0.1:47801/ws")
        );
        assert_eq!(pairs.get("token").map(String::as_str), Some("tok-wsl"));
        assert_eq!(pairs.get("wsl_primary").map(String::as_str), Some("Ubuntu"));

        let local_ep = DaemonEndpoint {
            distro: None,
            ..wsl_ep
        };
        apply_endpoint_query(&mut url, &local_ep);
        let pairs: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert!(!pairs.contains_key("wsl_primary"));
    }
}
