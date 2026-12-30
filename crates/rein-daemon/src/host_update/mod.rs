//! Updating this machine from another rein (ADR-095).
//!
//! A client with the admin scope asks in two steps, as T3 Code's remote
//! updates do. `PrepareHostUpdate` checks and downloads; it ends ready to
//! install, up to date or failed. `CommitHostUpdate`, within
//! [`PREPARED_TTL`] of a ready preparation, installs it and the daemon goes
//! away; the client proves the update by reconnecting to the new version.
//!
//! Two backends do the work:
//!
//! - [`standalone::StandaloneBackend`]: a standalone `reind` downloads and
//!   verifies the signed release like `reind update`, then replaces its
//!   binary and exits with [`crate::service::RESTART_EXIT_CODE`] so its
//!   service starts the new one, or, when nothing would start it again,
//!   restarts itself in place ([`in_place`], ADR-161);
//! - [`desktop::DesktopChannel`]: the bundled daemon of a desktop app forwards
//!   the request over its stdin/stdout to the app that started it, which runs
//!   its own updater (ADR-043) and stops this daemon to install.
//!
//! This module owns what both share: one update at a time, the preparation's
//! lifetime, the refusals, every bound on waiting, and the progress frames.

pub mod availability;
pub mod desktop;
pub mod in_place;
pub mod standalone;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use rein_managed_policy::ManagedPolicy;
use rein_protocol::{
    HostUpdateEvent, HostUpdateFailure, HostUpdateStage, SelfUpdate, SelfUpdateBlock,
    SelfUpdateMethod,
};
use tokio::sync::{Notify, broadcast};
use tokio::task::AbortHandle;
use tokio::time::Instant;

/// How long a preparation may take, download included.
pub const PREPARE_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// How long a ready preparation can be committed.
pub const PREPARED_TTL: Duration = Duration::from_secs(5 * 60);

/// How long a commit may wait before the install starts changing anything.
pub const COMMIT_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// What a backend reports while it works; each call becomes one frame.
pub type Progress = Arc<dyn Fn(HostUpdateStage) + Send + Sync>;

/// Told the newest release this machine would install whenever that changes
/// (ADR-138): `None` when there is none any more.
pub type AvailableListener = Arc<dyn Fn(Option<String>) + Send + Sync>;

/// A failure with the underlying error, for the frame's `detail`.
pub type Failure = (HostUpdateFailure, Option<String>);

/// How this machine updates right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capability {
    /// The method.
    pub method: SelfUpdateMethod,
    /// Why not, when the method is `none`.
    pub blocked: Option<SelfUpdateBlock>,
    /// A version whose install did not take here.
    pub not_applied_version: Option<String>,
}

impl Capability {
    /// No remote updates, for `reason`.
    pub fn blocked(reason: SelfUpdateBlock) -> Self {
        Self {
            method: SelfUpdateMethod::None,
            blocked: Some(reason),
            not_applied_version: None,
        }
    }
}

/// The side that checks, downloads and installs.
#[async_trait]
pub trait Backend: Send + Sync {
    /// How this machine updates now (a desktop app can attach or go away).
    fn capability(&self) -> Capability;

    /// The newest release this machine's update would install, when it is
    /// newer than the running version, as last read from its feed (ADR-138).
    /// Never waits for the feed; may start a check in the background.
    fn available_version(&self) -> Option<String> {
        None
    }

    /// Asks the backend to tell `listener` each change of
    /// [`Self::available_version`], so connected clients hear of a release
    /// found after their `Hello`. A backend that never learns of one later
    /// ignores it.
    fn watch_available(&self, _listener: AvailableListener) {}

    /// Checks and downloads. Returns the terminal stage: ready to install, up
    /// to date or failed. `progress` gets the stages before it.
    async fn prepare(&self, request_id: &str, progress: Progress) -> HostUpdateStage;

    /// Installs what `prepare` made ready under `request_id`. `Ok` means the
    /// install has started and this process is about to stop.
    ///
    /// The backend bounds its own waits ([`COMMIT_TIMEOUT`]), but only until
    /// it starts changing the installation: from then on it runs to success
    /// or failure, so the service never gives up on a half-done install.
    async fn commit(&self, request_id: &str, progress: Progress) -> Result<String, Failure>;

    /// Drops a preparation, or stops one under way.
    async fn cancel(&self, request_id: &str);
}

/// Counts the turns a restart would stop.
#[async_trait]
pub trait ActiveTurns: Send + Sync {
    /// Turns running now.
    async fn active_turns(&self) -> usize;

    /// Whether turns running at a restart continue after it (ADR-117), so a
    /// restart pauses them rather than stopping them.
    async fn continue_after_restart(&self) -> bool {
        false
    }

    /// Harness installs and updates running or waiting on this machine
    /// (ADR-138). A restart kills an install's whole process tree mid-write,
    /// which can leave a global package half-written, so they always count,
    /// even where turns continue after a restart.
    async fn running_installs(&self) -> usize {
        0
    }

    /// Terminals whose shell or command still runs (ADR-258). A restart ends
    /// them all, and nothing brings one back.
    fn open_terminals(&self) -> usize {
        0
    }

    /// Closes this machine to new installs and updates for a restart, in
    /// the same step as their count (ADR-161): `Err` with the count when
    /// some run or wait and `force` (the person agreed) is false.
    fn close_installs(&self, _force: bool) -> Result<(), usize> {
        Ok(())
    }

    /// Opens it again after a restart that did not happen.
    fn reopen_installs(&self) {}
}

