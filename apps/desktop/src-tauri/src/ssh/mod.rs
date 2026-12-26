//! Adding a computer over SSH from the desktop app (ADR-142).
//!
//! The person types `user@host` or an SSH alias. The shell signs in with
//! their own `ssh` using keys or a session password, reads the host,
//! installs or keeps a signed reind there, starts it, mints a one-time
//! pairing on it through reind, and opens an SSH local forward to its
//! loopback listener. The view then pairs over that forward, like a direct
//! pairing, and the computer is one more connected computer. The shell owns
//! each forward for the life of the app and dials it again when it drops.
//!
//! Everything the view can call is here; the rules live in the pure modules
//! beside it, which the tests cover with a fake `ssh`.

pub mod args;
pub mod askpass;
pub mod errors;
pub mod flow;
pub mod forward;
pub mod hostkeys;
pub mod ledger;
pub mod probe;
pub mod process;
pub mod runner;
pub mod session;
pub mod store;
pub mod suggest;
pub mod target;
pub mod wake;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::diagnostics;
use askpass::Auth;
use errors::{Failure, FailureKind};
use flow::{Event, ForwardState, Stage};
use forward::Forward;
use probe::{HostReport, InstallPlan, PlanError};
use runner::{HostBinary, Programs, Ssh};
use store::SshComputer;
use target::SshTarget;

/// The event a running add reports each stage on.
pub const PROGRESS_EVENT: &str = "rein://ssh-progress";

/// The event a forward reports its state on.
pub const FORWARD_EVENT: &str = "rein://ssh-forward";

/// The shell's SSH state: the forwards it keeps up, and host keys shown to
/// the person and waiting for their answer.
#[derive(Default)]
pub struct SshState {
    /// None until the normal session asks for them (`ssh_forwards_run`).
    forwards: Mutex<session::Forwards>,
    pending_keys: Mutex<HashMap<String, (String, Vec<String>)>>,
    /// One add (or pair again) at a time; a second is refused, not queued.
    busy: Mutex<bool>,
    /// Serialises reads and writes of the store file.
    store_lock: Mutex<()>,
    /// Whether the sleep watcher (`wake`) runs; it starts with the first
    /// forwards and runs for the life of the app.
    wake_watch: std::sync::atomic::AtomicBool,
}

impl SshState {
    /// Stops every forward: the app entered demo mode.
    pub fn stop_all(&self) {
        let forwards = lock(&self.forwards).take_all();
        for forward in forwards {
            forward.stop();
        }
    }

    /// Stops every forward and starts none from now on: the app is quitting
    /// or installing an update. Returns how many were running.
    pub fn close_all(&self) -> usize {
        let forwards = lock(&self.forwards).close();
        let count = forwards.len();
        for forward in forwards {
            forward.stop();
        }
        count
    }

    /// Lets forwards start again after [`SshState::close_all`] (an update
    /// install that did not start). Returns the generation to pass to
    /// [`restore_forwards`].
    pub fn reopen(&self) -> u64 {
        lock(&self.forwards).reopen()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// The folder the shell keeps its SSH files in.
fn config_dir(app: &AppHandle) -> Result<PathBuf, Failure> {
    app.path()
        .app_config_dir()
        .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))
}

fn ssh_for(app: &AppHandle) -> Result<Ssh, Failure> {
    let config = config_dir(app)?;
    let cache = app
        .path()
        .app_cache_dir()
        .unwrap_or_else(|_| config.join("cache"));
    let reind = crate::leftovers::bundled_sidecar_path()
        .filter(|path| path.metadata().is_ok_and(|meta| meta.len() > 0))
        .unwrap_or_else(|| PathBuf::from("reind"));
    Ok(Ssh {
        auth: Auth::default(),
        programs: Programs {
            ssh: PathBuf::from("ssh"),
            keygen: PathBuf::from("ssh-keygen"),
            reind,
        },
        rein_known_hosts: config.join("ssh_known_hosts"),
        scratch: cache.join("ssh"),
    })
}

fn load_store(app: &AppHandle) -> Vec<SshComputer> {
    match config_dir(app) {
        Ok(dir) => store::load(&store::store_path(&dir)),
        Err(_) => Vec::new(),
    }
}

