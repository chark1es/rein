//! Ending an `ssh` together with what it started.
//!
//! `ssh` may run helpers of its own: a `ProxyCommand` (cloudflared access,
//! `aws ssm`, a jump wrapper) or a `LocalCommand`. Killing `ssh` alone gives
//! it no chance to end them, and one that ignores SIGTERM keeps running, one
//! more per retry. It also keeps `ssh`'s standard error open, so a reader
//! waiting for the end of that pipe would wait for the helper (t3code #35775).
//!
//! So on Unix every `ssh` the shell runs leads a process group of its own, and
//! ending it signals the whole group: SIGTERM first, so `ssh` can close its
//! session, then SIGKILL once `ssh` has exited or a second has passed. The
//! leader is only reaped after that SIGKILL, so the group's id cannot have
//! been handed to another process in between.
//!
//! On Windows every `ssh` starts suspended, joins a job object of its own
//! that kills what is left in it when it closes, and only then runs, so a
//! helper it starts is in the job from its first instruction. Ending it ends
//! the job. Where a job cannot be made (an old Windows that refuses nested
//! jobs), the tree under `ssh` is ended with `taskkill /T` while `ssh` still
//! runs, and a `taskkill` that fails is reported.
//!
//! Nothing rein starts this way is a master the person's own sessions use
//! (`args`: its calls never start one), so ending the group never reaches
//! them.
//!
//! Output pipes are read on their own threads into a shared buffer, and the
//! caller waits for a reader only until a deadline: whatever a stray writer
//! outside the group holds open can never keep a call from returning.

use std::io::Read;
use std::process::{Child, Command};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long `ssh` has to exit on SIGTERM before its group is killed.
#[cfg(unix)]
pub const TERM_GRACE: Duration = Duration::from_secs(1);

/// How long a reader may still take once its process has ended.
pub const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// The exit code `ssh` gives when it failed itself (could not connect, the
/// link dropped), rather than the remote command.
pub const SSH_FAILED: i32 = 255;

/// A process the shell started, and what ends everything it started.
pub struct Owned {
    /// The process.
    pub child: Child,
    /// The job it and its helpers run in; `None` where none could be made.
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

/// Starts `command` as an [`Owned`] process: the leader of a process group of
/// its own on Unix, in a job of its own on Windows. A program file another
/// thread has just written can briefly refuse to run ("text file busy")
/// while a sibling process forked in between still holds it open; that is
/// retried a few times.
pub fn spawn(command: &mut Command) -> std::io::Result<Owned> {
    prepare(command);
    const TEXT_FILE_BUSY: i32 = 26;
    let mut attempt = 0;
    let child = loop {
        match command.spawn() {
            Err(error)
                if cfg!(unix) && error.raw_os_error() == Some(TEXT_FILE_BUSY) && attempt < 10 =>
            {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            result => break result?,
        }
    };
    adopt(child)
}

#[cfg(unix)]
fn prepare(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)]
fn adopt(child: Child) -> std::io::Result<Owned> {
    Ok(Owned { child })
}

/// Starts it suspended, without a console window: [`adopt`] puts it in its
/// job before it runs. This sets the command's creation flags whole.
#[cfg(windows)]
fn prepare(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
    command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
}

#[cfg(windows)]
fn adopt(mut child: Child) -> std::io::Result<Owned> {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let job = windows_job::Job::new().filter(|job| job.assign(&child));
    if job.is_none() && !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        crate::diagnostics::warn(
            "could not put ssh in a job object; its helpers are ended with taskkill instead",
        );
    }
    if !windows_job::resume(child.id()) {
        // A process that cannot run would only wait out its caller's budget.
        let error = std::io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(Owned { child, job })
}

#[cfg(not(any(unix, windows)))]
fn prepare(_command: &mut Command) {}

#[cfg(not(any(unix, windows)))]
#[allow(clippy::unnecessary_wraps)]
fn adopt(child: Child) -> std::io::Result<Owned> {
    Ok(Owned { child })
}

/// Where a child is, read without reaping it.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Running,
    /// Exited but unreaped, with its exit code (`None` for a signal): its
    /// process group's id is still reserved.
    Exited(Option<i32>),
    /// Already reaped: its id may belong to another process by now.
    Reaped,
}