/// The work a restart of this machine would stop: the turns, the harness
/// installs and updates (ADR-138, ADR-161), and the terminals (ADR-099).
pub struct RestartWork {
    /// The running turns, and whether they continue after a restart.
    pub turns: Arc<dyn ActiveTurns>,
    /// The harness installs and updates running or waiting.
    pub installs: Arc<crate::harness_versions::MachineInstalls>,
    /// How many terminals still run something.
    pub terminals: Arc<dyn Fn() -> usize + Send + Sync>,
}

#[async_trait]
impl ActiveTurns for RestartWork {
    async fn active_turns(&self) -> usize {
        self.turns.active_turns().await
    }

    async fn continue_after_restart(&self) -> bool {
        self.turns.continue_after_restart().await
    }

    async fn running_installs(&self) -> usize {
        self.installs.in_flight()
    }

    fn open_terminals(&self) -> usize {
        (self.terminals)()
    }

    fn close_installs(&self, force: bool) -> Result<(), usize> {
        self.installs.close_for_restart(force)
    }

    fn reopen_installs(&self) {
        self.installs.reopen();
    }
}

#[async_trait]
impl ActiveTurns for crate::threads::ThreadManager {
    async fn active_turns(&self) -> usize {
        self.active_turn_count().await
    }

    async fn continue_after_restart(&self) -> bool {
        self.thread_lifecycle_settings()
            .await
            .continue_after_restart
    }
}

/// Asks `serve` to stop and exit with the restart code, or to restart in
/// place on the binary it names (ADR-161).
///
/// It also keeps whether this process was told to stop, for good: a stop
/// wins over a restart in place whenever it arrives. The stop, publishing a
/// restart in place and the handover note are taken under one lock, so a
/// commit that finishes after a stop never hands over, and a stop after the
/// handover is published always leaves the watcher a stop note.
#[derive(Default)]
pub struct RestartSignal {
    requested: AtomicBool,
    stopping: AtomicBool,
    in_place: Mutex<Option<in_place::Handoff>>,
    notify: Notify,
}

/// Whether [`RestartSignal::hand_over`] wrote the handover note.
#[derive(Debug)]
pub enum HandedOver {
    /// The `exec` note is written: `exec` now.
    Written,
    /// A stop came first: the stop note stands, exit.
    Stopped,
    /// The note could not be written.
    Failed(std::io::Error),
}

impl RestartSignal {
    fn handoff_slot(&self) -> MutexGuard<'_, Option<in_place::Handoff>> {
        self.in_place
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Asks for the restart. The permit is kept, so a `wait` that starts
    /// later still returns.
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// Asks for a restart in place on the binary `handoff` names
    /// ([`in_place::restart`]). `Err` gives it back when this process was
    /// already told to stop: nothing is asked, and the caller undoes the
    /// install.
    pub fn request_in_place(
        &self,
        handoff: in_place::Handoff,
    ) -> Result<(), Box<in_place::Handoff>> {
        let mut slot = self.handoff_slot();
        if self.stopping() {
            return Err(Box::new(handoff));
        }
        *slot = Some(handoff);
        drop(slot);
        self.request();
        Ok(())
    }

    /// The restart in place asked for, if one was.
    pub fn in_place(&self) -> Option<in_place::Handoff> {
        self.handoff_slot().clone()
    }

    /// This process was told to stop (a stop signal): it stays stopping. A
    /// restart in place already asked for leaves its watcher the stop note
    /// ([`in_place::stand_down`]), even after the `exec` note.
    pub fn stop(&self) {
        let slot = self.handoff_slot();
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(handoff) = slot.as_ref() {
            in_place::stand_down(handoff);
        }
    }

    /// Whether this process was told to stop.
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Writes the `exec` handover note with `write`, unless a stop came
    /// first; a stop after it overwrites it ([`Self::stop`]).
    pub fn hand_over(&self, write: impl FnOnce() -> std::io::Result<()>) -> HandedOver {
        let _slot = self.handoff_slot();
        if self.stopping() {
            return HandedOver::Stopped;
        }
        match write() {
            Ok(()) => HandedOver::Written,
            Err(error) => HandedOver::Failed(error),
        }
    }

    /// Whether a restart was asked for.
    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Returns once a restart is asked for.
    pub async fn wait(&self) {
        if self.requested() {
            return;
        }
        self.notify.notified().await;
    }
}

/// Where the one update of this machine is.
enum Flight {
    Idle,
    Preparing {
        request_id: String,
        generation: u64,
        task: Option<AbortHandle>,
    },
    Prepared {
        request_id: String,
        target_version: String,
        expires: Instant,
    },
    Committing {
        request_id: String,
    },
}

struct Inner {
    flight: Flight,
    generation: u64,
}

/// One machine's remote updates.
pub struct HostUpdateService {
    backend: Arc<dyn Backend>,
    turns: Arc<dyn ActiveTurns>,
    events: broadcast::Sender<HostUpdateEvent>,
    /// Each change of the newest release this machine would install.
    available: broadcast::Sender<Option<String>>,
    inner: Mutex<Inner>,
    restart: Arc<RestartSignal>,
}

impl HostUpdateService {
    /// A service over `backend`.
    pub fn new(
        backend: Arc<dyn Backend>,
        turns: Arc<dyn ActiveTurns>,
        restart: Arc<RestartSignal>,
    ) -> Arc<Self> {
        let (events, _) = broadcast::channel(64);
        let (available, _) = broadcast::channel(8);
        let sender = available.clone();
        backend.watch_available(Arc::new(move |version| {
            let _ = sender.send(version);
        }));
        Arc::new(Self {
            backend,
            turns,
            events,
            available,
            inner: Mutex::new(Inner {
                flight: Flight::Idle,
                generation: 0,
            }),
            restart,
        })
    }

