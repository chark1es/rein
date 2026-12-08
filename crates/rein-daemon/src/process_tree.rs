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

use std::fs::File;
use std::io;
use std::process::{Child, Command};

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

/// A child process and, where the platform has one, the group or job that
/// holds every process it starts.
pub(crate) struct ChildTree {
    child: Child,
    #[cfg(windows)]
    job: Option<imp::Job>,
}

impl ChildTree {
    /// Spawns `command` with `spawn` as the leader of its own process group
    /// (Unix) or inside its own job object (Windows), so [`Self::kill`]
    /// reaches every process it starts.
    ///
    /// On Windows this sets `command`'s creation flags: the child starts
    /// suspended and windowless, joins the job, then runs. Nothing can start
    /// a process outside the job in between.
    pub(crate) fn spawn(
        command: &mut Command,
        spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            Ok(Self {
                child: spawn(command)?,
            })
        }
        #[cfg(windows)]
        {
            imp::spawn_in_job(command, spawn)
                .map(|(child, job)| Self {
                    child,
                    job: Some(job),
                })
                .or_else(|error| match error {
                    imp::JobSpawn::Spawn(error) => Err(error),
                    // No job: the child still runs, and a kill reaches it
                    // alone, as before.
                    imp::JobSpawn::NoJob(child) => Ok(Self { child, job: None }),
                })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(Self {
                child: spawn(command)?,
            })
        }
    }

    /// The child itself.
    pub(crate) fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Ends the child and every process it started, then reaps the child.
    pub(crate) fn kill(&mut self) {
        #[cfg(unix)]
        if let Ok(pid) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: killpg takes an integer group id. The group is the
            // child's own (`process_group(0)`), and the child is not reaped
            // yet, so the id cannot name another group.
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, SetStdHandle};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess, OpenThread, ResumeThread,
        THREAD_SUSPEND_RESUME,
    };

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

    /// A job object that holds one child and everything it starts.
    ///
    /// Not kill-on-close: a child that finished normally may leave a detached
    /// helper behind on purpose (`git gc --auto`). Only a timeout ends them.
    pub(super) struct Job(HANDLE);

    // SAFETY: a job handle is a kernel handle, usable from any thread.
    unsafe impl Send for Job {}
    // SAFETY: as above; TerminateJobObject is thread-safe.
    unsafe impl Sync for Job {}

    impl Job {
        pub(super) fn terminate(&self) {
            // SAFETY: a valid job handle this value owns.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closed once, here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Why a spawn has no job.
    pub(super) enum JobSpawn {
        /// The process did not start.
        Spawn(io::Error),
        /// It runs, outside any job of its own.
        NoJob(Child),
    }

    pub(super) fn spawn_in_job(
        command: &mut Command,
        spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    ) -> Result<(Child, Job), JobSpawn> {
        command.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        let mut child = spawn(command).map_err(JobSpawn::Spawn)?;
        // SAFETY: Win32 calls on handles owned by `child` and the new job.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let job = (!job.is_null()).then(|| Job(job));
            let joined = job.filter(|job| {
                AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) != 0
            });
            if let Err(error) = resume(child.id()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(JobSpawn::Spawn(error));
            }
            match joined {
                Some(job) => Ok((child, job)),
                None => Err(JobSpawn::NoJob(child)),
            }
        }
    }

    /// Resumes the one thread of a process created suspended.
    ///
    /// Standard Rust does not hand out a child's main thread handle yet, so
    /// the thread is found by its owner in a snapshot. A process created
    /// suspended has exactly that one thread until it runs.
    fn resume(pid: u32) -> io::Result<()> {
        // SAFETY: a thread snapshot read into a zeroed, sized entry; every
        // handle opened here is closed here.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut resumed = 0;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        if ResumeThread(thread) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            if resumed == 0 {
                return Err(io::Error::other("could not resume the new process"));
            }
            Ok(())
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
        tree.child().wait().expect("wait");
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
