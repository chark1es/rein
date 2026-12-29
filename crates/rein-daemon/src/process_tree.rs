//! Child processes that never share the daemon's standard input, and that end
//! with everything they started (ADR-099).
//!
//! The desktop app keeps the bundled daemon's stdin as its control channel
//! (ADR-095), and the daemon keeps a blocking read pending on it for as long
//! as it runs. A child spawned without an explicit stdin inherits that handle.
//! On Windows the pipe is synchronous: a child that queries its stdin at
//! startup (Git for Windows' MSYS2 runtime does) waits behind the daemon's
//! pending read, which never finishes, so the child never starts. On Unix a
//! child reading stdin would take the app's control lines instead.
//!
//! [`take_stdin`] moves the channel to a private handle and leaves an empty
//! stdin in its place, so every child spawned afterwards inherits nothing.
//! [`ChildTree`] runs a child so that a timeout ends its whole tree: on
//! Windows `git` is a launcher that starts the real `git.exe`, and killing the
//! launcher alone left the real one running forever.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use rein_harness::process_job::Job;

/// Takes this process's standard input and leaves an empty one in its place.
///
/// Returns the original input as a file that no child inherits. Every child
/// spawned afterwards with an inherited stdin reads end-of-file at once.
///
/// # Safety
///
/// Changes the process-wide standard handles: call it before any other
/// thread exists, as `main` does.
pub unsafe fn take_stdin() -> io::Result<File> {
    // SAFETY: forwarded from the caller.
    unsafe { imp::take_stdin() }
}

/// The trees still running, so a daemon that stops ends them (ADR-099).
///
/// A tree leads its own process group or job, so the desktop app's stop
/// (a signal to the daemon's group, or ending its job) no longer reaches a
/// git that is still waiting; the daemon ends them itself on the way out.
pub(crate) struct Registry {
    inner: Mutex<RegistryInner>,
}

struct RegistryInner {
    /// Set by [`Registry::close`]; no tree starts after it.
    closed: bool,
    next: u64,
    live: BTreeMap<u64, Killer>,
}

/// Ends one registered tree from any thread.
#[derive(Clone)]
struct Killer {
    #[cfg(unix)]
    group: libc::pid_t,
    #[cfg(windows)]
    job: Option<Arc<Job>>,
    /// The child's own process, when it has no job (the
    /// [`rein_harness::process_job::spawn_in_job`] fallback): ending it is
    /// then all a kill can do, as [`ChildTree::kill`]'s `child.kill()` does.
    /// A duplicated handle keeps the process object alive, so it never names
    /// another process.
    #[cfg(windows)]
    process: Option<Arc<std::os::windows::io::OwnedHandle>>,
}

impl Killer {
    /// Called with the registry locked: an owner removes its entry under the
    /// same lock when it reaps its child, so a registered group's leader is
    /// never reaped yet and its id names no other process.
    fn kill(&self) {
        #[cfg(unix)]
        // SAFETY: killpg takes an integer group id: the tree's own group,
        // whose leader is not reaped (see above).
        unsafe {
            libc::killpg(self.group, libc::SIGKILL)
        };
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        } else if let Some(process) = &self.process {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: a process handle this killer owns (duplicated from the
            // child's), valid until it is dropped.
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(
                    process.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                    1,
                );
            }
        }
    }
}