    /// The service this process runs: the desktop app's channel when the app
    /// started it with one, otherwise the standalone updater. Both are held
    /// to the administrator's `policy`.
    pub async fn production(
        data_dir: &std::path::Path,
        policy: &Arc<ManagedPolicy>,
        turns: Arc<dyn ActiveTurns>,
    ) -> Arc<Self> {
        let restart = Arc::new(RestartSignal::default());
        let launch = launch_env();
        let backend: Option<Arc<dyn Backend>> = if launch.desktop_control {
            Some(desktop::DesktopChannel::spawn_stdio())
        } else if policy.allows_updates() {
            let backend = standalone::StandaloneBackend::production(
                data_dir,
                &launch,
                Arc::clone(&restart),
                policy,
            );
            Some(backend.await)
        } else {
            None
        };
        let backend = crate::managed_policy::updates::restrict(backend, policy);
        Self::new(backend, turns, restart)
    }

    /// The restart a standalone commit asks for.
    pub fn restart_signal(&self) -> Arc<RestartSignal> {
        Arc::clone(&self.restart)
    }

    /// Progress frames for every request.
    pub fn subscribe(&self) -> broadcast::Receiver<HostUpdateEvent> {
        self.events.subscribe()
    }

    /// Each change of [`SelfUpdate::available_version`] after it was
    /// reported (ADR-138).
    pub fn subscribe_available(&self) -> broadcast::Receiver<Option<String>> {
        self.available.subscribe()
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(
            self.lock().flight,
            Flight::Preparing { .. } | Flight::Committing { .. }
        )
    }

