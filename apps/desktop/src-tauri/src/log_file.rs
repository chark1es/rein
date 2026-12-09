//! The shell's size-capped log file (ADR-127).
//!
//! Pure std, so its tests run without Tauri. The shell used to open the file
//! for every line (the bundled daemon's output is forwarded line by line) and
//! only checked its size at start-up, so a long session grew it without
//! limit. One handle is now kept open, and the file is rotated at write time:
//! past `max_bytes` it becomes `<name>.1` (replacing the previous one) and a
//! fresh file starts, so the shell keeps at most about twice the cap on disk.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

/// One log file, its open handle and its size.
#[derive(Debug)]
pub struct RotatingLog {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    size: u64,
}

impl RotatingLog {
    /// A log at `path`, rotated once it would pass `max_bytes`. Nothing is
    /// opened until the first line.
    pub fn new(path: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes,
            file: None,
            size: 0,
        }
    }

    /// The previous file a rotation keeps.
    pub fn rotated_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".1");
        PathBuf::from(name)
    }

    /// Appends one line. Failures are swallowed: the log is best effort and
    /// must never take the shell down.
    pub fn write_line(&mut self, line: &str) {
        let bytes = line.len() as u64 + 1;
        if self.file.is_none() {
            self.open();
        }
        if self.size > 0 && self.size + bytes > self.max_bytes {
            self.rotate();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if writeln!(file, "{line}").is_ok() {
            self.size += bytes;
        } else {
            // Reopen on the next line (the file may have been removed).
            self.file = None;
        }
    }

    fn open(&mut self) {
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .ok();
        self.size = self
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |metadata| metadata.len());
    }

    fn rotate(&mut self) {
        // Close before renaming: Windows refuses to rename an open file.
        self.file = None;
        let rotated = self.rotated_path();
        let _ = std::fs::remove_file(&rotated);
        if std::fs::rename(&self.path, &rotated).is_err() {
            let _ = std::fs::remove_file(&self.path);
        }
        self.open();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_rotates_at_write_time_and_keeps_one_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.log");
        let mut log = RotatingLog::new(&path, 1_000);
        let line = "x".repeat(99);
        for _ in 0..55 {
            log.write_line(&line);
        }
        let current = std::fs::metadata(&path).unwrap().len();
        let previous = std::fs::metadata(log.rotated_path()).unwrap().len();
        assert!(current <= 1_000, "{current}");
        assert!(previous <= 1_000, "{previous}");
        // 55 lines of 100 bytes: five full files rotated through, the last
        // five lines in the current one.
        assert_eq!(current, 500);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn an_existing_file_counts_toward_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.log");
        std::fs::write(&path, "y".repeat(950)).unwrap();
        let mut log = RotatingLog::new(&path, 1_000);
        log.write_line(&"z".repeat(99));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 100);
        assert_eq!(std::fs::metadata(log.rotated_path()).unwrap().len(), 950);
    }
}