impl Registry {
    pub(crate) const fn new() -> Self {
        Self {
            inner: Mutex::new(RegistryInner {
                closed: false,
                next: 0,
                live: BTreeMap::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Ends every tree still running and refuses new ones from now on.
    pub(crate) fn close(&self) -> usize {
        let mut inner = self.lock();
        inner.closed = true;
        let killers = std::mem::take(&mut inner.live);
        // Under the lock, so no owner reaps a child in between.
        for killer in killers.values() {
            killer.kill();
        }
        killers.len()
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// Registers a tree; `None` when the registry closed meanwhile.
    fn register(&self, killer: Killer) -> Option<u64> {
        let mut inner = self.lock();
        if inner.closed {
            return None;
        }
        inner.next += 1;
        let id = inner.next;
        inner.live.insert(id, killer);
        Some(id)
    }

    fn remove(&self, id: u64) {
        self.lock().live.remove(&id);
    }
}

/// Every tree this daemon runs.
static RUNNING: Registry = Registry::new();

/// Ends every child tree still running and starts no more: the last step of
/// the daemon's shutdown. Returns how many it ended.
pub fn end_running_trees() -> usize {
    RUNNING.close()
}

/// A child process and, where the platform has one, the group or job that
/// holds every process it starts.
pub(crate) struct ChildTree {
    child: Option<Child>,
    registry: &'static Registry,
    id: Option<u64>,
    /// Set once the child is reaped: its id may name another process then,
    /// so it is never signalled again.
    #[cfg_attr(not(unix), allow(dead_code))]
    reaped: bool,
    #[cfg(windows)]
    job: Option<Arc<Job>>,
}

impl ChildTree {
    /// Spawns `command` with `spawn` as the leader of its own process group
    /// (Unix) or inside its own job object (Windows), so [`Self::kill`]
    /// reaches every process it starts. It is registered until dropped, so
    /// the daemon's shutdown ends it too; once that began, it is refused.
    ///
    /// On Windows this sets `command`'s creation flags: the child starts
    /// suspended and windowless, joins the job, then runs. Nothing can start
    /// a process outside the job in between.
    pub(crate) fn spawn(
        command: &mut Command,
        spawn: impl FnMut(&mut Command) -> io::Result<Child>,
    ) -> io::Result<Self> {
        Self::spawn_in(&RUNNING, command, spawn)
    }

    fn spawn_in(
        registry: &'static Registry,
        command: &mut Command,
        #[cfg_attr(not(windows), allow(unused_mut))] mut spawn: impl FnMut(
            &mut Command,
        ) -> io::Result<Child>,
    ) -> io::Result<Self> {
        let stopping = || io::Error::other("the daemon is stopping");
        if registry.is_closed() {
            return Err(stopping());
        }
        #[cfg(unix)]
        let tree = {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            Self {
                child: Some(spawn(command)?),
                registry,
                id: None,
                reaped: false,
            }
        };
        #[cfg(windows)]
        let tree = {
            use std::os::windows::io::AsRawHandle;
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // Not kill-on-close: a child that finished normally may leave a
            // detached helper behind on purpose (`git gc --auto`). A timeout
            // or the daemon's exit ends them ([`end_running_trees`]); a
            // normal finish does not.
            let (child, job) = rein_harness::process_job::spawn_in_job(
                false,
                CREATE_NO_WINDOW,
                &mut |flags| {
                    command.creation_flags(flags);
                    spawn(command)
                },
                &|child: &Child| Some((child.as_raw_handle(), child.id())),
                &mut |child: &mut Child| {
                    let _ = child.kill();
                    let _ = child.wait();
                },
            )?;
            Self {
                child: Some(child),
                registry,
                id: None,
                reaped: false,
                job: job.map(Arc::new),
            }
        };
        #[cfg(not(any(unix, windows)))]
        let tree = Self {
            child: Some(spawn(command)?),
            registry,
            id: None,
            reaped: false,
        };
        tree.register()
    }

    /// A workflow uses the resource manager's nested jobs on Windows. Never
    /// retry a failed assignment outside those jobs. The caller retains the
    /// workload until the step ends, including during cancellation.
    pub(crate) fn spawn_workload(
        command: &mut Command,
        workload: &rein_harness::resources::Tree,
    ) -> io::Result<Self> {
        if RUNNING.is_closed() {
            return Err(io::Error::other("the daemon is stopping"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            workload.configure(command)?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const CREATE_SUSPENDED: u32 = 4;
            command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        }
        let mut child = command.spawn()?;
        #[cfg(unix)]
        let attached = workload.attach(child.id(), false);
        #[cfg(windows)]
        let attached = {
            use std::os::windows::io::AsRawHandle;
            workload.attach(child.id(), Some(child.as_raw_handle()), true)
        };
        if let Err(error) = attached {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Self {
            child: Some(child),
            registry: &RUNNING,
            id: None,
            reaped: false,
            #[cfg(windows)]
            job: None,
        }
        .register()
    }

    fn register(mut self) -> io::Result<Self> {
        let killer = Killer {
            #[cfg(unix)]
            group: libc::pid_t::try_from(self.child().id()).unwrap_or(0),
            #[cfg(windows)]
            job: self.job.clone(),
            #[cfg(windows)]
            process: if self.job.is_none() {
                use std::os::windows::io::AsHandle;
                self.child()
                    .as_handle()
                    .try_clone_to_owned()
                    .ok()
                    .map(Arc::new)
            } else {
                None
            },
        };
        #[cfg(unix)]
        if killer.group <= 0 {
            // Never `killpg(0)`, which would signal the daemon's own group.
            return Ok(self);
        }
        match self.registry.register(killer) {
            Some(id) => self.id = Some(id),
            None => {
                self.kill();
                return Err(io::Error::other("the daemon is stopping"));
            }
        }
        Ok(self)
    }

    /// The child itself, for its pipes. Wait through [`Self::try_wait`],
    /// never on the child: it leaves the registry as it reaps the child, so
    /// a closing registry never signals a reused id.
    pub(crate) fn child(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("child already handed to the reaper")
    }

    /// Whether the child has exited, without reaping it on Unix.
    ///
    /// An exited leader that is not reaped yet is a zombie that keeps its
    /// process group id reserved, so [`Self::kill`] can still end helpers it
    /// left running (a hook's `watcher &`) without ever signalling a reused
    /// id; the tree also stays registered, so a daemon that stops ends them.
    /// Windows keeps its job (and the child's handle) until the tree is
    /// dropped, so looking reaps nothing that matters there.
    pub(crate) fn exited(&mut self) -> io::Result<bool> {
        if self.child.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "child is still being reaped",
            ));
        }
        #[cfg(unix)]
        {
            if self.reaped {
                return Ok(true);
            }
            let pid = libc::pid_t::try_from(self.child().id()).unwrap_or(0);
            Ok(pid <= 0 || leader_exited(pid))
        }
        #[cfg(not(unix))]
        {
            self.child().try_wait().map(|status| status.is_some())
        }
    }

    /// [`Child::try_wait`], leaving the registry when the child is reaped.
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        // Under the registry's lock: a close cannot signal the group between
        // the reap and the removal. `try_wait` does not block.
        let mut inner = self.registry.lock();
        let status = self
            .child
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "child is still being reaped"))?
            .try_wait()?;
        if status.is_some() {
            self.reaped = true;
            if let Some(id) = self.id.take() {
                inner.live.remove(&id);
            }
        }
        Ok(status)
    }

    /// Ends the child and every process it started, then reaps the child.
    ///
    /// On Unix the group is asked to stop first (SIGTERM) and given
    /// [`TERM_GRACE`] to exit, so git can remove its lock files; whatever is
    /// left after that, the child's own helpers included, is killed (ADR-194).
    /// Windows has no such signal: the job is ended at once.
    pub(crate) fn kill(&mut self) {
        self.kill_until(Instant::now() + TERM_GRACE + Duration::from_millis(100));
    }

    fn kill_until(&mut self, deadline: Instant) {
        if self.reaped || self.child.is_none() {
            return;
        }
        // If a leader already exited, its status can still establish that
        // a write landed. Take it after the last group signal, even when a
        // descendant already spent the whole cleanup budget.
        let exited = self.exited().unwrap_or(false);
        #[cfg(unix)]
        let group = libc::pid_t::try_from(self.child().id())
            .ok()
            .filter(|pid| *pid > 0 && !self.reaped);
        #[cfg(unix)]
        if let Some(group) = group {
            // Still registered meanwhile, so a daemon that stops during the
            // grace ends the tree too.
            terminate_group(
                group,
                TERM_GRACE.min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        // Leave the registry while the child is not reaped yet.
        if let Some(id) = self.id.take() {
            self.registry.remove(id);
        }
        #[cfg(unix)]
        if let Some(group) = group {
            // SAFETY: killpg takes an integer group id. The group is the
            // child's own (`process_group(0)`), and the child is not reaped
            // yet (an exited leader is only a zombie until the wait below),
            // so the id cannot name another group.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child().kill();
        if exited && matches!(self.try_wait(), Ok(Some(_))) {
            return;
        }
        while Instant::now() < deadline {
            match self.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(1)),
                Err(_) => break,
            }
        }
        // Registration was removed before the final signal. Only the
        // reaper owns the child now, and it can wait but never signal.
        if let Some(mut child) = self.child.take() {
            #[cfg(windows)]
            let job = self.job.take();
            if let Err(error) = std::thread::Builder::new()
                .name("child-reaper".into())
                .spawn(move || {
                    #[cfg(windows)]
                    let _job = job;
                    if let Err(error) = child.wait() {
                        tracing::warn!(%error,"could not reap terminated helper");
                    }
                })
            {
                tracing::warn!(%error,"could not start helper reaper");
            }
        }
    }
}

/// Sends SIGTERM to `group` and waits up to `grace` for its leader to exit,
/// without reaping it.
///
/// SIGCONT follows the SIGTERM, so a member stopped on terminal input (an ssh
/// that wanted a passphrase) handles it instead of waiting for SIGKILL. The
/// leader is never reaped here: `waitid(WNOWAIT)` only looks, so the group id
/// stays reserved for the caller's final SIGKILL.
#[cfg(unix)]
fn terminate_group(group: libc::pid_t, grace: Duration) {
    // SAFETY: killpg takes integer ids; the caller's group, not reaped yet.
    unsafe {
        libc::killpg(group, libc::SIGTERM);
        libc::killpg(group, libc::SIGCONT);
    }
    let deadline = Instant::now() + grace;
    let mut polls = 0;
    while !leader_exited(group) && Instant::now() < deadline {
        std::thread::sleep(exit_poll_delay(polls));
        polls += 1;
    }
}

/// Short Git probes and processes stopping on SIGTERM often exit in a
/// millisecond or two. Check quickly at first, then settle at the usual
/// interval for longer commands.
fn exit_poll_delay(poll: u32) -> Duration {
    match poll {
        0 => Duration::from_millis(1),
        1 => Duration::from_millis(2),
        2 => Duration::from_millis(5),
        3 => Duration::from_millis(10),
        _ => POLL_INTERVAL,
    }
}

/// Whether the process `pid` (this process's child) has exited, leaving it
/// unreaped.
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

impl Drop for ChildTree {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.registry.remove(id);
        }
    }
}