/// What a failed `waitid` leaves to do.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitidFailed {
    /// `ECHILD`: the child is already reaped.
    Reaped,
    /// Any other error says nothing about the child: ask `try_wait`.
    AskTryWait,
}

#[cfg(unix)]
fn waitid_failed(errno: Option<i32>) -> WaitidFailed {
    if errno == Some(libc::ECHILD) {
        WaitidFailed::Reaped
    } else {
        WaitidFailed::AskTryWait
    }
}

#[cfg(unix)]
fn state(child: &mut Child) -> State {
    let pid: libc::id_t = child.id();
    // SAFETY: a zeroed siginfo_t is a valid out-parameter for waitid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid on our own child, with WNOWAIT so nothing is reaped.
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if status != 0 {
        return match waitid_failed(std::io::Error::last_os_error().raw_os_error()) {
            // The standard library reaped it (and kept its status).
            WaitidFailed::Reaped => State::Reaped,
            // A platform where this waitid fails otherwise: `try_wait`
            // still tells a running child from an exited one, though it
            // reaps an exited one, so its group is not signalled after.
            WaitidFailed::AskTryWait => match child.try_wait() {
                Ok(None) => State::Running,
                Ok(Some(_)) | Err(_) => State::Reaped,
            },
        };
    }
    // SAFETY: waitid sets si_pid when a child changed state; it stays 0 from
    // the zeroed struct when none has.
    if unsafe { info.si_pid() } == 0 {
        return State::Running;
    }
    let code = (info.si_code == libc::CLD_EXITED)
        // SAFETY: si_status holds the exit code of a child that exited.
        .then(|| unsafe { info.si_status() });
    State::Exited(code)
}

/// Whether `owned` has exited, and with which code (`None` for a signal, or
/// once it was reaped). On Unix it is left unreaped, so its process group's
/// id stays reserved until [`end`] has signalled the group.
#[cfg(unix)]
pub fn exit(owned: &mut Owned) -> Option<Option<i32>> {
    match state(&mut owned.child) {
        State::Running => None,
        State::Exited(code) => Some(code),
        State::Reaped => Some(owned.child.try_wait().ok().flatten().and_then(|s| s.code())),
    }
}

/// Whether `owned` has exited, and with which code.
#[cfg(not(unix))]
pub fn exit(owned: &mut Owned) -> Option<Option<i32>> {
    match owned.child.try_wait() {
        Ok(None) => None,
        Ok(Some(status)) => Some(status.code()),
        Err(_) => Some(None),
    }
}

/// Whether `owned` has exited (see [`exit`]).
pub fn exited(owned: &mut Owned) -> bool {
    exit(owned).is_some()
}

/// Ends `owned` and everything in its group, then reaps it. Safe to call on
/// one that has exited (its helpers are still ended) or was reaped; an
/// exited one keeps its exit status.
#[cfg(unix)]
pub fn end(owned: &mut Owned) {
    let child = &mut owned.child;
    // A reaped child's id may belong to someone else by now: only its own
    // kill below, which the standard library makes a no-op.
    if state(child) != State::Reaped
        && let Ok(pgid) = libc::pid_t::try_from(child.id())
        && pgid > 0
    {
        // SAFETY: signals the group this child leads (`spawn`); while the
        // leader is unreaped its id is not reused. ESRCH is ignored.
        unsafe { libc::killpg(pgid, libc::SIGTERM) };
        let deadline = Instant::now() + TERM_GRACE;
        while state(child) == State::Running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Checked again: only a fallback `try_wait` above can have reaped it.
        if state(child) != State::Reaped {
            // SAFETY: as above; the leader is still unreaped.
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends `owned` and the processes it started, then reaps it.
#[cfg(windows)]
pub fn end(owned: &mut Owned) {
    if let Some(job) = &owned.job
        && job.terminate()
    {
        let _ = owned.child.wait();
        return;
    }
    if matches!(owned.child.try_wait(), Ok(None)) {
        // The tree is found by parent process, so this runs before `ssh`
        // itself is killed.
        if let Err(problem) = taskkill_tree(owned.child.id()) {
            crate::diagnostics::warn(&format!(
                "could not end the processes ssh started: {problem}"
            ));
        }
    }
    let _ = owned.child.kill();
    let _ = owned.child.wait();
}

/// `taskkill /T /F` on `pid`'s tree. Bounded: a stuck `taskkill` never holds
/// a stop.
#[cfg(windows)]
fn taskkill_tree(pid: u32) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let mut killer = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("taskkill did not start: {error}"))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match killer.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("taskkill failed: {status}")),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                let _ = killer.kill();
                let _ = killer.wait();
                return Err("taskkill did not finish in 3 s".to_owned());
            }
        }
    }
}

