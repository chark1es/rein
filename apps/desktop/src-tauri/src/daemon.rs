//! Local daemon lifecycle (ADR-001, ADR-019).
//!
//! The shell owns exactly one process decision: if a local daemon is not
//! answering on the loopback port, start the bundled `reind` sidecar. It reads
//! the access token from that same binary (`reind token`) and never logs it.
//! WSL distributions are listed as additional hosts; a daemon inside one is
//! started on demand by `daemon_endpoints(activate: Some(distro))`.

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
use crate::lifecycle::{self, NotStarted, Quitting, Settle, SpawnAttempts, SpawnGate};
use crate::platform;
use crate::shutdown::{self, StopOutcome, StopReport, StopTarget, UpdateStopError};
use crate::takeover::{self, Takeover};

/// The local daemon's loopback port (`reind serve` default).
pub const LOCAL_PORT: u16 = 47800;

/// The loopback port requested from a daemon running inside WSL.
///
/// WSL2 forwards loopback listeners to Windows, so this is reachable as
/// `127.0.0.1:47801` without a proxy.
#[cfg(windows)]
pub const WSL_PORT: u16 = 47801;

const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(150);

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
    app.state::<DaemonState>().allow_respawn();
    ensure_local(app).await
}

/// Builds the local endpoint, starting the sidecar when nothing answers.
pub async fn local_endpoint(app: &AppHandle) -> DaemonEndpoint {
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

/// Lists WSL hosts and, when `activate` names one, starts its daemon.
#[cfg(windows)]
pub async fn wsl_endpoints(activate: Option<&str>) -> Vec<DaemonEndpoint> {
    let mut endpoints = Vec::new();

    for distro in platform::wsl_distros() {
        let probe = distro.clone();
        let token = tauri::async_runtime::spawn_blocking(move || {
            platform::wsl_output(&probe, &["reind", "token"]).or_else(|| {
                platform::wsl_output(&probe, &[crate::legacy::LEGACY_DAEMON_BINARY, "token"])
            })
        })
        .await
        .ok()
        .flatten();

        let mut online = is_healthy(WSL_PORT);
        if !online
            && activate == Some(distro.as_str())
            && platform::start_wsl_daemon(&distro, WSL_PORT)
        {
            diagnostics::info(&format!("starting reind inside WSL distribution {distro}"));
            online = wait_for_health(WSL_PORT, START_TIMEOUT).await;
        }

        endpoints.push(DaemonEndpoint {
            kind: EndpointKind::Wsl,
            host_label: distro.clone(),
            ws_url: ws_url(WSL_PORT),
            token: token.unwrap_or_default(),
            online,
            distro: Some(distro),
        });
    }

    endpoints
}

/// No WSL hosts outside Windows.
#[cfg(not(windows))]
pub async fn wsl_endpoints(_activate: Option<&str>) -> Vec<DaemonEndpoint> {
    Vec::new()
}

/// Loads the UI with the chosen endpoint.
///
/// The UI is `index.html` served from the shell's origin, loaded with
/// `?daemon=<ws_url>&token=<token>`. The token travels only in the page's query
/// string (the UI's boot contract), never through logs. If the daemon could not
/// be reached or has no token yet, the UI still loads so it can show its own
/// connection state.
pub async fn bootstrap(app: AppHandle) {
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
    if let Err(error) = view.navigate(url) {
        diagnostics::warn(&format!(
            "could not load the UI at the daemon endpoint: {error}"
        ));
    }
    if let Err(error) = window.show() {
        diagnostics::warn(&format!("could not show the main window: {error}"));
    }
    let _ = window.set_focus();
}

/// Ensures something answers on the local daemon port.
///
/// A sidecar that exits before it answers (a daemon that was still shutting
/// down held the data directory) is started again after a short backoff, a
/// bounded number of times ([`SpawnAttempts`]).
async fn ensure_local(app: &AppHandle) -> bool {
    take_over_leftovers(app).await;
    loop {
        if is_healthy(LOCAL_PORT) {
            return true;
        }
        let Some(launch) = launch_local(app).await else {
            return false;
        };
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
                NotStarted::Offline => return false,
            }
        }
        match wait_for_start(app, launch).await {
            Start::Healthy => return true,
            Start::TimedOut => return false,
            Start::Exited => {
                let next = lock(&app.state::<DaemonState>().spawn_attempts).next_at();
                let Some(next) = next else {
                    diagnostics::warn("reind exited before it answered; not starting it again");
                    return false;
                };
                diagnostics::info("reind exited before it answered; starting it again");
                tokio::time::sleep_until(next.into()).await;
            }
        }
    }
}