impl Registry {
    /// Ends the tree registered as `id`, if its owner has not reaped (and
    /// so unregistered) it yet. Under the lock, like [`Self::close`].
    fn kill_if_live(&self, id: u64) -> bool {
        let mut inner = self.lock();
        match inner.live.remove(&id) {
            Some(killer) => {
                killer.kill();
                true
            }
            None => false,
        }
    }
}

impl ChildTree {
    /// Ends this tree from another thread once `limit` passes, unless the
    /// returned guard is dropped first.
    ///
    /// For a caller that streams the child's output on its own thread and so
    /// cannot poll [`Self::try_wait`] against a deadline: the blocked read
    /// sees end-of-file when the tree is ended. The kill goes through the
    /// registry, so a child its owner already reaped is never signalled. On
    /// Windows without a job (the fallback spawn) it ends the child itself.
    pub(crate) fn watchdog(&self, limit: Duration) -> Watchdog {
        let fired = Arc::new(AtomicBool::new(false));
        let Some(id) = self.id else {
            return Watchdog {
                cancel: None,
                fired,
                thread: None,
            };
        };
        let registry = self.registry;
        let (cancel, cancelled) = channel::<()>();
        let flag = Arc::clone(&fired);
        let thread = std::thread::Builder::new()
            .name("child-tree-deadline".into())
            .spawn(move || {
                if matches!(
                    cancelled.recv_timeout(limit),
                    Err(RecvTimeoutError::Timeout)
                ) && registry.kill_if_live(id)
                {
                    flag.store(true, Ordering::SeqCst);
                }
            })
            .ok();
        Watchdog {
            cancel: Some(cancel),
            fired,
            thread,
        }
    }

