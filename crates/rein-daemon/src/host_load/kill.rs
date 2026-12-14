//! Ending a stuck agent's processes for a force stop, only when they are
//! provably the agent's (ADR-140).
//!
//! A pid alone is not a process: once the harness exits, the kernel may give
//! its number to anything else. So a harness's identity is recorded as its
//! session goes live (the pid plus the OS's own start time for it), and a
//! force stop signals that pid only while the OS still reports the same
//! start time for it. Where the identity cannot be read, nothing is
//! signalled.
//!
//! - **Linux:** the start time in `/proc/<pid>/stat`.
//! - **macOS:** the start time `proc_pidinfo(PROC_PIDTBSDINFO)` reports.
//! - **Windows:** the creation time `GetProcessTimes` reports, read through
//!   a handle that is kept open while the tree is ended, so the pid cannot
//!   be reused in between.

use std::fmt;

/// A process's start time as its OS records it: with the pid, it names one
/// process for as long as the machine runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity(pub u64);

/// What a force stop found when it went to end a harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillOutcome {
    /// The harness and every process it started were signalled.
    Ended,
    /// The recorded process is not running any more (gone, or its pid now
    /// names another process): there was nothing of the agent's to end.
    NotRunning,
}

/// Why a force stop refused to signal anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KillRefusal {
    /// The adapter runs no process of its own.
    NoProcess,
    /// Pid 0 or 1: signalling it would reach the daemon's own group or init.
    ReservedPid(u32),
    /// The OS did not say when the harness started, so a later process with
    /// the same pid could not be told apart from it.
    NoIdentity(u32),
    /// The signal itself failed.
    Failed(String),
}

impl fmt::Display for KillRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProcess => write!(f, "this agent has no process rein can end"),
            Self::ReservedPid(pid) => write!(f, "refused to end reserved process {pid}"),
            Self::NoIdentity(pid) => write!(
                f,
                "could not confirm that process {pid} is still this agent, so it was left alone"
            ),
            Self::Failed(error) => write!(f, "could not end the agent's processes: {error}"),
        }
    }
}

/// What the force stop asks of the OS. The daemon uses [`SystemKiller`];
/// tests give their own.
pub(crate) trait AgentKiller: Send + Sync {
    /// `pid`'s identity now, or `None` when it is gone or unreadable.
    fn identify(&self, pid: u32) -> Option<ProcessIdentity>;

    /// Ends `pid` and every process it started, provided `pid` is still the
    /// process `expected` names. Never waits for them to exit.
    fn end_tree(&self, pid: u32, expected: ProcessIdentity) -> Result<KillOutcome, KillRefusal>;
}

/// Whether a harness recorded as `pid` with `recorded` may be signalled now
/// that the OS reports `now` for that pid. Pure, so every case is a test.
pub(crate) fn verify(
    pid: u32,
    recorded: Option<ProcessIdentity>,
    now: Option<ProcessIdentity>,
) -> Result<Option<ProcessIdentity>, KillRefusal> {
    if pid <= 1 {
        return Err(KillRefusal::ReservedPid(pid));
    }
    let Some(recorded) = recorded else {
        return Err(KillRefusal::NoIdentity(pid));
    };
    // Gone, or another process now: nothing of the agent's runs under it.
    Ok((now == Some(recorded)).then_some(recorded))
}

/// The machine's own processes.
#[derive(Debug, Default)]
pub(crate) struct SystemKiller;

impl AgentKiller for SystemKiller {
    fn identify(&self, pid: u32) -> Option<ProcessIdentity> {
        if pid <= 1 {
            return None;
        }
        identify(pid)
    }

    #[cfg(unix)]
    fn end_tree(&self, pid: u32, expected: ProcessIdentity) -> Result<KillOutcome, KillRefusal> {
        if verify(pid, Some(expected), identify(pid))?.is_none() {
            return Ok(KillOutcome::NotRunning);
        }
        let group = libc::pid_t::try_from(pid).map_err(|_| KillRefusal::ReservedPid(pid))?;
        // A harness leads its own process group (its pid is the group id), so
        // one signal reaches every process it started. A group id stays
        // reserved while any member lives, so it cannot name a stranger.
        // SAFETY: plain signals to a positive group and process id.
        if unsafe { libc::killpg(group, libc::SIGKILL) } == 0 {
            return Ok(KillOutcome::Ended);
        }
        let group_error = std::io::Error::last_os_error();
        // No such group: the leader may run outside one (an adapter that did
        // not make it a leader); end the process itself, still verified.
        // SAFETY: as above.
        if unsafe { libc::kill(group, libc::SIGKILL) } == 0 {
            return Ok(KillOutcome::Ended);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            // It exited between the check and the signal.
            return Ok(KillOutcome::NotRunning);
        }
        Err(KillRefusal::Failed(format!("{group_error}; {error}")))
    }

    #[cfg(windows)]
    fn end_tree(&self, pid: u32, expected: ProcessIdentity) -> Result<KillOutcome, KillRefusal> {
        windows::end_tree(pid, expected)
    }

    #[cfg(not(any(unix, windows)))]
    fn end_tree(&self, pid: u32, _expected: ProcessIdentity) -> Result<KillOutcome, KillRefusal> {
        Err(KillRefusal::NoIdentity(pid))
    }
}

/// `pid`'s start time in clock ticks since boot (Linux).
#[cfg(target_os = "linux")]
pub(crate) fn identify(pid: u32) -> Option<ProcessIdentity> {
    let line = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    super::agents::parse_proc_stat(line.trim_end(), 1, 1.0).map(|proc| ProcessIdentity(proc.start))
}

