//! Local daemon lifecycle (ADR-001, ADR-019).
//!
//! The shell owns exactly one process decision: if a local daemon is not
//! answering on the loopback port, start the bundled `reind` sidecar. It reads
//! the access token from that same binary (`reind token`) and never logs it.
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
use std::sync::atomic::{AtomicBool, Ordering};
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
use crate::platform;
use crate::shutdown::{self, StopOutcome, StopReport, StopTarget, UpdateStopError};
use crate::takeover::{self, Takeover};

/// The local daemon's loopback port (`reind serve` default).
pub const LOCAL_PORT: u16 = 47800;

const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const START_POLL_STEPS_MS: [u64; 4] = [15, 30, 50, 100];

/// How long the supervisor waits after an exit before it starts the daemon
/// again: a quit or a logout that is ending the daemon first gets to say so.
const RESTART_DELAY: Duration = Duration::from_millis(500);

/// How long a sidecar start waits for the login shell's environment: the
/// read's own deadline and a little more, so a slow rc file (oh-my-zsh, nvm,
/// a cold login) is waited for rather than leaving this daemon without
/// `PATH`, CA or locale for its whole life. The read starts at bootstrap, so
/// only a shell slower than the takeover checks adds to the first start; a
/// later start (a restart) has the result at once.
const LOGIN_ENV_WAIT: Duration =
    rein_shell_env::DEFAULT_TIMEOUT.saturating_add(Duration::from_millis(500));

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
    /// Whether `/healthz` answered while this list was assembled.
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
}

/// The person's login-shell environment, read once in the background
/// (`rein_shell_env`), for the sidecar and so for every agent it runs.
#[derive(Default)]
struct LoginEnv {
    started: AtomicBool,
    /// Finished once the shell answered or gave up; empty when it gave
    /// nothing.
    vars: rein_shell_env::Pending,
}

impl LoginEnv {
    /// Asks the login shell, once, on a thread of its own. Windows has no
    /// login shell: nothing to ask.
    fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        if cfg!(windows) {
            self.finish(Vec::new());
            return;
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("rein-login-env".to_owned())
            .spawn(move || {
                let vars = match rein_shell_env::login_environment(rein_shell_env::DEFAULT_TIMEOUT)
                {
                    Ok(vars) => {
                        // Names only: values can name private paths.
                        let names: Vec<&str> = vars.iter().map(|(name, _)| name.as_str()).collect();
                        diagnostics::info(&format!(
                            "login shell environment for reind: {}",
                            if names.is_empty() {
                                "nothing to add".to_owned()
                            } else {
                                names.join(", ")
                            }
                        ));
                        vars
                    }
                    Err(error) => {
                        diagnostics::info(&format!(
                            "reind runs without the login shell's environment: {error}"
                        ));
                        Vec::new()
                    }
                };
                this.finish(vars);
            });
        if let Err(error) = spawned {
            diagnostics::warn(&format!("could not ask the login shell: {error}"));
            self.finish(Vec::new());
        }
    }

    fn finish(&self, vars: Vec<(String, String)>) {
        self.vars.finish(vars);
    }

    /// The variables, waiting up to `bound` for the shell to answer.
    /// Synchronous: call it off the async workers.
    fn wait(&self, bound: Duration) -> Vec<(String, String)> {
        self.vars.wait(bound).unwrap_or_else(|| {
            diagnostics::info(
                "the login shell is still answering; this reind start goes without it",
            );
            Vec::new()
        })
    }
}

/// The local daemon's state, as the view's `rein://daemon-state` event and
/// `daemon_state` command carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatePayload {
    /// Why it cannot run, or `None` while nothing is known to be wrong.
    pub failure: Option<DaemonFailure>,
}

