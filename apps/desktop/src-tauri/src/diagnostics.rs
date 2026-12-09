//! Token-free diagnostics for the desktop shell.
//!
//! The shell is deliberately quiet: it has no console in release builds, so
//! startup failures would otherwise be invisible. Messages are mirrored to
//! stderr and appended to the platform log directory. Callers must never pass
//! access tokens, endpoint query strings or other secrets to these functions.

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
    eprintln!("[rein] {level}: {message}");

    let Some(Some(log)) = LOG_FILE.get() else {
        return;
    };
    // One handle for every line, rotated by size as it is written; the
    // bundled daemon's output arrives here line by line.
    log.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .write_line(&format!("{level}\t{message}"));
}