    /// What `Hello` reports. `allowed` is whether the connection holds the
    /// admin scope.
    pub fn self_update(&self, allowed: bool) -> SelfUpdate {
        let capability = self.backend.capability();
        SelfUpdate {
            method: capability.method,
            blocked: capability.blocked,
            allowed,
            busy: self.busy(),
            not_applied_version: capability.not_applied_version,
            available_version: self.backend.available_version(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit(&self, request_id: &str, state: HostUpdateStage) {
        let _ = self.events.send(HostUpdateEvent {
            request_id: request_id.to_owned(),
            from_version: crate::version().to_owned(),
            state,
        });
    }

    fn progress(self: &Arc<Self>, request_id: &str) -> Progress {
        let service = Arc::downgrade(self);
        let request_id = request_id.to_owned();
        Arc::new(move |state| {
            if let Some(service) = service.upgrade() {
                service.emit(&request_id, state);
            }
        })
    }

    /// Starts a preparation. `None` when it was accepted; its frames follow.
    pub fn prepare(self: &Arc<Self>, request_id: String) -> Option<HostUpdateFailure> {
        let capability = self.backend.capability();
        if capability.method == SelfUpdateMethod::None {
            return Some(HostUpdateFailure::Unavailable {
                blocked: capability.blocked,
            });
        }
        let generation = {
            let mut inner = self.lock();
            match &inner.flight {
                Flight::Preparing { .. } | Flight::Committing { .. } => {
                    return Some(HostUpdateFailure::Busy);
                }
                // A new preparation replaces one nobody committed; that one's
                // commit is refused from now on.
                Flight::Prepared { .. } | Flight::Idle => {}
            }
            inner.generation += 1;
            let generation = inner.generation;
            inner.flight = Flight::Preparing {
                request_id: request_id.clone(),
                generation,
                task: None,
            };
            generation
        };

        let service = Arc::clone(self);
        let id = request_id.clone();
        let task = tokio::spawn(async move {
            let progress = service.progress(&id);
            let terminal =
                match tokio::time::timeout(PREPARE_TIMEOUT, service.backend.prepare(&id, progress))
                    .await
                {
                    Ok(stage) if stage.is_terminal() => stage,
                    Ok(other) => HostUpdateStage::Failed {
                        failure: HostUpdateFailure::DownloadFailed,
                        detail: Some(format!("the preparation ended at {other:?}")),
                    },
                    Err(_) => {
                        service.backend.cancel(&id).await;
                        timed_out(service.backend.capability().method)
                    }
                };
            service.finish_prepare(&id, generation, terminal);
        });

        let mut inner = self.lock();
        if let Flight::Preparing {
            generation: current,
            task: slot,
            ..
        } = &mut inner.flight
            && *current == generation
        {
            *slot = Some(task.abort_handle());
        }
        None
    }

    fn finish_prepare(&self, request_id: &str, generation: u64, terminal: HostUpdateStage) {
        {
            let mut inner = self.lock();
            let current = matches!(
                &inner.flight,
                Flight::Preparing { generation: g, .. } if *g == generation
            );
            if !current {
                // Cancelled or replaced meanwhile; its own frame went out.
                return;
            }
            inner.flight = match &terminal {
                HostUpdateStage::ReadyToInstall { target_version } => Flight::Prepared {
                    request_id: request_id.to_owned(),
                    target_version: target_version.clone(),
                    expires: Instant::now() + PREPARED_TTL,
                },
                _ => Flight::Idle,
            };
        }
        self.emit(request_id, terminal);
    }

    /// Installs a ready preparation. `None` when the install is starting.
    pub async fn commit(
        self: &Arc<Self>,
        request_id: String,
        stop_running_turns: bool,
        stop_terminals: bool,
    ) -> Option<HostUpdateFailure> {
        // Checked first so a refusal leaves the preparation in place.
        let target = match self.prepared_target(&request_id) {
            Ok(target) => target,
            Err(refusal) => return Some(refusal),
        };
        // Running turns pause and continue after the restart when the machine
        // continues threads after restarts (ADR-117): nothing to agree to. A
        // harness install never continues, so it is asked about like a turn
        // that would stop (ADR-138), and so is an open terminal (ADR-099).
        let refuse = |work: usize, terminals: usize| {
            let count = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
            Some(HostUpdateFailure::ActiveTurns {
                count: count(work + terminals),
                terminals: (terminals > 0).then(|| count(terminals)),
            })
        };
        let turns = if stop_running_turns || self.turns.continue_after_restart().await {
            0
        } else {
            self.turns.active_turns().await
        };
        let terminals = if stop_terminals {
            0
        } else {
            self.turns.open_terminals()
        };
        if turns > 0 || terminals > 0 {
            let installs = if stop_running_turns {
                0
            } else {
                self.turns.running_installs().await
            };
            return refuse(turns + installs, terminals);
        }
        {
            let mut inner = self.lock();
            // Claimed under the lock: a cancel or a second commit meanwhile
            // wins or loses here, never both. The flight is checked again
            // before admission closes, so a commit that loses never touches
            // the admission the winner closed (ADR-161).
            let refusal = match &inner.flight {
                Flight::Prepared {
                    request_id: prepared,
                    target_version,
                    expires,
                } if *prepared == request_id
                    && *target_version == target
                    && *expires > Instant::now() =>
                {
                    None
                }
                Flight::Committing { .. } | Flight::Preparing { .. } => {
                    Some(HostUpdateFailure::Busy)
                }
                _ => Some(HostUpdateFailure::NotPrepared),
            };
            if let Some(refusal) = refusal {
                return Some(refusal);
            }
            // From here no new install or update starts on this machine: the
            // count and the closing are one step, taken by the commit that
            // owns the flight. Only that commit reopens it.
            if let Err(installs) = self.turns.close_installs(stop_running_turns) {
                return refuse(installs, 0);
            }
            inner.flight = Flight::Committing {
                request_id: request_id.clone(),
            };
        }

        self.emit(
            &request_id,
            HostUpdateStage::Installing {
                target_version: target,
            },
        );
        // The commit runs on its own task, and the machine stays busy until
        // it ends: the backend bounds the wait before anything changes, and
        // an install that started is never abandoned halfway.
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let progress = service.progress(&request_id);
            let result = service.backend.commit(&request_id, progress).await;
            match result {
                // The process is about to stop; the client proves the rest
                // by reconnecting.
                Ok(_) => {}
                Err((failure, detail)) => {
                    // Nothing restarts: installs and updates may start again.
                    service.turns.reopen_installs();
                    {
                        let mut inner = service.lock();
                        if matches!(
                            &inner.flight,
                            Flight::Committing { request_id: id } if *id == request_id
                        ) {
                            inner.flight = Flight::Idle;
                        }
                    }
                    service.emit(&request_id, HostUpdateStage::Failed { failure, detail });
                }
            }
        });
        None
    }

    fn prepared_target(&self, request_id: &str) -> Result<String, HostUpdateFailure> {
        let inner = self.lock();
        match &inner.flight {
            Flight::Prepared {
                request_id: prepared,
                target_version,
                expires,
            } if prepared == request_id && *expires > Instant::now() => Ok(target_version.clone()),
            Flight::Committing { .. } => Err(HostUpdateFailure::Busy),
            _ => Err(HostUpdateFailure::NotPrepared),
        }
    }

    /// Cancels a preparation that was not committed. Unknown ids are fine.
    pub async fn cancel(&self, request_id: String) {
        let cancelled = {
            let mut inner = self.lock();
            let matches = match &inner.flight {
                Flight::Preparing { request_id: id, .. }
                | Flight::Prepared { request_id: id, .. } => *id == request_id,
                _ => false,
            };
            if matches {
                if let Flight::Preparing {
                    task: Some(task), ..
                } = &inner.flight
                {
                    task.abort();
                }
                inner.flight = Flight::Idle;
            }
            matches
        };
        if cancelled {
            self.backend.cancel(&request_id).await;
            self.emit(&request_id, HostUpdateStage::Cancelled);
        }
    }
}

fn timed_out(method: SelfUpdateMethod) -> HostUpdateStage {
    HostUpdateStage::Failed {
        failure: match method {
            SelfUpdateMethod::Desktop => HostUpdateFailure::AppUnresponsive,
            _ => HostUpdateFailure::DownloadFailed,
        },
        detail: Some("the update did not finish preparing in time".to_owned()),
    }
}

/// What the process's environment said at startup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    /// The desktop app started this daemon with a control channel on its
    /// stdin and stdout.
    pub desktop_control: bool,
    /// [`crate::service::WINDOWS_LAUNCHER_ENV`].
    pub windows_launcher: Option<String>,
    /// `XPC_SERVICE_NAME`: the launchd job that started this process.
    pub launchd_job: Option<String>,
    /// Started to take over from a daemon that is exiting
    /// ([`in_place::HANDOFF_ENV`]): the data-folder lock waits for it.
    pub handoff: bool,
    /// Started by a restart in place: the file to say it serves in
    /// ([`in_place::READY_ENV`]).
    pub ready_file: Option<std::path::PathBuf>,
}

/// The variable the desktop app sets when it holds the daemon's stdin and
/// stdout as a control channel; its value is [`DESKTOP_CONTROL_STDIO`].
pub const DESKTOP_CONTROL_ENV: &str = "REIN_DESKTOP_CONTROL";

/// The one value of [`DESKTOP_CONTROL_ENV`].
pub const DESKTOP_CONTROL_STDIO: &str = "stdio";

static LAUNCH: OnceLock<LaunchEnv> = OnceLock::new();

