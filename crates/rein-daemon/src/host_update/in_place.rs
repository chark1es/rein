//! Restarting a standalone `reind` in place after a remote update (ADR-161).
//!
//! A daemon whose service would not start it again (started by hand in a
//! terminal or tmux, a systemd unit or launchd job with no restart policy, an
//! older Windows task) used to refuse remote updates. It now restarts itself
//! once its new binary is in place and answers `--version`, and the update
//! only counts once the new daemon has **proved it is serving**: once it has
//! taken the data folder it writes a "started" note, and after it has bound
//! its listeners a "serving" one ([`announce_started`], [`announce_ready`])
//! to the file named by [`READY_ENV`]. Until the serving note arrives,
//! something that runs the previous version's code is watching and can put
//! that version back:
//!
//! - **Unix:** the daemon `exec`s the installed binary with the same
//!   arguments and environment, so it keeps its PID, its terminal and its
//!   parent (a unit tracking the main PID, a tmux pane, a shell job). Every
//!   descriptor rein opens is close-on-exec, so the listeners and the
//!   data-folder lock close with the `exec` itself. The watcher is started
//!   by the commit, while the old daemon still serves, from the backup of the
//!   binary it runs (`reind.previous __restart-watch`, [`watch_main`]), and
//!   the watcher itself (not the launcher in between) must say it watches
//!   ([`WATCHER_FILE`]) before anything stops: if it does not, the previous
//!   binary goes back and the old daemon keeps serving. The daemon writes a
//!   handover note ([`HANDOVER_FILE`]) right before its `exec`, or a stop
//!   note when it was told to stop instead. The watcher follows the PID: no
//!   serving note in time after the handover, or the PID gone, and it puts
//!   the previous binary back and starts it again.
//! - **Windows:** the old process starts the installed binary as a detached
//!   child and keeps its handle; the child waits for the data-folder lock
//!   ([`HANDOFF_ENV`]) the old process gave up at the end of its shutdown.
//!   The old process is the watcher: on the serving note it exits; otherwise
//!   it ends the child, puts the previous binary back and starts that.
//!
//! A stop (Ctrl+C, the unit stopping) always wins: seen before or with the
//! end of the watched process, the previous binary goes back and nothing is
//! started.
//!
//! Putting the previous binary back ([`give_back`]) takes the installation's
//! update lock and only acts while the binary at the install path is still
//! the target the commit installed, so it never undoes someone else's
//! install. It rewrites the install record, so the previous daemon's next
//! `Hello` reports the target as not applied.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

/// Set on a process started to take over from one that is exiting (Windows):
/// its data-folder lock waits up to [`HANDOFF_WAIT`] instead of failing at
/// once. Read and removed at startup, like the other launch variables.
pub const HANDOFF_ENV: &str = "REIN_RESTART_HANDOFF";

/// How long a handed-over start waits for the old process's lock.
pub const HANDOFF_WAIT: Duration = Duration::from_secs(30);

/// Names the file a restarted daemon writes once it serves ([`announce_ready`]).
/// Read and removed at startup, like the other launch variables.
pub const READY_ENV: &str = "REIN_RESTART_READY";

/// The ready note's file, in the data folder.
pub const READY_FILE: &str = "host-update-ready.json";

/// The handover note's file, in the data folder: the daemon says it is
/// about to `exec` the update, or that it was stopped instead (Unix).
pub const HANDOVER_FILE: &str = "host-update-handover.json";

/// The watcher's acknowledgement, in the data folder: it runs and watches.
pub const WATCHER_FILE: &str = "host-update-watcher.json";

/// How long a restarted daemon has to say it started: its lock wait
/// ([`HANDOFF_WAIT`]) and opening its data folder, with room to spare.
pub const READY_TIMEOUT: Duration = Duration::from_secs(90);

/// How long a daemon that said it started (it holds the data folder, and a
/// database migration may run) may take to serve while it is still alive.
/// One that ends meanwhile is still caught at once.
pub const STARTED_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How long the daemon may take from the commit to its handover: the
/// graceful shutdown after the update was installed.
pub const HANDOVER_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long the watcher has to say it watches before the commit gives up.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the `--detach` launcher waits for its watcher: well inside
/// [`ACK_TIMEOUT`], so the launcher ends a watcher that is late itself and
/// exits before the commit gives up on it, and leaves no stray watcher.
pub const LAUNCH_ACK_TIMEOUT: Duration = Duration::from_secs(6);

/// How long a watched process that ended gets to have been ended by a stop:
/// Ctrl+C reaches the watcher and the daemon together, and the daemon may go
/// first.
const EXIT_GRACE: Duration = Duration::from_millis(500);

/// How long a stopped process gets to end by itself before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// How long the new binary's `--version` may take before it counts as not
/// starting.
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

/// How long giving the previous binary back waits for the update lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// How often a watcher looks for the ready note.
const POLL: Duration = Duration::from_millis(100);

/// The hidden subcommand the Unix watcher runs as.
pub const WATCH_COMMAND: &str = "__restart-watch";

/// How this daemon comes back after its binary was replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartMode {
    /// It exits with the restart code and its service starts the new binary.
    Service,
    /// Nothing would start it again: it restarts itself ([`restart`]).
    InPlace,
}

/// How this daemon comes back after an update, for what started it.
pub fn restart_mode(supervision: crate::service::Supervision) -> RestartMode {
    match supervision {
        crate::service::Supervision::Started { restarts: true } => RestartMode::Service,
        _ => RestartMode::InPlace,
    }
}

/// What a restart in place needs, fixed when the commit asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    /// The install path, captured at startup: on Linux the running image's
    /// own path names the replaced file once the new one is in place.
    pub current: PathBuf,
    /// The version installed there now.
    pub target_version: String,
    /// The version this process runs.
    pub from_version: String,
    /// The SHA-256 of the binary the commit installed.
    pub target_sha256: String,
    /// The install record ([`super::standalone::RECORD_FILE`]).
    pub record: PathBuf,
    /// Where the new daemon says it serves ([`READY_FILE`]).
    pub ready: PathBuf,
    /// Where this daemon says it hands over ([`HANDOVER_FILE`]).
    pub handover: PathBuf,
    /// Where the watcher says it watches ([`WATCHER_FILE`]).
    pub ack: PathBuf,
    /// The watcher, once it said it watches (Unix).
    pub watcher: Option<WatcherNote>,
    /// Set in the watcher itself: it gives the previous binary back only
    /// while the acknowledgement still names this process, so a watcher a
    /// later commit replaced never undoes that commit's install.
    pub owner: Option<u32>,
}

impl Handoff {
    /// A handoff whose notes sit beside the install record, in the data
    /// folder.
    pub fn new(
        current: PathBuf,
        target_version: String,
        from_version: String,
        target_sha256: String,
        record: PathBuf,
    ) -> Self {
        Self {
            ready: record.with_file_name(READY_FILE),
            handover: record.with_file_name(HANDOVER_FILE),
            ack: record.with_file_name(WATCHER_FILE),
            current,
            target_version,
            from_version,
            target_sha256,
            record,
            watcher: None,
            owner: None,
        }
    }

    /// Whether a ready note's version is one this handoff can end with: the
    /// update, or the previous version when the `exec` failed and the daemon
    /// went back to it itself.
    fn expects(&self, version: &str) -> bool {
        version == self.target_version || version == self.from_version
    }
}

/// How far a restarted daemon got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// It holds the data folder; opening it (and any migration) follows.
    Started,
    /// Its listeners are bound.
    #[default]
    Serving,
    /// It was told to stop before it served, and exits: a stop, not a
    /// failed start.
    Stopped,
}

/// What a restarted daemon writes to [`READY_ENV`]'s file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyNote {
    /// Its process id.
    pub pid: u32,
    /// The version it runs.
    pub version: String,
    /// How far it got; a note without one serves.
    #[serde(default)]
    pub stage: Stage,
}