/// Ends `owned`, then reaps it.
#[cfg(not(any(unix, windows)))]
pub fn end(owned: &mut Owned) {
    let _ = owned.child.kill();
    let _ = owned.child.wait();
}

/// A job object that kills every process in it when it closes.
#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub struct Job(HANDLE);

    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}
    // SAFETY: as above; the calls on it are thread-safe kernel calls.
    unsafe impl Sync for Job {}

    impl Job {
        /// A new job that kills what is in it when its last handle closes.
        pub fn new() -> Option<Self> {
            // SAFETY: no attributes and no name: a new anonymous job.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Self(handle);
            // SAFETY: a zeroed limit struct is valid; only the flag is set.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the struct and its size match the information class.
            let set = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).ok()?,
                )
            };
            (set != 0).then_some(job)
        }

        /// Puts `child` (still suspended) in the job.
        pub fn assign(&self, child: &Child) -> bool {
            // SAFETY: both handles are live: the job's and the child's own.
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle().cast()) != 0 }
        }

        /// Ends every process in the job.
        pub fn terminate(&self) -> bool {
            // SAFETY: the job's handle is live.
            unsafe { TerminateJobObject(self.0, 1) != 0 }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and closed once; closing it ends
            // whatever is still in the job (KILL_ON_JOB_CLOSE).
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Resumes every thread of the suspended process `pid` (a new process
    /// has one). Returns whether one was resumed.
    pub fn resume(pid: u32) -> bool {
        // SAFETY: a snapshot of every thread on the system.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return false;
        }
        let mut entry = THREADENTRY32 {
            dwSize: u32::try_from(size_of::<THREADENTRY32>()).unwrap_or(0),
            ..THREADENTRY32::default()
        };
        let mut resumed = false;
        // SAFETY: the snapshot is live and the entry's size is set.
        let mut more = unsafe { Thread32First(snapshot, &raw mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: opens a thread of our own child to resume it.
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    // SAFETY: the thread handle is live; closed right after.
                    if unsafe { ResumeThread(thread) } != u32::MAX {
                        resumed = true;
                    }
                    // SAFETY: as above.
                    unsafe { CloseHandle(thread) };
                }
            }
            // SAFETY: as for Thread32First.
            more = unsafe { Thread32Next(snapshot, &raw mut entry) } != 0;
        }
        // SAFETY: the snapshot handle is ours.
        unsafe { CloseHandle(snapshot) };
        resumed
    }
}

/// One output pipe, read to its end on its own thread.
pub struct Reader {
    text: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
    _thread: Option<JoinHandle<()>>,
}

