//! Token-free diagnostics for the desktop shell.
//!
//! The shell is deliberately quiet: it has no console in release builds, so
//! startup failures would otherwise be invisible. Messages are mirrored to
//! stderr and appended to the platform log directory. Callers must never pass
//! access tokens, endpoint query strings or other secrets to these functions.
//!
//! The stderr copy is best effort: stderr can be a closed pipe (a terminal
//! that went away, a journald stream that restarted) or a full disk, and
//! `eprintln!` panics on every one of those. A panic here would unwind into
//! the event loop or kill the task that watches the daemon, so a failed
//! write is ignored; the log file stays the record (t3code #4213).

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use tauri::Manager;

use crate::log_file::RotatingLog;

/// Rotate the log once it would grow past this size; one previous file is
/// kept beside it (ADR-127).
const MAX_LOG_BYTES: u64 = 512 * 1024;

static LOG_FILE: OnceLock<Option<Mutex<RotatingLog>>> = OnceLock::new();

/// Points diagnostics at the platform log directory.
///
/// Call once during setup, before anything worth reporting happens.
pub fn init(app: &tauri::AppHandle) {
    let file = app
        .path()
        .app_log_dir()
        .ok()
        .and_then(|directory| prepare(&directory));
    let _ = LOG_FILE.set(file);
}

/// Records an informational message.
pub fn info(message: &str) {
    record("info", message);
}

/// Records a warning.
pub fn warn(message: &str) {
    record("warn", message);
}

fn prepare(directory: &Path) -> Option<Mutex<RotatingLog>> {
    std::fs::create_dir_all(directory).ok()?;
    Some(Mutex::new(RotatingLog::new(
        directory.join("shell.log"),
        MAX_LOG_BYTES,
    )))
}

fn record(level: &str, message: &str) {
    mirror(&mut std::io::stderr().lock(), level, message);

    let Some(Some(log)) = LOG_FILE.get() else {
        return;
    };
    // One handle for every line, rotated by size as it is written; the
    // bundled daemon's output arrives here line by line.
    log.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .write_line(&format!("{level}\t{message}"));
}

/// Writes one line to `out`, ignoring any error: see the module notes.
fn mirror(out: &mut impl Write, level: &str, message: &str) {
    let _ = writeln!(out, "[rein] {level}: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stderr whose reader went away: every write fails.
    struct BrokenPipe;

    impl Write for BrokenPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn a_broken_stderr_never_panics() {
        mirror(&mut BrokenPipe, "warn", "reind: a line");
        mirror(&mut BrokenPipe, "info", "");
    }

    #[test]
    fn a_working_stderr_gets_the_line() {
        let mut out = Vec::new();
        mirror(&mut out, "info", "started");
        assert_eq!(String::from_utf8(out).unwrap(), "[rein] info: started\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_pipe_never_panics() {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for both ends.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: both descriptors were just created and are owned here.
        let (reader, mut writer) = unsafe {
            (
                std::fs::File::from_raw_fd(fds[0]),
                std::fs::File::from_raw_fd(fds[1]),
            )
        };
        drop(reader);
        // Rust ignores SIGPIPE, so the write returns EPIPE.
        mirror(&mut writer, "warn", "after the reader went away");
    }
}
