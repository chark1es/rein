//! Whether the shell is on its way out, and how a quit and an update install
//! share that.
//!
//! An update install stops the daemon, hands the bundle to the installer and
//! relaunches. While that runs nothing may undo it: background update checks
//! must not start, a second install must not begin, and a page asking for
//! daemon endpoints must not start the sidecar again. Every one of those
//! reads this state.
//!
//! A quit the person asks for during that handoff (tray Quit, Cmd/Ctrl-Q,
//! Settings' Quit) is deferred rather than allowed: the shell would otherwise
//! exit between the daemon stop and the installer, and the update would never
//! start. The updater's own relaunch goes ahead; if the install fails, the
//! deferred quit is carried out instead of bringing the app back. Closing the
//! window then only hides it, as closing never quits; a failed install
//! brings it back to report the failure.
//!
//! Closing the window is not a quit: it hides or minimizes the window
//! ([`close_target`]) and the daemon keeps running. A quit the shell asks for
//! itself (tray Quit, Cmd/Ctrl-Q, Settings' Quit)
//! stops the daemon before the app exits, not after: [`Quitting::on_exit_requested`].
//! Tauri hands `RunEvent::Exit` to the single-instance plugin first, which
//! lets go of its lock, so a stop that ran only then let a quick reopen
//! start a second shell while the old daemon still held its data directory.
//!
//! Starting the sidecar and stopping it go through one [`SpawnGate`]: the
//! "may it start?" check and the registration of the new process happen
//! under it, and a stop waits there (until its deadline) for a launch in
//! between before it looks for processes. So a spawn can never slip in after
//! a stop has looked: it is either seen by the stop, or stops itself.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const RUNNING: u8 = 0;
/// A real quit is under way.
const QUITTING: u8 = 1;
/// An update install is stopping the daemon and starting the installer.
const HANDOFF: u8 = 2;
/// As [`HANDOFF`], and the person asked to quit meanwhile.
const HANDOFF_EXIT: u8 = 3;

/// The daemon stop that runs before a quit: not started yet.
const EXIT_STOP_PENDING: u8 = 0;
/// Running off the main thread; it exits the app when it ends.
const EXIT_STOP_RUNNING: u8 = 1;
/// Done: the next exit request goes through.
const EXIT_STOP_DONE: u8 = 2;

/// The shell's quit and install state.
#[derive(Default)]
pub struct Quitting {
    state: AtomicU8,
    exit_stop: AtomicU8,
}

/// What `RunEvent::ExitRequested` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStep {
    /// Let the app exit.
    Proceed,
    /// Keep running until the install handoff ends; the quit is remembered.
    Defer,
    /// Hold the exit, stop the daemon off the main thread, call
    /// [`Quitting::exit_stop_done`], then ask to exit again.
    StopDaemonFirst,
    /// Hold the exit: the stop that began earlier exits when it ends.
    AwaitStop,
}

/// What to do with a quit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitRequest {
    /// Let the app exit.
    Proceed,
    /// Keep running until the install handoff ends; the quit is remembered.
    Defer,
}

/// What the window's close button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    /// Close it for real: only while a quit is under way.
    Close,
    /// Hide it and keep running; the tray icon or the Dock brings it back.
    Hide,
    /// Minimize it and keep running; the taskbar brings it back.
    Minimize,
}

/// Where the close button puts the window while the app keeps running.
///
/// Closing the window never stops rein: the daemon and every running turn
/// stay alive, and quitting is its own action (tray Quit, the app menu,
/// Cmd/Ctrl+Q, Settings). The window goes where the person can find it
/// again on this platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseTarget {
    /// "Keep running in tray" is on and the tray icon exists: hidden, and
    /// the tray icon brings it back.
    Tray,
    /// macOS without the tray choice: hidden like any Mac app's closed
    /// window; a Dock click brings it back.
    Dock,
    /// Windows and Linux without a tray: minimized to the taskbar or window
    /// list. Hiding would leave no way back there.
    Taskbar,
}

/// Where closing the window sends it, from the tray choice, whether this run
/// created a tray icon, and whether this is macOS.
pub fn close_target(keep_in_tray: bool, tray_available: bool, macos: bool) -> CloseTarget {
    if keep_in_tray && tray_available {
        CloseTarget::Tray
    } else if macos {
        CloseTarget::Dock
    } else {
        CloseTarget::Taskbar
    }
}

/// What the close button does when the window manager refuses to minimize
/// (some Linux window managers cannot): with a tray icon, hide the window to
/// it, since the tray brings it back; without one, keep the window where it
/// is (Quit or Ctrl+Q closes rein there), because hiding would leave no way
/// back.
pub fn after_failed_minimize(tray_available: bool) -> Option<CloseAction> {
    tray_available.then_some(CloseAction::Hide)
}