/// What the old daemon does instead of serving on (Unix).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoverKind {
    /// It is about to `exec` the update.
    Exec,
    /// It was told to stop: it exits, and nothing is started.
    Stop,
}

/// The old daemon's [`HANDOVER_FILE`] note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverNote {
    /// Its process id (the `exec` keeps it).
    pub pid: u32,
    /// What it does.
    pub kind: HandoverKind,
}

/// The watcher's [`WATCHER_FILE`] note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherNote {
    /// The watcher's own process id.
    pub pid: u32,
    /// When that process started ([`process_start`]), where the system says:
    /// a process id reused by another process does not pass for the watcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<u64>,
}

impl WatcherNote {
    /// This process's note.
    pub fn own() -> Self {
        let pid = std::process::id();
        Self {
            pid,
            started: process_start(pid),
        }
    }
}

/// When process `pid` started, in clock ticks since boot (Linux). `None`
/// elsewhere, where the watcher is known by its process id alone.
pub fn process_start(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // After the command name (which may hold spaces), the fields from
        // the state on; the start time is the 22nd field, the 20th here.
        let (_, rest) = stat.rsplit_once(')')?;
        rest.split_whitespace().nth(19)?.parse().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Whether the watcher `note` names still runs: the same process id and,
/// where known, the same start.
#[cfg(unix)]
pub fn watcher_alive(note: &WatcherNote) -> bool {
    if PidWatched(note.pid).exited() {
        return false;
    }
    match note.started {
        Some(started) => process_start(note.pid) == Some(started),
        None => true,
    }
}

/// Says that this daemon holds its data folder, when it was started to take
/// over from a restart in place: from here a slow start (a migration) is
/// waited for while the process lives.
pub fn announce_started() {
    announce(Stage::Started);
}

/// Says that this daemon serves, when it was started to take over from a
/// restart in place. `serve` calls it once its listeners are bound.
pub fn announce_ready() {
    announce(Stage::Serving);
}

/// Says that this daemon was told to stop before it served, when it was
/// started to take over from a restart in place: its watcher takes it as a
/// stop and starts nothing.
pub fn announce_stopped() {
    announce(Stage::Stopped);
}

fn announce(stage: Stage) {
    let Some(path) = super::launch_env().ready_file else {
        return;
    };
    let note = ReadyNote {
        pid: std::process::id(),
        version: crate::version().to_owned(),
        stage,
    };
    if let Err(error) = write_note(&path, &note) {
        tracing::warn!(%error, path = %path.display(), ?stage, "could not say how far the restart got");
    }
}

/// Writes `note` to `path` in one step (a whole file or none).
pub fn write_note<T: Serialize>(path: &Path, note: &T) -> std::io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(
        &temp,
        serde_json::to_vec(note).map_err(std::io::Error::other)?,
    )?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

fn read_note<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The process a watcher follows.
pub trait Watched {
    /// Its process id: the ready note must carry it.
    fn pid(&self) -> u32;
    /// Whether it has ended.
    fn exited(&mut self) -> bool;
    /// Ends it, and waits briefly for it to go.
    fn end(&mut self);
    /// Asks it to stop gracefully (a stop it may not have got itself).
    fn ask_to_stop(&mut self) {}
    /// Gives it `grace` to end by itself (a stop it got too), then ends it.
    fn end_within(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if self.exited() {
                return;
            }
            std::thread::sleep(POLL);
        }
        self.end();
    }
}

/// How long a watched start may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// To say it started ([`READY_TIMEOUT`]).
    pub ready: Duration,
    /// To serve once it said it started ([`STARTED_TIMEOUT`]).
    pub started: Duration,
}

impl Limits {
    /// The limits a real restart uses.
    pub const DEFAULT: Self = Self {
        ready: READY_TIMEOUT,
        started: STARTED_TIMEOUT,
    };
}

/// How a watched start ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It said it serves.
    Ready {
        /// The version it runs.
        version: String,
    },
    /// It ended before it said so.
    Exited,
    /// It said nothing within the time.
    TimedOut,
    /// This watcher was told to stop first.
    Stopped,
}

/// After the watched process was seen to end: a stop that arrives within
/// [`EXIT_GRACE`] (it was likely what ended it) or a note it wrote just
/// before still decides.
fn after_exit(stopped: &dyn Fn() -> bool, note: &dyn Fn() -> Option<Verdict>) -> Verdict {
    let deadline = Instant::now() + EXIT_GRACE;
    loop {
        if let Some(verdict) = note() {
            return verdict;
        }
        if stopped() {
            return Verdict::Stopped;
        }
        if Instant::now() >= deadline {
            return Verdict::Exited;
        }
        std::thread::sleep(POLL / 4);
    }
}

/// Waits for the watched process to say it serves. A stop wins over its end.
///
/// A stop note from the old daemon (it was told to stop after its handover,
/// before its `exec` took effect) or a "stopped" note from the update itself
/// (told to stop before it served) is a stop too.
pub fn await_ready(
    handoff: &Handoff,
    watched: &mut dyn Watched,
    limits: Limits,
    stopped: &dyn Fn() -> bool,
) -> Verdict {
    let begun = Instant::now();
    let pid = watched.pid();
    let note = || {
        read_note::<ReadyNote>(&handoff.ready)
            .filter(|note| note.pid == pid && handoff.expects(&note.version))
    };
    let decided = || {
        let stop_note = read_note::<HandoverNote>(&handoff.handover)
            .is_some_and(|note| note.pid == pid && note.kind == HandoverKind::Stop);
        if stop_note {
            return Some(Verdict::Stopped);
        }
        note().and_then(|note| match note.stage {
            Stage::Serving => Some(Verdict::Ready {
                version: note.version,
            }),
            Stage::Stopped => Some(Verdict::Stopped),
            Stage::Started => None,
        })
    };
    let mut started = false;
    loop {
        if let Some(verdict) = decided() {
            return verdict;
        }
        if stopped() {
            return Verdict::Stopped;
        }
        started = started || note().is_some();
        if watched.exited() {
            return after_exit(stopped, &decided);
        }
        let limit = if started {
            limits.started
        } else {
            limits.ready
        };
        if begun.elapsed() >= limit {
            return Verdict::TimedOut;
        }
        std::thread::sleep(POLL);
    }
}

/// How the old daemon's part of a handover ended (Unix).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// It is `exec`ing the update.
    Exec,
    /// It, or this watcher, was told to stop.
    Stopped,
    /// It ended without either.
    Exited,
    /// It said nothing within the time.
    TimedOut,
}

/// Waits for the old daemon to hand over: from the commit, through its
/// shutdown, to the moment before its `exec`.
pub fn await_handover(
    handoff: &Handoff,
    watched: &mut dyn Watched,
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
) -> Handover {
    let deadline = Instant::now() + timeout;
    let pid = watched.pid();
    let note = || {
        read_note::<HandoverNote>(&handoff.handover)
            .filter(|note| note.pid == pid)
            .map(|note| match note.kind {
                HandoverKind::Exec => Verdict::Ready {
                    version: String::new(),
                },
                HandoverKind::Stop => Verdict::Stopped,
            })
    };
    let verdict = loop {
        if let Some(verdict) = note() {
            break verdict;
        }
        if stopped() {
            break Verdict::Stopped;
        }
        if watched.exited() {
            break after_exit(stopped, &note);
        }
        if Instant::now() >= deadline {
            break Verdict::TimedOut;
        }
        std::thread::sleep(POLL);
    };
    match verdict {
        Verdict::Ready { .. } => Handover::Exec,
        Verdict::Stopped => Handover::Stopped,
        Verdict::Exited => Handover::Exited,
        Verdict::TimedOut => Handover::TimedOut,
    }
}