/// How long the takeover may read `/healthz`: it lists every thread.
const TAKEOVER_HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// How often a busy leftover is asked whether its turns finished.
const TAKEOVER_IDLE_POLL: Duration = Duration::from_secs(15);

/// Once per launch, before the first start: a daemon that runs this
/// install's bundled binary but that this launch did not start is replaced
/// by this app's own, like T3 Code does with a backend an earlier desktop
/// left (ADR-099). Never while turns run: then it waits for them in the
/// background and uses the old daemon meanwhile.
async fn take_over_leftovers(app: &AppHandle) {
    if app
        .state::<DaemonState>()
        .takeover_checked
        .swap(true, Ordering::SeqCst)
    {
        return;
    }
    let handle = app.clone();
    let deferred = tauri::async_runtime::spawn_blocking(move || check_takeover(&handle))
        .await
        .ok()
        .flatten();
    if let Some(silent_polls) = deferred {
        let handle = app.clone();
        tauri::async_runtime::spawn(replace_when_idle(handle, silent_polls));
    }
}

/// Decides about the daemon that holds the port, and replaces it now when
/// that is the decision. `Some(silent polls so far)` when the replacement
/// waits: for running turns, or for a silent leftover to answer.
fn check_takeover(app: &AppHandle) -> Option<u32> {
    if !app.state::<Quitting>().may_spawn_sidecar() {
        return None;
    }
    let health = read_health(LOCAL_PORT, TAKEOVER_HEALTH_TIMEOUT);
    if health.is_none() && !port_held(LOCAL_PORT) {
        // Nothing holds the port: the normal start runs this app's own.
        return None;
    }
    let identity = bundled_identity()?;
    // Found by executable, so a leftover that does not answer still counts.
    let leftovers = match find_leftovers(app, &identity) {
        Ok(leftovers) => leftovers,
        Err(error) => {
            diagnostics::warn(&format!(
                "could not look for a reind left by an earlier launch ({error}); \
                 using the daemon on the local port as it is"
            ));
            return None;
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
            None
        }
        Takeover::Keep => None,
        Takeover::Foreign { version: theirs } => {
            diagnostics::warn(&format!(
                "the daemon on the local port is reind {} from another install, not this \
                 app's {version}; it is left running",
                theirs.as_deref().unwrap_or("of an unknown version")
            ));
            None
        }
        Takeover::Replace => {
            diagnostics::info(&format!(
                "replacing reind {theirs} left by an earlier launch with this app's {version}"
            ));
            stop_leftovers(&identity, &leftovers);
            None
        }
        Takeover::ReplaceWhenIdle {
            active_turns: Some(active_turns),
        } => {
            diagnostics::info(&format!(
                "reind {theirs} left by an earlier launch runs {active_turns} turn(s); it \
                 is replaced with this app's {version} once they finish"
            ));
            Some(0)
        }
        Takeover::ReplaceWhenIdle { active_turns: None } => {
            diagnostics::info(&format!(
                "reind left by an earlier launch holds the local port but does not answer; \
                 it is replaced with this app's {version} if it stays silent"
            ));
            Some(1)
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
                let health = read_health(LOCAL_PORT, TAKEOVER_HEALTH_TIMEOUT);
                let held = health.is_some() || port_held(LOCAL_PORT);
                (health, held)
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

/// Whether anything accepts a connection on a loopback port, answering or
/// not.
fn port_held(port: u16) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&address, HEALTH_TIMEOUT).is_ok()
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
/// `timeout`.
fn read_health(port: u16, timeout: Duration) -> Option<takeover::Health> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    // The answer is a few hundred bytes; cap it anyway.
    let mut response = Vec::new();
    let _ = stream.take(64 * 1024).read_to_end(&mut response);
    takeover::parse_health(&String::from_utf8_lossy(&response))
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
            || spawn_local(&handle),
            |spawned, settle| settle_local(&state, spawned, settle),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Waits for the port to answer, giving up early when our sidecar exits.
async fn wait_for_start(app: &AppHandle, launch: Launch) -> Start {
    if launch == Launch::Failed {
        return Start::Exited;
    }
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if is_healthy(LOCAL_PORT) {
            return Start::Healthy;
        }
        let exited = lock(&app.state::<DaemonState>().sidecar)
            .as_ref()
            .is_some_and(StopTarget::has_exited);
        if exited {
            return Start::Exited;
        }
        if Instant::now() >= deadline {
            return Start::TimedOut;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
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
fn spawn_local(app: &AppHandle) -> Result<Sidecar, String> {
    let shell = app.shell();
    let sidecar = shell
        .sidecar("reind")
        .map_err(|error| format!("the bundled daemon is unavailable: {error}"))?;

    // The control channel for updates another rein asks for (ADR-095): the
    // daemon reads this shell's lines on stdin and writes its own, prefixed,
    // on stdout. A daemon too old to know the variable ignores it.
    let (control_key, control_value) = crate::control::CONTROL_ENV;
    let (receiver, mut child) = match sidecar
        .args(["serve"])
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
                .env(control_key, control_value)
                .set_process_group(true)
                .spawn()
                .or_else(|path_error| {
                    // A 1.x daemon updated in place still runs as `h4rnd`.
                    shell
                        .command(crate::legacy::LEGACY_DAEMON_BINARY)
                        .args(["serve"])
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
                    crate::remote_updates::receive(&app, message);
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
                exited.store(true, Ordering::SeqCst);
                diagnostics::info(&format!("bundled reind exited (code {:?})", payload.code));
                return;
            }
            _ => {}
        }
    }
    exited.store(true, Ordering::SeqCst);
}

/// How long `reind token` may run. It reads a file; a stop waits on it.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads the local access token through `reind token`, caching it for the
/// lifetime of the shell.
///
/// Running `reind token` launches the bundled binary, which on Windows locks
/// `reind.exe` like the sidecar does. So it goes through the spawn gate and
/// never runs once a quit or an update's handoff has begun: then this is the
/// cached token or `None`.
async fn local_token(app: &AppHandle) -> Option<String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<DaemonState>();
        let quitting = handle.state::<Quitting>();
        lifecycle::cached_or_launch(&state.local_token, &state.spawn_gate, &quitting, || {
            run_token(&handle, Instant::now() + TOKEN_TIMEOUT)
        })
    })
    .await
    .ok()
    .flatten()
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

#[cfg(windows)]
async fn wait_for_health(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if is_healthy(port) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Builds `index.html?daemon=<ws_url>&token=<token>` on top of the shell's own
/// origin, so the UI keeps loading from `frontendDist` and keeps its CSP.
fn ui_url(app: &AppHandle, view: &Webview, endpoint: &DaemonEndpoint) -> tauri::Url {
    let mut url = base_url(app, view);
    // Keep the root path: the UI's router treats `/` as the inbox and would
    // render a placeholder for `/index.html`. Both the Tauri asset protocol and
    // Vite serve `index.html` at `/`.
    if url.path().is_empty() {
        url.set_path("/");
    }
    url.set_query(None);
    url.set_fragment(None);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("daemon", &endpoint.ws_url);
        if !endpoint.token.is_empty() {
            query.append_pair("token", &endpoint.token);
        }
    }
    url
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

    #[cfg(windows)]
    #[test]
    fn wsl_websocket_url_uses_the_wsl_port() {
        assert_eq!(ws_url(WSL_PORT), "ws://127.0.0.1:47801/ws");
    }

    #[test]
    fn health_check_rejects_a_closed_port() {
        // Port 9 (discard) is not a daemon; connection refused, not a panic.
        assert!(!is_healthy(9));
    }
}