impl Reader {
    /// Starts reading `pipe`; nothing to read gives an empty text.
    pub fn start(pipe: Option<impl Read + Send + 'static>) -> Self {
        let text = Arc::new(Mutex::new(Vec::new()));
        let (sender, done) = mpsc::channel();
        let thread = pipe.and_then(|mut pipe| {
            let text = Arc::clone(&text);
            let sender = sender.clone();
            std::thread::Builder::new()
                .name("rein-ssh-output".to_owned())
                .spawn(move || {
                    let mut chunk = [0u8; 8192];
                    loop {
                        match pipe.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(read) => text
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .extend_from_slice(&chunk[..read]),
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => break,
                        }
                    }
                    let _ = sender.send(());
                })
                .ok()
        });
        // No thread (no pipe, or none could start): nothing to wait for.
        if thread.is_none() {
            let _ = sender.send(());
        }
        Self {
            text,
            done,
            _thread: thread,
        }
    }

    /// What was read, waiting until the pipe ends or `grace` passes. A
    /// writer that outlived its process leaves its reader running detached.
    pub fn finish(self, grace: Duration) -> String {
        let _ = self.done.recv_timeout(grace);
        let text = self
            .text
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        String::from_utf8_lossy(&text).into_owned()
    }
}

/// Waits for `thread` until `grace` passes, leaving it detached after that.
pub fn join_for<T: Send + 'static>(thread: JoinHandle<T>, grace: Duration) -> Option<T> {
    let deadline = Instant::now() + grace;
    while !thread.is_finished() {
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    thread.join().ok()
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn a_reader_returns_what_it_read_when_a_stray_writer_keeps_the_pipe() {
        // The shell exits at once; its background child keeps the pipe.
        let mut command = Command::new("sh");
        command
            .args(["-c", "echo first >&2; (sleep 5; echo late >&2) & exit 0"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let reader = Reader::start(child.stderr.take());
        child.wait().unwrap();
        let started = Instant::now();
        let text = reader.finish(Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(text, "first\n");
    }

    #[test]
    fn ending_a_group_reaches_a_helper_that_ignores_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("helper");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "sh -c 'trap \"\" TERM; while :; do sleep 1; done' & echo $! > {}; wait",
                pid_file.display()
            ))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut owned = spawn(&mut command).unwrap();
        let helper = wait_for_pid(&pid_file);
        assert!(running(helper));
        let started = Instant::now();
        end(&mut owned);
        assert!(started.elapsed() < Duration::from_secs(3));
        let gone = Instant::now() + Duration::from_secs(3);
        while running(helper) && Instant::now() < gone {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!running(helper), "the helper ended with ssh");
        // Ending it again is harmless.
        end(&mut owned);
    }

    #[test]
    fn exited_does_not_reap() {
        let mut owned = spawn(&mut Command::new("true")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !exited(&mut owned) {
            assert!(Instant::now() < deadline, "true exits");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Still there to reap, with its status.
        assert!(owned.child.wait().unwrap().success());
    }

    #[test]
    fn an_exit_code_is_read_without_reaping_and_kept_after_the_group_ends() {
        let mut owned = spawn(Command::new("sh").args(["-c", "exit 255"])).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let code = loop {
            if let Some(code) = exit(&mut owned) {
                break code;
            }
            assert!(Instant::now() < deadline, "sh exits");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(code, Some(SSH_FAILED));
        // Unreaped until the group is ended; the status survives that.
        assert_eq!(state(&mut owned.child), State::Exited(Some(SSH_FAILED)));
        end(&mut owned);
        assert_eq!(owned.child.wait().unwrap().code(), Some(SSH_FAILED));
        assert_eq!(exit(&mut owned), Some(Some(SSH_FAILED)));
    }

    #[test]
    fn only_echild_from_waitid_means_reaped() {
        // Any other failure (EINVAL on some platform, an interrupted call)
        // says nothing about the child: reading it as exited skipped the
        // deadline and left an untimed wait on a hung ssh.
        assert_eq!(waitid_failed(Some(libc::ECHILD)), WaitidFailed::Reaped);
        for errno in [
            Some(libc::EINVAL),
            Some(libc::EINTR),
            Some(libc::EFAULT),
            None,
        ] {
            assert_eq!(waitid_failed(errno), WaitidFailed::AskTryWait, "{errno:?}");
        }
    }

    pub(crate) fn wait_for_pid(file: &std::path::Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "no pid in {}", file.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Alive and not a zombie waiting for its new parent to reap it.
    pub(crate) fn running(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        let state = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default();
        !state.is_empty() && !state.starts_with('Z')
    }
}