/// What [`give_back`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaveBack {
    /// The previous binary is back at the install path.
    RolledBack,
    /// The install path no longer holds the target (another install, or the
    /// daemon already put the previous one back): nothing was touched.
    NotOurs,
}

/// Puts the previous binary back after the target did not come up: under the
/// installation's update lock, only while the install path still holds the
/// target, and with the install record rewritten so the previous daemon
/// reports the target as not applied.
pub fn give_back(handoff: &Handoff) -> anyhow::Result<GaveBack> {
    let deadline = Instant::now() + LOCK_WAIT;
    let _lock = loop {
        if let Some(lock) = crate::update::UpdateLock::try_acquire(&handoff.current)? {
            break lock;
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "another update of {} held its lock too long",
                handoff.current.display()
            );
        }
        std::thread::sleep(POLL);
    };
    // Read under the lock: a later commit of the same target (whose own
    // watcher replaced this one's acknowledgement) is not undone.
    if let Some(owner) = handoff.owner
        && read_note::<WatcherNote>(&handoff.ack).is_none_or(|note| note.pid != owner)
    {
        return Ok(GaveBack::NotOurs);
    }
    let installed = std::fs::read(&handoff.current)
        .with_context(|| format!("could not read {}", handoff.current.display()))?;
    if crate::update::sha256_hex(&installed) != handoff.target_sha256 {
        return Ok(GaveBack::NotOurs);
    }
    crate::update::rollback_binary(&handoff.current)?;
    let record = super::standalone::InstallRecord {
        from_version: handoff.from_version.clone(),
        target_version: handoff.target_version.clone(),
    };
    if let Err(error) = super::standalone::write_record(&handoff.record, &record) {
        tracing::warn!(%error, "could not record that the update did not apply");
    }
    Ok(GaveBack::RolledBack)
}

/// What a failed handoff ends as, for the process that watched it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The previous binary is back and started.
    Restarted,
    /// Nothing could be started (or nothing should be): the machine needs a
    /// person or its service.
    Failed,
}

/// After the target did not come up: puts the previous binary back and,
/// when `may_start` still says so right before (no stop arrived), starts it
/// with `args`. An install path that no longer holds the target is someone
/// else's to start.
pub fn recover(handoff: &Handoff, args: &[OsString], may_start: &dyn Fn() -> bool) -> Recovery {
    match give_back(handoff) {
        Ok(GaveBack::RolledBack) => tracing::warn!(
            target_version = %handoff.target_version,
            "reind {} did not start serving; the previous version was put back",
            handoff.target_version
        ),
        Ok(GaveBack::NotOurs) => {
            tracing::warn!("the install path no longer holds the update; leaving it as it is");
            return Recovery::Failed;
        }
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "could not put the previous reind back");
            return Recovery::Failed;
        }
    }
    if !may_start() {
        tracing::info!("stopped during the update; nothing is started");
        return Recovery::Failed;
    }
    match start_detached(&handoff.current, args, None, false) {
        Ok(_) => Recovery::Restarted,
        Err(error) => {
            tracing::error!(%error, "the previous reind did not start");
            Recovery::Failed
        }
    }
}

/// Whether the watched process `pid` said itself that it was told to stop
/// before it served (its [`Stage::Stopped`] note). With the previous
/// version's note (it went back itself) the install path no longer holds
/// the update, and keeping it changes nothing either.
fn stopped_itself(handoff: &Handoff, pid: u32) -> bool {
    read_note::<ReadyNote>(&handoff.ready).is_some_and(|note| {
        note.pid == pid && handoff.expects(&note.version) && note.stage == Stage::Stopped
    })
}

/// Follows a restarted daemon until it serves, and recovers when it does
/// not. `None` when it serves. A stop the update itself took keeps it
/// installed and starts nothing; any other stop puts the previous version
/// back and starts nothing; a crash or silence puts it back and starts it.
pub fn follow(
    handoff: &Handoff,
    watched: &mut dyn Watched,
    args: &[OsString],
    limits: Limits,
    stopped: &dyn Fn() -> bool,
) -> Option<Recovery> {
    let verdict = await_ready(handoff, watched, limits, stopped);
    match verdict {
        Verdict::Ready { version } => {
            tracing::info!(%version, "the restarted reind is serving");
            None
        }
        Verdict::Stopped => {
            // It may have got the stop too: let it end on its own first.
            watched.ask_to_stop();
            watched.end_within(STOP_GRACE);
            if stopped_itself(handoff, watched.pid()) {
                // Its own stop, not a failed start: it passed the check and
                // may have migrated the data folder, so it stays installed
                // for the next start, as on Windows. Nothing is started.
                tracing::info!(
                    target_version = %handoff.target_version,
                    "the updated reind was told to stop before it served; it stays installed"
                );
                return Some(Recovery::Failed);
            }
            Some(recover(handoff, args, &|| false))
        }
        Verdict::Exited => {
            tracing::error!(?verdict, "the updated reind did not start serving");
            Some(recover(handoff, args, &|| !stopped()))
        }
        Verdict::TimedOut => {
            tracing::error!(?verdict, "the updated reind did not start serving");
            watched.end();
            Some(recover(handoff, args, &|| !stopped()))
        }
    }
}

/// Starts `program` as a new process that outlives this one, with an empty
/// stdin. `ready` names the file it says it serves in; `handoff` makes its
/// data-folder lock wait for this process (Windows).
pub fn start_detached(
    program: &Path,
    args: &[OsString],
    ready: Option<&Path>,
    handoff: bool,
) -> std::io::Result<std::process::Child> {
    let spawn = |flags: u32| {
        let mut command = std::process::Command::new(program);
        command.args(args).stdin(std::process::Stdio::null());
        if let Some(ready) = ready {
            command.env(READY_ENV, ready);
        }
        if handoff {
            command.env(HANDOFF_ENV, std::process::id().to_string());
        }
        if let Some(launcher) = super::launch_env().windows_launcher {
            command.env(crate::service::WINDOWS_LAUNCHER_ENV, launcher);
        }
        // Taken out of this process's environment at startup (ADR-231): the
        // pairing secret and the service's log file, so a standalone daemon
        // restarted in place keeps writing its capped log (its stdout and
        // stderr are null here).
        command.envs(crate::daemon::restart_env());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(flags);
        }
        #[cfg(not(windows))]
        let _ = flags;
        command.spawn()
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        };
        // Out of this process's job, so it outlives this process even when
        // the job ends with it; a job that forbids that still lets it start
        // inside.
        spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
    }
    #[cfg(not(windows))]
    {
        spawn(0)
    }
}

/// A child this process started.
pub struct ChildWatched(pub std::process::Child);

impl Watched for ChildWatched {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn exited(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }

