//! Stopping one dev server a thread started (ADR-203).
//!
//! The service checks ownership with a fresh scan first; this module only
//! decides what to signal and does it. A server is ended with its process
//! group, since `npm run dev` is a tree (npm, a shell, node) whose parts
//! share one group, unless that group is one rein must keep: the daemon's,
//! a harness's (which holds the agent and its MCP servers), or a terminal
//! shell's. Then only the server process itself is signalled. A harness
//! (its session's process and the launchers below it down to the real
//! program), the daemon and pids 0 and 1 are never signalled at all.
//!
//! - **Unix:** SIGTERM, then SIGKILL after [`GRACE`] if anything is left.
//! - **Windows:** `taskkill /T` (a polite close), then `taskkill /T /F`.
//!
//! A pid is signalled only while the OS still reports the start time the scan
//! that listed it saw, so a pid reused meanwhile is never touched.

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use rein_protocol::{LocalServerSource, ProtoError, ProtoErrorCode};

use super::scan::Root;
use crate::host_load::kill::{self, ProcessIdentity};

/// How long a server has to exit after the polite signal.
pub(crate) const GRACE: Duration = Duration::from_secs(3);

/// How often the stop looks whether the server has gone.
const POLL: Duration = Duration::from_millis(100);

/// What a stop may not touch.
#[derive(Clone, Debug, Default)]
pub(crate) struct Guard {
    /// Never signalled: the daemon and each harness process.
    refuse: HashSet<u32>,
    /// Groups never signalled as a whole: the daemon's, each harness's and
    /// each terminal shell's.
    keep_groups: HashSet<u32>,
}

impl Guard {
    /// The guard for a daemon whose threads run `roots`, with the harness
    /// processes a scan found (`scan::harnesses`: each agent root and the
    /// launchers below it down to the real program).
    pub(crate) fn new(roots: &[Root], harnesses: &BTreeSet<u32>, daemon_pid: u32) -> Self {
        let mut guard = Self::default();
        guard.refuse.insert(daemon_pid);
        guard.keep_groups.insert(daemon_pid);
        if let Some(group) = group_of(daemon_pid) {
            guard.keep_groups.insert(group);
        }
        for root in roots {
            if root.source == LocalServerSource::Agent {
                guard.refuse.insert(root.pid);
            }
            guard.keep_groups.insert(root.pid);
        }
        for &pid in harnesses {
            guard.refuse.insert(pid);
            guard.keep_groups.insert(pid);
        }
        guard
    }
}

/// What a stop signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The whole process group with this id.
    Group(u32),
    /// The server process alone.
    Process(u32),
}

/// Why a stop did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StopError {
    /// The listener is the harness or the daemon itself.
    Protected,
    /// The process still runs but the OS will not say which one it is (its
    /// start time cannot be read), so it is not signalled.
    Unidentified,
    /// The OS refused the signal.
    Failed(String),
}

impl StopError {
    pub(crate) fn into_proto(self) -> ProtoError {
        match self {
            Self::Protected => ProtoError::new(
                ProtoErrorCode::Forbidden,
                "this port belongs to the agent itself, not a server it started",
                "Stop the agent's turn instead",
            ),
            Self::Unidentified => ProtoError::new(
                ProtoErrorCode::Forbidden,
                "this computer could not check which process holds the port, so it was left running",
                "Stop it from a terminal on that computer",
            ),
            Self::Failed(reason) => ProtoError::new(
                ProtoErrorCode::Internal,
                format!("the server could not be stopped: {reason}"),
                "Stop it from a terminal on that computer",
            ),
        }
    }
}

/// What to signal for the server `pid` in group `group`.
pub(crate) fn target(pid: u32, group: Option<u32>, guard: &Guard) -> Result<Target, StopError> {
    if pid <= 1 || guard.refuse.contains(&pid) {
        return Err(StopError::Protected);
    }
    Ok(match group {
        Some(group) if group > 1 && !guard.refuse.contains(&group) => {
            // A group rein keeps may still be the server's own when it leads
            // it (a terminal shell that `exec`-ed the server).
            if group == pid || !guard.keep_groups.contains(&group) {
                Target::Group(group)
            } else {
                Target::Process(pid)
            }
        }
        _ => Target::Process(pid),
    })
}

/// Stops the server `pid`, which the scan that listed it saw start at
/// `scanned`. Already gone counts as stopped, and so does a pid that now
/// names a later process: nothing is signalled then. With no scanned start
/// time (the OS would not say), the one read now is held to instead. A live
/// pid the OS will not identify now is refused, never signalled.
pub(crate) fn stop_server(
    pid: u32,
    scanned: Option<ProcessIdentity>,
    guard: &Guard,
) -> Result<(), StopError> {
    // Checked before anything is read, so a protected pid is refused even
    // when it cannot be identified.
    target(pid, None, guard)?;
    let Some(identity) = identified(kill::identify(pid), || exists(pid))? else {
        return Ok(());
    };
    if scanned.is_some_and(|scanned| scanned != identity) {
        // The listed server is gone and its pid was reused.
        return Ok(());
    }
    let target = target(pid, group_of(pid), guard)?;
    if !signal(target, pid, identity, false)? {
        return Ok(());
    }
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        if !alive(target, pid, identity) {
            return Ok(());
        }
        std::thread::sleep(POLL);
    }
    if alive(target, pid, identity) {
        signal(target, pid, identity, true)?;
    }
    Ok(())
}