/// The daemon process this shell spawned.
struct Sidecar {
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

fn local_port_answers() -> bool {
    answers_within(LOCAL_PORT, STOP_PROBE_TIMEOUT)
}

impl DaemonState {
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
        self.stop_sidecar(deadline, &local_port_answers)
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
        DaemonStatePayload {
            failure: *lock(&self.failure),
        }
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
        local_port_answers()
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

/// Builds the local endpoint, starting the sidecar when nothing answers.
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
        ws_url: ws_url(LOCAL_PORT),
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

/// Loads the UI with the chosen endpoint.
///
/// The UI is `index.html` served from the shell's origin, loaded with
/// `?daemon=<ws_url>&token=<token>`. The token travels only in the page's query
/// string (the UI's boot contract), never through logs. If the daemon could not
/// be reached or has no token yet, the UI still loads so it can show its own
/// connection state.
pub async fn bootstrap(app: AppHandle) {
    // Overlaps with the takeover checks below; the first start waits for it
    // (at most its own deadline, ADR-220).
    app.state::<DaemonState>().login_env.start();
    let endpoint = local_endpoint(&app).await;
    diagnostics::info(&format!(
        "local daemon {} at {}",
        if endpoint.online {
            "is online"
        } else {
            "is unreachable"
        },
        endpoint.ws_url
    ));

    let (Some(window), Some(view)) = (
        crate::main_view::window(&app),
        crate::main_view::webview(&app),
    ) else {
        diagnostics::warn("the main window is missing; not loading the UI");
        return;
    };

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
    if let Err(error) = window.show() {
        diagnostics::warn(&format!("could not show the main window: {error}"));
    }
    let _ = window.set_focus();
    crate::wsl::spawn_background_reconcile(app);
}

/// Ensures something answers on the local daemon port.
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
    let mut mark = restarting.mark();
    let mut port_state = take_over_leftovers(app).await;
    loop {
        match port_state {
            PortState::AlreadyHealthy => return Some(mark),
            PortState::NotListening => {
                // `take_over_leftovers` just saw ECONNREFUSED on the loopback
                // port; skip a duplicate `/healthz` probe before spawning.
                port_state = PortState::CheckAgain;
            }
            PortState::CheckAgain => {
                mark = restarting.mark();
                let healthy = tauri::async_runtime::spawn_blocking(|| is_healthy(LOCAL_PORT))
                    .await
                    .unwrap_or(false);
                if healthy {
                    return Some(mark);
                }
            }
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
            Start::Healthy => return Some(mark),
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

/// How often a busy leftover is asked whether its turns finished.
const TAKEOVER_IDLE_POLL: Duration = Duration::from_secs(15);

/// What the single startup probe observed on [`LOCAL_PORT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortState {
    /// A healthy daemon is already answering and was kept.
    AlreadyHealthy,
    /// Nothing was listening (`ECONNREFUSED`), so we can spawn immediately.
    NotListening,
    /// Caller should run a normal health check.
    CheckAgain,
}

struct TakeoverOutcome {
    deferred: Option<u32>,
    port_state: PortState,
}

/// Once per launch, before the first start: a daemon that runs this
/// install's bundled binary but that this launch did not start is replaced
/// by this app's own, like T3 Code does with a backend an earlier desktop
/// left (ADR-099). Never while turns run: then it waits for them in the
/// background and uses the old daemon meanwhile.
async fn take_over_leftovers(app: &AppHandle) -> PortState {
    if app
        .state::<DaemonState>()
        .takeover_checked
        .swap(true, Ordering::SeqCst)
    {
        return PortState::CheckAgain;
    }
    let handle = app.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || check_takeover(&handle))
        .await
        .ok()
        .unwrap_or(TakeoverOutcome {
            deferred: None,
            port_state: PortState::CheckAgain,
        });
    if let Some(silent_polls) = outcome.deferred {
        let handle = app.clone();
        tauri::async_runtime::spawn(replace_when_idle(handle, silent_polls));
    }
    outcome.port_state
}

/// Decides about the daemon that holds the port, and replaces it now when
/// that is the decision. `deferred` is `Some(silent polls so far)` when the
/// replacement waits: for running turns, or for a silent leftover to answer.
fn check_takeover(app: &AppHandle) -> TakeoverOutcome {
    if !app.state::<Quitting>().may_spawn_sidecar() {
        return TakeoverOutcome {
            deferred: None,
            port_state: PortState::CheckAgain,
        };
    }
    let health = match probe_health(LOCAL_PORT, TAKEOVER_HEALTH_TIMEOUT) {
        HealthProbe::NotListening => {
            // Nothing holds the port: skip redundant probes and start our own.
            return TakeoverOutcome {
                deferred: None,
                port_state: PortState::NotListening,
            };
        }
        HealthProbe::ConnectedSilent => None,
        HealthProbe::Healthy(health) => Some(health),
    };
    let Some(identity) = bundled_identity() else {
        return TakeoverOutcome {
            deferred: None,
            port_state: if health.is_some() {
                PortState::AlreadyHealthy
            } else {
                PortState::CheckAgain
            },
        };
    };
    // Found by executable, so a leftover that does not answer still counts.
    let leftovers = match find_leftovers(app, &identity) {
        Ok(leftovers) => leftovers,
        Err(error) => {
            diagnostics::warn(&format!(
                "could not look for a reind left by an earlier launch ({error}); \
                 using the daemon on the local port as it is"
            ));
            return TakeoverOutcome {
                deferred: None,
                port_state: if health.is_some() {
                    PortState::AlreadyHealthy
                } else {
                    PortState::CheckAgain
                },
            };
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
            TakeoverOutcome {
                deferred: None,
                port_state: PortState::CheckAgain,
            }
        }
        Takeover::Keep => TakeoverOutcome {
            deferred: None,
            port_state: PortState::AlreadyHealthy,
        },
        Takeover::Foreign { version: theirs } => {
            diagnostics::warn(&format!(
                "the daemon on the local port is reind {} from another install, not this \
                 app's {version}; it is left running",
                theirs.as_deref().unwrap_or("of an unknown version")
            ));
            TakeoverOutcome {
                deferred: None,
                port_state: if health.is_some() {
                    PortState::AlreadyHealthy
                } else {
                    PortState::CheckAgain
                },
            }
        }
        Takeover::Replace => {
            diagnostics::info(&format!(
                "replacing reind {theirs} left by an earlier launch with this app's {version}"
            ));
            stop_leftovers(&identity, &leftovers);
            TakeoverOutcome {
                deferred: None,
                port_state: PortState::CheckAgain,
            }
        }
        Takeover::ReplaceWhenIdle {
            active_turns: Some(active_turns),
        } => {
            diagnostics::info(&format!(
                "reind {theirs} left by an earlier launch runs {active_turns} turn(s); it \
                 is replaced with this app's {version} once they finish"
            ));
            TakeoverOutcome {
                deferred: Some(0),
                port_state: PortState::AlreadyHealthy,
            }
        }
        Takeover::ReplaceWhenIdle { active_turns: None } => {
            diagnostics::info(&format!(
                "reind left by an earlier launch holds the local port but does not answer; \
                 it is replaced with this app's {version} if it stays silent"
            ));
            TakeoverOutcome {
                deferred: Some(1),
                port_state: PortState::CheckAgain,
            }
        }
    }
}

/// Waits until the leftover daemon runs no turn, then replaces it and starts
/// this app's own. Gives up when a quit or an install begins: both stop it.
///
/// `silent_polls` counts the checks in a row it did not answer so far.
///
/// Boxed: it ends in [`ensure_local`], which can start it again.
fn replace_when_idle(
    app: AppHandle,
    mut silent_polls: u32,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        loop {
            tokio::time::sleep(TAKEOVER_IDLE_POLL).await;
            if !app.state::<Quitting>().may_spawn_sidecar() {
                return;
            }
            let (health, held) = tauri::async_runtime::spawn_blocking(|| {
                match probe_health(LOCAL_PORT, TAKEOVER_HEALTH_TIMEOUT) {
                    HealthProbe::NotListening => (None, false),
                    HealthProbe::ConnectedSilent => (None, true),
                    HealthProbe::Healthy(health) => (Some(health), true),
                }
            })
            .await
            .unwrap_or((None, true));
            silent_polls = if health.is_some() {
                0
            } else {
                silent_polls + 1
            };
            if takeover::may_replace(health.as_ref(), held, silent_polls) {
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
                Ok(leftovers) => stop_leftovers(&identity, &leftovers),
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
/// the port to be free.
fn stop_leftovers(identity: &leftovers::Identity, pids: &[u32]) {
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
    if !shutdown::wait_for_port_release(&local_port_answers, deadline, shutdown::STOP_POLL) {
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
        state.login_env.start();
        let login_env = state.login_env.wait(LOGIN_ENV_WAIT);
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
            || spawn_local(&handle, login_env),
            |spawned, settle| settle_local(&state, spawned, settle),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Waits for the daemon to announce `ToShell::Ready` on its control channel or
/// answer `/healthz` (fallback for older daemons), giving up immediately when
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

        if *lock(&state.ready_port) == Some(LOCAL_PORT) {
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
        {
            if *lock(&state.ready_port) == Some(LOCAL_PORT) {
                return Start::Healthy;
            }
            let healthy = tauri::async_runtime::spawn_blocking(|| is_healthy(LOCAL_PORT))
                .await
                .unwrap_or(false);
            if healthy {
                return Start::Healthy;
            }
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
    *lock(&app.state::<DaemonState>().ready_port) = None;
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
        .args(["serve"])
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
                .args(["serve"])
                .envs(login_env.clone())
                .env(control_key, control_value)
                .set_process_group(true)
                .spawn()
                .or_else(|path_error| {
                    // A 1.x daemon updated in place still runs as `h4rnd`.
                    shell
                        .command(crate::legacy::LEGACY_DAEMON_BINARY)
                        .args(["serve"])
                        .envs(login_env)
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
        child: Some(child),
        pid,
        exited,
        #[cfg(windows)]
        handle: leftovers::ProcessHandle::open(pid, true),
    })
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

/// Whether `/healthz` answers on a loopback port.
///
/// A raw HTTP/1.1 request keeps the shell free of an HTTP client dependency;
/// the daemon's health endpoint is a public, unauthenticated liveness check.
pub fn is_healthy(port: u16) -> bool {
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
    // Keep the root path: the UI's router treats `/` as the inbox and would
    // render a placeholder for `/index.html`. Both the Tauri asset protocol and
    // Vite serve `index.html` at `/`.
    if url.path().is_empty() {
        url.set_path("/");
    }
    apply_endpoint_query(&mut url, endpoint);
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
        assert_eq!(ws_url(LOCAL_PORT), "ws://127.0.0.1:47800/ws");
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