/// Reads, changes and writes the store under its lock.
fn edit_store<R>(
    app: &AppHandle,
    change: impl FnOnce(&mut Vec<SshComputer>) -> R,
) -> Result<R, Failure> {
    let state = app.state::<SshState>();
    let _guard = lock(&state.store_lock);
    let path = store::store_path(&config_dir(app)?);
    let mut computers = store::load(&path);
    let result = change(&mut computers);
    store::save(&path, &computers)
        .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
    Ok(result)
}

/// A computer added over SSH, as the view lists it.
#[derive(Clone, Debug, Serialize)]
pub struct ComputerView {
    /// rein's id for it.
    pub id: String,
    /// The destination as typed.
    pub target: String,
    /// The name to show until its daemon says its own.
    pub label: String,
    /// The daemon's Noise key, hex.
    pub daemon_key: String,
    /// The loopback port the app dials.
    pub port: u16,
    /// The forward's state.
    pub forward: ForwardState,
}

fn view(computer: &SshComputer, status: Option<(ForwardState, u16)>) -> ComputerView {
    let (forward, port) = status.unwrap_or((ForwardState::Connecting, computer.local_port));
    ComputerView {
        id: computer.id.clone(),
        target: computer.target.clone(),
        label: computer.label.clone(),
        daemon_key: computer.daemon_key.clone(),
        port,
        forward,
    }
}

#[derive(Clone, Serialize)]
struct ForwardChange {
    id: String,
    port: u16,
    forward: ForwardState,
}

/// A forward for `computer`, kept up from now on. Its port moving (the kept
/// one was taken) is written back, and every change goes to the view.
fn new_forward(app: &AppHandle, computer: &SshComputer, auth: Auth) -> Option<Forward> {
    let Ok(target) = SshTarget::parse(&computer.target) else {
        diagnostics::warn("ignoring an SSH computer whose stored address is not valid");
        return None;
    };
    let mut ssh = match ssh_for(app) {
        Ok(ssh) => ssh,
        Err(failure) => {
            diagnostics::warn(&format!(
                "could not set up SSH forwards: {}",
                failure.detail
            ));
            return None;
        }
    };
    ssh.auth = auth.clone();
    let remote_host = computer.remote_host.clone();
    let remote_port = computer.remote_port;
    let command_for: forward::CommandFor = Box::new(move |port| {
        ssh.forward_command(&target, port, &remote_host, remote_port)
            .map_err(|failure| failure.kind)
    });
    let id = computer.id.clone();
    let kept_port = Arc::new(Mutex::new(computer.local_port));
    let handle = app.clone();
    let listener: forward::Listener = Arc::new(move |state, port| {
        let moved = {
            let mut kept = lock(&kept_port);
            let moved = *kept != port;
            *kept = port;
            moved
        };
        if moved {
            let id = id.clone();
            let _ = edit_store(&handle, |computers| {
                if let Some(computer) = computers.iter_mut().find(|computer| computer.id == id) {
                    computer.local_port = port;
                }
            });
        }
        let _ = handle.emit(
            FORWARD_EVENT,
            ForwardChange {
                id: id.clone(),
                port,
                forward: state,
            },
        );
    });
    Some(Forward::start(
        computer.local_port,
        auth,
        command_for,
        listener,
    ))
}

/// Starts keeping `computer`'s forward up, replacing one it had. Started
/// under the registry's lock, so quitting or an update install either stops
/// it or comes first, and then nothing starts.
fn start_forward(app: &AppHandle, computer: &SshComputer, auth: Auth) {
    let state = app.state::<SshState>();
    let started =
        lock(&state.forwards).start_one(&computer.id, || new_forward(app, computer, auth));
    match started {
        session::StartOne::Started(Some(previous)) => previous.stop(),
        session::StartOne::Started(None) | session::StartOne::Failed => {}
        session::StartOne::Closed => {
            diagnostics::info("not starting an SSH forward: the app is quitting or updating");
        }
    }
}