/// The identity a stop holds to: `None` when the process is gone, and an
/// error when it still runs but could not be identified, so the person sees
/// why nothing happened instead of a Stop that did nothing.
fn identified(
    now: Option<ProcessIdentity>,
    exists: impl FnOnce() -> bool,
) -> Result<Option<ProcessIdentity>, StopError> {
    match now {
        Some(identity) => Ok(Some(identity)),
        None if exists() => Err(StopError::Unidentified),
        None => Ok(None),
    }
}

/// Whether any process has `pid`, including one rein may not inspect.
#[cfg(unix)]
fn exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal zero to a positive pid only checks it.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn exists(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: a plain call; a non-null handle is closed below.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // SAFETY: reads this thread's last error, set by the call above.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    // SAFETY: a handle this function opened.
    unsafe { CloseHandle(handle) };
    true
}

#[cfg(not(any(unix, windows)))]
fn exists(_pid: u32) -> bool {
    false
}

/// `pid`'s process group, where the OS has them.
#[cfg(unix)]
fn group_of(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: a plain query of a positive pid.
    let group = unsafe { libc::getpgid(pid) };
    u32::try_from(group).ok().filter(|group| *group > 0)
}

#[cfg(not(unix))]
fn group_of(_pid: u32) -> Option<u32> {
    None
}

/// Whether `pid` is still the process the stop began with. A zombie has
/// exited already; only its parent's wait is missing.
fn still(pid: u32, identity: ProcessIdentity) -> bool {
    kill::identify(pid) == Some(identity) && !defunct(pid)
}

#[cfg(target_os = "linux")]
fn defunct(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rfind(')')
            .and_then(|close| stat[close + 1..].split_whitespace().next())
            == Some("Z")
    })
}

#[cfg(not(target_os = "linux"))]
fn defunct(_pid: u32) -> bool {
    false
}

/// Whether anything the stop aims at still runs.
fn alive(target: Target, pid: u32, identity: ProcessIdentity) -> bool {
    match target {
        Target::Process(_) => still(pid, identity),
        #[cfg(unix)]
        Target::Group(group) => {
            if still(pid, identity) {
                return true;
            }
            let Ok(group) = libc::pid_t::try_from(group) else {
                return false;
            };
            // Signal zero: whether any member is left. A member that is a
            // zombie answers too, which only costs the wait.
            // SAFETY: a plain probe of a positive group id.
            unsafe { libc::killpg(group, 0) == 0 }
        }
        #[cfg(not(unix))]
        Target::Group(_) => still(pid, identity),
    }
}

/// Sends the polite signal, or the forceful one. `false` when the server
/// was already gone.
#[cfg(unix)]
fn signal(
    target: Target,
    pid: u32,
    identity: ProcessIdentity,
    force: bool,
) -> Result<bool, StopError> {
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    let result = match target {
        Target::Group(group) => {
            // Signal the group only while its member the person stopped is
            // still the same process, or, after the polite signal, while the
            // group still has members: a group id stays taken while any
            // member lives, so it cannot name a stranger then.
            if !force && !still(pid, identity) {
                return Ok(false);
            }
            let group = libc::pid_t::try_from(group).map_err(|_| StopError::Protected)?;
            // SAFETY: a plain signal to a positive group id.
            unsafe { libc::killpg(group, signal) }
        }
        Target::Process(pid) => {
            if !still(pid, identity) {
                return Ok(false);
            }
            let pid = libc::pid_t::try_from(pid).map_err(|_| StopError::Protected)?;
            // SAFETY: a plain signal to a positive pid checked just above.
            unsafe { libc::kill(pid, signal) }
        }
    };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(false);
    }
    Err(StopError::Failed(error.to_string()))
}

#[cfg(windows)]
fn signal(
    target: Target,
    pid: u32,
    identity: ProcessIdentity,
    force: bool,
) -> Result<bool, StopError> {
    use crate::host_load::kill::{AgentKiller as _, KillOutcome, SystemKiller};
    // Windows has no process groups: the target is always the server, and
    // `/T` takes the tree it started.
    let _ = target;
    if force {
        return match SystemKiller.end_tree(pid, identity) {
            Ok(KillOutcome::Ended) => Ok(true),
            Ok(KillOutcome::NotRunning) => Ok(false),
            Err(error) => Err(StopError::Failed(error.to_string())),
        };
    }
    if !still(pid, identity) {
        return Ok(false);
    }
    // A polite close: console servers often ignore it, and the forceful
    // stop follows after the grace.
    let mut command = std::process::Command::new("taskkill");
    command.args(["/T", "/PID", &pid.to_string()]);
    let _ = crate::process_tree::run_bounded(&mut command, None, GRACE, |command| {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW).spawn()
    });
    Ok(true)
}

