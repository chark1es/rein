//! Process-group plumbing shared by ACP agents and the Antigravity fallback
//! (ADR-021).
//!
//! Every agent process is spawned into its own process group so `interrupt`
//! and `shutdown` reach the tools it started, not just the CLI. On Unix the
//! group is created with `process_group(0)` and signalled with `killpg`. On
//! Windows the child gets `CREATE_NEW_PROCESS_GROUP` and is terminated with
//! `taskkill /T`, which walks the descendant tree.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::process::Child;

/// The signal to deliver to an agent process group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupSignal {
    /// Ask the running turn to stop (Unix `SIGINT`).
    Interrupt,
    /// Ask the process to exit cleanly (Unix `SIGTERM`).
    Terminate,
    /// Force the process tree down (Unix `SIGKILL`).
    Kill,
}

/// Sends a signal to the process group led by `pid`.
///
/// Failures are best effort: the process may already be gone, and shutdown
/// must never fail because a signal raced the exit.
pub(crate) fn signal_group(pid: u32, signal: GroupSignal) {
    #[cfg(unix)]
    {
        let signal = match signal {
            GroupSignal::Interrupt => libc::SIGINT,
            GroupSignal::Terminate => libc::SIGTERM,
            GroupSignal::Kill => libc::SIGKILL,
        };
        if pid == 0 {
            return;
        }
        // SAFETY: killpg is async-signal-safe and takes an integer group id.
        // A stale group id can only signal processes that reused it, which is
        // the same risk every supervisor takes; the child is reaped first.
        let result = unsafe { libc::killpg(pid as libc::pid_t, signal) };
        if result != 0 {
            // Fall back to the pid itself if the group is already gone.
            // SAFETY: as above.
            unsafe {
                libc::kill(pid as libc::pid_t, signal);
            }
        }
    }

    #[cfg(windows)]
    {
        let mut command = std::process::Command::new("taskkill");
        command.args(["/PID", &pid.to_string(), "/T"]);
        if matches!(signal, GroupSignal::Kill) {
            command.arg("/F");
        }
        let _ = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (pid, signal);
    }
}

/// Spawns one agent into its own process group with piped stdio.
pub(crate) fn spawn_agent(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &std::collections::BTreeMap<String, String>,
    scrubbed: &[&str],
) -> std::io::Result<Child> {
    // Through the shared helper, so a `.cmd` agent (Antigravity's `agy.cmd`)
    // starts on Windows the same way the probes start it.
    let mut command = crate::models::command_for(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for key in scrubbed {
        command.env_remove(key);
    }
    for (key, value) in env {
        command.env(key, value);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // New process group whose id is the child's pid.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    tokio::process::Command::from(command).spawn()
}

const STDERR_RING_BYTES: usize = 8 * 1024;

/// A bounded ring of stderr lines for error reporting.
///
/// A long-lived agent occasionally writes diagnostics to stderr even in
/// protocol mode. Keeping the tail lets the adapter explain a crash without
/// buffering an unbounded log in memory (ADR-023).
#[derive(Clone, Debug, Default)]
pub(crate) struct StderrRing {
    inner: Arc<Mutex<RingInner>>,
    bytes: Arc<AtomicUsize>,
    /// Whether the reader has seen the pipe close, so [`Self::wait_closed`] can
    /// tell a drained tail from one that is still arriving.
    closed: Arc<AtomicBool>,
    closed_notify: Arc<tokio::sync::Notify>,
}

#[derive(Debug, Default)]
struct RingInner {
    lines: VecDeque<String>,
}

impl StderrRing {
    /// Creates an empty ring.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Appends one line, dropping the oldest lines to stay under the cap.
    pub(crate) fn push(&self, line: &str) {
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        let line = if line.len() > STDERR_RING_BYTES {
            let mut start = line.len() - STDERR_RING_BYTES;
            while start < line.len() && !line.is_char_boundary(start) {
                start += 1;
            }
            line[start..].to_string()
        } else {
            line.to_string()
        };
        let mut inner = lock(&self.inner);
        self.bytes.fetch_add(line.len() + 1, Ordering::Relaxed);
        inner.lines.push_back(line);
        while self.bytes.load(Ordering::Relaxed) > STDERR_RING_BYTES {
            let Some(front) = inner.lines.pop_front() else {
                self.bytes.store(0, Ordering::Relaxed);
                break;
            };
            self.bytes.fetch_sub(front.len() + 1, Ordering::Relaxed);
        }
    }

    /// Returns the buffered tail, newest last.
    pub(crate) fn snapshot(&self) -> String {
        lock(&self.inner)
            .lines
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Marks the reader's pipe as drained and wakes anyone waiting on it.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.closed_notify.notify_waiters();
    }

    /// Waits up to `timeout` for the reader to drain the pipe to its end.
    ///
    /// A failure row built before the reader caught up can miss the agent's
    /// only diagnostic, so a caller that just saw the transport die waits here
    /// before reading [`Self::snapshot`]. A grandchild can hold the pipe open
    /// past the process's exit, hence the bound.
    pub(crate) async fn wait_closed(&self, timeout: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return true;
            }
            let notified = self.closed_notify.notified();
            if self.closed.load(Ordering::SeqCst) {
                return true;
            }
            match tokio::time::timeout_at(deadline, notified).await {
                Ok(()) => {}
                Err(_) => return self.closed.load(Ordering::SeqCst),
            }
        }
    }
}

/// Reads a child's stderr into a [`StderrRing`] until it closes.
pub(crate) fn spawn_stderr_reader(
    stderr: tokio::process::ChildStderr,
    ring: StderrRing,
) -> tokio::task::JoinHandle<()> {
    use tokio::io::AsyncBufReadExt;

    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => ring.push(&line),
                Ok(None) => break,
                Err(error) => {
                    ring.push(&format!("failed reading agent stderr: {error}"));
                    break;
                }
            }
        }
        ring.close();
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_cmd_shim_starts_as_an_agent_with_its_arguments() {
        use tokio::io::AsyncReadExt;

        let dir = tempfile::tempdir().expect("temp dir");
        let folder = dir.path().join("First Last");
        std::fs::create_dir(&folder).expect("folder");
        let shim = folder.join("agy.cmd");
        std::fs::write(&shim, "@echo off\r\necho [%~1] [%~2]\r\n").expect("shim");
        let mut child = spawn_agent(
            &shim,
            &["--model".into(), String::new()],
            dir.path(),
            &std::collections::BTreeMap::new(),
            &[],
        )
        .expect("a .cmd agent starts");
        let mut stdout = String::new();
        child
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut stdout)
            .await
            .expect("read");
        assert!(child.wait().await.expect("exit").success());
        assert_eq!(stdout.trim(), "[--model] []");
    }

    #[test]
    fn the_stderr_ring_stays_bounded() {
        let ring = StderrRing::new();
        for index in 0..2_000 {
            ring.push(&format!("line {index} with some padding to reach the cap"));
        }
        let snapshot = ring.snapshot();
        assert!(snapshot.len() <= STDERR_RING_BYTES + 64);
        assert!(snapshot.ends_with("line 1999 with some padding to reach the cap"));
    }
}
