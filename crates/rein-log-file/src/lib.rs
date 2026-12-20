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
//! 2. Only once it is out of the way do the backups age: `<log>.N-1` …
//!    `<log>.1` move up one, each rename replacing the next (so `<log>.N` is
//!    dropped only by being replaced), and `<log>.rotating` becomes
//!    `<log>.1`. Nothing is deleted first, and the first move that fails
//!    stops the rest, so a rotation that cannot move a file never loses or
//!    overwrites a backup (t3code #44763); the staged file waits for the
//!    next rotation.
//! 3. A rotation that could not move the file is not tried again on the next
//!    line, only after the file has grown by another quarter of the cap. A
//!    stuck file costs a few syscalls per quarter-cap, not per line.
//!
//! A `<log>.rotating` left by a rotation that was cut short becomes a backup
//! on the next one.
//!
//! The log is only ever a regular file: a symbolic link or anything else at
//! its path is not written to. On Unix it is readable by its owner only, and
//! a file an older release created with a wider mode is narrowed when it is
//! opened.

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
        self.file = open_log(&self.path).ok();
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
        // A log staged by an interrupted (or blocked) rotation becomes a
        // backup first; while it can't, it stays where it is.
        if staged.exists() {
            let _ = self.publish_staged();
        }
        // Never move the active file onto a staged one that is still there:
        // that would drop it.
        let moved = !staged.exists() && self.stage_active(&staged);
        if moved {
            // A backup that can't move keeps the staged file for the next
            // rotation; the active file is out of the way either way.
            let _ = self.publish_staged();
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

    /// Ages the backups and turns the staged file into `<log>.1`. Each move
    /// replaces its destination by rename, oldest first, and the first that
    /// fails stops the rest: a backup is never deleted ahead of a move that
    /// might not happen, and `<log>.1` is never overwritten while it could
    /// not age. False when the staged file is still waiting.
    fn publish_staged(&self) -> bool {
        for index in (1..self.backups).rev() {
            let source = self.backup_path(index);
            if source.exists() && (self.fs.rename)(&source, &self.backup_path(index + 1)).is_err() {
                return false;
            }
        }
        (self.fs.rename)(&self.staged_path(), &self.backup_path(1)).is_ok()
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

/// Whether `path` can hold a log: it is missing, or it is a regular file and
/// not a symbolic link.
pub fn check_path(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(not_a_regular_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn not_a_regular_file() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "the log path is a link or not a regular file",
    )
}

/// Opens (or creates) the log at `path` for appending, refusing a link or a
/// non-regular file. Everything after the open goes through the handle, so
/// a path swapped meanwhile is caught: the opened file must be the one that
/// was checked. On Unix it ends up readable by its owner only.
fn open_log(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = open_checked(path, &options)?;
    owner_only(&file)?;
    Ok(file)
}

/// Opens `path` with `options` once [`check_path`] allows it, and checks that
/// the handle is a regular file and (on Unix) the very file that was checked.
fn open_checked(path: &Path, options: &OpenOptions) -> io::Result<File> {
    check_path(path)?;
    let before = std::fs::symlink_metadata(path).ok();
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Err(not_a_regular_file());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // Created by this open: nothing was there to compare with. Otherwise
        // the path must not have turned into another file (or a link to one)
        // between the check and the open.
        let after = std::fs::symlink_metadata(path)?;
        let same = |metadata: &std::fs::Metadata| {
            metadata.dev() == opened.dev() && metadata.ino() == opened.ino()
        };
        if !after.file_type().is_file() || !same(&after) || before.is_some_and(|b| !same(&b)) {
            return Err(not_a_regular_file());
        }
    }
    #[cfg(not(unix))]
    let _ = before;
    Ok(file)
}

/// Narrows a log an older release created with a wider mode to 0600 (Unix).
fn owner_only(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = file.metadata()?.permissions().mode();
        if mode & 0o077 != 0 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// Empties the log at `path` when it is larger than `limit` bytes and
/// returns the size it had. For a log that an older release let grow without
/// limit: rotating it would only keep it as a backup.
///
/// Only a regular file is touched, never through a link: the size check, the
/// permission narrowing and the truncation all go through one opened handle.
/// A missing file is `Ok(None)`.
pub fn clear_if_larger_than(path: &Path, limit: u64) -> io::Result<Option<u64>> {
    let mut options = OpenOptions::new();
    options.write(true);
    let file = match open_checked(path, &options) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    owner_only(&file)?;
    let size = file.metadata()?.len();
    if size <= limit {
        return Ok(None);
    }
    file.set_len(0)?;
    Ok(Some(size))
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

    thread_local! {
        /// Renames onto a path ending in this suffix fail, as onto a backup
        /// a Windows reader holds open.
        static BLOCKED_TARGET: std::cell::RefCell<String> =
            const { std::cell::RefCell::new(String::new()) };
        static BLOCKED_MOVES: Cell<usize> = const { Cell::new(0) };
    }

    fn block_moves_onto(suffix: &str) {
        BLOCKED_TARGET.with(|target| *target.borrow_mut() = suffix.to_owned());
        BLOCKED_MOVES.with(|moves| moves.set(0));
    }

    fn rename_unless_blocked(from: &Path, to: &Path) -> io::Result<()> {
        let blocked = BLOCKED_TARGET.with(|target| {
            let target = target.borrow();
            !target.is_empty() && to.to_string_lossy().ends_with(target.as_str())
        });
        if blocked {
            BLOCKED_MOVES.with(|moves| moves.set(moves.get() + 1));
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        std::fs::rename(from, to)
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// A log of 1 000 bytes with two backups, its active file full of `a`.
    fn full_log_with_two_backups(dir: &Path) -> (PathBuf, RotatingLog) {
        let path = dir.join("reind.log");
        let mut log = RotatingLog::new(&path, 1_000).with_backups(2);
        std::fs::write(log.backup_path(1), "older\n").unwrap();
        std::fs::write(log.backup_path(2), "oldest\n").unwrap();
        std::fs::write(&path, "a".repeat(999) + "\n").unwrap();
        log.fs.rename = rename_unless_blocked;
        (path, log)
    }

    /// Writes 100-byte lines of `b` until the staged file is gone.
    fn write_until_published(log: &mut RotatingLog) {
        for _ in 0..10 {
            log.write_line(&"b".repeat(99));
            if !log.staged_path().exists() {
                return;
            }
        }
        panic!("the staged file was never published");
    }

    fn first_char(path: &Path) -> char {
        read(path).remove(0)
    }

    #[test]
    fn a_staged_file_that_cannot_become_the_newest_backup_loses_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let (path, mut log) = full_log_with_two_backups(dir.path());
        block_moves_onto("reind.log.1");
        // Two caps' worth of lines while `.rotating` can't become `.1`.
        for _ in 0..20 {
            log.write_line(&"b".repeat(99));
        }
        // `.1` aged into `.2` once (dropping the oldest, as any rotation
        // does), and that backup survives every retry: nothing is deleted
        // ahead of a move that then fails.
        assert_eq!(read(&log.backup_path(2)), "older\n");
        assert!(!log.backup_path(1).exists());
        assert_eq!(first_char(&log.staged_path()), 'a');
        // No line was lost: the active file kept growing, and the staged
        // file was retried once per quarter cap, not on every line.
        assert_eq!(size(&path), 20 * 100);
        let tries = BLOCKED_MOVES.with(Cell::get);
        assert!((2..=8).contains(&tries), "{tries} tries");

        // Once `.1` can be written, the staged file becomes a backup and the
        // grown active file is rotated behind it.
        block_moves_onto("");
        write_until_published(&mut log);
        assert_eq!(first_char(&log.backup_path(1)), 'b');
        assert_eq!(first_char(&log.backup_path(2)), 'a');
        assert!(size(&path) <= 1_000);
    }

    #[test]
    fn a_backup_that_cannot_age_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (path, mut log) = full_log_with_two_backups(dir.path());
        // `.2` is held open: `.1` can't age, so `.rotating` must not replace
        // it.
        block_moves_onto("reind.log.2");
        for _ in 0..20 {
            log.write_line(&"b".repeat(99));
        }
        assert_eq!(read(&log.backup_path(1)), "older\n");
        assert_eq!(read(&log.backup_path(2)), "oldest\n");
        assert_eq!(first_char(&log.staged_path()), 'a');
        assert_eq!(size(&path), 20 * 100);
        let tries = BLOCKED_MOVES.with(Cell::get);
        assert!((2..=8).contains(&tries), "{tries} tries");

        block_moves_onto("");
        write_until_published(&mut log);
        assert_eq!(first_char(&log.backup_path(1)), 'b');
        assert_eq!(first_char(&log.backup_path(2)), 'a');
        assert!(size(&path) <= 1_000);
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
        assert_eq!(
            clear_if_larger_than(&path, 10).unwrap(),
            None,
            "missing is fine"
        );
        std::fs::write(&path, "x".repeat(20)).unwrap();
        assert_eq!(clear_if_larger_than(&path, 50).unwrap(), None);
        assert_eq!(size(&path), 20);
        assert_eq!(clear_if_larger_than(&path, 10).unwrap(), Some(20));
        assert_eq!(size(&path), 0);
    }

    #[test]
    fn a_folder_at_the_log_path_is_neither_cleared_nor_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        std::fs::create_dir(&path).unwrap();
        assert!(check_path(&path).is_err());
        assert!(clear_if_larger_than(&path, 0).is_err());
        let mut log = RotatingLog::new(&path, 100);
        log.write_line("x");
        assert!(path.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_log_target_is_neither_cleared_nor_written() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("precious");
        std::fs::write(&target, "x".repeat(100)).unwrap();
        let path = dir.path().join("reind.log");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(check_path(&path).is_err());
        assert!(clear_if_larger_than(&path, 10).is_err());
        assert_eq!(size(&target), 100, "the link's target is untouched");
        let mut log = RotatingLog::new(&path, 1_000);
        log.write_line("y");
        assert_eq!(size(&target), 100, "nothing is written through the link");
        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_wider_log_is_narrowed_to_its_owner() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.log");
        std::fs::write(&path, "old\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        RotatingLog::new(&path, 1_000).write_line("x");
        assert_eq!(mode(&path), 0o600);
        // The one-time clean-up narrows it too, through the same handle.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(clear_if_larger_than(&path, 1_000).unwrap(), None);
        assert_eq!(mode(&path), 0o600);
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