#[cfg(not(any(unix, windows)))]
fn signal(
    _target: Target,
    _pid: u32,
    _identity: ProcessIdentity,
    _force: bool,
) -> Result<bool, StopError> {
    Err(StopError::Failed("not supported on this system".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{TerminalId, ThreadId};

    fn guard() -> Guard {
        let roots = [
            Root {
                thread_id: ThreadId::new("t1"),
                pid: 100,
                source: LocalServerSource::Agent,
                ports: Vec::new(),
            },
            Root {
                thread_id: ThreadId::new("t1"),
                pid: 200,
                source: LocalServerSource::Terminal {
                    terminal_id: TerminalId::new("term_1"),
                },
                ports: Vec::new(),
            },
        ];
        Guard::new(&roots, &BTreeSet::from([100, 101]), 1)
    }

    #[test]
    fn the_harness_the_daemon_and_init_are_never_signalled() {
        let guard = guard();
        // 101 is the harness behind the launcher 100 (`cmd.exe` →
        // `opencode`), on Windows with no group.
        for pid in [0, 1, 100, 101] {
            assert_eq!(target(pid, Some(pid), &guard), Err(StopError::Protected));
            assert_eq!(target(pid, None, &guard), Err(StopError::Protected));
        }
        assert_eq!(stop_server(101, None, &guard), Err(StopError::Protected));
    }

    #[test]
    fn a_server_is_stopped_with_its_own_group() {
        // `npm run dev` from the agent's Bash tool: its shell's group.
        assert_eq!(target(301, Some(300), &guard()), Ok(Target::Group(300)));
        assert_eq!(target(301, Some(301), &guard()), Ok(Target::Group(301)));
    }

    #[test]
    fn a_group_rein_keeps_is_never_signalled_whole() {
        let guard = guard();
        // In the harness's group (beside its MCP servers): the server only.
        assert_eq!(target(301, Some(100), &guard), Ok(Target::Process(301)));
        // In a terminal shell's group: the server only, the shell stays.
        assert_eq!(target(201, Some(200), &guard), Ok(Target::Process(201)));
        // A terminal shell that `exec`-ed the server leads its own group.
        assert_eq!(target(200, Some(200), &guard), Ok(Target::Group(200)));
        // No group known (Windows): the server and its tree.
        assert_eq!(target(301, None, &guard), Ok(Target::Process(301)));
    }

    #[cfg(unix)]
    fn spawn_group(script: &str) -> (u32, std::thread::JoinHandle<()>) {
        use std::os::unix::process::CommandExt as _;
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh");
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("ready");
        let pid = child.id();
        // Reaped as soon as it exits, as init reaps a reparented server.
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });
        (pid, reaper)
    }

    #[cfg(unix)]
    #[test]
    fn a_server_ends_at_the_polite_signal() {
        let (pid, reaper) = spawn_group("echo up; exec sleep 30");
        let started = Instant::now();
        stop_server(pid, kill::identify(pid), &guard()).expect("stop");
        reaper.join().unwrap();
        assert!(started.elapsed() < GRACE, "it ended without the grace");
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_ignores_the_polite_signal_is_killed_after_the_grace() {
        // The shell ignores SIGTERM and so does the sleep it waits on.
        let (pid, reaper) = spawn_group("trap '' TERM; echo up; sleep 30; sleep 30");
        let started = Instant::now();
        stop_server(pid, None, &guard()).expect("stop");
        reaper.join().unwrap();
        assert!(started.elapsed() >= GRACE, "SIGKILL waited for the grace");
        assert!(kill::identify(pid).is_none() || defunct(pid));
    }

    #[test]
    fn a_server_that_is_gone_is_already_stopped() {
        // A pid no process has: nothing to do.
        assert_eq!(stop_server(u32::MAX - 7, None, &guard()), Ok(()));
        assert!(!exists(u32::MAX - 7));
    }

    /// A live process the OS will not identify is refused with an error the
    /// row shows, not answered as stopped.
    #[test]
    fn a_live_server_that_cannot_be_identified_is_refused_not_ignored() {
        let identity = ProcessIdentity(42);
        assert_eq!(
            identified(Some(identity), || unreachable!()),
            Ok(Some(identity))
        );
        assert_eq!(identified(None, || false), Ok(None));
        assert_eq!(identified(None, || true), Err(StopError::Unidentified));
        let error = StopError::Unidentified.into_proto();
        assert_eq!(error.code, ProtoErrorCode::Forbidden);
        assert!(error.message.contains("left running"), "{}", error.message);
        // The real check sees a live process.
        assert!(exists(std::process::id()));
    }

    /// The pid the scan listed now names a later process: it is left alone.
    #[cfg(unix)]
    #[test]
    fn a_pid_that_started_after_the_scan_is_never_signalled() {
        let (pid, reaper) = spawn_group("echo up; exec sleep 30");
        let now = kill::identify(pid).expect("identity");
        let earlier = ProcessIdentity(now.0.wrapping_sub(1));
        assert_eq!(stop_server(pid, Some(earlier), &guard()), Ok(()));
        assert_eq!(kill::identify(pid), Some(now), "still running");
        stop_server(pid, Some(now), &guard()).expect("stop");
        reaper.join().unwrap();
    }
}