impl Quitting {
    fn transition(&self, step: impl Fn(u8) -> u8) -> (u8, u8) {
        let mut current = self.state.load(Ordering::SeqCst);
        loop {
            let next = step(current);
            match self
                .state
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return (current, next),
                Err(actual) => current = actual,
            }
        }
    }

    /// A quit the person or the OS asked for. Deferred while an install is
    /// handing off; otherwise the shell is marked as quitting.
    pub fn request_exit(&self) -> ExitRequest {
        let (_, next) = self.transition(|state| match state {
            RUNNING | QUITTING => QUITTING,
            _ => HANDOFF_EXIT,
        });
        if next == HANDOFF_EXIT {
            ExitRequest::Defer
        } else {
            ExitRequest::Proceed
        }
    }

    /// Starts an install's handoff. Returns `false` when the shell is already
    /// quitting or another install is handing off.
    pub fn begin_handoff(&self) -> bool {
        self.state
            .compare_exchange(RUNNING, HANDOFF, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Ends a handoff whose install failed. Returns `true` when a quit was
    /// deferred meanwhile: the caller exits instead of restoring the app.
    pub fn handoff_failed(&self) -> bool {
        let (before, _) = self.transition(|state| match state {
            HANDOFF_EXIT => QUITTING,
            HANDOFF => RUNNING,
            other => other,
        });
        before == HANDOFF_EXIT
    }

    /// An exit request from Tauri. `restart` is the updater's own relaunch
    /// (`RESTART_EXIT_CODE`), which always goes ahead: the install stopped
    /// the daemon already, and Tauri ignores a prevented restart anyway.
    ///
    /// Any other request is deferred during an install handoff. Otherwise the
    /// first one stops the daemon before the app exits, while the
    /// single-instance lock is still held; requests while that stop runs
    /// wait for it, and the one it makes when done goes through.
    pub fn on_exit_requested(&self, restart: bool) -> ExitStep {
        if restart {
            return ExitStep::Proceed;
        }
        if self.request_exit() == ExitRequest::Defer {
            return ExitStep::Defer;
        }
        match self.exit_stop.compare_exchange(
            EXIT_STOP_PENDING,
            EXIT_STOP_RUNNING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => ExitStep::StopDaemonFirst,
            Err(EXIT_STOP_RUNNING) => ExitStep::AwaitStop,
            Err(_) => ExitStep::Proceed,
        }
    }

    /// The stop before the exit has ended; the next exit request proceeds.
    pub fn exit_stop_done(&self) {
        self.exit_stop.store(EXIT_STOP_DONE, Ordering::SeqCst);
    }

    /// Ends the handoff of an install that failed. Unless a quit was
    /// deferred meanwhile, `restore` brings the window back, `publish`
    /// reports the failure and frees the install action, and only then
    /// `restart` starts the daemon again. `restart` must only start it, not
    /// wait for it: it can wait on a launch that is still stuck in process
    /// creation, and the action must not be held by that.
    ///
    /// Returns `true` when a quit was deferred: the failure is published and
    /// the caller exits instead of bringing the app back.
    pub fn end_failed_handoff(
        &self,
        restore: impl FnOnce(),
        publish: impl FnOnce(),
        restart: impl FnOnce(),
    ) -> bool {
        let exit_now = self.handoff_failed();
        if !exit_now {
            restore();
        }
        publish();
        if !exit_now {
            restart();
        }
        exit_now
    }

    /// Whether `RunEvent::Exit` still has to stop the daemon: not once the
    /// stop before the exit has run. A sidecar that survived it would only
    /// hold the exit for a second stop budget.
    pub fn exit_stop_needed(&self) -> bool {
        self.exit_stop.load(Ordering::SeqCst) != EXIT_STOP_DONE
    }

    /// Whether a real quit is under way (not an install handoff).
    pub fn is_quitting(&self) -> bool {
        self.state.load(Ordering::SeqCst) == QUITTING
    }

    /// Whether the shell is quitting or handing off to an installer.
    pub fn is_set(&self) -> bool {
        self.state.load(Ordering::SeqCst) != RUNNING
    }

    /// Whether the sidecar may be started: never while quitting or while an
    /// install has stopped it on purpose.
    pub fn may_spawn_sidecar(&self) -> bool {
        !self.is_set()
    }

    /// What the close button does. It never asks to quit: while the app
    /// runs the window goes to `target`, and during an install's handoff it
    /// is hidden (the install relaunches the app or, failing, shows it again).
    /// Only once a quit is under way does it close for real, since keeping
    /// the window would keep the process alive.
    pub fn on_close_requested(&self, target: CloseTarget) -> CloseAction {
        match self.state.load(Ordering::SeqCst) {
            HANDOFF | HANDOFF_EXIT => CloseAction::Hide,
            QUITTING => CloseAction::Close,
            _ => match target {
                CloseTarget::Tray | CloseTarget::Dock => CloseAction::Hide,
                CloseTarget::Taskbar => CloseAction::Minimize,
            },
        }
    }
}

/// Starts in a row, none of which became ready, that one caller waits
/// through before it reports the daemon offline. The supervisor keeps
/// trying after that, more slowly ([`SpawnAttempts::next_at`]).
pub const INLINE_ATTEMPTS: u32 = 3;

/// The wait before the second start of a streak; it doubles with each
/// start that did not become ready (t3code `calculateRestartDelay`).
pub const RESTART_BACKOFF_FIRST: Duration = Duration::from_millis(500);

/// The longest wait between two starts of a streak.
pub const RESTART_BACKOFF_MAX: Duration = Duration::from_secs(10);

/// How long a start counts against [`STARTS_PER_WINDOW`].
pub const CRASH_WINDOW: Duration = Duration::from_secs(5 * 60);

/// The most starts in any [`CRASH_WINDOW`]: a daemon that crashes soon
/// after each start is started again only as the oldest leaves the window.
pub const STARTS_PER_WINDOW: usize = 6;

/// The exit code `reind` uses when its data was written by a newer rein
/// (`rein_daemon::INCOMPATIBLE_DATA_EXIT_CODE`, ADR-220). Starting it again
/// cannot help.
pub const INCOMPATIBLE_DATA_EXIT_CODE: i32 = 78;

/// The exit code `reind` uses when its thread history (`events.db`) is damaged
/// (`rein_daemon::data_compat::DAMAGED_DATA_EXIT_CODE`, ADR-263). It leaves
/// the file as it is, so starting it again cannot help either.
pub const DAMAGED_DATA_EXIT_CODE: i32 = 65;

/// Why the local daemon cannot run until something changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonFailure {
    /// Its data was written by a newer rein: install that version (or a
    /// newer one) again.
    NewerData,
    /// Its thread history (`events.db`) is damaged: restore it, or move it
    /// away to start with an empty one.
    DamagedData,
}

/// What the shell does after its sidecar exited on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterExit {
    /// Start it again, when the attempts allow.
    Restart,
    /// Do not: report this and wait for the person.
    Fail(DaemonFailure),
}

/// What an exit with `code` asks of the shell. Every exit is started again
/// (a crash, a kill, a stop from Activity Monitor) except the ones the
/// daemon marks as permanent.
pub fn after_exit(code: Option<i32>) -> AfterExit {
    match code {
        Some(INCOMPATIBLE_DATA_EXIT_CODE) => AfterExit::Fail(DaemonFailure::NewerData),
        Some(DAMAGED_DATA_EXIT_CODE) => AfterExit::Fail(DaemonFailure::DamagedData),
        _ => AfterExit::Restart,
    }
}

/// Lets one supervisor at a time start the sidecar again (ADR-220).
///
/// An exit that arrives while a supervisor runs is left to it. That supervisor
/// must then not stop just because the daemon answered: the sidecar that
/// answered may have exited between the answer and the release. So every
/// exit of the shell's own sidecar is counted ([`RestartGuard::record_exit`]),
/// the supervisor notes the count before the check that answered
/// ([`RestartGuard::mark`]), and [`RestartGuard::finish_after_ready`] goes on
/// only for an exit after that. An exit the supervisor already saw (a start
/// that failed before another daemon, a launch agent, answered) is behind
/// the mark and never makes it poll a healthy daemon again.
#[derive(Debug, Default)]
pub struct RestartGuard {
    held: AtomicBool,
    exits: AtomicU64,
}