/// `pid`'s start time in microseconds since the epoch (macOS).
#[cfg(target_os = "macos")]
pub(crate) fn identify(pid: u32) -> Option<ProcessIdentity> {
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: a zeroed plain struct the call fills.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: an out buffer of exactly the size given.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    Some(ProcessIdentity(
        info.pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec),
    ))
}

#[cfg(windows)]
pub(crate) fn identify(pid: u32) -> Option<ProcessIdentity> {
    let handle = windows::Handle::open(pid)?;
    handle.created()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn identify(_pid: u32) -> Option<ProcessIdentity> {
    None
}

#[cfg(windows)]
mod windows {
    use super::{KillOutcome, KillRefusal, ProcessIdentity, verify};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// An open process handle: while it is open, the pid is not reused.
    pub(super) struct Handle(HANDLE);

    impl Handle {
        pub(super) fn open(pid: u32) -> Option<Self> {
            // SAFETY: a plain call; a null handle is checked below.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            (!handle.is_null()).then_some(Self(handle))
        }

        pub(super) fn created(&self) -> Option<ProcessIdentity> {
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: an open handle and four valid out pointers.
            let ok = unsafe {
                GetProcessTimes(self.0, &mut created, &mut exited, &mut kernel, &mut user)
            };
            (ok != 0).then(|| {
                ProcessIdentity(
                    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
                )
            })
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle this value opened and closes once.
            unsafe { CloseHandle(self.0) };
        }
    }

    pub(super) fn end_tree(
        pid: u32,
        expected: ProcessIdentity,
    ) -> Result<KillOutcome, KillRefusal> {
        let Some(handle) = Handle::open(pid) else {
            return Ok(KillOutcome::NotRunning);
        };
        if verify(pid, Some(expected), handle.created())?.is_none() {
            return Ok(KillOutcome::NotRunning);
        }
        // `taskkill /T` walks the tree from the pid; the handle above keeps
        // the pid from being reused until it is done.
        let mut command = std::process::Command::new("taskkill");
        command.args(["/T", "/F", "/PID", &pid.to_string()]);
        let finished = crate::process_tree::run_bounded(
            &mut command,
            None,
            std::time::Duration::from_secs(5),
            |command| {
                use std::os::windows::process::CommandExt as _;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW).spawn()
            },
        )
        .map_err(|error| KillRefusal::Failed(format!("{error:?}")))?;
        drop(handle);
        if finished.status.success() {
            Ok(KillOutcome::Ended)
        } else {
            Err(KillRefusal::Failed(
                String::from_utf8_lossy(&finished.stderr).trim().to_owned(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_recorded_matching_identity_may_be_signalled() {
        let started = ProcessIdentity(42);
        // The same process: signal it.
        assert_eq!(verify(500, Some(started), Some(started)), Ok(Some(started)));
        // Its pid now names a later process: leave that one alone.
        assert_eq!(
            verify(500, Some(started), Some(ProcessIdentity(43))),
            Ok(None)
        );
        // Gone.
        assert_eq!(verify(500, Some(started), None), Ok(None));
        // Never identified: refused, whatever runs there now.
        assert_eq!(
            verify(500, None, Some(started)),
            Err(KillRefusal::NoIdentity(500))
        );
        assert_eq!(verify(500, None, None), Err(KillRefusal::NoIdentity(500)));
        // Pid 0 is the caller's own group and 1 is init.
        for pid in [0, 1] {
            assert_eq!(
                verify(pid, Some(started), Some(started)),
                Err(KillRefusal::ReservedPid(pid))
            );
        }
    }

    #[test]
    fn reserved_pids_have_no_identity() {
        assert_eq!(SystemKiller.identify(0), None);
        assert_eq!(SystemKiller.identify(1), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn this_process_has_a_stable_identity() {
        let me = std::process::id();
        let first = identify(me).expect("readable");
        assert_eq!(identify(me), Some(first));
    }

    #[cfg(unix)]
    #[test]
    fn a_mismatched_identity_is_never_signalled() {
        use std::os::unix::process::CommandExt as _;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let pid = child.id();
        let real = SystemKiller.identify(pid).expect("identity");
        let wrong = ProcessIdentity(real.0.wrapping_add(1));
        assert_eq!(
            SystemKiller.end_tree(pid, wrong),
            Ok(KillOutcome::NotRunning)
        );
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "a process that is not the agent was signalled"
        );
        assert_eq!(SystemKiller.end_tree(pid, real), Ok(KillOutcome::Ended));
        let status = child.wait().expect("wait");
        assert!(!status.success());
    }

    #[cfg(unix)]
    #[test]
    fn ending_a_tree_takes_the_processes_its_leader_started() {
        use std::os::unix::process::CommandExt as _;
        let mut leader = std::process::Command::new("sh")
            .args(["-c", "sleep 60 & echo $!; wait"])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh");
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(leader.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("child pid");
        let child: libc::pid_t = line.trim().parse().expect("pid");
        let identity = SystemKiller.identify(leader.id()).expect("identity");
        assert_eq!(
            SystemKiller.end_tree(leader.id(), identity),
            Ok(KillOutcome::Ended)
        );
        let _ = leader.wait();
        // The grandchild is gone too (a zombie is reaped by init shortly).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            // SAFETY: signal 0 only checks that the process exists.
            let exists = unsafe { libc::kill(child, 0) } == 0;
            let zombie = std::fs::read_to_string(format!("/proc/{child}/stat"))
                .map(|stat| stat.contains(") Z "))
                .unwrap_or(!cfg!(target_os = "linux"));
            if !exists || zombie {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the grandchild still runs"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
