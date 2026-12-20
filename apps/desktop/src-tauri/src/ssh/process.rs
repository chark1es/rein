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
//! been handed to another process in between. On Windows the tree under
//! `ssh` is ended with `taskkill /T` while `ssh` still runs.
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

/// Makes the command lead a process group of its own (Unix), so ending it
/// reaches every helper it starts.
#[cfg(unix)]
pub fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

/// Windows ends the tree by parent process instead (see [`end`]).
#[cfg(not(unix))]
pub fn own_group(_command: &mut Command) {}

/// Where a child is, read without reaping it.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Running,
    /// Exited but unreaped: its process group's id is still reserved.
    Exited,
    /// Already reaped: its id may belong to another process by now.
    Reaped,
}

#[cfg(unix)]
fn state(child: &Child) -> State {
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
        // ECHILD: the standard library reaped it (and kept its status).
        return State::Reaped;
    }
    // SAFETY: waitid sets si_pid when a child changed state; it stays 0 from
    // the zeroed struct when none has.
    if unsafe { info.si_pid() } == 0 {
        State::Running
    } else {
        State::Exited
    }
}

/// Whether `child` has exited. On Unix it is left unreaped, so its process
/// group's id stays reserved until [`end`] has signalled the group.
#[cfg(unix)]
pub fn exited(child: &mut Child) -> bool {
    state(child) != State::Running
}

/// Whether `child` has exited.
#[cfg(not(unix))]
pub fn exited(child: &mut Child) -> bool {
    !matches!(child.try_wait(), Ok(None))
}

/// Ends `child` and everything in its group, then reaps it. Safe to call on
/// a child that has exited (its helpers are still ended) or was reaped.
#[cfg(unix)]
pub fn end(child: &mut Child) {
    // A reaped child's id may belong to someone else by now: only its own
    // kill below, which the standard library makes a no-op.
    if state(child) != State::Reaped
        && let Ok(pgid) = libc::pid_t::try_from(child.id())
        && pgid > 0
    {
        // SAFETY: signals the group this child leads (`own_group`); while the
        // leader is unreaped its id is not reused. ESRCH is ignored.
        unsafe { libc::killpg(pgid, libc::SIGTERM) };
        let deadline = Instant::now() + TERM_GRACE;
        while state(child) == State::Running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: as above; the leader is still unreaped.
        unsafe { libc::killpg(pgid, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends `child` and the processes it started, then reaps it.
#[cfg(windows)]
pub fn end(child: &mut Child) {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if matches!(child.try_wait(), Ok(None)) {
        // The tree is found by parent process, so this runs before `ssh`
        // itself is killed. Bounded: a stuck `taskkill` never holds a stop.
        let killer = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut killer) = killer {
            let deadline = Instant::now() + Duration::from_secs(3);
            while matches!(killer.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = killer.kill();
            let _ = killer.wait();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends `child`, then reaps it.
#[cfg(not(any(unix, windows)))]
pub fn end(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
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
        own_group(&mut command);
        let mut child = command.spawn().unwrap();
        let helper = wait_for_pid(&pid_file);
        assert!(running(helper));
        let started = Instant::now();
        end(&mut child);
        assert!(started.elapsed() < Duration::from_secs(3));
        let gone = Instant::now() + Duration::from_secs(3);
        while running(helper) && Instant::now() < gone {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!running(helper), "the helper ended with ssh");
        // Ending it again is harmless.
        end(&mut child);
    }

    #[test]
    fn exited_does_not_reap() {
        let mut child = Command::new("true").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !exited(&mut child) {
            assert!(Instant::now() < deadline, "true exits");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Still there to reap, with its status.
        assert!(child.wait().unwrap().success());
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
