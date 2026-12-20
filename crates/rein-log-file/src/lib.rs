//! A size-capped log file that keeps a few backups (ADR-127).
//!
//! Used by the desktop shell for `shell.log` and by `reind --log-file` for the
//! daemon's own log, so no log rein writes grows without limit. Pure std: the
//! tests run without Tauri or a daemon.
//!
//! One handle stays open and the size is checked as lines are written. Past
//! `max_bytes` the file is rotated:
//!
//! 1. The active file is moved to `<log>.rotating` first. When it cannot be
//!    moved (on Windows a reader holding it open blocks a rename), it is
//!    copied there and emptied instead.
//! 2. Only once it is out of the way do the backups age: `<log>.N` is
//!    dropped, `<log>.1` … `<log>.N-1` move up one, and `<log>.rotating`
//!    becomes `<log>.1`. A rotation that cannot move the active file never
//!    loses a backup (t3code #44763).
//! 3. A rotation that could not move the file is not tried again on the next
//!    line, only after the file has grown by another quarter of the cap. A
//!    stuck file costs a few syscalls per quarter-cap, not per line.
//!
//! A `<log>.rotating` left by a rotation that was cut short becomes a backup
//! on the next one.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The filesystem calls rotation makes; tests replace them to fail on cue.
#[derive(Clone, Copy)]
struct Fs {
    rename: fn(&Path, &Path) -> io::Result<()>,
    copy: fn(&Path, &Path) -> io::Result<u64>,
    truncate: fn(&Path) -> io::Result<()>,
}

impl Fs {
    const STD: Self = Self {
        rename: |from, to| std::fs::rename(from, to),
        copy: |from, to| std::fs::copy(from, to),
        truncate: |path| OpenOptions::new().write(true).open(path)?.set_len(0),
    };
}

impl std::fmt::Debug for Fs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Fs")
    }
}

/// One log file, its open handle and its size.
#[derive(Debug)]
pub struct RotatingLog {
    path: PathBuf,
    max_bytes: u64,
    backups: usize,
    file: Option<File>,
    size: u64,
    /// After a rotation that could not move the file: the size at which the
    /// next one is tried.
    retry_at: Option<u64>,
    fs: Fs,
}