/// How many of the shell's own sidecars had exited when a supervisor checked
/// that the daemon answers ([`RestartGuard::mark`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitMark(u64);

impl RestartGuard {
    /// Whether the caller is now the one supervisor.
    pub fn try_begin(&self) -> bool {
        !self.held.swap(true, Ordering::SeqCst)
    }

    /// Releases the guard after the supervisor gave up.
    pub fn end(&self) {
        self.held.store(false, Ordering::SeqCst);
    }

    /// Counts an exit of the sidecar the shell runs as its own. Before the
    /// exit tries [`RestartGuard::try_begin`], so a supervisor releasing at
    /// the same time sees one or the other.
    pub fn record_exit(&self) {
        self.exits.fetch_add(1, Ordering::SeqCst);
    }

    /// The exits so far: taken just before the check whose answer ends a
    /// supervisor run.
    pub fn mark(&self) -> ExitMark {
        ExitMark(self.exits.load(Ordering::SeqCst))
    }

    /// Releases the guard after the daemon answered; `true` when the caller
    /// must go on: an own sidecar exited after `mark` (its exit found the
    /// guard held), and no other supervisor took it since.
    pub fn finish_after_ready(&self, mark: ExitMark) -> bool {
        self.end();
        self.mark() != mark && self.try_begin()
    }

    /// Whether a supervisor is running.
    #[cfg(test)]
    fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }
}

/// The shell's own starts of the sidecar: a supervisor's restart policy.
///
/// A sidecar can exit at once (a daemon still shutting down holds the data
/// directory), or crash later. Every start counts in a streak that ends when
/// the daemon reports ready; within a streak the starts back off from
/// [`RESTART_BACKOFF_FIRST`] to [`RESTART_BACKOFF_MAX`]. Across streaks, at
/// most [`STARTS_PER_WINDOW`] starts fit in any [`CRASH_WINDOW`], so a daemon
/// that crashes on every start is never restarted in a loop, yet is always
/// tried again later: the budget is per window, not for the shell's life.
#[derive(Debug, Default)]
pub struct SpawnAttempts {
    /// Starts since the daemon was last ready.
    streak: u32,
    /// When the latest start began.
    last: Option<Instant>,
    /// When each recent start began, oldest first.
    recent: std::collections::VecDeque<Instant>,
    /// The daemon cannot run until the person acts ([`DaemonFailure`]).
    blocked: bool,
}

impl SpawnAttempts {
    /// Whether to start the sidecar at `now`, counting the attempt if so.
    /// `running`: a sidecar this shell started is still alive (perhaps still
    /// starting up), so another must not start beside it.
    pub fn begin(&mut self, now: Instant, running: bool) -> bool {
        if running || self.blocked {
            return false;
        }
        if self.due_at().is_some_and(|at| at > now) {
            return false;
        }
        self.streak = self.streak.saturating_add(1);
        self.last = Some(now);
        while self
            .recent
            .front()
            .is_some_and(|oldest| now.saturating_duration_since(*oldest) >= CRASH_WINDOW)
        {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        true
    }

    /// When the next start may begin; `None` while blocked. In the past (or
    /// now) when one may begin at once.
    pub fn next_at(&self) -> Option<Instant> {
        if self.blocked {
            return None;
        }
        Some(self.due_at().unwrap_or_else(Instant::now))
    }

    /// When the next start is due after the latest one; `None` before any.
    fn due_at(&self) -> Option<Instant> {
        let last = self.last?;
        let backoff = if self.streak == 0 {
            Duration::ZERO
        } else {
            backoff(self.streak)
        };
        let mut at = last + backoff;
        if self.recent.len() >= STARTS_PER_WINDOW {
            let oldest_counted = self.recent[self.recent.len() - STARTS_PER_WINDOW];
            at = at.max(oldest_counted + CRASH_WINDOW);
        }
        Some(at)
    }

    /// When a caller waiting for the daemon to answer may try again itself;
    /// `None` once this streak has used [`INLINE_ATTEMPTS`] (the supervisor
    /// goes on) or while blocked.
    pub fn inline_retry_at(&self) -> Option<Instant> {
        if self.streak >= INLINE_ATTEMPTS {
            return None;
        }
        self.next_at()
    }

    /// What a caller does after a launch that started nothing. `own_alive`:
    /// a sidecar this shell started is still running (perhaps still starting
    /// up, from another caller's launch).
    pub fn after_skipped(&self, own_alive: bool) -> NotStarted {
        if own_alive {
            return NotStarted::Wait;
        }
        match self.inline_retry_at() {
            Some(at) => NotStarted::RetryAt(at),
            None => NotStarted::Offline,
        }
    }

    /// The daemon reported ready: the streak ends, and the next exit is
    /// restarted without a backoff. Recent starts still count in the window.
    pub fn on_ready(&mut self) {
        self.streak = 0;
    }

    /// The daemon exited in a way starting it again cannot fix.
    pub fn block(&mut self) {
        self.blocked = true;
    }

    /// Whether [`SpawnAttempts::block`] stopped the starts.
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    /// Starts counting again: after an update install that stopped the
    /// sidecar on purpose and then failed, or after the shell replaced a
    /// frozen daemon that made every earlier start exit.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The wait after the `streak`-th start in a row that did not become ready.
pub fn backoff(streak: u32) -> Duration {
    let doublings = streak.saturating_sub(1).min(16);
    RESTART_BACKOFF_FIRST
        .saturating_mul(1 << doublings)
        .min(RESTART_BACKOFF_MAX)
}

/// Starts the sidecar through `gate` when an attempt is due: `running` says
/// whether one this shell started is alive, `spawn` creates the process and
/// `settle` keeps or stops it ([`SpawnGate::spawn_if_allowed`]).
///
/// The attempts are counted before `spawn` and their lock is let go first:
/// process creation can stall, and a failed install's restart resets them
/// meanwhile.
pub fn launch_if_due<T, R>(
    gate: &SpawnGate,
    quitting: &Quitting,
    attempts: &Mutex<SpawnAttempts>,
    running: impl FnOnce() -> bool,
    spawn: impl FnOnce() -> T,
    settle: impl FnOnce(Option<T>, Settle) -> R,
) -> Option<R> {
    gate.spawn_if_allowed(
        quitting,
        || {
            let due = attempts
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .begin(Instant::now(), running());
            due.then(spawn)
        },
        settle,
    )
}

/// What to do after a launch that started nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotStarted {
    /// One of ours is running: wait for it to answer.
    Wait,
    /// Nothing runs and this caller may try again: at this time.
    RetryAt(Instant),
    /// Nothing runs and this caller's attempts are used up: the daemon is
    /// offline for now (the supervisor keeps trying later).
    Offline,
}

/// Serializes starting the sidecar with stopping it.
///
/// Without it, a page asking for endpoints could pass the quitting check,
/// pause, and spawn `reind` after an update's stop had already listed and
/// stopped every daemon: the installer would find the binary locked again.
///
/// A launch is admitted under the gate, creates its process with the gate
/// open (process creation can be slow, and a stop must never wait on it
/// without a bound), and settles under the gate again. A stop that begins in
/// between waits for the settle until its deadline ([`SpawnGate::close`]); if
/// the time runs out first, the launch is told to stop what it started
/// instead of keeping it ([`Settle::Stop`]).
#[derive(Default)]
pub struct SpawnGate {
    state: Mutex<GateState>,
    settled: Condvar,
}

#[derive(Default)]
struct GateState {
    /// A launch was admitted and has not settled yet.
    in_flight: bool,
    /// A stop stopped waiting for that launch before it settled.
    abandoned: bool,
}

/// How an admitted launch ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settle {
    /// Keep the process: register it where a stop will find it.
    Keep,
    /// A stop gave up waiting for this launch and has looked already: stop
    /// the process instead of keeping it.
    Stop,
}