/// Reads the launch variables once and removes the ones rein sets, so the
/// harnesses this daemon starts do not inherit them. With the desktop app's
/// control channel, it also takes stdin away from every future child.
///
/// # Safety
///
/// Changes the environment: call it before any other thread exists.
pub unsafe fn capture_launch_env() {
    let read = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let env = LaunchEnv {
        desktop_control: read(DESKTOP_CONTROL_ENV).as_deref() == Some(DESKTOP_CONTROL_STDIO),
        windows_launcher: read(crate::service::WINDOWS_LAUNCHER_ENV),
        launchd_job: read("XPC_SERVICE_NAME"),
        handoff: read(in_place::HANDOFF_ENV).is_some(),
        ready_file: read(in_place::READY_ENV).map(std::path::PathBuf::from),
    };
    // SAFETY: the caller guarantees no other thread reads the environment.
    unsafe {
        std::env::remove_var(DESKTOP_CONTROL_ENV);
        std::env::remove_var(crate::service::WINDOWS_LAUNCHER_ENV);
        std::env::remove_var(in_place::HANDOFF_ENV);
        std::env::remove_var(in_place::READY_ENV);
    }
    if env.desktop_control {
        // The channel's stdin moves to a handle only its reader holds, and
        // every child gets an empty stdin instead (ADR-099). On Windows a
        // child that inherited the pipe waited behind the reader's pending
        // read and never started.
        // SAFETY: the caller guarantees no other thread exists yet.
        desktop::keep_control_input(unsafe { crate::process_tree::take_stdin() });
    }
    let _ = LAUNCH.set(env);
}