impl RotatingLog {
    /// A log at `path` that keeps one backup and rotates once it would pass
    /// `max_bytes`. Nothing is opened until the first write.
    pub fn new(path: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes: max_bytes.max(1),
            backups: 1,
            file: None,
            size: 0,
            retry_at: None,
            fs: Fs::STD,
        }
    }

    /// Keeps `backups` previous files (at least one): `<log>.1` is the newest.
    #[must_use]
    pub fn with_backups(mut self, backups: usize) -> Self {
        self.backups = backups.max(1);
        self
    }

    /// The active file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The newest backup, `<log>.1`.
    pub fn rotated_path(&self) -> PathBuf {
        self.backup_path(1)
    }

    /// Backup number `index` (1 is the newest).
    pub fn backup_path(&self, index: usize) -> PathBuf {
        suffixed(&self.path, &index.to_string())
    }

    /// Where the active file waits while the backups age.
    pub fn staged_path(&self) -> PathBuf {
        suffixed(&self.path, "rotating")
    }

    /// Appends one line. Failures are swallowed: the log is best effort and
    /// must never take its writer down.
    pub fn write_line(&mut self, line: &str) {
        let mut text = String::with_capacity(line.len() + 1);
        text.push_str(line);
        text.push('\n');
        self.append(text.as_bytes());
    }

    /// Appends `bytes`, rotating first when they would pass the cap.
    fn append(&mut self, bytes: &[u8]) {
        let length = bytes.len() as u64;
        if self.file.is_none() {
            self.open();
            if self.size < self.max_bytes {
                // A file someone else moved or emptied starts afresh.
                self.retry_at = None;
            }
        }
        let over = self.size > 0 && self.size.saturating_add(length) > self.max_bytes;
        let may_retry = self.retry_at.is_none_or(|at| self.size >= at);
        if over && may_retry {
            self.rotate();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if file.write_all(bytes).is_ok() {
            self.size = self.size.saturating_add(length);
        } else {
            // Reopen on the next write (the file may have been removed).
            self.file = None;
        }
    }

    fn open(&mut self) {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        self.file = options.open(&self.path).ok();
        self.size = self
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |metadata| metadata.len());
    }

    fn rotate(&mut self) {
        // Close before moving: Windows refuses to rename an open file.
        self.file = None;
        let staged = self.staged_path();
        // A log staged by an interrupted rotation becomes a backup first.
        if staged.exists() {
            self.publish_staged();
        }
        // Never move the active file onto a staged one that is still there:
        // that would drop it.
        let moved = !staged.exists() && self.stage_active(&staged);
        if moved {
            self.publish_staged();
        }
        self.open();
        let step = (self.max_bytes / 4).max(1);
        self.retry_at = (!moved).then(|| self.size.saturating_add(step));
    }

    /// Moves the active file to `staged`; copies and empties it when it
    /// cannot be moved. False when neither worked.
    fn stage_active(&self, staged: &Path) -> bool {
        if (self.fs.rename)(&self.path, staged).is_ok() {
            return true;
        }
        if (self.fs.copy)(&self.path, staged).is_ok() {
            if (self.fs.truncate)(&self.path).is_ok() {
                return true;
            }
            // The copy would only duplicate lines the active file keeps.
            let _ = std::fs::remove_file(staged);
            return false;
        }
        let _ = std::fs::remove_file(staged);
        false
    }

    /// Ages the backups and turns the staged file into `<log>.1`.
    fn publish_staged(&self) {
        let _ = std::fs::remove_file(self.backup_path(self.backups));
        for index in (1..self.backups).rev() {
            let source = self.backup_path(index);
            if source.exists() {
                let _ = (self.fs.rename)(&source, &self.backup_path(index + 1));
            }
        }
        let _ = (self.fs.rename)(&self.staged_path(), &self.backup_path(1));
    }
}

impl Write for RotatingLog {
    /// Takes the whole buffer, so a formatted record is never split across
    /// two files. Errors are swallowed like [`RotatingLog::write_line`]'s.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.append(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
        Ok(())
    }
}