/// Clears the in-flight mark if a launch unwinds before it settles, so the
/// gate never stays shut.
struct Launching<'a> {
    gate: &'a SpawnGate,
    settled: bool,
}

impl Drop for Launching<'_> {
    fn drop(&mut self) {
        if !self.settled {
            *self.gate.hold() = GateState::default();
            self.gate.settled.notify_all();
        }
    }
}

impl SpawnGate {
    fn hold(&self) -> MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Runs `launch` only while `quitting` still allows a sidecar, then
    /// `settle` with its result under the gate. `settle` must register the
    /// process where a stop will find it on [`Settle::Keep`], and stop it on
    /// [`Settle::Stop`]. `None` when the sidecar may not start.
    ///
    /// Waits for a launch already in flight first. Never call it on the UI
    /// thread: that wait is as long as process creation.
    pub fn spawn_if_allowed<T, R>(
        &self,
        quitting: &Quitting,
        launch: impl FnOnce() -> T,
        settle: impl FnOnce(T, Settle) -> R,
    ) -> Option<R> {
        let mut state = self.hold();
        while state.in_flight {
            state = self
                .settled
                .wait(state)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        if !quitting.may_spawn_sidecar() {
            return None;
        }
        state.in_flight = true;
        drop(state);

        let mut launching = Launching {
            gate: self,
            settled: false,
        };
        let launched = launch();

        let mut state = self.hold();
        let how = if std::mem::take(&mut state.abandoned) {
            Settle::Stop
        } else {
            Settle::Keep
        };
        let result = settle(launched, how);
        state.in_flight = false;
        launching.settled = true;
        drop(state);
        self.settled.notify_all();
        Some(result)
    }

    /// Waits, until `deadline`, for a launch that was admitted before the
    /// quit or handoff began to settle. Call it after the state is set and
    /// before looking for processes to stop: every later launch sees the
    /// state and stands down.
    ///
    /// `false` when the launch was still in flight at `deadline`. It will
    /// stop its own process when it settles, but this stop could not see
    /// it: an update must not install on that.
    pub fn close(&self, deadline: Instant) -> bool {
        let mut state = self.hold();
        while state.in_flight {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                state.abandoned = true;
                return false;
            }
            state = self
                .settled
                .wait_timeout(state, left)
                .map(|(state, _)| state)
                .unwrap_or_else(|poison| poison.into_inner().0);
        }
        true
    }
}

/// A value read by running the bundled binary (its access token), from
/// `cache` when it was read before.
///
/// Running the binary is a launch like starting the sidecar: on Windows it
/// locks `reind.exe` while it runs. So it goes through `gate`, and once a
/// quit or an install handoff has begun it does not run at all: the cached
/// value or `None`.
pub fn cached_or_launch(
    cache: &Mutex<Option<String>>,
    gate: &SpawnGate,
    quitting: &Quitting,
    launch: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let cached = |cache: &Mutex<Option<String>>| {
        cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    };
    if let Some(value) = cached(cache) {
        return Some(value);
    }
    let value = gate
        .spawn_if_allowed(quitting, launch, |value, _| value)
        .flatten()?;
    Some(
        cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get_or_insert(value)
            .clone(),
    )
}