/// Starts the forwards again after an update install that did not start,
/// unless the app has since quit or stopped them again (`generation` is the
/// one [`SshState::reopen`] gave).
pub async fn restore_forwards(app: AppHandle, generation: u64) -> Result<(), Failure> {
    blocking(move || {
        let computers = load_store(&app);
        let state = app.state::<SshState>();
        let started = lock(&state.forwards).run_in(generation, &computers, |computer| {
            new_forward(&app, computer, Auth::default())
        });
        if started > 0 {
            diagnostics::info(&format!("started {started} SSH forward(s) again"));
        }
        Ok(())
    })
    .await
}

/// The normal desktop session asks for the forwards of every computer added
/// over SSH, once the view knows it is not the demo. Nothing starts them
/// before (ADR-142); asking again keeps the ones running.
#[tauri::command]
pub async fn ssh_forwards_run(app: AppHandle) -> Result<(), Failure> {
    blocking(move || {
        let computers = load_store(&app);
        let state = app.state::<SshState>();
        let started = lock(&state.forwards).run(&computers, |computer| {
            new_forward(&app, computer, Auth::default())
        });
        if started > 0 {
            diagnostics::info(&format!("started {started} SSH forward(s)"));
        }
        watch_for_sleep(&app);
        Ok(())
    })
    .await
}

/// Starts the sleep watcher once: after the computer wakes, every forward
/// that is up checks it still reaches its daemon, and is replaced if not
/// (`forward`), whether or not the view asks.
fn watch_for_sleep(app: &AppHandle) {
    let state = app.state::<SshState>();
    if state
        .wake_watch
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let handle = app.clone();
    let started = wake::spawn(move || {
        let state = handle.state::<SshState>();
        let checked = lock(&state.forwards).wake();
        if checked > 0 {
            diagnostics::info(&format!(
                "this computer woke from sleep: checking {checked} SSH forward(s)"
            ));
        }
    });
    if started.is_err() {
        state
            .wake_watch
            .store(false, std::sync::atomic::Ordering::SeqCst);
        diagnostics::warn("could not watch for sleep; SSH forwards are checked when they drop");
    }
}

/// Demo mode or the dev mock: every forward stops, so no `ssh` runs to the
/// person's hosts behind it (ADR-142).
#[tauri::command]
pub async fn ssh_forwards_stop(app: AppHandle) -> Result<(), Failure> {
    blocking(move || {
        app.state::<SshState>().stop_all();
        Ok(())
    })
    .await
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?
}

fn parse_target(raw: &str) -> Result<SshTarget, Failure> {
    SshTarget::parse(raw)
        .map_err(|error| Failure::new(FailureKind::InvalidTarget, error.to_string()))
}

/// What a check found.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckResult {
    /// Signed in and read the host.
    Ready {
        /// What the host has.
        report: HostReport,
    },
    /// The host's key is new: the person confirms it before anything runs.
    HostKey {
        /// Passed back to `ssh_trust_host_key`.
        token: String,
        /// `host` or `host:port`.
        host: String,
        /// The key's fingerprints.
        fingerprints: Vec<hostkeys::Fingerprint>,
    },
}

/// Checks SSH, the host's OS and its harness CLIs (Test connection).
#[tauri::command]
pub async fn ssh_check(
    app: AppHandle,
    target: String,
    password: Option<String>,
) -> Result<CheckResult, Failure> {
    let target = parse_target(&target)?;
    let ssh = ssh_for(&app)?;
    ssh.auth.set(password)?;
    let state_app = app.clone();
    blocking(move || match ssh.probe(&target) {
        Ok(report) => Ok(CheckResult::Ready { report }),
        Err(failure) if failure.kind == FailureKind::HostKeyUnknown => {
            let key = ssh.scan_host_key(&target)?;
            let token = store::new_id();
            lock(&state_app.state::<SshState>().pending_keys).insert(
                token.clone(),
                (target.as_str().to_owned(), key.lines.clone()),
            );
            Ok(CheckResult::HostKey {
                token,
                host: key.host,
                fingerprints: key.fingerprints,
            })
        }
        Err(failure) => Err(failure),
    })
    .await
}