/// Empties `path` when it is larger than `limit` bytes and returns the size
/// it had. For a log that an older release let grow without limit: rotating
/// it would only keep it as a backup.
pub fn clear_if_larger_than(path: &Path, limit: u64) -> Option<u64> {
    let size = std::fs::metadata(path).ok()?.len();
    if size <= limit {
        return None;
    }
    OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(0))
        .ok()?;
    Some(size)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn size(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().len()
    }

    thread_local! {
        static ACTIVE_MOVES: Cell<usize> = const { Cell::new(0) };
    }

    /// The active `*.log` cannot be renamed (a Windows reader holds it);
    /// backups and the staged file can.
    fn rename_unless_active(from: &Path, to: &Path) -> io::Result<()> {
        if from.extension().is_some_and(|extension| extension == "log") {
            ACTIVE_MOVES.with(|moves| moves.set(moves.get() + 1));
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        std::fs::rename(from, to)
    }

    fn copy_fails(_: &Path, _: &Path) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    }

    #[test]
    fn the_log_rotates_at_write_time_and_keeps_one_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.log");
        let mut log = RotatingLog::new(&path, 1_000);
        let line = "x".repeat(99);
        for _ in 0..55 {
            log.write_line(&line);
        }
        let current = size(&path);
        let previous = size(&log.rotated_path());
        assert!(current <= 1_000, "{current}");
        assert!(previous <= 1_000, "{previous}");
        // 55 lines of 100 bytes: five full files rotated through, the last
        // five lines in the current one.
        assert_eq!(current, 500);
        assert_eq!(names(dir.path()), ["shell.log", "shell.log.1"]);
    }

    #[test]
    fn an_existing_file_counts_toward_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.log");
        std::fs::write(&path, "y".repeat(950)).unwrap();
        let mut log = RotatingLog::new(&path, 1_000);
        log.write_line(&"z".repeat(99));
        assert_eq!(size(&path), 100);
        assert_eq!(size(&log.rotated_path()), 950);
    }

    #[test]
    fn several_backups_age_in_order_and_the_oldest_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        let mut log = RotatingLog::new(&path, 100).with_backups(2);
        // Each line fills a file, so every write after the first rotates.
        for letter in ['a', 'b', 'c', 'd'] {
            log.write_line(&letter.to_string().repeat(99));
        }
        assert_eq!(
            names(dir.path()),
            ["reind.log", "reind.log.1", "reind.log.2"]
        );
        let first = |path: PathBuf| std::fs::read_to_string(path).unwrap().remove(0);
        assert_eq!(first(path.clone()), 'd');
        assert_eq!(first(log.backup_path(1)), 'c');
        assert_eq!(first(log.backup_path(2)), 'b', "'a' aged out");
    }

    #[test]
    fn a_log_that_cannot_be_renamed_is_copied_aside_and_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.log");
        std::fs::write(&path, "old\n").unwrap();
        let mut log = RotatingLog::new(&path, 10);
        log.fs.rename = rename_unless_active;
        log.write_line("new line");
        assert_eq!(
            std::fs::read_to_string(log.rotated_path()).unwrap(),
            "old\n"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new line\n");
        assert!(!log.staged_path().exists());
    }

    #[test]
    fn a_log_that_cannot_move_keeps_its_backup_and_is_not_retried_on_every_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.log");
        let mut log = RotatingLog::new(&path, 1_000);
        log.write_line(&"a".repeat(999));
        log.write_line(&"b".repeat(99));
        assert_eq!(size(&log.rotated_path()), 1_000, "one normal rotation");

        log.fs.rename = rename_unless_active;
        log.fs.copy = copy_fails;
        ACTIVE_MOVES.with(|moves| moves.set(0));
        for _ in 0..20 {
            log.write_line(&"c".repeat(99));
        }
        // The backup from before is still there, untouched.
        assert_eq!(size(&log.rotated_path()), 1_000);
        assert!(
            std::fs::read_to_string(log.rotated_path())
                .unwrap()
                .starts_with('a')
        );
        // The file grew past the cap instead of losing lines, and rotation
        // was tried once per quarter cap (250 bytes), not on every line.
        assert_eq!(size(&path), 100 + 20 * 100);
        let tries = ACTIVE_MOVES.with(Cell::get);
        assert!((4..=6).contains(&tries), "{tries} tries");
        assert!(!log.staged_path().exists());
    }

    #[test]
    fn a_staged_file_left_by_an_interrupted_rotation_becomes_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        let log = RotatingLog::new(&path, 10).with_backups(2);
        std::fs::write(log.staged_path(), "interrupted\n").unwrap();
        std::fs::write(log.backup_path(1), "older\n").unwrap();
        std::fs::write(&path, "current\n").unwrap();
        let mut log = log;
        log.write_line("next");
        let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(path.clone()), "next\n");
        assert_eq!(read(log.backup_path(1)), "current\n");
        assert_eq!(read(log.backup_path(2)), "interrupted\n");
        assert!(!log.staged_path().exists());
    }

    #[test]
    fn written_records_are_never_split_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        let mut log = RotatingLog::new(&path, 100);
        for _ in 0..3 {
            log.write_all(&[b'r'; 60]).unwrap();
        }
        log.flush().unwrap();
        assert_eq!(size(&path), 60);
        assert_eq!(size(&log.rotated_path()), 60);
    }

    #[test]
    fn an_oversized_file_from_an_older_release_is_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        assert_eq!(clear_if_larger_than(&path, 10), None, "missing is fine");
        std::fs::write(&path, "x".repeat(20)).unwrap();
        assert_eq!(clear_if_larger_than(&path, 50), None);
        assert_eq!(size(&path), 20);
        assert_eq!(clear_if_larger_than(&path, 10), Some(20));
        assert_eq!(size(&path), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_log_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        RotatingLog::new(&path, 100).write_line("x");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