    /// Waits for the child to exit, leaving the registry as it is reaped.
    ///
    /// Only bounded when something ends the tree: a [`Self::watchdog`], or a
    /// child that is known to be finishing.
    pub(crate) fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

/// Ends a [`ChildTree`] at its deadline; dropping it disarms the deadline.
pub(crate) struct Watchdog {
    cancel: Option<Sender<()>>,
    fired: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    /// Whether the deadline passed and ended the tree.
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        // Disconnecting wakes the deadline thread at once.
        drop(self.cancel.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// How often a bounded run checks whether its child has exited.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long a tree that is being ended has to exit on SIGTERM before it is
/// killed (ADR-194).
///
/// git removes `index.lock`, `config.lock`, ref locks and temporary packs in
/// its SIGTERM handler; SIGKILL leaves them behind, and every later git in
/// that repository fails until someone deletes them by hand.
#[cfg(unix)]
const TERM_GRACE: Duration = Duration::from_secs(1);
#[cfg(not(unix))]
const TERM_GRACE: Duration = Duration::ZERO;

/// How long output may still be arriving after the child is gone.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// What a bounded run printed, and how it ended.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// Why a bounded run gave no answer.
#[derive(Debug)]
pub(crate) enum RunError {
    /// The program could not be started (or the daemon is stopping).
    Spawn(io::Error),
    /// Waiting for it failed; the tree was ended.
    Wait(io::Error),
    /// The deadline passed (or a descendant held its output open past it);
    /// the tree was ended.
    TimedOut,
    /// Its [`Cancel`] was set; the tree was ended (or never started).
    Cancelled,
    /// The child exited with this status, but a process it started (a hook's
    /// `watcher &`) still held a pipe open once the output wait was over.
    /// The status is real: a commit that exited 0 did commit. Output holders
    /// may keep running. A blocked input writer requires ending the tree.
    OutputHeld(std::process::ExitStatus),
}

/// Ends a [`run_cancellable`] run from another thread (ADR-208).
///
/// Clones share one flag. Setting it ends the run's tree the same way a
/// deadline does (SIGTERM, a grace, then SIGKILL; the job on Windows), and a
/// run that has not started yet never starts.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Ends every run that watches this flag, now and later.
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The only wall-clock bound on a long local write (ADR-208): a checkout
/// that runs the project's hook and LFS, a submodule update, a commit's
/// hooks, a worktree removal. Not a time such a write is expected to meet,
/// only a guard against a tree that never ends; cancelling is how a person
/// or a shutdown ends one sooner.
pub(crate) const LONG_WRITE_CEILING: Duration = Duration::from_secs(30 * 60);

/// After a run's child exits, how long its output may still be arriving. A
/// hook that leaves a background process holding git's stdout open must not
/// hold a long write until [`LONG_WRITE_CEILING`] (ADR-208); a run with a
/// shorter deadline keeps that deadline.
const LONG_OUTPUT_WAIT: Duration = Duration::from_secs(30);

#[cfg(test)]
thread_local! {
    /// Test-only: [`LONG_OUTPUT_WAIT`] for runs on this thread.
    pub(crate) static OUTPUT_WAIT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// [`LONG_OUTPUT_WAIT`], or a test's shorter one on this thread.
fn long_output_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = OUTPUT_WAIT.with(std::cell::Cell::get) {
        return wait;
    }
    LONG_OUTPUT_WAIT
}

/// Runs `command` as a [`ChildTree`] with an empty (or the given) stdin,
/// collecting its output, and ends the whole tree once `limit` passes.
///
/// Every helper process the daemon waits on goes through this: git, `wsl.exe`,
/// `kill`, `taskkill`. Nothing it runs can inherit the daemon's own stdin
/// (ADR-099), and a hung child costs at most `limit` plus a second of grace.
pub(crate) fn run_bounded(
    command: &mut Command,
    input: Option<&[u8]>,
    limit: Duration,
    spawn: impl FnMut(&mut Command) -> io::Result<Child>,
) -> Result<Finished, RunError> {
    run_tree(command, input, limit, None, u64::MAX, spawn)
}

/// [`run_bounded`] for a long local write that runs someone's own code (a
/// hook, an LFS filter): no deadline but `ceiling` ([`LONG_WRITE_CEILING`]),
/// and ended as soon as `cancel` is set (ADR-208). Network steps keep their
/// stall limits instead; this is for work that is slow because it is big.
pub(crate) fn run_cancellable(
    command: &mut Command,
    input: Option<&[u8]>,
    ceiling: Duration,
    cancel: &Cancel,
    spawn: impl FnMut(&mut Command) -> io::Result<Child>,
) -> Result<Finished, RunError> {
    run_tree(command, input, ceiling, Some(cancel), u64::MAX, spawn)
}

/// Like run_bounded, rejecting either pipe past the byte limit.
pub(crate) fn limited_output(
    command: &mut Command,
    limit: Duration,
    bytes: u64,
    spawn: impl FnMut(&mut Command) -> io::Result<Child>,
) -> Result<Finished, RunError> {
    let output = run_tree(command, None, limit, None, bytes.saturating_add(1), spawn)?;
    if output.stdout.len() as u64 > bytes || output.stderr.len() as u64 > bytes {
        return Err(RunError::Wait(io::Error::other(
            "command output exceeded its limit",
        )));
    }
    Ok(output)
}

fn run_tree(
    command: &mut Command,
    input: Option<&[u8]>,
    limit: Duration,
    cancel: Option<&Cancel>,
    bytes: u64,
    spawn: impl FnMut(&mut Command) -> io::Result<Child>,
) -> Result<Finished, RunError> {
    use std::io::Write as _;
    let cancelled = || cancel.is_some_and(Cancel::is_cancelled);
    if cancelled() {
        return Err(RunError::Cancelled);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut tree = ChildTree::spawn(command, spawn).map_err(RunError::Spawn)?;
    let child = tree.child();
    // The write runs on its own thread: a child that fills its stdout pipe
    // before reading all of stdin would otherwise deadlock both sides.
    let writer = match (input, child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => {
            let bytes = bytes.to_vec();
            let (sent, finished) = channel();
            std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
                let _ = sent.send(());
            });
            Some(finished)
        }
        _ => None,
    };
    // Drain both pipes while the child runs: a command whose output fills the
    // pipe buffer would otherwise never exit and look like a timeout.
    let stdout = child
        .stdout
        .take()
        .map(|pipe| spawn_reader(std::io::Read::take(pipe, bytes)));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| spawn_reader(std::io::Read::take(pipe, bytes)));
    let deadline = Instant::now() + limit;
    // The leader is only looked at here, never reaped (Unix): until the
    // output is collected its group id stays reserved, so a cancel that
    // comes while a hook's helper still holds the pipes can end that helper
    // too (ADR-208).
    let mut polls = 0;
    loop {
        match tree.exited() {
            Ok(true) => break,
            Ok(false) if Instant::now() >= deadline || cancelled() => {
                tree.kill();
                return Err(if cancelled() {
                    RunError::Cancelled
                } else {
                    RunError::TimedOut
                });
            }
            Ok(false) => {
                std::thread::sleep(exit_poll_delay(polls));
                polls += 1;
            }
            Err(error) => {
                tree.kill();
                return Err(RunError::Wait(error));
            }
        }
    }
    // Collecting output is bounded too: a descendant (a background process a
    // git alias or a hook left running) can keep the pipes open long after
    // the child exited. Wait for each reader with the deadline left, at most
    // [`LONG_OUTPUT_WAIT`], plus a short grace, then detach it instead of
    // hanging. A cancel ends the wait at once.
    let left = deadline
        .saturating_duration_since(Instant::now())
        .min(long_output_wait());
    let output_deadline = Instant::now() + left + OUTPUT_GRACE;
    let stdout = read_output(stdout, output_deadline, cancel);
    let stderr = read_output(stderr, output_deadline, cancel);
    let held = stdout.is_err() || stderr.is_err();
    // A helper may inherit stdin even when the leader already exited.
    // It shares the readers' deadline. Kill while we still own the group.
    if let Some(writer) = writer {
        while matches!(
            writer.recv_timeout(
                POLL_INTERVAL.min(output_deadline.saturating_duration_since(Instant::now()))
            ),
            Err(RecvTimeoutError::Timeout)
        ) {
            if cancelled() || Instant::now() >= output_deadline {
                tree.kill_until(output_deadline);
                return Err(if cancelled() {
                    RunError::Cancelled
                } else if let Ok(Some(status)) = tree.try_wait() {
                    RunError::OutputHeld(status)
                } else {
                    RunError::TimedOut
                });
            }
        }
    }
    if held && cancelled() {
        // Cancelled while the leader's helpers still run: end them through
        // the group (job) the tree still owns, then reap.
        tree.kill();
        return Err(RunError::Cancelled);
    }
    // Reaping now: the leader has exited, so this returns at once.
    let status = loop {
        match tree.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= output_deadline => {
                tree.kill_until(output_deadline);
                return Err(RunError::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            Err(error) => {
                tree.kill();
                return Err(RunError::Wait(error));
            }
        }
    };
    match (stdout, stderr) {
        (Ok(stdout), Ok(stderr)) => Ok(Finished {
            status,
            stdout,
            stderr,
        }),
        _ => Err(RunError::OutputHeld(status)),
    }
}

/// Reads one pipe to the end on its own thread and sends the bytes back.
///
/// The sender drops when the pipe closes, so the receiver can tell "no more
/// output" from "a descendant still holds the pipe".
fn spawn_reader(
    mut pipe: impl std::io::Read + Send + 'static,
) -> (std::thread::JoinHandle<()>, Receiver<Vec<u8>>) {
    let (sender, receiver) = channel();
    let handle = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });
    (handle, receiver)
}