/// [`cached_or_launch`] for a value the view checks against one it met: a
/// cached value other than `seen` may be stale (the daemon's data folder was
/// reset while the app ran, so its journal has a new id), so it is dropped and
/// read again. The view asks once per value it meets, so this reads at most
/// once for each.
pub fn cached_or_launch_seen(
    cache: &Mutex<Option<String>>,
    gate: &SpawnGate,
    quitting: &Quitting,
    seen: Option<&str>,
    launch: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(seen) = seen {
        let mut cached = cache.lock().unwrap_or_else(|poison| poison.into_inner());
        if cached.as_deref().is_some_and(|value| value != seen) {
            *cached = None;
        }
    }
    cached_or_launch(cache, gate, quitting, launch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn one_handoff_at_a_time_and_none_while_quitting() {
        let state = Quitting::default();
        assert!(!state.is_set());
        assert!(state.begin_handoff());
        assert!(!state.begin_handoff(), "a second install must not start");
        assert!(state.is_set());
        assert!(!state.handoff_failed());
        assert!(!state.is_set(), "a failed install gives the app back");

        assert_eq!(state.request_exit(), ExitRequest::Proceed);
        assert!(!state.begin_handoff(), "no install once quitting");
    }

    #[test]
    fn a_quit_during_the_handoff_is_deferred_then_carried_out() {
        let state = Quitting::default();
        assert!(state.begin_handoff());
        assert_eq!(state.request_exit(), ExitRequest::Defer);
        assert_eq!(state.request_exit(), ExitRequest::Defer);
        assert!(state.handoff_failed(), "the failed install exits instead");
        assert!(state.is_set());
        assert_eq!(state.request_exit(), ExitRequest::Proceed);
    }

    #[test]
    fn the_sidecar_is_not_respawned_while_quitting_or_handing_off() {
        let state = Quitting::default();
        assert!(state.may_spawn_sidecar());
        assert!(state.begin_handoff());
        assert!(!state.may_spawn_sidecar());
        state.handoff_failed();
        assert!(state.may_spawn_sidecar(), "a failed install restarts it");
        state.request_exit();
        assert!(!state.may_spawn_sidecar());
    }

    #[test]
    fn closing_the_window_never_quits_a_running_app() {
        let state = Quitting::default();
        assert_eq!(
            state.on_close_requested(CloseTarget::Tray),
            CloseAction::Hide
        );
        assert_eq!(
            state.on_close_requested(CloseTarget::Dock),
            CloseAction::Hide
        );
        assert_eq!(
            state.on_close_requested(CloseTarget::Taskbar),
            CloseAction::Minimize
        );
        assert!(!state.is_set(), "a close is not a quit");
        assert!(state.may_spawn_sidecar(), "the daemon stays wanted");
    }

    #[test]
    fn the_window_closes_for_real_once_a_quit_is_under_way() {
        // Tray Quit, Cmd/Ctrl+Q and Settings' Quit all mark the shell as
        // quitting first; the window must then go, whatever the tray choice.
        let state = Quitting::default();
        state.request_exit();
        for target in [CloseTarget::Tray, CloseTarget::Dock, CloseTarget::Taskbar] {
            assert_eq!(state.on_close_requested(target), CloseAction::Close);
        }
    }

    #[test]
    fn closing_during_the_handoff_hides_without_asking_to_quit() {
        let state = Quitting::default();
        assert!(state.begin_handoff());
        assert_eq!(
            state.on_close_requested(CloseTarget::Taskbar),
            CloseAction::Hide
        );
        assert!(
            !state.handoff_failed(),
            "a failed install brings the app back rather than quitting"
        );
    }

    #[test]
    fn a_quit_during_the_handoff_is_still_carried_out_after_it() {
        let state = Quitting::default();
        assert!(state.begin_handoff());
        assert_eq!(state.request_exit(), ExitRequest::Defer);
        // Closing the window meanwhile neither cancels nor repeats the quit.
        assert_eq!(
            state.on_close_requested(CloseTarget::Tray),
            CloseAction::Hide
        );
        assert!(state.handoff_failed(), "the deferred quit is honoured");
        assert_eq!(
            state.on_close_requested(CloseTarget::Tray),
            CloseAction::Close
        );
    }

    #[test]
    fn the_window_goes_where_this_platform_can_bring_it_back() {
        // The tray needs both the choice and a created icon.
        assert_eq!(close_target(true, true, false), CloseTarget::Tray);
        assert_eq!(close_target(true, true, true), CloseTarget::Tray);
        // A Mac always has the Dock.
        assert_eq!(close_target(false, true, true), CloseTarget::Dock);
        assert_eq!(close_target(true, false, true), CloseTarget::Dock);
        // Windows and Linux without a usable tray minimize: hiding there
        // would leave no way back.
        assert_eq!(close_target(false, true, false), CloseTarget::Taskbar);
        assert_eq!(close_target(true, false, false), CloseTarget::Taskbar);
        assert_eq!(close_target(false, false, false), CloseTarget::Taskbar);
    }

    #[test]
    fn a_window_that_cannot_minimize_hides_to_the_tray_when_there_is_one() {
        assert_eq!(after_failed_minimize(true), Some(CloseAction::Hide));
        assert_eq!(after_failed_minimize(false), None);
    }

    /// A fake spawner admitted by `gate` that pauses between creating its
    /// process (pid 4242) and settling. Returns the thread, a receiver that
    /// fires once it is paused, and the sender that resumes it.
    #[allow(clippy::type_complexity)]
    fn paused_spawner(
        quitting: &Arc<Quitting>,
        gate: &Arc<SpawnGate>,
        registered: &Arc<Mutex<Vec<u32>>>,
        stopped: &Arc<Mutex<Vec<u32>>>,
    ) -> (
        std::thread::JoinHandle<Option<Settle>>,
        mpsc::Receiver<()>,
        mpsc::Sender<()>,
    ) {
        let (entered_tx, entered) = mpsc::channel();
        let (resume, resume_rx) = mpsc::channel::<()>();
        let (quitting, gate) = (quitting.clone(), gate.clone());
        let (registered, stopped) = (registered.clone(), stopped.clone());
        let spawner = std::thread::spawn(move || {
            gate.spawn_if_allowed(
                &quitting,
                || {
                    entered_tx.send(()).unwrap();
                    resume_rx.recv().unwrap();
                    4242
                },
                |pid, settle| {
                    match settle {
                        Settle::Keep => registered.lock().unwrap().push(pid),
                        Settle::Stop => stopped.lock().unwrap().push(pid),
                    }
                    settle
                },
            )
        });
        (spawner, entered, resume)
    }

    #[test]
    fn a_spawn_paused_after_its_check_registers_before_the_stop_looks() {
        let quitting = Arc::new(Quitting::default());
        let gate = Arc::new(SpawnGate::default());
        let registered = Arc::new(Mutex::new(Vec::<u32>::new()));
        let stopped = Arc::new(Mutex::new(Vec::<u32>::new()));
        let (spawner, entered, resume) = paused_spawner(&quitting, &gate, &registered, &stopped);
        entered.recv().unwrap();

        // The update's stop begins meanwhile.
        assert!(quitting.begin_handoff());
        let (seen_tx, seen) = mpsc::channel();
        let stopper = {
            let (gate, registered) = (gate.clone(), registered.clone());
            std::thread::spawn(move || {
                let settled = gate.close(Instant::now() + Duration::from_secs(10));
                seen_tx
                    .send((settled, registered.lock().unwrap().clone()))
                    .unwrap();
            })
        };
        assert!(
            seen.recv_timeout(Duration::from_millis(100)).is_err(),
            "the stop must not look while a spawn is between check and registration"
        );
        resume.send(()).unwrap();
        assert_eq!(
            seen.recv().unwrap(),
            (true, vec![4242]),
            "the stop finds the new process"
        );
        assert_eq!(spawner.join().unwrap(), Some(Settle::Keep));
        stopper.join().unwrap();
        assert!(stopped.lock().unwrap().is_empty());

        // Every spawn after the stop began stands down.
        assert_eq!(gate.spawn_if_allowed(&quitting, || (), |(), _| ()), None);
    }

    #[test]
    fn a_stop_waits_for_a_slow_spawn_only_until_its_deadline() {
        let quitting = Arc::new(Quitting::default());
        let gate = Arc::new(SpawnGate::default());
        let registered = Arc::new(Mutex::new(Vec::<u32>::new()));
        let stopped = Arc::new(Mutex::new(Vec::<u32>::new()));
        let (spawner, entered, resume) = paused_spawner(&quitting, &gate, &registered, &stopped);
        entered.recv().unwrap();

        assert!(quitting.begin_handoff());
        let started = Instant::now();
        assert!(
            !gate.close(started + Duration::from_millis(50)),
            "a launch still in flight at the deadline is reported"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the stop does not wait past its deadline"
        );

        // The launch finishes after the stop has looked: it stops its
        // process instead of registering it.
        resume.send(()).unwrap();
        assert_eq!(spawner.join().unwrap(), Some(Settle::Stop));
        assert!(registered.lock().unwrap().is_empty());
        assert_eq!(*stopped.lock().unwrap(), [4242]);

        // The gate is open again for the next stop, and a failed install
        // lets the sidecar start again, kept this time.
        assert!(gate.close(Instant::now()));
        quitting.handoff_failed();
        assert_eq!(
            gate.spawn_if_allowed(&quitting, || 7, |pid, settle| (pid, settle)),
            Some((7, Settle::Keep))
        );
    }

    #[test]
    fn an_uncached_token_is_not_read_during_the_handoff() {
        let quitting = Quitting::default();
        let gate = SpawnGate::default();
        let cache = Mutex::new(None);
        let launches = std::cell::Cell::new(0);
        let read = || {
            launches.set(launches.get() + 1);
            Some("token".to_owned())
        };

        assert!(quitting.begin_handoff());
        assert_eq!(cached_or_launch(&cache, &gate, &quitting, read), None);
        assert_eq!(launches.get(), 0, "the bundled binary must not run");

        quitting.handoff_failed();
        assert_eq!(
            cached_or_launch(&cache, &gate, &quitting, read).as_deref(),
            Some("token")
        );
        assert_eq!(launches.get(), 1);

        // Once read, a quit still gets the token, without a launch.
        quitting.request_exit();
        assert_eq!(
            cached_or_launch(&cache, &gate, &quitting, read).as_deref(),
            Some("token")
        );
        assert_eq!(launches.get(), 1);
    }

    #[test]
    fn a_journal_id_the_view_did_not_meet_is_read_again() {
        let quitting = Quitting::default();
        let gate = SpawnGate::default();
        let cache = Mutex::new(None);
        let on_disk = std::cell::RefCell::new("jrn_first".to_owned());
        let launches = std::cell::Cell::new(0);
        let read = || {
            launches.set(launches.get() + 1);
            Some(on_disk.borrow().clone())
        };
        let ask = |seen| cached_or_launch_seen(&cache, &gate, &quitting, seen, read);

        assert_eq!(ask(Some("jrn_first")).as_deref(), Some("jrn_first"));
        assert_eq!(ask(Some("jrn_first")).as_deref(), Some("jrn_first"));
        assert_eq!(launches.get(), 1, "kept once read");

        // The daemon's data folder was reset: its hello names a new journal.
        *on_disk.borrow_mut() = "jrn_second".to_owned();
        assert_eq!(
            ask(Some("jrn_second")).as_deref(),
            Some("jrn_second"),
            "This computer comes back without a restart"
        );
        assert_eq!(launches.get(), 2);

        // Another daemon's journal (a forward on loopback) reads again, and
        // still does not match.
        assert_eq!(ask(Some("jrn_other")).as_deref(), Some("jrn_second"));
        assert_eq!(launches.get(), 3);
        assert_eq!(ask(None).as_deref(), Some("jrn_second"));
        assert_eq!(launches.get(), 3, "nothing met, nothing read");
    }

    #[test]
    fn a_token_read_in_flight_holds_the_stop_until_it_ends() {
        let quitting = Arc::new(Quitting::default());
        let gate = Arc::new(SpawnGate::default());
        let (entered_tx, entered) = mpsc::channel();
        let (resume, resume_rx) = mpsc::channel::<()>();
        let reader = {
            let (quitting, gate) = (quitting.clone(), gate.clone());
            std::thread::spawn(move || {
                cached_or_launch(&Mutex::new(None), &gate, &quitting, || {
                    entered_tx.send(()).unwrap();
                    resume_rx.recv().unwrap();
                    Some("token".to_owned())
                })
            })
        };
        entered.recv().unwrap();
        assert!(quitting.begin_handoff());
        assert!(
            !gate.close(Instant::now() + Duration::from_millis(30)),
            "an install must not go ahead while `reind token` may still run"
        );
        resume.send(()).unwrap();
        assert_eq!(reader.join().unwrap().as_deref(), Some("token"));
        assert!(gate.close(Instant::now()));
    }

    #[test]
    fn a_quit_stops_the_daemon_before_the_app_exits() {
        let state = Quitting::default();
        assert_eq!(state.on_exit_requested(false), ExitStep::StopDaemonFirst);
        assert!(state.is_quitting());
        assert!(
            !state.may_spawn_sidecar(),
            "nothing starts it again meanwhile"
        );
        // Tray Quit again, or the last window closing, while it stops.
        assert_eq!(state.on_exit_requested(false), ExitStep::AwaitStop);
        state.exit_stop_done();
        // The stop's own exit request.
        assert_eq!(state.on_exit_requested(false), ExitStep::Proceed);
        assert!(!state.exit_stop_needed(), "`Exit` does not stop it again");
    }

    #[test]
    fn an_exit_that_skipped_the_request_still_stops_the_daemon() {
        let state = Quitting::default();
        assert!(state.exit_stop_needed());
        // The updater's relaunch after an install.
        assert!(state.begin_handoff());
        assert_eq!(state.on_exit_requested(true), ExitStep::Proceed);
        assert!(state.exit_stop_needed());
    }

    #[test]
    fn the_updaters_restart_is_never_held() {
        let state = Quitting::default();
        assert!(state.begin_handoff());
        assert_eq!(state.on_exit_requested(true), ExitStep::Proceed);
        assert_eq!(state.on_exit_requested(false), ExitStep::Defer);
        assert!(!state.is_quitting(), "a handoff is not a quit");
    }

    #[test]
    fn a_quit_deferred_by_a_failed_install_still_stops_the_daemon_first() {
        let state = Quitting::default();
        assert!(state.begin_handoff());
        assert_eq!(state.on_exit_requested(false), ExitStep::Defer);
        assert!(state.handoff_failed());
        assert_eq!(state.on_exit_requested(false), ExitStep::StopDaemonFirst);
    }

    #[test]
    fn a_sidecar_that_exits_at_once_is_started_again_with_a_growing_backoff() {
        let start = Instant::now();
        let mut attempts = SpawnAttempts::default();
        assert!(attempts.begin(start, false));
        assert!(
            !attempts.begin(start + Duration::from_secs(60), true),
            "not beside one that still runs"
        );
        assert!(
            !attempts.begin(start + Duration::from_millis(100), false),
            "not before the backoff"
        );
        assert_eq!(attempts.next_at(), Some(start + RESTART_BACKOFF_FIRST));
        let second = start + RESTART_BACKOFF_FIRST;
        assert!(attempts.begin(second, false));
        assert_eq!(attempts.next_at(), Some(second + RESTART_BACKOFF_FIRST * 2));
        let third = second + RESTART_BACKOFF_FIRST * 2;
        assert!(attempts.begin(third, false));
        assert_eq!(
            attempts.inline_retry_at(),
            None,
            "a waiting caller stops after three"
        );
        assert_eq!(
            attempts.next_at(),
            Some(third + RESTART_BACKOFF_FIRST * 4),
            "the supervisor goes on"
        );

        attempts.reset();
        assert!(attempts.begin(third + Duration::from_millis(1), false));
    }

    #[test]
    fn the_backoff_doubles_up_to_its_cap() {
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(2), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(2));
        assert_eq!(backoff(5), Duration::from_secs(8));
        assert_eq!(backoff(6), RESTART_BACKOFF_MAX);
        assert_eq!(backoff(u32::MAX), RESTART_BACKOFF_MAX);
    }

    #[test]
    fn the_budget_is_per_window_not_for_the_shells_life() {
        // A daemon that crashes soon after each ready: restarted at once
        // until the window is full, then as the oldest start leaves it.
        let start = Instant::now();
        let mut attempts = SpawnAttempts::default();
        let mut now = start;
        for _ in 0..STARTS_PER_WINDOW {
            assert!(attempts.begin(now, false));
            attempts.on_ready();
            now += Duration::from_secs(1);
        }
        assert!(!attempts.begin(now, false), "the window is full");
        assert_eq!(attempts.next_at(), Some(start + CRASH_WINDOW));
        assert!(attempts.begin(start + CRASH_WINDOW, false));
        // Long after, the old starts no longer count.
        let later = start + CRASH_WINDOW * 10;
        attempts.on_ready();
        for step in 0..STARTS_PER_WINDOW as u32 {
            assert!(attempts.begin(later + Duration::from_secs(step.into()), false));
            attempts.on_ready();
        }
    }

    #[test]
    fn a_start_after_a_long_ready_run_is_immediate() {
        let start = Instant::now();
        let mut attempts = SpawnAttempts::default();
        assert!(attempts.begin(start, false));
        assert!(attempts.begin(start + RESTART_BACKOFF_FIRST, false));
        attempts.on_ready();
        // Ready ends the streak: the next exit is not held by its backoff.
        assert_eq!(attempts.next_at(), Some(start + RESTART_BACKOFF_FIRST));
        assert!(attempts.begin(start + RESTART_BACKOFF_FIRST, false));
    }

    #[test]
    fn replacing_a_frozen_daemon_starts_a_fresh_budget() {
        // Every start exits while a frozen daemon holds the data directory;
        // once the shell has replaced it, a start is due at once.
        let start = Instant::now();
        let mut attempts = SpawnAttempts::default();
        let mut now = start;
        for _ in 0..INLINE_ATTEMPTS {
            assert!(attempts.begin(now, false));
            now += Duration::from_secs(10);
        }
        assert_eq!(attempts.after_skipped(false), NotStarted::Offline);
        attempts.reset();
        assert!(attempts.begin(now, false));
    }

    #[test]
    fn a_permanent_failure_stops_the_starts_until_reset() {
        let start = Instant::now();
        let mut attempts = SpawnAttempts::default();
        assert!(attempts.begin(start, false));
        attempts.block();
        assert!(attempts.is_blocked());
        assert_eq!(attempts.next_at(), None);
        assert_eq!(attempts.after_skipped(false), NotStarted::Offline);
        assert!(!attempts.begin(start + CRASH_WINDOW, false));
        attempts.reset();
        assert!(attempts.begin(start + CRASH_WINDOW, false));
    }

    #[test]
    fn only_data_reind_cannot_open_is_a_permanent_exit() {
        assert_eq!(
            after_exit(Some(INCOMPATIBLE_DATA_EXIT_CODE)),
            AfterExit::Fail(DaemonFailure::NewerData)
        );
        assert_eq!(INCOMPATIBLE_DATA_EXIT_CODE, 78);
        assert_eq!(
            after_exit(Some(DAMAGED_DATA_EXIT_CODE)),
            AfterExit::Fail(DaemonFailure::DamagedData)
        );
        assert_eq!(DAMAGED_DATA_EXIT_CODE, 65);
        for code in [None, Some(0), Some(1), Some(75), Some(101), Some(-1)] {
            assert_eq!(after_exit(code), AfterExit::Restart, "{code:?}");
        }
    }

    #[test]
    fn a_failed_install_frees_the_action_while_a_launch_is_stuck() {
        let quitting = Arc::new(Quitting::default());
        let gate = Arc::new(SpawnGate::default());
        let attempts = Arc::new(Mutex::new(SpawnAttempts::default()));
        let launch = |quitting: Arc<Quitting>,
                      gate: Arc<SpawnGate>,
                      attempts: Arc<Mutex<SpawnAttempts>>,
                      spawn: Box<dyn FnOnce() -> u32 + Send>| {
            std::thread::spawn(move || {
                launch_if_due(
                    &gate,
                    &quitting,
                    &attempts,
                    || false,
                    spawn,
                    |pid, how| (pid, how),
                )
            })
        };

        // A launch admitted before the handoff stalls in process creation.
        let (entered_tx, entered) = mpsc::channel();
        let (resume, resume_rx) = mpsc::channel::<()>();
        let stuck = launch(
            quitting.clone(),
            gate.clone(),
            attempts.clone(),
            Box::new(move || {
                entered_tx.send(()).unwrap();
                resume_rx.recv().unwrap();
                4242
            }),
        );
        entered.recv().unwrap();

        // The install's stop runs out of time on it.
        assert!(quitting.begin_handoff());
        assert!(!gate.close(Instant::now() + Duration::from_millis(30)));

        // Recovery, on its own thread so a hang shows up as a timeout.
        let order = Arc::new(Mutex::new(Vec::new()));
        let (published_tx, published) = mpsc::channel();
        let (reset_tx, reset_done) = mpsc::channel();
        let (relaunched_tx, relaunched) = mpsc::channel();
        let recovery = {
            let (quitting, gate, attempts, order) = (
                quitting.clone(),
                gate.clone(),
                attempts.clone(),
                order.clone(),
            );
            let restart_order = order.clone();
            std::thread::spawn(move || {
                quitting.end_failed_handoff(
                    || order.lock().unwrap().push("restore"),
                    || {
                        order.lock().unwrap().push("publish");
                        published_tx.send(()).unwrap();
                    },
                    || {
                        restart_order.lock().unwrap().push("restart");
                        // Starts the daemon in the background, as the shell
                        // does: reset the attempts, then launch.
                        let quitting = quitting.clone();
                        std::thread::spawn(move || {
                            attempts.lock().unwrap().reset();
                            reset_tx.send(()).unwrap();
                            let relaunch = launch(quitting, gate, attempts, Box::new(|| 7)).join();
                            relaunched_tx.send(relaunch.unwrap()).unwrap();
                        });
                    },
                )
            })
        };
        published
            .recv_timeout(Duration::from_secs(1))
            .expect("the failure is published while the launch is stuck");
        assert!(!recovery.join().unwrap(), "no quit was deferred");
        assert_eq!(*order.lock().unwrap(), ["restore", "publish", "restart"]);
        // The restart's own reset takes the attempts' lock briefly; once it
        // has, its launch waits at the gate behind the stuck one without
        // holding them, so nothing may hold them now.
        reset_done
            .recv_timeout(Duration::from_secs(1))
            .expect("the restart resets the attempts while the launch is stuck");
        assert!(
            attempts.try_lock().is_ok(),
            "the stuck launch does not hold the spawn attempts"
        );

        // The stuck launch stops what it started; the restart then runs.
        resume.send(()).unwrap();
        assert_eq!(stuck.join().unwrap(), Some((Some(4242), Settle::Stop)));
        assert_eq!(
            relaunched.recv_timeout(Duration::from_secs(5)).unwrap(),
            Some((Some(7), Settle::Keep))
        );
    }

    #[test]
    fn a_failed_install_with_a_deferred_quit_exits_instead() {
        let quitting = Quitting::default();
        assert!(quitting.begin_handoff());
        assert_eq!(quitting.request_exit(), ExitRequest::Defer);
        let order = std::cell::RefCell::new(Vec::new());
        assert!(quitting.end_failed_handoff(
            || order.borrow_mut().push("restore"),
            || order.borrow_mut().push("publish"),
            || order.borrow_mut().push("restart"),
        ));
        assert_eq!(*order.borrow(), ["publish"]);
    }

    #[test]
    fn a_launch_that_started_nothing_waits_only_for_a_running_sidecar() {
        let start = Instant::now();
        let mut attempts = SpawnAttempts::default();
        assert!(attempts.begin(start, false));
        assert_eq!(attempts.after_skipped(true), NotStarted::Wait);
        assert_eq!(
            attempts.after_skipped(false),
            NotStarted::RetryAt(start + RESTART_BACKOFF_FIRST)
        );
        assert!(attempts.begin(start + Duration::from_secs(1), false));
        assert!(attempts.begin(start + Duration::from_secs(5), false));
        // This caller's attempts used (or every spawn failed): offline at
        // once, not after the start timeout.
        assert_eq!(attempts.after_skipped(false), NotStarted::Offline);
        assert_eq!(attempts.after_skipped(true), NotStarted::Wait);
    }

    #[test]
    fn closing_an_idle_gate_does_not_wait() {
        let gate = SpawnGate::default();
        assert!(gate.close(Instant::now()));
    }

    #[test]
    fn a_launch_that_panics_does_not_leave_the_gate_shut() {
        let quitting = Quitting::default();
        let gate = SpawnGate::default();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            gate.spawn_if_allowed(&quitting, || panic!("spawn failed"), |(), _| ())
        }));
        assert!(unwound.is_err());
        assert!(gate.close(Instant::now()));
        assert_eq!(gate.spawn_if_allowed(&quitting, || 1, |n, _| n), Some(1));
    }

    #[test]
    fn one_supervisor_at_a_time() {
        let guard = RestartGuard::default();
        assert!(guard.try_begin());
        assert!(!guard.try_begin(), "an exit during a run is left to it");
        guard.end();
        assert!(!guard.is_held());
        assert!(guard.try_begin(), "a later exit starts a new one");
    }

    #[test]
    fn an_exit_between_the_answer_and_the_release_is_not_lost() {
        let guard = RestartGuard::default();
        assert!(guard.try_begin());
        // The sidecar answered and nothing exited: the run ends.
        let mark = guard.mark();
        assert!(!guard.finish_after_ready(mark));
        assert!(!guard.is_held());

        // The sidecar answered, then exited while the guard was still held
        // (its exit was dropped): the same run goes on and keeps the guard.
        assert!(guard.try_begin());
        let mark = guard.mark();
        guard.record_exit();
        assert!(!guard.try_begin(), "the exit found the guard held");
        assert!(guard.finish_after_ready(mark));
        assert!(guard.is_held());
    }

    /// The supervisor's loop, as `daemon::schedule_restart` runs it: each
    /// pass ends when the daemon answers, `pass` returning the mark taken
    /// before the check that answered. Returns how many passes ran.
    fn supervise(guard: &RestartGuard, mut pass: impl FnMut(&RestartGuard) -> ExitMark) -> usize {
        let mut passes = 0;
        loop {
            passes += 1;
            let mark = pass(guard);
            if !guard.finish_after_ready(mark) || passes >= 10 {
                return passes;
            }
        }
    }

    #[test]
    fn a_failed_start_then_a_healthy_external_daemon_ends_the_supervisor() {
        // A launch agent holds the data lock while it starts: the bundled
        // sidecar this run started exits, then the agent answers. Nothing of
        // the shell's own is running, so nothing is left to watch.
        let guard = RestartGuard::default();
        assert!(guard.try_begin());
        let passes = supervise(&guard, |guard| {
            // The start: the sidecar exits before it answers, and its exit
            // event finds this supervisor holding the guard.
            guard.record_exit();
            assert!(!guard.try_begin());
            // The next check: the external daemon answers.
            guard.mark()
        });
        assert_eq!(passes, 1, "no second look at a healthy daemon");
        assert!(!guard.is_held());
    }

    #[test]
    fn a_sidecar_that_answers_then_exits_gets_one_more_pass() {
        let guard = RestartGuard::default();
        assert!(guard.try_begin());
        let mut first = true;
        let passes = supervise(&guard, |guard| {
            let mark = guard.mark();
            if std::mem::take(&mut first) {
                // It answered, then crashed before the release.
                guard.record_exit();
            }
            mark
        });
        assert_eq!(passes, 2);
        assert!(!guard.is_held());
    }
}