    fn end(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Another process, by its id (the Unix watcher follows the daemon).
#[cfg(unix)]
pub struct PidWatched(pub u32);

#[cfg(unix)]
impl Watched for PidWatched {
    fn pid(&self) -> u32 {
        self.0
    }

    fn exited(&mut self) -> bool {
        let Ok(pid) = libc::pid_t::try_from(self.0) else {
            return true;
        };
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        // An ended process its parent has not reaped yet still answers.
        #[cfg(target_os = "linux")]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some(state) = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
        {
            return state == "Z" || state == "X";
        }
        false
    }

    fn ask_to_stop(&mut self) {
        let Ok(pid) = libc::pid_t::try_from(self.0) else {
            return;
        };
        if !self.exited() {
            // SAFETY: plain signal to a process id.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }

    fn end(&mut self) {
        let Ok(pid) = libc::pid_t::try_from(self.0) else {
            return;
        };
        // SAFETY: plain kill of a process id.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.exited() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }
}

/// Tells this daemon's watcher that it stopped instead of handing over: the
/// watcher puts the previous binary back and starts nothing (Unix; on
/// Windows nothing watches before [`restart`]).
pub fn stand_down(handoff: &Handoff) {
    #[cfg(unix)]
    match write_note(
        &handoff.handover,
        &HandoverNote {
            pid: std::process::id(),
            kind: HandoverKind::Stop,
        },
    ) {
        Ok(()) => tracing::info!("stopped during an update; the previous version goes back"),
        Err(error) => {
            tracing::warn!(%error, "could not tell the restart watcher about the stop");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = handoff;
        tracing::info!("stopped during an update; the next start runs the installed reind");
    }
}

/// What a restart in place does next (Unix).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Hand over and `exec` the update.
    Exec,
    /// Put the previous binary back and become it.
    Previous,
    /// Stop: start nothing.
    Stop,
}

/// The next step of a restart in place: a stop wins over everything, and only
/// an update something watches is started.
pub fn next_step(stopped: bool, watcher_alive: bool) -> Step {
    if stopped {
        Step::Stop
    } else if watcher_alive {
        Step::Exec
    } else {
        Step::Previous
    }
}

/// Restarts this process on the binary the commit installed. Never returns.
///
/// Called by `serve` after its shutdown, unless a stop signal arrived
/// meanwhile. `signal`'s stop is read again before every step ([`next_step`])
/// and taken with the handover note, and a stop then ends the process instead
/// ([`stand_down`]).
pub fn restart(handoff: &Handoff, signal: &super::RestartSignal) -> ! {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let _ = std::fs::remove_file(&handoff.ready);
    let stop = || -> ! {
        stand_down(handoff);
        std::process::exit(0);
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let previous = |why: &str| -> ! {
            // Put the previous binary back and become it. Its ready note
            // (its own version) tells a watcher to stand down. A stop that
            // came meanwhile still wins: nothing is started.
            tracing::error!("{why}; putting the previous reind back");
            if next_step(signal.stopping(), false) == Step::Stop {
                stop();
            }
            let gave_back = give_back(handoff);
            if next_step(signal.stopping(), false) == Step::Stop {
                stop();
            }
            if gave_back.is_ok() {
                let error = std::process::Command::new(&handoff.current)
                    .args(&args)
                    .env(READY_ENV, &handoff.ready)
                    .envs(crate::daemon::restart_env())
                    .exec();
                tracing::error!(%error, "the previous reind did not start either");
            }
            std::process::exit(crate::service::RESTART_EXIT_CODE);
        };
        // Only a watched update is started: the watcher said it watches at
        // the commit, and must still be that process.
        let watched = handoff.watcher.as_ref().is_some_and(watcher_alive);
        match next_step(signal.stopping(), watched) {
            Step::Stop => stop(),
            Step::Previous => previous("the restart watcher is gone"),
            Step::Exec => {}
        }
        let note = HandoverNote {
            pid: std::process::id(),
            kind: HandoverKind::Exec,
        };
        match signal.hand_over(|| write_note(&handoff.handover, &note)) {
            super::HandedOver::Written => {}
            super::HandedOver::Stopped => stop(),
            super::HandedOver::Failed(error) => previous(&format!(
                "could not hand over to the restart watcher: {error}"
            )),
        }
        // A stop from here on leaves the stop note over this one, and the
        // watcher stops the update before it serves.
        let error = std::process::Command::new(&handoff.current)
            .args(&args)
            .env(READY_ENV, &handoff.ready)
            .envs(crate::daemon::restart_env())
            .exec();
        previous(&format!("the updated reind did not start: {error}"));
    }
    #[cfg(not(unix))]
    {
        let stopped = || signal.stopping();
        if stopped() {
            stop();
        }
        let code = match start_detached(&handoff.current, &args, Some(&handoff.ready), true) {
            Ok(child) => {
                let mut watched = ChildWatched(child);
                match follow(handoff, &mut watched, &args, Limits::DEFAULT, &stopped) {
                    None => 0,
                    Some(recovery) => recovery_exit(recovery),
                }
            }
            Err(error) => {
                tracing::error!(%error, "the updated reind did not start");
                recovery_exit(recover(handoff, &args, &|| !stopped()))
            }
        };
        std::process::exit(code);
    }
}

#[cfg(not(unix))]
fn recovery_exit(recovery: Recovery) -> i32 {
    match recovery {
        Recovery::Restarted => 0,
        Recovery::Failed => crate::service::RESTART_EXIT_CODE,
    }
}

/// The arguments of [`WATCH_COMMAND`].
#[derive(Clone, Debug, clap::Args)]
pub struct WatchArgs {
    /// Start the watcher as its own process and return once it says it
    /// watches, so it is not left a child of the daemon it watches.
    #[arg(long)]
    pub detach: bool,
    /// The daemon's process id.
    #[arg(long)]
    pub pid: u32,
    /// The install path.
    #[arg(long)]
    pub current: PathBuf,
    /// The version installed there.
    #[arg(long)]
    pub target_version: String,
    /// The version the daemon ran before.
    #[arg(long)]
    pub from_version: String,
    /// The SHA-256 of the installed binary.
    #[arg(long)]
    pub target_sha256: String,
    /// The install record.
    #[arg(long)]
    pub record: PathBuf,
    /// The ready note's file.
    #[arg(long)]
    pub ready: PathBuf,
    /// The handover note's file.
    #[arg(long)]
    pub handover: PathBuf,
    /// Where the watcher says it watches.
    #[arg(long)]
    pub ack: PathBuf,
    /// Seconds to wait for the started note.
    #[arg(long, default_value_t = READY_TIMEOUT.as_secs())]
    pub timeout_secs: u64,
    /// Seconds to wait for the serving note once it started.
    #[arg(long, default_value_t = STARTED_TIMEOUT.as_secs())]
    pub started_timeout_secs: u64,
    /// Seconds to wait for the handover.
    #[arg(long, default_value_t = HANDOVER_TIMEOUT.as_secs())]
    pub handover_timeout_secs: u64,
    /// The daemon's own arguments, to start the previous version with.
    #[arg(last = true)]
    pub args: Vec<OsString>,
}

impl WatchArgs {
    #[cfg(any(unix, test))]
    fn for_handoff(handoff: &Handoff, pid: u32, args: &[OsString]) -> Self {
        Self {
            detach: true,
            pid,
            current: handoff.current.clone(),
            target_version: handoff.target_version.clone(),
            from_version: handoff.from_version.clone(),
            target_sha256: handoff.target_sha256.clone(),
            record: handoff.record.clone(),
            ready: handoff.ready.clone(),
            handover: handoff.handover.clone(),
            ack: handoff.ack.clone(),
            timeout_secs: READY_TIMEOUT.as_secs(),
            started_timeout_secs: STARTED_TIMEOUT.as_secs(),
            handover_timeout_secs: HANDOVER_TIMEOUT.as_secs(),
            args: args.to_vec(),
        }
    }

    #[cfg(any(unix, test))]
    fn handoff(&self) -> Handoff {
        Handoff {
            current: self.current.clone(),
            target_version: self.target_version.clone(),
            from_version: self.from_version.clone(),
            target_sha256: self.target_sha256.clone(),
            record: self.record.clone(),
            ready: self.ready.clone(),
            handover: self.handover.clone(),
            ack: self.ack.clone(),
            watcher: None,
            owner: None,
        }
    }

    fn to_args(&self, detach: bool) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![WATCH_COMMAND.into()];
        if detach {
            args.push("--detach".into());
        }
        for (flag, value) in [
            ("--pid", OsString::from(self.pid.to_string())),
            ("--current", self.current.clone().into()),
            ("--target-version", self.target_version.clone().into()),
            ("--from-version", self.from_version.clone().into()),
            ("--target-sha256", self.target_sha256.clone().into()),
            ("--record", self.record.clone().into()),
            ("--ready", self.ready.clone().into()),
            ("--handover", self.handover.clone().into()),
            ("--ack", self.ack.clone().into()),
            ("--timeout-secs", self.timeout_secs.to_string().into()),
            (
                "--started-timeout-secs",
                self.started_timeout_secs.to_string().into(),
            ),
            (
                "--handover-timeout-secs",
                self.handover_timeout_secs.to_string().into(),
            ),
        ] {
            args.push(flag.into());
            args.push(value);
        }
        args.push("--".into());
        args.extend(self.args.iter().cloned());
        args
    }
}

/// Starts the watcher for a restart in place, from the backup of the
/// running binary (the previous version's code), while this daemon still
/// serves. Returns the watcher's note once the watcher itself said it
/// watches; `None` where nothing watches before the restart (Windows).
///
/// A failure leaves no watcher behind; the caller puts the previous binary
/// back and keeps serving.
pub fn start_watcher(handoff: &Handoff) -> anyhow::Result<Option<WatcherNote>> {
    #[cfg(unix)]
    {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        start_watcher_within(handoff, &args, ACK_TIMEOUT).map(Some)
    }
    #[cfg(not(unix))]
    {
        let _ = handoff;
        Ok(None)
    }
}

#[cfg(unix)]
fn start_watcher_within(
    handoff: &Handoff,
    args: &[OsString],
    wait: Duration,
) -> anyhow::Result<WatcherNote> {
    for stale in [&handoff.handover, &handoff.ack, &handoff.ready] {
        let _ = std::fs::remove_file(stale);
    }
    let watch = WatchArgs::for_handoff(handoff, std::process::id(), args);
    let previous = crate::update::previous_binary_path(&handoff.current);
    let mut launcher = std::process::Command::new(&previous)
        .args(watch.to_args(true))
        .envs(crate::daemon::restart_env())
        .stdin(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {}", previous.display()))?;
    let acknowledged = || read_note::<WatcherNote>(&handoff.ack).filter(watcher_alive);
    let deadline = Instant::now() + wait;
    let result = loop {
        match launcher.try_wait() {
            Ok(Some(status)) if !status.success() => {
                break Err(anyhow::anyhow!("the restart watcher exited with {status}"));
            }
            Ok(Some(_)) => {
                break acknowledged()
                    .ok_or_else(|| anyhow::anyhow!("the restart watcher did not say it watches"));
            }
            Ok(None) => {}
            Err(error) => break Err(error).context("could not wait for the restart watcher"),
        }
        if Instant::now() >= deadline {
            let _ = launcher.kill();
            let _ = launcher.wait();
            break Err(anyhow::anyhow!("the restart watcher did not start in time"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if result.is_err() {
        // A watcher that says so after the commit gave up must not act on
        // a restart that will not happen.
        if let Some(note) = read_note::<WatcherNote>(&handoff.ack) {
            PidWatched(note.pid).end();
        }
        let _ = std::fs::remove_file(&handoff.ack);
    }
    result
}

/// [`WATCH_COMMAND`]: follows a daemon restarting in place until it says it
/// serves, and puts the previous version back when it does not.
pub async fn watch_main(args: WatchArgs) -> anyhow::Result<()> {
    if args.detach {
        return launch_watcher(&args);
    }
    #[cfg(unix)]
    {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::signal::unix::{SignalKind, signal};

        // A stop (Ctrl+C in the terminal, the unit stopping) during the
        // handoff ends the update: the previous binary goes back and nothing
        // is started. Listened for before saying it watches, for the whole
        // watch.
        // A hangup stops it as it stops the daemon, unless the daemon was
        // started to ignore one (`nohup`): then the watcher ignores it too,
        // and a closed terminal never stops a healthy update.
        let stopped = Arc::new(AtomicBool::new(false));
        let mut kinds = vec![SignalKind::terminate(), SignalKind::interrupt()];
        if !hangup_ignored() {
            kinds.push(SignalKind::hangup());
        }
        for kind in kinds {
            let mut stream = signal(kind).context("could not listen for a stop")?;
            let stopped = Arc::clone(&stopped);
            tokio::spawn(async move {
                stream.recv().await;
                stopped.store(true, Ordering::SeqCst);
            });
        }
        let note = WatcherNote::own();
        let me = note.pid;
        write_note(&args.ack, &note)
            .with_context(|| format!("could not write {}", args.ack.display()))?;
        let mut handoff = args.handoff();
        handoff.owner = Some(me);
        let limits = Limits {
            ready: Duration::from_secs(args.timeout_secs),
            started: Duration::from_secs(args.started_timeout_secs),
        };
        let handover_timeout = Duration::from_secs(args.handover_timeout_secs);
        let pid = args.pid;
        let daemon_args = args.args.clone();
        let ack = args.ack.clone();
        let mine = move || read_note::<WatcherNote>(&ack).is_some_and(|note| note.pid == me);
        let watching = mine.clone();
        tokio::task::spawn_blocking(move || {
            let mine = watching;
            // Another commit's watcher took over: this one does nothing.
            let stopped = || stopped.load(Ordering::SeqCst);
            let mut watched = PidWatched(pid);
            let handover = await_handover(&handoff, &mut watched, handover_timeout, &stopped);
            if !mine() {
                return;
            }
            match handover {
                Handover::Exec => {}
                Handover::Stopped => {
                    recover(&handoff, &daemon_args, &|| false);
                    return;
                }
                Handover::Exited => {
                    tracing::error!("reind ended during its update without starting it");
                    recover(&handoff, &daemon_args, &|| !stopped());
                    return;
                }
                Handover::TimedOut => {
                    // The old daemon still runs: nothing to start, but the
                    // update it never started does not stay installed.
                    tracing::error!("reind did not hand over to its update in time");
                    let _ = give_back(&handoff);
                    return;
                }
            }
            follow(&handoff, &mut watched, &daemon_args, limits, &stopped);
        })
        .await?;
        if mine() {
            let _ = std::fs::remove_file(&args.ack);
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("only Unix restarts in place through a watcher")
    }
}

/// Whether this process started with hangups ignored (`nohup`).
#[cfg(unix)]
fn hangup_ignored() -> bool {
    // SAFETY: reads the current disposition only; nothing is changed.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut current) == 0
            && current.sa_sigaction == libc::SIG_IGN
    }
}

/// `--detach`: starts the real watcher as its own process and returns once
/// that process says it watches; fails when it ends or stays silent first.
fn launch_watcher(args: &WatchArgs) -> anyhow::Result<()> {
    let program = std::env::current_exe().context("could not find the watcher's binary")?;
    let mut child = std::process::Command::new(program)
        .args(args.to_args(false))
        .envs(crate::daemon::restart_env())
        .stdin(std::process::Stdio::null())
        .spawn()
        .context("could not start the watcher")?;
    let deadline = Instant::now() + LAUNCH_ACK_TIMEOUT;
    loop {
        if read_note::<WatcherNote>(&args.ack).is_some_and(|note| note.pid == child.id()) {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            anyhow::bail!("the watcher ended before it watched ({status})");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("the watcher did not say it watches in time");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Checks that the binary now at `current` runs and is `version`, before
/// this daemon stops for it. Its `--version` takes the installation lock's
/// path through startup recovery, which leaves everything alone while the
/// caller still holds that lock.
pub fn verify(current: &Path, version: &str) -> anyhow::Result<()> {
    let output = version_output(current)?;
    if !output.split_whitespace().any(|word| word == version) {
        anyhow::bail!(
            "it reports {:?}, not {version}",
            output.trim().lines().next().unwrap_or_default()
        );
    }
    Ok(())
}

/// The version the reind at `binary` says it is (`reind 2.6.0`).
pub fn reported_version(binary: &Path) -> anyhow::Result<String> {
    let output = version_output(binary)?;
    output
        .split_whitespace()
        .nth(1)
        .map(str::to_owned)
        .with_context(|| format!("{} reports no version", binary.display()))
}

/// What the reind at `binary` prints for `--version`.
fn version_output(binary: &Path) -> anyhow::Result<String> {
    use std::io::Read as _;
    let mut child = std::process::Command::new(binary)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {}", binary.display()))?;
    let deadline = Instant::now() + VERIFY_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().context("could not wait for it")? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("it did not answer --version in time");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut output);
    }
    if !status.success() {
        anyhow::bail!("--version exited with {status}");
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Supervision;

    #[test]
    fn only_a_service_that_restarts_keeps_the_service_restart() {
        assert_eq!(
            restart_mode(Supervision::Started { restarts: true }),
            RestartMode::Service
        );
        assert_eq!(
            restart_mode(Supervision::Started { restarts: false }),
            RestartMode::InPlace
        );
        assert_eq!(restart_mode(Supervision::NotStarted), RestartMode::InPlace);
    }

    #[test]
    fn the_watcher_gets_every_value_back_and_the_daemon_arguments_verbatim() {
        use clap::Parser as _;
        let handoff = Handoff::new(
            "/opt/rein/reind".into(),
            "9.9.9".into(),
            "9.9.8".into(),
            "ab".into(),
            "/srv/rein/host-update.json".into(),
        );
        let mut watch = WatchArgs::for_handoff(
            &handoff,
            42,
            &["--data-dir".into(), "/srv/rein".into(), "serve".into()],
        );
        watch.timeout_secs = 7;
        watch.started_timeout_secs = 8;
        watch.handover_timeout_secs = 9;
        let mut argv: Vec<OsString> = vec!["reind".into()];
        argv.extend(watch.to_args(true));
        let cli = crate::Cli::try_parse_from(argv).expect("parses");
        let Some(crate::cli::Command::RestartWatch(parsed)) = cli.command else {
            panic!("not the watcher");
        };
        assert!(parsed.detach);
        assert_eq!(parsed.handoff(), handoff);
        assert_eq!(parsed.timeout_secs, 7);
        assert_eq!(parsed.started_timeout_secs, 8);
        assert_eq!(parsed.handover_timeout_secs, 9);
        assert_eq!(parsed.args, watch.args);
    }

    /// The previous build ("old") and the update ("new") as shell scripts
    /// that act like reind: `--version` prints the version, anything else
    /// serves according to `serve`. `old` notes its arguments when it starts.
    #[cfg(unix)]
    struct Install {
        dir: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl Install {
        fn new(serve: &str) -> (Self, Handoff) {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = tempfile::tempdir().unwrap();
            let current = dir.path().join("reind");
            let started = dir.path().join("old-started");
            let script = |version: &str, serve: &str| {
                format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo \"reind {version}\"; exit 0; fi\n{serve}\n"
                )
            };
            let old = script(
                "1.0.0",
                &format!("echo \"$@\" > '{}'\nexit 0", started.display()),
            );
            let new = script("2.0.0", serve);
            let previous = crate::update::previous_binary_path(&current);
            for (path, body) in [(&current, &new), (&previous, &old)] {
                std::fs::write(path, body).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let handoff = Handoff::new(
                current.clone(),
                "2.0.0".into(),
                "1.0.0".into(),
                crate::update::sha256_hex(new.as_bytes()),
                dir.path().join(super::super::standalone::RECORD_FILE),
            );
            (Self { dir }, handoff)
        }

        fn start_new(&self, handoff: &Handoff) -> ChildWatched {
            ChildWatched(
                start_detached(
                    &handoff.current,
                    &["--data-dir".into(), "/srv/rein".into(), "serve".into()],
                    Some(&handoff.ready),
                    false,
                )
                .unwrap(),
            )
        }

        fn old_started(&self) -> Option<String> {
            let path = self.dir.path().join("old-started");
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    return Some(text.trim().to_owned());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            None
        }
    }

    /// The update answers `--version` and then fails to serve (a database
    /// it cannot open, an argument it rejects): the watcher sees it end, the
    /// previous binary goes back, is started with the same arguments, and
    /// the record says 2.0.0 did not apply.
    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_exits_before_serving_is_rolled_back_and_the_old_one_serves() {
        let (install, handoff) = Install::new("exit 3");
        verify(&handoff.current, "2.0.0").expect("the smoke test passes");
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(&handoff, &mut watched, within(10_000), &|| false);
        assert_eq!(verdict, Verdict::Exited);
        assert_eq!(
            recover(
                &handoff,
                &["--data-dir".into(), "/srv/rein".into(), "serve".into()],
                &|| true
            ),
            Recovery::Restarted
        );
        assert_eq!(
            install.old_started().as_deref(),
            Some("--data-dir /srv/rein serve")
        );
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
        assert_eq!(
            super::super::standalone::read_not_applied(&handoff.record, "1.0.0").as_deref(),
            Some("2.0.0")
        );
    }

    /// The update answers `--version` and then hangs before it serves: the
    /// watcher gives up at its limit, ends it, and the previous one serves.
    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_hangs_before_serving_is_ended_and_rolled_back() {
        let (install, handoff) = Install::new("exec sleep 600");
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(&handoff, &mut watched, within(600), &|| false);
        assert_eq!(verdict, Verdict::TimedOut);
        watched.end();
        assert!(watched.exited());
        assert_eq!(recover(&handoff, &[], &|| true), Recovery::Restarted);
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
    }

    /// A new binary that says it serves keeps its place.
    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_says_it_serves_is_kept() {
        let (install, handoff) = Install::new(
            "printf '{\"pid\":%s,\"version\":\"2.0.0\"}' $$ > \"$REIN_RESTART_READY\"\nexec sleep 600",
        );
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(&handoff, &mut watched, within(10_000), &|| false);
        assert_eq!(
            verdict,
            Verdict::Ready {
                version: "2.0.0".into()
            }
        );
        watched.end();
        verify(&handoff.current, "2.0.0").expect("still the update");
    }

    /// A stop during the handoff puts the previous binary back and starts
    /// nothing.
    #[cfg(unix)]
    #[test]
    fn a_stop_during_the_handoff_rolls_back_and_starts_nothing() {
        let (install, handoff) = Install::new("exec sleep 600");
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(&handoff, &mut watched, within(10_000), &|| true);
        assert_eq!(verdict, Verdict::Stopped);
        watched.end();
        assert_eq!(recover(&handoff, &[], &|| false), Recovery::Failed);
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
        assert!(
            !install.dir.path().join("old-started").exists(),
            "nothing started"
        );
    }

    /// Opus r4 P2-2: an update told to stop before it served (it may have
    /// migrated the data folder by then) says so and is kept for the next
    /// start, as on Windows; nothing is started. A stop it never took
    /// itself still puts the previous version back.
    #[cfg(unix)]
    #[test]
    fn an_update_that_took_a_stop_itself_stays_installed() {
        let said_stopped = "printf '{\"pid\":%s,\"version\":\"2.0.0\",\"stage\":\"stopped\"}' $$ > \"$REIN_RESTART_READY\"";
        // It says so and ends while the watcher waits.
        let (install, handoff) = Install::new(&format!("{said_stopped}\nexit 0"));
        let mut watched = install.start_new(&handoff);
        assert_eq!(
            follow(&handoff, &mut watched, &[], within(10_000), &|| false),
            Some(Recovery::Failed),
            "nothing started"
        );
        verify(&handoff.current, "2.0.0").expect("the update stays installed");
        assert!(!install.dir.path().join("old-started").exists());

        // The stop reached both: the watcher first, the update's note after.
        let (install, handoff) = Install::new(&format!("sleep 0.3\n{said_stopped}\nexit 0"));
        let mut watched = install.start_new(&handoff);
        assert_eq!(
            follow(&handoff, &mut watched, &[], within(10_000), &|| true),
            Some(Recovery::Failed)
        );
        verify(&handoff.current, "2.0.0").expect("the update stays installed");
        assert!(!install.dir.path().join("old-started").exists());

        // A stop the update never said it took: the previous version goes back.
        let (install, handoff) = Install::new("sleep 0.3\nexit 0");
        let mut watched = install.start_new(&handoff);
        assert_eq!(
            follow(&handoff, &mut watched, &[], within(10_000), &|| true),
            Some(Recovery::Failed)
        );
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
        assert!(!install.dir.path().join("old-started").exists());
    }

    /// Giving back never undoes another install: once the install path holds
    /// something other than the target, it is left alone.
    #[cfg(unix)]
    #[test]
    fn giving_back_leaves_another_install_alone() {
        let (_install, handoff) = Install::new("exit 0");
        std::fs::write(&handoff.current, "#!/bin/sh\necho reind 3.0.0\n").unwrap();
        assert_eq!(give_back(&handoff).unwrap(), GaveBack::NotOurs);
        assert!(
            crate::update::previous_binary_path(&handoff.current).exists(),
            "the backup is untouched"
        );
    }

    /// The Unix watcher follows its parent by process id, and sees it end
    /// even before anything reaps it.
    #[cfg(unix)]
    #[test]
    fn a_watched_process_id_ends_when_the_process_does() {
        let mut child = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let mut watched = PidWatched(child.id());
        assert!(!watched.exited());
        watched.end();
        assert!(watched.exited(), "ended, though not reaped yet");
        let _ = child.wait();
    }

    /// Limits where only the first one matters.
    fn within(millis: u64) -> Limits {
        Limits {
            ready: Duration::from_millis(millis),
            started: Duration::from_millis(millis),
        }
    }

    /// A process as the watcher sees it, with every `end` counted.
    struct Seen {
        pid: u32,
        exited: bool,
        ends: usize,
    }

    impl Watched for Seen {
        fn pid(&self) -> u32 {
            self.pid
        }

        fn exited(&mut self) -> bool {
            self.exited
        }

        fn end(&mut self) {
            self.ends += 1;
            self.exited = true;
        }
    }

    fn handoff_in(dir: &Path) -> Handoff {
        Handoff::new(
            dir.join("reind"),
            "2.0.0".into(),
            "1.0.0".into(),
            "ab".into(),
            dir.join(super::super::standalone::RECORD_FILE),
        )
    }

    /// Opus r2 nit: a ready note left from an earlier restart carries the
    /// same PID after an `exec`; only the update's version, or the previous
    /// version the daemon went back to itself, counts.
    #[test]
    fn only_a_ready_note_for_the_update_or_the_previous_version_counts() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let note = |version: &str| ReadyNote {
            pid: 77,
            version: version.into(),
            stage: Stage::Serving,
        };
        let mut watched = Seen {
            pid: 77,
            exited: false,
            ends: 0,
        };
        write_note(&handoff.ready, &note("0.9.0")).unwrap();
        assert_eq!(
            await_ready(&handoff, &mut watched, within(300), &|| false),
            Verdict::TimedOut
        );
        write_note(&handoff.ready, &note("1.0.0")).unwrap();
        assert_eq!(
            await_ready(&handoff, &mut watched, within(300), &|| false),
            Verdict::Ready {
                version: "1.0.0".into()
            }
        );
        write_note(&handoff.ready, &note("2.0.0")).unwrap();
        assert_eq!(
            await_ready(&handoff, &mut watched, within(300), &|| false),
            Verdict::Ready {
                version: "2.0.0".into()
            }
        );
    }

    /// Opus r2 nit: once the new daemon holds its data folder (a migration
    /// may run), it is not killed at the short limit while it lives.
    #[test]
    fn a_daemon_that_started_gets_the_longer_limit_while_it_lives() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let limits = Limits {
            ready: Duration::from_millis(300),
            started: Duration::from_secs(10),
        };
        let mut watched = Seen {
            pid: 77,
            exited: false,
            ends: 0,
        };
        write_note(
            &handoff.ready,
            &ReadyNote {
                pid: 77,
                version: "2.0.0".into(),
                stage: Stage::Started,
            },
        )
        .unwrap();
        let ready = handoff.ready.clone();
        let serves = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            write_note(
                &ready,
                &ReadyNote {
                    pid: 77,
                    version: "2.0.0".into(),
                    stage: Stage::Serving,
                },
            )
            .unwrap();
        });
        assert_eq!(
            await_ready(&handoff, &mut watched, limits, &|| false),
            Verdict::Ready {
                version: "2.0.0".into()
            },
            "waited past the short limit"
        );
        serves.join().unwrap();

        // One that started and then ended is still caught at once.
        std::fs::remove_file(&handoff.ready).unwrap();
        write_note(
            &handoff.ready,
            &ReadyNote {
                pid: 77,
                version: "2.0.0".into(),
                stage: Stage::Started,
            },
        )
        .unwrap();
        watched.exited = true;
        let begun = Instant::now();
        assert_eq!(
            await_ready(&handoff, &mut watched, limits, &|| false),
            Verdict::Exited
        );
        assert!(begun.elapsed() < Duration::from_secs(5));
    }

    /// GPT r2 P2-1: Ctrl+C reaches the daemon and the watcher together. When
    /// the watcher sees the process gone before its own flag is set, the stop
    /// still wins: nothing is started again.
    #[test]
    fn a_stop_that_lands_just_after_the_exit_still_wins() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let begun = Instant::now();
        let stopped = || begun.elapsed() > Duration::from_millis(150);
        let mut watched = Seen {
            pid: 77,
            exited: true,
            ends: 0,
        };
        assert_eq!(
            await_ready(&handoff, &mut watched, within(10_000), &stopped),
            Verdict::Stopped
        );
        let begun = Instant::now();
        let stopped = || begun.elapsed() > Duration::from_millis(150);
        assert_eq!(
            await_handover(&handoff, &mut watched, Duration::from_secs(10), &stopped),
            Handover::Stopped
        );
        // A stop and a serving note: the update serves, and is kept.
        write_note(
            &handoff.ready,
            &ReadyNote {
                pid: 77,
                version: "2.0.0".into(),
                stage: Stage::Serving,
            },
        )
        .unwrap();
        assert!(matches!(
            await_ready(&handoff, &mut watched, within(10_000), &|| true),
            Verdict::Ready { .. }
        ));
    }

    /// Opus r2 nit: a process that already ended is not killed again (its
    /// PID may be someone else's by then).
    #[test]
    fn a_process_that_ended_is_not_ended_again() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let mut watched = Seen {
            pid: 77,
            exited: true,
            ends: 0,
        };
        assert_eq!(
            follow(&handoff, &mut watched, &[], within(10_000), &|| false),
            Some(Recovery::Failed),
            "nothing to put back here"
        );
        assert_eq!(watched.ends, 0);
    }

    /// The old daemon's handover: an `exec` note moves on, a stop note means
    /// stop, and an end with neither is an end.
    #[test]
    fn the_handover_follows_the_old_daemons_note() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let mut alive = Seen {
            pid: 77,
            exited: false,
            ends: 0,
        };
        let note = |pid, kind| write_note(&handoff.handover, &HandoverNote { pid, kind }).unwrap();
        note(78, HandoverKind::Exec);
        assert_eq!(
            await_handover(&handoff, &mut alive, Duration::from_millis(300), &|| false),
            Handover::TimedOut,
            "another process's note"
        );
        note(77, HandoverKind::Exec);
        assert_eq!(
            await_handover(&handoff, &mut alive, Duration::from_secs(10), &|| false),
            Handover::Exec
        );
        note(77, HandoverKind::Stop);
        assert_eq!(
            await_handover(&handoff, &mut alive, Duration::from_secs(10), &|| false),
            Handover::Stopped
        );
        std::fs::remove_file(&handoff.handover).unwrap();
        let mut gone = Seen {
            pid: 77,
            exited: true,
            ends: 0,
        };
        assert_eq!(
            await_handover(&handoff, &mut gone, Duration::from_secs(10), &|| false),
            Handover::Exited
        );
    }

    /// GPT r2 P1-3: the commit needs the watcher itself to say it watches.
    /// A helper that fails, a launcher that returns without its watcher
    /// saying so, and one that hangs all fail the start; a watcher that says
    /// so is returned.
    #[cfg(unix)]
    #[test]
    fn a_restart_is_watched_only_once_the_watcher_itself_says_so() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let previous = crate::update::previous_binary_path(&handoff.current);
        let helper = |body: &str| {
            std::fs::write(&previous, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&previous, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let start = |wait_ms| {
            start_watcher_within(&handoff, &[], Duration::from_millis(wait_ms))
                .map_err(|error| format!("{error:#}"))
        };

        helper("exit 1");
        let error = start(5_000).unwrap_err();
        assert!(error.contains("exited with"), "{error}");

        // The launcher returns as if its watcher started, but the watcher
        // ended before it said it watches.
        helper("exit 0");
        let error = start(5_000).unwrap_err();
        assert!(error.contains("did not say it watches"), "{error}");

        helper("exec sleep 600");
        let error = start(300).unwrap_err();
        assert!(error.contains("in time"), "{error}");

        // A watcher that says it watches and is still there.
        helper(
            "while [ $# -gt 0 ]; do [ \"$1\" = --ack ] && ack=\"$2\"; shift; done\n\
             sleep 600 &\n\
             printf '{\"pid\":%s}' $! > \"$ack\"",
        );
        let watcher = start(5_000).expect("the watcher said it watches");
        assert!(watcher_alive(&watcher));
        let mut process = PidWatched(watcher.pid);
        assert!(!process.exited());
        process.end();

        // One that said so and then ended does not count.
        helper(
            "while [ $# -gt 0 ]; do [ \"$1\" = --ack ] && ack=\"$2\"; shift; done\n\
             printf '{\"pid\":%s}' $$ > \"$ack\"",
        );
        let error = start(5_000).unwrap_err();
        assert!(error.contains("did not say it watches"), "{error}");
        assert!(!handoff.ack.exists(), "no acknowledgement is left behind");
    }

    /// Opus r3 P2-1: a stop wins over a missing watcher, so the previous
    /// daemon is not `exec`ed after Ctrl+C; only a watched update is started.
    #[test]
    fn a_stop_wins_over_a_missing_watcher_and_only_a_watched_update_starts() {
        assert_eq!(next_step(true, false), Step::Stop, "watcher gone, stopped");
        assert_eq!(next_step(true, true), Step::Stop);
        assert_eq!(next_step(false, false), Step::Previous);
        assert_eq!(next_step(false, true), Step::Exec);
    }

    /// GPT r3 P2-1 / Opus r3 P2-2: after the handover, a stop note the old
    /// daemon wrote over its `exec` note, or a "stopped" note from the update
    /// itself, is a stop: the update is asked to stop, and nothing starts.
    #[test]
    fn a_late_stop_note_or_a_stopped_update_is_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let mut alive = Seen {
            pid: 77,
            exited: false,
            ends: 0,
        };
        let handover = |kind| {
            write_note(&handoff.handover, &HandoverNote { pid: 77, kind }).unwrap();
        };
        handover(HandoverKind::Exec);
        assert_eq!(
            await_ready(&handoff, &mut alive, within(300), &|| false),
            Verdict::TimedOut,
            "the exec note alone decides nothing"
        );
        handover(HandoverKind::Stop);
        // Even a serving note does not keep an update the old daemon was
        // told to stop before its `exec`.
        write_note(
            &handoff.ready,
            &ReadyNote {
                pid: 77,
                version: "2.0.0".into(),
                stage: Stage::Serving,
            },
        )
        .unwrap();
        assert_eq!(
            await_ready(&handoff, &mut alive, within(10_000), &|| false),
            Verdict::Stopped
        );
        handover(HandoverKind::Exec);
        write_note(
            &handoff.ready,
            &ReadyNote {
                pid: 77,
                version: "2.0.0".into(),
                stage: Stage::Stopped,
            },
        )
        .unwrap();
        let mut gone = Seen {
            pid: 77,
            exited: true,
            ends: 0,
        };
        assert_eq!(
            await_ready(&handoff, &mut gone, within(10_000), &|| false),
            Verdict::Stopped,
            "it ended after saying it stopped: not a failed start"
        );
        assert_eq!(
            follow(&handoff, &mut gone, &[], within(10_000), &|| false),
            Some(Recovery::Failed),
            "nothing started"
        );
    }

    /// Opus r3 nit: a watcher is known by its process id and, where the
    /// system says, its start: a reused id does not pass for it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_watcher_is_its_process_not_just_its_id() {
        let own = WatcherNote::own();
        assert!(own.started.is_some());
        assert!(watcher_alive(&own));
        let reused = WatcherNote {
            pid: own.pid,
            started: own.started.map(|started| started + 1),
        };
        assert!(!watcher_alive(&reused), "another start under the same id");
    }

    /// Opus r3 nit: a watcher whose commit gave up (or that a retry
    /// replaced) waits for the update lock while a retry of the same target
    /// installs; once it gets the lock the acknowledgement names the retry's
    /// watcher, and it leaves the retry's install alone.
    #[cfg(unix)]
    #[test]
    fn a_replaced_watcher_never_undoes_a_retrys_install() {
        let (_install, mut handoff) = Install::new("exit 0");
        handoff.owner = Some(77);
        write_note(
            &handoff.ack,
            &WatcherNote {
                pid: 77,
                started: None,
            },
        )
        .unwrap();
        let retry = crate::update::UpdateLock::try_acquire(&handoff.current)
            .unwrap()
            .expect("the retry holds the lock");
        let stray = {
            let handoff = handoff.clone();
            std::thread::spawn(move || give_back(&handoff))
        };
        std::thread::sleep(Duration::from_millis(300));
        // The retry's watcher says it watches, and the retry lets go.
        write_note(
            &handoff.ack,
            &WatcherNote {
                pid: 88,
                started: None,
            },
        )
        .unwrap();
        drop(retry);
        assert_eq!(stray.join().unwrap().unwrap(), GaveBack::NotOurs);
        verify(&handoff.current, "2.0.0").expect("the retry's install stays");

        // Its own acknowledgement still there: it gives back as before.
        write_note(
            &handoff.ack,
            &WatcherNote {
                pid: 77,
                started: None,
            },
        )
        .unwrap();
        assert_eq!(give_back(&handoff).unwrap(), GaveBack::RolledBack);
    }

    /// The launcher ends its own late watcher before the commit gives up on
    /// the launcher, so no watcher outlives a commit that gave up.
    #[test]
    fn the_launcher_gives_up_before_the_commit_does() {
        assert!(LAUNCH_ACK_TIMEOUT + Duration::from_secs(2) < ACK_TIMEOUT);
    }

    /// The smoke test reads the version the binary prints.
    #[cfg(unix)]
    #[test]
    fn verify_runs_the_new_binary_and_checks_its_version() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("reind");
        std::fs::write(&binary, "#!/bin/sh\necho \"reind 9.8.7\"\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        verify(&binary, "9.8.7").expect("the new binary answers");
        let wrong = verify(&binary, "9.8.8").expect_err("another version");
        assert!(format!("{wrong:#}").contains("9.8.8"), "{wrong:#}");

        std::fs::write(&binary, "#!/bin/sh\nexit 3\n").unwrap();
        assert!(verify(&binary, "9.8.7").is_err());
        assert!(verify(&dir.path().join("missing"), "9.8.7").is_err());
    }
}