/// Waits for one reader's output until `deadline` (or until `cancel` is
/// set); then detaches the thread.
///
/// `Err(())` means the bound passed (or the run was cancelled) with the pipe
/// still open, which is a timeout for the whole call rather than empty output.
fn read_output(
    reader: Option<(std::thread::JoinHandle<()>, Receiver<Vec<u8>>)>,
    deadline: Instant,
    cancel: Option<&Cancel>,
) -> Result<Vec<u8>, ()> {
    let Some((handle, receiver)) = reader else {
        return Ok(Vec::new());
    };
    let output = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // A cancellable wait looks at its flag every few polls.
        let wait = match cancel {
            Some(_) => left.min(POLL_INTERVAL * 5),
            None => left,
        };
        match receiver.recv_timeout(wait) {
            Ok(buffer) => break Ok(buffer),
            Err(RecvTimeoutError::Timeout)
                if Instant::now() < deadline && !cancel.is_some_and(Cancel::is_cancelled) => {}
            Err(RecvTimeoutError::Timeout) => break Err(()),
            // The reader thread panicked; treat it as no output.
            Err(RecvTimeoutError::Disconnected) => break Ok(Vec::new()),
        }
    };
    // Dropping the handle detaches a stuck reader instead of joining it.
    drop(handle);
    output
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};

    pub(super) unsafe fn take_stdin() -> io::Result<File> {
        // A private copy, closed on exec so no child inherits it.
        // SAFETY: fcntl on fd 0 with an integer argument.
        let private = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
        if private < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `private` is a fresh descriptor this function owns.
        let private = unsafe { File::from_raw_fd(private) };
        let empty = File::open("/dev/null")?;
        // SAFETY: both are valid descriptors; dup2 replaces fd 0 atomically.
        if unsafe { libc::dup2(empty.as_raw_fd(), libc::STDIN_FILENO) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(private)
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, RawHandle};

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, SetStdHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    pub(super) unsafe fn take_stdin() -> io::Result<File> {
        // SAFETY: plain Win32 calls on this process's own handles; the
        // caller guarantees no other thread spawns meanwhile.
        unsafe {
            let current = GetStdHandle(STD_INPUT_HANDLE);
            if current.is_null() || current == INVALID_HANDLE_VALUE {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "this process has no standard input",
                ));
            }
            // A private, non-inheritable copy for the reader.
            let mut private: HANDLE = std::ptr::null_mut();
            let process = GetCurrentProcess();
            if DuplicateHandle(
                process,
                current,
                process,
                &mut private,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let private = File::from_raw_handle(private as RawHandle);
            let empty = OpenOptions::new().read(true).open("NUL")?;
            if SetStdHandle(STD_INPUT_HANDLE, empty.as_raw_handle() as HANDLE) == 0 {
                return Err(io::Error::last_os_error());
            }
            // The standard handle now owns it for the life of the process.
            let _ = empty.into_raw_handle();
            // The original was inheritable: close it so no child holds the
            // pipe, even as a stray handle.
            CloseHandle(current);
            Ok(private)
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::fs::File;
    use std::io;

    pub(super) unsafe fn take_stdin() -> io::Result<File> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "standard input cannot be moved on this platform",
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// Set in a re-run of this test binary that plays the daemon.
    const CHILD_ENV: &str = "REIN_PROCESS_TREE_TEST_CHILD";

    /// A shell that reports whether its stdin has anything to read.
    const PROBE: &str = "if IFS= read -r line; then echo \"read:$line\"; else echo eof; fi";

    /// Runs `test` (this module's test of that name) in a fresh copy of this
    /// binary whose stdin is a pipe the parent keeps open and never writes
    /// to until `send` — the desktop app's control channel. Returns its
    /// stdout, or fails after `limit`.
    fn run_as_daemon(test: &str, send: &[u8], limit: Duration) -> String {
        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("re-run the test binary");
        let mut stdin = child.stdin.take().expect("stdin");
        let mut stdout = std::io::BufReader::new(child.stdout.take().expect("stdout"));
        let (lines, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            while stdout.read_line(&mut line).unwrap_or(0) > 0 {
                let _ = lines.send(std::mem::take(&mut line));
            }
        });
        let deadline = Instant::now() + limit;
        let mut output = String::new();
        let mut sent = false;
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            match received.recv_timeout(wait) {
                Ok(line) => {
                    // The probes ran; now the control line the reader waits for.
                    if line.starts_with("probes-done") && !sent {
                        stdin.write_all(send).expect("write the control line");
                        stdin.flush().expect("flush");
                        sent = true;
                    }
                    output.push_str(&line);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("the daemon stand-in hung; output so far:\n{output}");
                }
            }
        }
        drop(stdin);
        let status = child.wait().expect("wait");
        assert!(status.success(), "the stand-in failed:\n{output}");
        output
    }

    /// The daemon side of
    /// [`children_never_read_the_control_channel_and_its_reader_still_does`].
    #[test]
    fn daemon_stand_in_with_a_control_channel() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        // Before stdin is taken: the git helper names an empty stdin itself.
        let dir = tempfile::tempdir().expect("dir");
        let fake = dir.path().join("git");
        std::fs::write(&fake, format!("#!/bin/sh\n{PROBE}\n")).expect("fake git");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        crate::worktrees::git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = Some(fake));
        let answer = crate::worktrees::git::run_with_timeout(
            dir.path(),
            ["rev-parse", "--git-dir"],
            Duration::from_secs(10),
        );
        crate::worktrees::git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = None);
        println!("git-helper {}", answer.unwrap_or_else(|error| error));
        // SAFETY: the test harness runs this one test on its own; the
        // harness thread that started it is not spawning anything.
        let control = unsafe { take_stdin() }.expect("take stdin");
        // The desktop channel's reader: a blocking read, pending for as long
        // as the probes run.
        let (lines, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let mut reader = std::io::BufReader::new(control);
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let _ = lines.send(std::mem::take(&mut line));
            }
        });
        // A default spawn, as every helper that does not name a stdin.
        let inherited = Command::new("sh")
            .args(["-c", PROBE])
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn")
            .wait_with_output()
            .expect("probe");
        println!(
            "inherited {}",
            String::from_utf8_lossy(&inherited.stdout).trim()
        );
        let mut tree = ChildTree::spawn(
            Command::new("sh")
                .args(["-c", PROBE])
                .stdout(Stdio::piped()),
            Command::spawn,
        )
        .expect("spawn a tree");
        let mut tree_out = String::new();
        tree.child()
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut tree_out)
            .expect("read");
        tree.wait().expect("wait");
        println!("tree {}", tree_out.trim());
        println!("probes-done");
        let line = received
            .recv_timeout(Duration::from_secs(10))
            .expect("the control line reached the reader");
        println!("control {}", line.trim());
    }

    #[test]
    fn children_never_read_the_control_channel_and_its_reader_still_does() {
        let output = run_as_daemon(
            "process_tree::tests::daemon_stand_in_with_a_control_channel",
            b"{\"type\":\"hello\"}\n",
            Duration::from_secs(30),
        );
        assert!(output.contains("git-helper eof"), "{output}");
        assert!(output.contains("inherited eof"), "{output}");
        assert!(output.contains("tree eof"), "{output}");
        assert!(output.contains("control {\"type\":\"hello\"}"), "{output}");
    }

    #[test]
    fn closing_the_registry_ends_running_trees_and_refuses_new_ones() {
        static REGISTRY: Registry = Registry::new();
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("grandchild.pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; wait",
            marker.to_str().expect("utf-8 path")
        );
        let mut tree = ChildTree::spawn_in(
            &REGISTRY,
            Command::new("sh")
                .args(["-c", &script])
                .stdin(Stdio::null()),
            Command::spawn,
        )
        .expect("spawn");
        let grandchild = wait_for_pid(&marker);
        assert_eq!(REGISTRY.close(), 1, "the running tree was ended");
        let deadline = Instant::now() + Duration::from_secs(10);
        while tree.try_wait().expect("try_wait").is_none() {
            assert!(Instant::now() < deadline, "the child survived the close");
            std::thread::sleep(Duration::from_millis(20));
        }
        wait_gone(grandchild);
        let refused = ChildTree::spawn_in(
            &REGISTRY,
            Command::new("true").stdin(Stdio::null()),
            Command::spawn,
        );
        assert!(refused.is_err(), "no tree starts after the close");
        drop(tree);
        assert!(REGISTRY.lock().live.is_empty());
    }

    #[test]
    fn a_finished_tree_leaves_the_registry() {
        static REGISTRY: Registry = Registry::new();
        let mut tree = ChildTree::spawn_in(
            &REGISTRY,
            Command::new("true").stdin(Stdio::null()),
            Command::spawn,
        )
        .expect("spawn");
        assert_eq!(REGISTRY.lock().live.len(), 1);
        tree.wait().expect("wait");
        // Gone as soon as it is reaped, before the tree is dropped: a close
        // now must not signal a group id that may already be reused.
        assert!(REGISTRY.lock().live.is_empty());
        assert_eq!(REGISTRY.close(), 0);
        drop(tree);
    }

    /// The pid a test script wrote to `marker`.
    fn wait_for_pid(marker: &std::path::Path) -> libc::pid_t {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pid) = std::fs::read_to_string(marker)
                .ok()
                .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "the grandchild never started");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until `pid` no longer exists.
    fn wait_gone(pid: libc::pid_t) {
        let deadline = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks that the pid exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "the grandchild survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn inherited_stdin_and_a_deferred_reap_do_not_hold_the_caller() {
        let start = Instant::now();
        let result = run_bounded(
            Command::new("sh").args(["-c", "exec 3<&0; sleep 20 <&3 >/dev/null 2>&1 & exit 0"]),
            Some(&vec![1; 4 * 1024 * 1024]),
            Duration::from_secs(1),
            Command::spawn,
        );
        assert!(matches!(result, Err(RunError::OutputHeld(status)) if status.success()));
        assert!(start.elapsed() < Duration::from_secs(5));

        let registry = Box::leak(Box::new(Registry::new()));
        let mut tree =
            ChildTree::spawn_in(registry, Command::new("sleep").arg("20"), Command::spawn).unwrap();
        let pid = tree.child().id() as libc::pid_t;
        tree.kill_until(Instant::now());
        assert!(tree.child.is_none());
        tree.kill();
        assert_eq!(registry.close(), 0);
        wait_gone(pid);
    }

    #[test]
    fn a_bounded_run_answers_or_ends_at_its_deadline() {
        assert!(
            limited_output(
                Command::new("sh").args(["-c", "printf abcdef"]),
                Duration::from_secs(2),
                4,
                Command::spawn
            )
            .is_err()
        );
        let done = run_bounded(
            Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]),
            None,
            Duration::from_secs(10),
            Command::spawn,
        )
        .expect("finished");
        assert_eq!(done.status.code(), Some(3));
        assert_eq!(done.stdout, b"out\n");
        assert_eq!(done.stderr, b"err\n");

        let echoed = run_bounded(
            &mut Command::new("cat"),
            Some(b"fed"),
            Duration::from_secs(10),
            Command::spawn,
        )
        .expect("finished");
        assert_eq!(echoed.stdout, b"fed");

        let started = Instant::now();
        let hung = run_bounded(
            Command::new("sh").args(["-c", "sleep 30 & wait"]),
            None,
            Duration::from_millis(200),
            Command::spawn,
        );
        assert!(matches!(hung, Err(RunError::TimedOut)), "{hung:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A cancellable run has no deadline but its ceiling: a child that runs
    /// past what a short bound would allow still finishes (ADR-208).
    #[test]
    fn a_cancellable_run_lets_a_slow_child_finish() {
        let cancel = Cancel::new();
        let done = run_cancellable(
            Command::new("sh").args(["-c", "sleep 1; echo done"]),
            None,
            LONG_WRITE_CEILING,
            &cancel,
            Command::spawn,
        )
        .expect("finished");
        assert!(done.status.success());
        assert_eq!(done.stdout, b"done\n");
    }

    /// Setting the cancel flag ends the tree the way a deadline does: SIGTERM
    /// first, so a git can remove its lock, then the group is gone.
    #[test]
    fn a_cancelled_run_ends_its_tree_and_lets_it_clean_up() {
        let dir = tempfile::tempdir().expect("dir");
        let lock = dir.path().join("index.lock");
        let ready = dir.path().join("ready");
        let script = format!(
            "trap 'rm -f \"$0\"; exit 143' TERM; : > \"$0\"; : > '{}'; while :; do sleep 0.05; done",
            ready.to_str().expect("utf-8 path"),
        );
        let cancel = Cancel::new();
        let canceller = {
            let cancel = cancel.clone();
            let ready = ready.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !ready.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                cancel.cancel();
            })
        };
        let started = Instant::now();
        let ended = run_cancellable(
            Command::new("sh").args(["-c", &script, lock.to_str().expect("utf-8 path")]),
            None,
            LONG_WRITE_CEILING,
            &cancel,
            Command::spawn,
        );
        canceller.join().expect("canceller");
        assert!(matches!(ended, Err(RunError::Cancelled)), "{ended:?}");
        assert!(ready.exists(), "the stand-in started");
        assert!(!lock.exists(), "the stand-in cleaned up its lock");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A run whose flag is already set never starts.
    #[test]
    fn a_run_cancelled_before_it_starts_spawns_nothing() {
        let cancel = Cancel::new();
        cancel.cancel();
        let mut spawned = false;
        let ended = run_cancellable(
            &mut Command::new("true"),
            None,
            LONG_WRITE_CEILING,
            &cancel,
            |command| {
                spawned = true;
                command.spawn()
            },
        );
        assert!(matches!(ended, Err(RunError::Cancelled)), "{ended:?}");
        assert!(!spawned);
    }

    /// A child that exits but leaves a background process holding its output
    /// open does not hold a cancellable run until the ceiling: a cancel ends
    /// the wait at once, and the helper still holding the pipes is ended
    /// with it, through the group the run still owns, while a process
    /// outside the tree keeps running (ADR-208).
    #[test]
    fn a_cancel_after_the_leader_exits_ends_its_helper_and_nothing_else() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("helper.pid");
        let mut unrelated = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("an unrelated process");
        let cancel = Cancel::new();
        let canceller = {
            let cancel = cancel.clone();
            let marker = marker.clone();
            std::thread::spawn(move || {
                let helper = wait_for_pid(&marker);
                // The leader has exited by now: only its helper is left.
                std::thread::sleep(Duration::from_millis(300));
                cancel.cancel();
                helper
            })
        };
        let started = Instant::now();
        let script = format!(
            "sleep 30 & echo $! > '{}'; exit 0",
            marker.to_str().expect("utf-8 path")
        );
        let ended = run_cancellable(
            Command::new("sh").args(["-c", &script]),
            None,
            LONG_WRITE_CEILING,
            &cancel,
            Command::spawn,
        );
        let helper = canceller.join().expect("canceller");
        assert!(matches!(ended, Err(RunError::Cancelled)), "{ended:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        wait_gone(helper);
        assert!(
            unrelated.try_wait().expect("look").is_none(),
            "a process outside the tree survives the cancel"
        );
        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }

    /// A child that exits 0 while a helper it started keeps the pipes open
    /// ends the run after the output wait, not at its (long) deadline, and
    /// keeps the real exit status: a commit whose post-commit hook left a
    /// watcher running did commit. The helper is left running.
    #[test]
    fn a_held_pipe_after_a_successful_exit_keeps_the_status() {
        OUTPUT_WAIT.with(|wait| wait.set(Some(Duration::from_millis(300))));
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("helper.pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; exit 0",
            marker.to_str().expect("utf-8 path")
        );
        for cancellable in [true, false] {
            let started = Instant::now();
            let ended = if cancellable {
                run_cancellable(
                    Command::new("sh").args(["-c", &script]),
                    None,
                    LONG_WRITE_CEILING,
                    &Cancel::new(),
                    Command::spawn,
                )
            } else {
                run_bounded(
                    Command::new("sh").args(["-c", &script]),
                    None,
                    Duration::from_secs(60),
                    Command::spawn,
                )
            };
            match ended {
                Err(RunError::OutputHeld(status)) => assert!(status.success()),
                other => panic!("expected the held output to be reported: {other:?}"),
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the output wait, not the deadline: {:?}",
                started.elapsed()
            );
            let helper = wait_for_pid(&marker);
            // SAFETY: signal 0 only checks that the pid exists.
            assert_eq!(unsafe { libc::kill(helper, 0) }, 0, "the helper is left");
            // SAFETY: the helper this test's script started.
            unsafe { libc::kill(helper, libc::SIGKILL) };
            let _ = std::fs::remove_file(&marker);
        }
        OUTPUT_WAIT.with(|wait| wait.set(None));
    }

    /// A timed-out tree gets SIGTERM first, so git's signal handler can
    /// remove its lock files before anything is forced (ADR-194).
    #[test]
    fn a_timed_out_tree_is_asked_to_stop_before_it_is_killed() {
        let dir = tempfile::tempdir().expect("dir");
        let lock = dir.path().join("index.lock");
        let ready = dir.path().join("ready");
        // Stands in for git: holds a lock and removes it when terminated.
        let script = format!(
            "trap 'rm -f \"$0\"; exit 143' TERM; : > \"$0\"; : > '{}'; while :; do sleep 0.05; done",
            ready.to_str().expect("utf-8 path"),
        );
        let started = Instant::now();
        let ended = run_bounded(
            Command::new("sh").args(["-c", &script, lock.to_str().expect("utf-8 path")]),
            None,
            Duration::from_millis(500),
            Command::spawn,
        );
        assert!(matches!(ended, Err(RunError::TimedOut)), "{ended:?}");
        assert!(ready.exists(), "the stand-in started");
        assert!(!lock.exists(), "the stand-in cleaned up its lock");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A tree that ignores SIGTERM is still ended after the grace period,
    /// grandchildren included.
    #[test]
    fn a_tree_that_ignores_sigterm_is_killed_after_the_grace() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("grandchild.pid");
        let script = format!(
            "trap '' TERM; sh -c 'trap \"\" TERM; while :; do sleep 0.05; done' & echo $! > '{}'; while :; do sleep 0.05; done",
            marker.to_str().expect("utf-8 path")
        );
        let started = Instant::now();
        let ended = run_bounded(
            Command::new("sh").args(["-c", &script]),
            None,
            Duration::from_millis(300),
            Command::spawn,
        );
        assert!(matches!(ended, Err(RunError::TimedOut)), "{ended:?}");
        let elapsed = started.elapsed();
        assert!(elapsed >= TERM_GRACE, "the grace was given: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
        wait_gone(wait_for_pid(&marker));
    }

    /// When the leader exits on SIGTERM but a helper in its group ignores it,
    /// the helper is still ended: the group is killed before the leader is
    /// reaped, so its id cannot name another group.
    #[test]
    fn a_helper_that_outlives_its_terminated_leader_is_killed() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("helper.pid");
        let script = format!(
            "sh -c 'trap \"\" TERM; while :; do sleep 0.05; done' & echo $! > '{}'; while :; do sleep 0.05; done",
            marker.to_str().expect("utf-8 path")
        );
        let mut tree = ChildTree::spawn(
            Command::new("sh")
                .args(["-c", &script])
                .stdin(Stdio::null()),
            Command::spawn,
        )
        .expect("spawn");
        let helper = wait_for_pid(&marker);
        let started = Instant::now();
        tree.kill();
        assert!(
            started.elapsed() < TERM_GRACE,
            "the leader exited on SIGTERM, so no grace was waited out"
        );
        wait_gone(helper);
    }

    /// A tree that stops at once on SIGTERM is looked at again within a
    /// millisecond, not a whole poll interval later.
    #[test]
    fn a_child_is_polled_quickly_at_first() {
        assert_eq!(exit_poll_delay(0), Duration::from_millis(1));
        let ramp: Duration = (0..4).map(exit_poll_delay).sum();
        assert!(ramp < POLL_INTERVAL, "{ramp:?}");
        assert!((0..4).all(|poll| exit_poll_delay(poll) <= exit_poll_delay(poll + 1)));
        assert_eq!(exit_poll_delay(4), POLL_INTERVAL);
        assert_eq!(exit_poll_delay(1000), POLL_INTERVAL);
    }

    #[test]
    fn a_watchdog_ends_a_streaming_tree_at_its_deadline() {
        let mut tree = ChildTree::spawn(
            Command::new("sh")
                .args(["-c", "echo first; sleep 30"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
            Command::spawn,
        )
        .expect("spawn");
        let watchdog = tree.watchdog(Duration::from_millis(200));
        let mut out = String::new();
        let started = Instant::now();
        tree.child()
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut out)
            .expect("read");
        assert_eq!(out, "first\n");
        assert!(started.elapsed() < Duration::from_secs(5), "the read ended");
        tree.wait().expect("reaped");
        assert!(watchdog.fired());

        // Disarmed in time: never fires.
        let mut quick = ChildTree::spawn(Command::new("true").stdin(Stdio::null()), Command::spawn)
            .expect("spawn");
        let watchdog = quick.watchdog(Duration::from_secs(30));
        quick.wait().expect("reaped");
        assert!(!watchdog.fired());
        drop(watchdog);
    }

    #[test]
    fn a_killed_tree_takes_its_grandchildren_with_it() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("grandchild.pid");
        // The child starts a grandchild that outlives it unless killed, as
        // Git for Windows' launcher starts the real git.
        let script = format!(
            "sleep 30 & echo $! > '{}'; wait",
            marker.to_str().expect("utf-8 path")
        );
        let mut tree = ChildTree::spawn(
            Command::new("sh")
                .args(["-c", &script])
                .stdin(Stdio::null()),
            Command::spawn,
        )
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        let grandchild = loop {
            if let Some(pid) = std::fs::read_to_string(&marker)
                .ok()
                .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the grandchild never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        tree.kill();
        let deadline = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks that the pid exists.
        while unsafe { libc::kill(grandchild, 0) } == 0 {
            assert!(
                Instant::now() < deadline,
                "the grandchild survived the kill"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