/// Trusts the host key the person was shown under `token`.
#[tauri::command]
pub async fn ssh_trust_host_key(app: AppHandle, token: String) -> Result<(), Failure> {
    let pending = lock(&app.state::<SshState>().pending_keys).remove(&token);
    let Some((target, lines)) = pending else {
        return Err(Failure::new(
            FailureKind::NotFound,
            "that host key is no longer waiting",
        ));
    };
    let ssh = ssh_for(&app)?;
    blocking(move || {
        ssh.trust(&lines)
            .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
        diagnostics::info(&format!("trusted a new SSH host key for {target}"));
        Ok(())
    })
    .await
}

/// What an add gives the view.
#[derive(Clone, Debug, Serialize)]
pub struct Added {
    /// The new computer.
    pub computer: ComputerView,
    /// The pairing link, with its one-time secret, for the first handshake.
    pub pairing: String,
    /// The host's harness check, for the summary.
    pub report: HostReport,
}

/// One add's progress.
#[derive(Clone, Serialize)]
struct Progress {
    target: String,
    stage: Stage,
}

/// Reports stages in order; a step out of order is logged, never shown.
struct Steps {
    app: AppHandle,
    target: String,
    stage: Stage,
}

impl Steps {
    fn new(app: &AppHandle, target: &SshTarget) -> Self {
        let steps = Self {
            app: app.clone(),
            target: target.as_str().to_owned(),
            stage: Stage::Checking,
        };
        steps.emit();
        steps
    }

    fn emit(&self) {
        let _ = self.app.emit(
            PROGRESS_EVENT,
            Progress {
                target: self.target.clone(),
                stage: self.stage,
            },
        );
    }

    fn step(&mut self, event: Event) {
        match flow::advance(self.stage, event) {
            Ok(next) => {
                self.stage = next;
                self.emit();
            }
            Err(out_of_order) => {
                diagnostics::warn(&format!("SSH add step out of order: {out_of_order:?}"))
            }
        }
    }

    fn fail(&mut self, failure: Failure) -> Failure {
        self.step(Event::Failed(failure.kind));
        failure
    }
}

/// Releases the one-add-at-a-time flag however the add ends.
struct Busy<'a>(&'a Mutex<bool>);

impl<'a> Busy<'a> {
    fn take(flag: &'a Mutex<bool>) -> Option<Self> {
        let mut busy = lock(flag);
        if *busy {
            return None;
        }
        *busy = true;
        Some(Self(flag))
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        *lock(self.0) = false;
    }
}

/// Ensures reind runs on the host (starting it, or restarting an older one
/// onto a binary just installed) and mints a pairing there.
fn start_and_mint(
    ssh: &Ssh,
    target: &SshTarget,
    binary: &HostBinary,
    steps: &mut Steps,
) -> Result<runner::Offer, Failure> {
    let offer = ssh.start_and_mint(target, binary)?;
    steps.step(Event::Started);
    steps.step(Event::Minted);
    Ok(offer)
}

/// Words a plan that cannot go ahead.
fn plan_failure(error: PlanError, offline: Option<&Failure>) -> Failure {
    match error {
        PlanError::ReleaseTooOld(version) => Failure::new(
            FailureKind::ReleaseUnavailable,
            format!(
                "the newest release ({version}) predates adding a computer over SSH ({})",
                probe::MIN_SSH_REIND
            ),
        ),
        PlanError::ReindTooOld(version) => Failure::new(
            FailureKind::ReindTooOld,
            format!(
                "reind {version} is on that computer; adding it over SSH needs {} or newer{}",
                probe::MIN_SSH_REIND,
                offline
                    .map(|failure| format!(
                        ", and no release could be read here: {}",
                        failure.detail
                    ))
                    .unwrap_or_default()
            ),
        ),
        PlanError::NoReind => offline.cloned().unwrap_or_else(|| {
            Failure::new(FailureKind::ReleaseUnavailable, "no release could be read")
        }),
    }
}