/// The launch variables, or none when they were not captured (tests and
/// embedders).
pub fn launch_env() -> LaunchEnv {
    LAUNCH.get().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A backend that answers from a script.
    struct Fake {
        capability: Mutex<Capability>,
        prepare: Mutex<Option<HostUpdateStage>>,
        prepare_gate: Notify,
        gated: bool,
        commit: Mutex<Option<Result<String, Failure>>>,
        commit_gate: Mutex<bool>,
        commit_release: Notify,
        cancels: AtomicUsize,
        available: Mutex<Option<String>>,
        listener: Mutex<Option<AvailableListener>>,
    }

    impl Fake {
        fn new(method: SelfUpdateMethod) -> Arc<Self> {
            Arc::new(Self {
                capability: Mutex::new(Capability {
                    method,
                    blocked: None,
                    not_applied_version: None,
                }),
                prepare: Mutex::new(Some(HostUpdateStage::ReadyToInstall {
                    target_version: "9.9.9".into(),
                })),
                prepare_gate: Notify::new(),
                gated: false,
                commit: Mutex::new(Some(Ok("9.9.9".into()))),
                commit_gate: Mutex::new(false),
                commit_release: Notify::new(),
                cancels: AtomicUsize::new(0),
                available: Mutex::new(None),
                listener: Mutex::new(None),
            })
        }

        fn gated(method: SelfUpdateMethod) -> Arc<Self> {
            let mut fake = Arc::try_unwrap(Self::new(method)).ok().expect("fresh");
            fake.gated = true;
            Arc::new(fake)
        }
    }

    #[async_trait]
    impl Backend for Fake {
        fn capability(&self) -> Capability {
            self.capability.lock().unwrap().clone()
        }

        fn available_version(&self) -> Option<String> {
            self.available.lock().unwrap().clone()
        }

        fn watch_available(&self, listener: AvailableListener) {
            *self.listener.lock().unwrap() = Some(listener);
        }

        async fn prepare(&self, _request_id: &str, progress: Progress) -> HostUpdateStage {
            progress(HostUpdateStage::Checking);
            if self.gated {
                self.prepare_gate.notified().await;
            }
            self.prepare.lock().unwrap().clone().expect("scripted")
        }

        async fn commit(&self, _request_id: &str, progress: Progress) -> Result<String, Failure> {
            let gated = *self.commit_gate.lock().unwrap();
            if gated {
                self.commit_release.notified().await;
            }
            let result = self.commit.lock().unwrap().clone().expect("scripted");
            if let Ok(version) = &result {
                progress(HostUpdateStage::Restarting {
                    target_version: version.clone(),
                });
            }
            result
        }

        async fn cancel(&self, _request_id: &str) {
            self.cancels.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Turns(usize);

    #[async_trait]
    impl ActiveTurns for Turns {
        async fn active_turns(&self) -> usize {
            self.0
        }
    }

    /// Running turns on a machine that continues them after a restart.
    struct ContinuingTurns(usize);

    #[async_trait]
    impl ActiveTurns for ContinuingTurns {
        async fn active_turns(&self) -> usize {
            self.0
        }

        async fn continue_after_restart(&self) -> bool {
            true
        }
    }

    fn service(backend: Arc<Fake>, turns: usize) -> Arc<HostUpdateService> {
        HostUpdateService::new(
            backend,
            Arc::new(Turns(turns)),
            Arc::new(RestartSignal::default()),
        )
    }

    async fn next(events: &mut broadcast::Receiver<HostUpdateEvent>) -> HostUpdateEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("a frame")
            .expect("open")
    }

    async fn prepared(service: &Arc<HostUpdateService>, id: &str) {
        let mut events = service.subscribe();
        assert_eq!(service.prepare(id.into()), None);
        loop {
            let event = next(&mut events).await;
            if event.state.is_terminal() {
                assert!(matches!(
                    event.state,
                    HostUpdateStage::ReadyToInstall { .. }
                ));
                return;
            }
        }
    }

    #[tokio::test]
    async fn a_machine_that_cannot_update_refuses_with_its_reason() {
        let fake = Fake::new(SelfUpdateMethod::None);
        fake.capability.lock().unwrap().blocked = Some(SelfUpdateBlock::NoService);
        let service = service(fake, 0);
        assert_eq!(
            service.prepare("r1".into()),
            Some(HostUpdateFailure::Unavailable {
                blocked: Some(SelfUpdateBlock::NoService)
            })
        );
        let hello = service.self_update(false);
        assert_eq!(hello.method, SelfUpdateMethod::None);
        assert_eq!(hello.blocked, Some(SelfUpdateBlock::NoService));
        assert!(!hello.allowed);
    }

    #[tokio::test]
    async fn the_hello_carries_the_machines_own_newest_release() {
        let fake = Fake::new(SelfUpdateMethod::Daemon);
        let service = service(Arc::clone(&fake), 0);
        assert_eq!(service.self_update(true).available_version, None);
        *fake.available.lock().unwrap() = Some("9.9.9".into());
        assert_eq!(
            service.self_update(false).available_version.as_deref(),
            Some("9.9.9"),
            "reported whatever the connection's scope"
        );
    }

    #[tokio::test]
    async fn a_release_found_after_the_hello_reaches_connected_clients() {
        let fake = Fake::new(SelfUpdateMethod::Daemon);
        let service = service(Arc::clone(&fake), 0);
        // A client connected and read its hello before the check ended.
        assert_eq!(service.self_update(true).available_version, None);
        let mut frames = service.subscribe_available();
        *fake.available.lock().unwrap() = Some("9.9.9".into());
        let listener = fake.listener.lock().unwrap().clone().expect("watched");
        listener(Some("9.9.9".into()));
        assert_eq!(
            frames.recv().await.expect("frame").as_deref(),
            Some("9.9.9")
        );
        listener(None);
        assert_eq!(frames.recv().await.expect("frame"), None);
    }

    #[tokio::test]
    async fn prepare_reports_each_stage_and_ends_ready() {
        let service = service(Fake::new(SelfUpdateMethod::Daemon), 0);
        let mut events = service.subscribe();
        assert_eq!(service.prepare("r1".into()), None);
        let first = next(&mut events).await;
        assert_eq!(first.request_id, "r1");
        assert_eq!(first.from_version, crate::version());
        assert_eq!(first.state, HostUpdateStage::Checking);
        assert_eq!(
            next(&mut events).await.state,
            HostUpdateStage::ReadyToInstall {
                target_version: "9.9.9".into()
            }
        );
        assert!(!service.self_update(true).busy, "ready is not busy");
    }

    #[tokio::test]
    async fn one_update_at_a_time() {
        let fake = Fake::gated(SelfUpdateMethod::Daemon);
        let service = service(Arc::clone(&fake), 0);
        assert_eq!(service.prepare("r1".into()), None);
        assert!(service.self_update(true).busy);
        assert_eq!(service.prepare("r2".into()), Some(HostUpdateFailure::Busy));
        fake.prepare_gate.notify_one();
    }

    #[tokio::test]
    async fn commit_installs_only_the_ready_preparation() {
        let service = service(Fake::new(SelfUpdateMethod::Daemon), 0);
        assert_eq!(
            service.commit("r1".into(), false, false).await,
            Some(HostUpdateFailure::NotPrepared),
            "nothing prepared"
        );
        prepared(&service, "r1").await;
        assert_eq!(
            service.commit("other".into(), false, false).await,
            Some(HostUpdateFailure::NotPrepared)
        );
        let mut events = service.subscribe();
        assert_eq!(service.commit("r1".into(), false, false).await, None);
        assert_eq!(
            next(&mut events).await.state,
            HostUpdateStage::Installing {
                target_version: "9.9.9".into()
            }
        );
        assert_eq!(
            next(&mut events).await.state,
            HostUpdateStage::Restarting {
                target_version: "9.9.9".into()
            }
        );
        assert_eq!(
            service.commit("r1".into(), false, false).await,
            Some(HostUpdateFailure::Busy),
            "a second commit"
        );
    }

    #[tokio::test]
    async fn a_new_preparation_replaces_one_nobody_committed() {
        let service = service(Fake::new(SelfUpdateMethod::Daemon), 0);
        prepared(&service, "r1").await;
        prepared(&service, "r2").await;
        assert_eq!(
            service.commit("r1".into(), false, false).await,
            Some(HostUpdateFailure::NotPrepared),
            "replaced"
        );
        assert_eq!(service.commit("r2".into(), false, false).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_preparation_is_refused() {
        let service = service(Fake::new(SelfUpdateMethod::Daemon), 0);
        prepared(&service, "r1").await;
        tokio::time::advance(PREPARED_TTL + Duration::from_secs(1)).await;
        assert_eq!(
            service.commit("r1".into(), false, false).await,
            Some(HostUpdateFailure::NotPrepared)
        );
    }

    #[tokio::test]
    async fn running_turns_stop_a_commit_unless_the_person_agreed() {
        let service = service(Fake::new(SelfUpdateMethod::Daemon), 2);
        prepared(&service, "r1").await;
        assert_eq!(
            service.commit("r1".into(), false, false).await,
            Some(HostUpdateFailure::ActiveTurns {
                count: 2,
                terminals: None
            })
        );
        // The refusal kept the preparation.
        assert_eq!(service.commit("r1".into(), true, true).await, None);
    }

    /// With Continue threads after restarts on, the update only pauses the
    /// running turns, so there is nothing for the person to agree to
    /// (ADR-117).
    #[tokio::test]
    async fn running_turns_that_continue_do_not_stop_a_commit() {
        let service = HostUpdateService::new(
            Fake::new(SelfUpdateMethod::Daemon),
            Arc::new(ContinuingTurns(2)),
            Arc::new(RestartSignal::default()),
        );
        prepared(&service, "r1").await;
        assert_eq!(service.commit("r1".into(), false, false).await, None);
    }

    /// Turns and harness installs, as a machine reports them.
    struct Work {
        turns: usize,
        continues: bool,
        installs: usize,
    }

    #[async_trait]
    impl ActiveTurns for Work {
        async fn active_turns(&self) -> usize {
            self.turns
        }

        async fn continue_after_restart(&self) -> bool {
            self.continues
        }

        async fn running_installs(&self) -> usize {
            self.installs
        }

        fn close_installs(&self, force: bool) -> Result<(), usize> {
            if self.installs > 0 && !force {
                Err(self.installs)
            } else {
                Ok(())
            }
        }
    }

    /// A harness install holding the machine's install slot is asked about
    /// like a running turn, even where turns continue after a restart: the
    /// restart would kill it mid-write (ADR-138).
    #[tokio::test]
    async fn a_running_harness_install_stops_a_commit_unless_the_person_agreed() {
        for continues in [false, true] {
            let service = HostUpdateService::new(
                Fake::new(SelfUpdateMethod::Daemon),
                Arc::new(Work {
                    turns: 1,
                    continues,
                    installs: 1,
                }),
                Arc::new(RestartSignal::default()),
            );
            prepared(&service, "r1").await;
            let count = if continues { 1 } else { 2 };
            assert_eq!(
                service.commit("r1".into(), false, false).await,
                Some(HostUpdateFailure::ActiveTurns {
                    count,
                    terminals: None
                })
            );
            // The refusal kept the preparation; a yes goes ahead.
            assert_eq!(service.commit("r1".into(), true, true).await, None);
        }
    }

    /// A restart ends every open terminal, so they are asked about like turns
    /// that would stop, on their own and after a yes that was about the turns.
    #[tokio::test]
    async fn open_terminals_stop_a_commit_until_the_person_agreed() {
        for (turns, count) in [(0, 2), (1, 3)] {
            let service = HostUpdateService::new(
                Fake::new(SelfUpdateMethod::Daemon),
                Arc::new(RestartWork {
                    turns: Arc::new(Turns(turns)),
                    installs: crate::harness_versions::MachineInstalls::new(),
                    terminals: Arc::new(|| 2),
                }),
                Arc::new(RestartSignal::default()),
            );
            prepared(&service, "r1").await;
            assert_eq!(
                service.commit("r1".into(), false, false).await,
                Some(HostUpdateFailure::ActiveTurns {
                    count,
                    terminals: Some(2)
                })
            );
            assert_eq!(
                service.commit("r1".into(), true, false).await,
                Some(HostUpdateFailure::ActiveTurns {
                    count: 2,
                    terminals: Some(2)
                })
            );
            assert_eq!(service.commit("r1".into(), true, true).await, None);
        }
    }

    /// Turns that both commits count at the same moment, so neither has
    /// claimed the flight when the other checks it.
    struct MeetingTurns(tokio::sync::Barrier);

    #[async_trait]
    impl ActiveTurns for MeetingTurns {
        async fn active_turns(&self) -> usize {
            self.0.wait().await;
            0
        }
    }

    /// A commit that loses to another for the same preparation leaves the
    /// winner's closed admission alone: no install starts while the winner
    /// replaces the binary and restarts (ADR-161).
    #[tokio::test]
    async fn a_losing_commit_never_reopens_the_winners_install_gate() {
        let fake = Fake::new(SelfUpdateMethod::Daemon);
        // The winner stays mid-install for the whole test.
        *fake.commit_gate.lock().unwrap() = true;
        let installs = crate::harness_versions::MachineInstalls::new();
        let service = HostUpdateService::new(
            Arc::clone(&fake) as Arc<dyn Backend>,
            Arc::new(RestartWork {
                turns: Arc::new(MeetingTurns(tokio::sync::Barrier::new(2))),
                installs: Arc::clone(&installs),
                terminals: Arc::new(|| 0),
            }),
            Arc::new(RestartSignal::default()),
        );
        prepared(&service, "r1").await;
        let (first, second) = tokio::join!(
            service.commit("r1".into(), false, false),
            service.commit("r1".into(), false, false)
        );
        let mut results = [first, second];
        results.sort_by_key(Option::is_some);
        assert_eq!(results, [None, Some(HostUpdateFailure::Busy)]);
        assert!(
            installs.admit().is_err(),
            "admission stays closed for the commit that won"
        );
        fake.commit_release.notify_one();
    }

    /// A backend commit that fails opens the machine to installs again,
    /// through the service itself.
    #[tokio::test]
    async fn a_failed_commit_reopens_the_machine_to_installs() {
        let fake = Fake::new(SelfUpdateMethod::Daemon);
        *fake.commit.lock().unwrap() = Some(Err((HostUpdateFailure::InstallFailed, None)));
        *fake.commit_gate.lock().unwrap() = true;
        let installs = crate::harness_versions::MachineInstalls::new();
        let service = HostUpdateService::new(
            Arc::clone(&fake) as Arc<dyn Backend>,
            Arc::new(RestartWork {
                turns: Arc::new(Turns(0)),
                installs: Arc::clone(&installs),
                terminals: Arc::new(|| 0),
            }),
            Arc::new(RestartSignal::default()),
        );
        prepared(&service, "r1").await;
        let mut events = service.subscribe();
        assert_eq!(service.commit("r1".into(), false, false).await, None);
        assert!(installs.admit().is_err(), "closed while it installs");
        fake.commit_release.notify_one();
        loop {
            if matches!(
                next(&mut events).await.state,
                HostUpdateStage::Failed { .. }
            ) {
                break;
            }
        }
        assert!(installs.admit().is_ok(), "open again after the failure");
    }

    #[tokio::test]
    async fn a_failed_install_reports_and_frees_the_machine() {
        let fake = Fake::new(SelfUpdateMethod::Desktop);
        *fake.commit.lock().unwrap() = Some(Err((
            HostUpdateFailure::InstallFailed,
            Some("installer did not start".into()),
        )));
        let service = service(fake, 0);
        prepared(&service, "r1").await;
        let mut events = service.subscribe();
        assert_eq!(service.commit("r1".into(), false, false).await, None);
        assert!(matches!(
            next(&mut events).await.state,
            HostUpdateStage::Installing { .. }
        ));
        assert_eq!(
            next(&mut events).await.state,
            HostUpdateStage::Failed {
                failure: HostUpdateFailure::InstallFailed,
                detail: Some("installer did not start".into())
            }
        );
        assert!(!service.self_update(true).busy);
        assert_eq!(service.prepare("r2".into()), None, "free again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_commit_that_outlasts_the_bound_keeps_the_machine_busy_until_it_ends() {
        let fake = Fake::new(SelfUpdateMethod::Daemon);
        *fake.commit_gate.lock().unwrap() = true;
        let service = service(Arc::clone(&fake), 0);
        prepared(&service, "r1").await;
        let mut events = service.subscribe();
        assert_eq!(service.commit("r1".into(), false, false).await, None);
        assert!(matches!(
            next(&mut events).await.state,
            HostUpdateStage::Installing { .. }
        ));
        tokio::time::sleep(COMMIT_TIMEOUT * 2).await;
        assert!(service.self_update(true).busy, "still installing");
        assert_eq!(service.prepare("r2".into()), Some(HostUpdateFailure::Busy));
        fake.commit_release.notify_one();
        assert_eq!(
            next(&mut events).await.state,
            HostUpdateStage::Restarting {
                target_version: "9.9.9".into()
            },
            "the service did not give up on it"
        );
    }

    #[tokio::test]
    async fn cancel_stops_a_preparation_and_drops_a_ready_one() {
        let fake = Fake::gated(SelfUpdateMethod::Desktop);
        let service = service(Arc::clone(&fake), 0);
        let mut events = service.subscribe();
        assert_eq!(service.prepare("r1".into()), None);
        assert_eq!(next(&mut events).await.state, HostUpdateStage::Checking);
        service.cancel("r1".into()).await;
        assert_eq!(next(&mut events).await.state, HostUpdateStage::Cancelled);
        assert_eq!(fake.cancels.load(Ordering::SeqCst), 1);
        assert!(!service.self_update(true).busy);

        service.cancel("unknown".into()).await;
        assert_eq!(
            fake.cancels.load(Ordering::SeqCst),
            1,
            "unknown ids are no-ops"
        );

        let ready = service_ready().await;
        ready.cancel("r1".into()).await;
        assert_eq!(
            ready.commit("r1".into(), false, false).await,
            Some(HostUpdateFailure::NotPrepared)
        );
    }

    async fn service_ready() -> Arc<HostUpdateService> {
        let service = service(Fake::new(SelfUpdateMethod::Daemon), 0);
        prepared(&service, "r1").await;
        service
    }

    #[tokio::test]
    async fn the_restart_signal_keeps_its_permit() {
        let signal = RestartSignal::default();
        assert!(!signal.requested());
        signal.request();
        tokio::time::timeout(Duration::from_secs(1), signal.wait())
            .await
            .expect("returns at once");
        assert!(signal.requested());
    }

    /// GPT r3 P2-1: a stop stays. A restart in place asked for after it is
    /// refused (the commit undoes its install), and a handover after it is
    /// never written.
    #[test]
    fn a_stop_wins_over_a_later_restart_in_place_and_handover() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = in_place::Handoff::new(
            dir.path().join("reind"),
            "2.0.0".into(),
            "1.0.0".into(),
            "ab".into(),
            dir.path().join(standalone::RECORD_FILE),
        );
        let signal = RestartSignal::default();
        signal.stop();
        assert!(signal.stopping());
        assert!(signal.request_in_place(handoff.clone()).is_err());
        assert!(!signal.requested());
        assert_eq!(signal.in_place(), None);
        assert!(matches!(
            signal.hand_over(|| panic!("never written after a stop")),
            HandedOver::Stopped
        ));
    }

    /// A stop after the restart in place was asked for, even after the
    /// `exec` note, leaves the watcher the stop note.
    #[cfg(unix)]
    #[test]
    fn a_stop_after_the_handover_leaves_the_stop_note() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = in_place::Handoff::new(
            dir.path().join("reind"),
            "2.0.0".into(),
            "1.0.0".into(),
            "ab".into(),
            dir.path().join(standalone::RECORD_FILE),
        );
        let signal = RestartSignal::default();
        signal.request_in_place(handoff.clone()).unwrap();
        let note = || {
            serde_json::from_slice::<in_place::HandoverNote>(
                &std::fs::read(&handoff.handover).unwrap(),
            )
            .unwrap()
        };
        assert!(matches!(
            signal.hand_over(|| in_place::write_note(
                &handoff.handover,
                &in_place::HandoverNote {
                    pid: std::process::id(),
                    kind: in_place::HandoverKind::Exec,
                }
            )),
            HandedOver::Written
        ));
        assert_eq!(note().kind, in_place::HandoverKind::Exec);
        signal.stop();
        assert_eq!(note().kind, in_place::HandoverKind::Stop);
        assert_eq!(note().pid, std::process::id());
    }
}