/// Waits for `id`'s forward to reach the daemon.
fn wait_for_forward(app: &AppHandle, id: &str) -> Result<u16, Failure> {
    let deadline =
        std::time::Instant::now() + forward::DIAL_TIMEOUT + std::time::Duration::from_secs(5);
    loop {
        let status = lock(&app.state::<SshState>().forwards)
            .get(id)
            .map(Forward::status);
        match status {
            Some((ForwardState::Up, port)) => return Ok(port),
            Some((ForwardState::Waiting { reason, .. }, _)) => {
                return Err(Failure::new(
                    reason,
                    "the forward to the computer's daemon did not stay up",
                ));
            }
            None => {
                return Err(Failure::new(
                    FailureKind::ForwardFailed,
                    "the forward stopped",
                ));
            }
            _ => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err(Failure::new(
                FailureKind::ForwardFailed,
                "the forward did not reach the computer's daemon in time",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// The add itself, on a blocking thread.
fn add_blocking(
    app: &AppHandle,
    ssh: &Ssh,
    target: &SshTarget,
    steps: &mut Steps,
) -> Result<Added, Failure> {
    let report = ssh.probe(target)?;
    let release_target = report.target.clone().ok_or_else(|| {
        Failure::new(
            FailureKind::Unsupported,
            format!("{} {}", report.os, report.arch),
        )
    })?;
    let latest = ssh.latest_release(&release_target);
    let plan = match &latest {
        Ok(latest) => {
            probe::plan_install(&report, latest).map_err(|error| plan_failure(error, None))?
        }
        // Offline here, or a build that reads no releases: keep a reind the
        // host already has that pairs over SSH, else say why nothing can be
        // used.
        Err(failure) => {
            probe::plan_offline(&report).map_err(|error| plan_failure(error, Some(failure)))?
        }
    };
    let binary = match plan {
        InstallPlan::Reuse(existing) => {
            steps.step(Event::Checked { reuse: true });
            existing
                .path
                .map(HostBinary::At)
                .unwrap_or(HostBinary::Ours)
        }
        InstallPlan::Install => {
            steps.step(Event::Checked { reuse: false });
            let version = latest.clone()?;
            let (bytes, sha256) = ssh.fetch_release(&release_target, &version)?;
            steps.step(Event::Fetched);
            let staged = ssh.upload(target, bytes, &sha256)?;
            steps.step(Event::Uploaded);
            // Moved into place by reind on the host, in the same step that
            // checks the daemon it would replace is idle (`start_and_mint`).
            staged
        }
    };
    let offer = start_and_mint(ssh, target, &binary, steps)?;

    let computer = SshComputer {
        id: store::new_id(),
        target: target.as_str().to_owned(),
        label: offer
            .label
            .clone()
            .unwrap_or_else(|| target.host().to_owned()),
        remote_host: offer.host.clone(),
        remote_port: offer.port,
        local_port: runner::free_port(None).unwrap_or(0),
        daemon_key: offer.daemon_key.clone(),
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or_default(),
        binary: match &binary {
            HostBinary::Ours | HostBinary::Staged(_) => None,
            HostBinary::At(path) => Some(path.clone()),
        },
    };
    edit_store(app, |computers| computers.push(computer.clone()))?;
    start_forward(app, &computer, ssh.auth.clone());
    let port = match wait_for_forward(app, &computer.id) {
        Ok(port) => port,
        Err(failure) => {
            // Nothing half-added stays behind.
            if let Err(error) = remove_blocking(app, &computer.id) {
                diagnostics::warn(&format!(
                    "could not forget a half-added SSH computer: {}",
                    error.detail
                ));
            }
            return Err(failure);
        }
    };
    steps.step(Event::Forwarded);
    Ok(Added {
        computer: view(&computer, Some((ForwardState::Up, port))),
        pairing: offer.uri,
        report,
    })
}

/// Adds a computer over SSH. Progress goes out on [`PROGRESS_EVENT`].
#[tauri::command]
pub async fn ssh_add(
    app: AppHandle,
    target: String,
    password: Option<String>,
) -> Result<Added, Failure> {
    let target = parse_target(&target)?;
    if load_store(&app)
        .iter()
        .any(|computer| computer.target == target.as_str())
    {
        return Err(Failure::new(FailureKind::AlreadyAdded, target.as_str()));
    }
    let ssh = ssh_for(&app)?;
    ssh.auth.set(password)?;
    blocking(move || {
        let state = app.state::<SshState>();
        let Some(_busy) = Busy::take(&state.busy) else {
            return Err(Failure::new(
                FailureKind::Other,
                "another computer is being added",
            ));
        };
        let mut steps = Steps::new(&app, &target);
        let result = add_blocking(&app, &ssh, &target, &mut steps);
        match result {
            Ok(added) => {
                diagnostics::info(&format!(
                    "added a computer over SSH ({})",
                    added.computer.label
                ));
                Ok(added)
            }
            Err(failure) => {
                diagnostics::warn(&format!(
                    "adding a computer over SSH failed: {:?}",
                    failure.kind
                ));
                Err(steps.fail(failure))
            }
        }
    })
    .await
}

/// Mints a new pairing for a computer already added (its first pairing did
/// not finish, or it was revoked on the host). Returns the link.
#[tauri::command]
pub async fn ssh_pair_again(
    app: AppHandle,
    id: String,
    password: Option<String>,
) -> Result<String, Failure> {
    let computer = load_store(&app)
        .into_iter()
        .find(|computer| computer.id == id)
        .ok_or_else(|| Failure::new(FailureKind::NotFound, id.clone()))?;
    let target = parse_target(&computer.target)?;
    let mut ssh = ssh_for(&app)?;
    if let Some(forward) = lock(&app.state::<SshState>().forwards).get(&id) {
        ssh.auth = forward.auth();
    }
    blocking(move || {
        let state = app.state::<SshState>();
        let Some(_busy) = Busy::take(&state.busy) else {
            return Err(Failure::new(
                FailureKind::Other,
                "another computer is being added",
            ));
        };
        let signing_in = password.is_some();
        if signing_in {
            ssh.auth.set(password)?;
        }
        let binary = computer
            .binary
            .clone()
            .map(HostBinary::At)
            .unwrap_or(HostBinary::Ours);
        let mut steps = Steps {
            app: app.clone(),
            target: target.as_str().to_owned(),
            stage: Stage::Starting,
        };
        let offer = start_and_mint(&ssh, &target, &binary, &mut steps)?;
        // Only the daemon this computer was added with (ADR-142).
        let paired = store::paired_again(&computer, &offer.daemon_key, &offer.host, offer.port)?;
        let moved = offer.port != computer.remote_port || offer.host != computer.remote_host;
        edit_store(&app, |computers| {
            if let Some(stored) = computers.iter_mut().find(|stored| stored.id == computer.id) {
                stored.remote_host = paired.remote_host.clone();
                stored.remote_port = paired.remote_port;
            }
        })?;
        if moved
            && let Some(updated) = load_store(&app)
                .into_iter()
                .find(|stored| stored.id == computer.id)
        {
            start_forward(&app, &updated, ssh.auth);
        } else if signing_in && let Some(forward) = lock(&state.forwards).get(&id) {
            // The tunnel may have gone down and paused for sign-in during pairing.
            forward.reconnect();
        }
        Ok(offer.uri)
    })
    .await
}

/// Hosts the person's SSH config names and this app has not added, for the
/// form to suggest (ADR-271). Only reads files: nothing is run or dialled.
#[tauri::command]
pub async fn ssh_suggestions(app: AppHandle) -> Result<Vec<String>, Failure> {
    blocking(move || {
        let added: Vec<String> = load_store(&app)
            .into_iter()
            .map(|computer| computer.target)
            .collect();
        Ok(dirs::home_dir()
            .map(|home| suggest::hosts(&home, &added))
            .unwrap_or_default())
    })
    .await
}

/// Every computer added over SSH, with its forward's state.
#[tauri::command]
pub fn ssh_computers(app: AppHandle) -> Vec<ComputerView> {
    let state = app.state::<SshState>();
    let forwards = lock(&state.forwards);
    load_store(&app)
        .iter()
        .map(|computer| view(computer, forwards.get(&computer.id).map(Forward::status)))
        .collect()
}

/// Dials a computer's forward again now (the view woke, or the person asked).
#[tauri::command]
pub fn ssh_reconnect(app: AppHandle, id: String, password: Option<String>) -> Result<(), Failure> {
    let state = app.state::<SshState>();
    let forwards = lock(&state.forwards);
    let forward = forwards
        .get(&id)
        .ok_or_else(|| Failure::new(FailureKind::NotFound, id.clone()))?;
    if password.is_some() {
        forward.auth().set(password)?;
    }
    forward.reconnect();
    Ok(())
}

// ---------------------------------------------------------------------------
// The keys each computer may trust (ADR-142)
// ---------------------------------------------------------------------------

/// The ledger, and the computer `id` names in it.
fn ledger_for(app: &AppHandle, id: &str) -> Result<(PathBuf, SshComputer), Failure> {
    if !store::valid_id(id) {
        return Err(Failure::new(FailureKind::NotFound, id));
    }
    let dir = config_dir(app)?;
    let computer = load_store(app)
        .into_iter()
        .find(|computer| computer.id == id)
        .ok_or_else(|| Failure::new(FailureKind::NotFound, id))?;
    Ok((ledger::ledger_path(&dir), computer))
}

fn unreadable(error: std::io::Error) -> Failure {
    Failure::new(FailureKind::KeysUnreadable, error.to_string())
}

fn checked_key(key: &str) -> Result<(), Failure> {
    if ledger::valid_key(key) {
        Ok(())
    } else {
        Err(Failure::new(FailureKind::Other, "not a public key"))
    }
}

/// Every key computer `id` may still trust: the ones paired by any attempt
/// at adding it (its destination and daemon key, not this id), until it
/// confirmed each revoke. A ledger that cannot be read fails; it never reads
/// as none.
#[tauri::command]
pub async fn ssh_keys(app: AppHandle, id: String) -> Result<Vec<String>, Failure> {
    blocking(move || {
        let state = app.state::<SshState>();
        let _guard = lock(&state.store_lock);
        let (path, computer) = ledger_for(&app, &id)?;
        ledger::keys(
            &path,
            ledger::Computer {
                target: &computer.target,
                daemon_key: &computer.daemon_key,
            },
        )
        .map_err(unreadable)
    })
    .await
}

/// Writes `key` (hex) for computer `id`, durably, before the app pairs with
/// it. The app does not use the key until this returned.
#[tauri::command]
pub async fn ssh_key_record(app: AppHandle, id: String, key: String) -> Result<(), Failure> {
    checked_key(&key)?;
    blocking(move || {
        let state = app.state::<SshState>();
        let _guard = lock(&state.store_lock);
        let (path, computer) = ledger_for(&app, &id)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or_default();
        ledger::record(
            &path,
            ledger::Computer {
                target: &computer.target,
                daemon_key: &computer.daemon_key,
            },
            &key,
            now,
        )
        .map_err(unreadable)
    })
    .await
}

/// Drops `key` for computer `id`: the computer answered its revoke.
#[tauri::command]
pub async fn ssh_key_revoked(app: AppHandle, id: String, key: String) -> Result<(), Failure> {
    checked_key(&key)?;
    blocking(move || {
        let state = app.state::<SshState>();
        let _guard = lock(&state.store_lock);
        let (path, computer) = ledger_for(&app, &id)?;
        ledger::confirm_revoked(
            &path,
            ledger::Computer {
                target: &computer.target,
                daemon_key: &computer.daemon_key,
            },
            &key,
        )
        .map_err(unreadable)
    })
    .await
}

/// Forgets `id` in the store first, then stops its forward (and cancels it in
/// the person's master when it ran through one). A store that cannot be
/// written keeps the computer and its forward, and the error goes back, so
/// Remove can be tried again rather than the computer coming back at the
/// next start.
fn remove_blocking(app: &AppHandle, id: &str) -> Result<(), Failure> {
    {
        let state = app.state::<SshState>();
        let _guard = lock(&state.store_lock);
        store::forget(&store::store_path(&config_dir(app)?), id)
            .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
    }
    let forward = lock(&app.state::<SshState>().forwards).remove(id);
    if let Some(forward) = forward {
        forward.stop();
    }
    Ok(())
}

/// Forgets a computer added over SSH and stops its forward. The view revokes
/// this device on the computer first, over the forward, while it still can.
#[tauri::command]
pub async fn ssh_remove(app: AppHandle, id: String) -> Result<(), Failure> {
    if !store::valid_id(&id) {
        return Err(Failure::new(FailureKind::NotFound, id));
    }
    blocking(move || {
        remove_blocking(&app, &id)?;
        diagnostics::info("removed a computer added over SSH");
        Ok(())
    })
    .await
}
