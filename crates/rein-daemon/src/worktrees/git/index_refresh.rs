//! Working-tree reads that never write the checkout's own index (ADR-207).
//!
//! Porcelain `git diff` against the working tree refreshes stat-dirty entries
//! and saves that refresh to the index under `index.lock`, even with
//! `GIT_OPTIONAL_LOCKS=0` (t3code #35770). A status read that ran beside an
//! agent's `git add` or `git commit` made that git fail with "index.lock: File
//! exists". The plumbing reads (`diff-files`, `diff-index`) never write, but
//! against a stat-stale index they list every touched file as changed.
//!
//! So a read refreshes a private hard link of the index and reads through it
//! with `GIT_INDEX_FILE`. Git replaces an index by writing a new file and
//! renaming it into place, so the refresh lands on a new file under the
//! private name and the real index is never written. At most every
//! [`SWAP_INTERVAL`] the refreshed copy is swapped in (t3code #49875), so later
//! reads stop re-hashing: only while nobody holds `index.lock` and the index
//! is unchanged, holding the lock for one link and one rename.
//!
//! A new worktree's index gets one refresh right after its checkout
//! ([`refresh_new_checkout`], t3code #21341), before anyone else uses it.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{command, path_output, run_raw_command};

/// The shortest time between two swaps into one index.
pub(crate) const SWAP_INTERVAL: Duration = Duration::from_secs(10);

/// Config for every refresh, after the daemon's own ([`super::NO_MONITOR_CONFIG`]
/// turns the untracked cache off, and a later `-c` wins):
///
/// - `core.untrackedCache=keep` leaves the untracked cache extension as it
///   is, rather than dropping it from the refreshed copy;
/// - `splitIndex.sharedIndexExpire=never`: with a split index the real index
///   keeps naming its shared index until the swap, which may never happen,
///   so the refresh must not expire it.
const REFRESH_CONFIG: [&str; 4] = [
    "-c",
    "core.untrackedCache=keep",
    "-c",
    "splitIndex.sharedIndexExpire=never",
];

/// What tells two versions of an index apart: git writes a new file and
/// renames it into place, so a write changes the inode and the mtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    inode: u64,
}

impl Stamp {
    fn of(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            size: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&meta),
        })
    }
}

/// A private, refreshed copy of a checkout's index for one read. Point a
/// working-tree read at it with `GIT_INDEX_FILE` ([`ReadIndex::path`]). The
/// file is removed when this is dropped.
#[derive(Debug)]
pub(crate) struct ReadIndex {
    path: PathBuf,
}

impl ReadIndex {
    /// The copy, for `GIT_INDEX_FILE`.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ReadIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // A refresh killed at its deadline leaves git's own lock behind.
        let _ = std::fs::remove_file(with_suffix(&self.path, ".lock"));
    }
}

/// `path` with `suffix` appended to its last component.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

/// The checkout's index file, absolute.
fn index_path(dir: &Path, limit: Duration) -> Option<PathBuf> {
    let mut lookup = command(dir);
    lookup.args(["rev-parse", "--path-format=absolute", "--git-path", "index"]);
    let (status, stdout, _) = run_raw_command(&mut lookup, limit).ok()?;
    if !status.success() {
        return None;
    }
    path_output(stdout).ok().filter(|path| path.is_absolute())
}

/// A name beside `index` that no other read uses: this process's id and a
/// counter.
fn private_path(index: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    with_suffix(index, &format!(".rein-read-{}-{n}", std::process::id()))
}

/// A refreshed private copy of `dir`'s index, for one working-tree read.
///
/// `None` when the checkout has no index yet, its git directory cannot take
/// a copy (a read-only mount, where git could not save a refresh either), or
/// the refresh did not finish within `limit`. The caller then reads the
/// porcelain way, which is what git itself would do there.
///
/// A refresh that exits with an error still counts: `update-index --refresh`
/// exits 1 for an unmerged entry ("needs merge") after refreshing every other
/// entry.
pub(crate) fn refreshed_index(dir: &Path, limit: Duration) -> Option<ReadIndex> {
    let started = Instant::now();
    let index = index_path(dir, limit)?;
    let before = Stamp::of(&index).ok()?;
    let read = ReadIndex {
        path: private_path(&index),
    };
    let linked = match std::fs::hard_link(&index, &read.path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // A copy a crashed daemon with this same process id left.
            let _ = std::fs::remove_file(&read.path);
            std::fs::hard_link(&index, &read.path).is_ok()
        }
        Err(_) => false,
    };
    // A filesystem without hard links (FAT, some network shares) gets a
    // copy: still private, but it is never swapped in.
    if !linked && std::fs::copy(&index, &read.path).is_err() {
        return None;
    }
    // The copy is the index named before only if nothing replaced it while
    // it was taken; a link is the same file, so it is that version anyway.
    let linked_stamp = if linked {
        Stamp::of(&read.path).ok()?
    } else {
        before
    };
    let mut refresh = command(dir);
    refresh
        .env("GIT_INDEX_FILE", &read.path)
        .args(REFRESH_CONFIG)
        .args(["update-index", "-q", "--ignore-submodules", "--refresh"]);
    run_raw_command(&mut refresh, limit.saturating_sub(started.elapsed())).ok()?;
    if linked {
        save_refresh(&index, linked_stamp, &read.path);
    }
    Some(read)
}

/// Swaps the refreshed copy at `refreshed` into `index` when that is safe and
/// due. `linked` is the index as it was when the copy was linked.
fn save_refresh(index: &Path, linked: Stamp, refreshed: &Path) {
    let Ok(after) = Stamp::of(refreshed) else {
        return;
    };
    // Git did not rewrite the copy: nothing was stat-dirty.
    if after == linked {
        return;
    }
    // A stat refresh never changes the size. A size change means git added
    // or dropped an extension (fsmonitor data, a format change), which is
    // not this read's to make.
    if after.size != linked.size {
        return;
    }
    if !swap_due(index) {
        return;
    }
    let lock = with_suffix(index, ".lock");
    // Creating the lock as a hard link fails when it exists, as git's own
    // exclusive create does, so a git that holds it is never disturbed.
    if std::fs::hard_link(refreshed, &lock).is_err() {
        return;
    }
    // Under the lock nobody else may replace the index; it must still be
    // the version the copy was refreshed from.
    let swapped =
        Stamp::of(index).is_ok_and(|now| now == linked) && std::fs::rename(&lock, index).is_ok();
    if !swapped {
        let _ = std::fs::remove_file(&lock);
    }
}

/// When each index last had a refresh swapped in.
static SWAPPED: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);

/// Whether `index` may take a swap now; records it when so.
fn swap_due(index: &Path) -> bool {
    let now = Instant::now();
    let mut guard = SWAPPED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let swapped = guard.get_or_insert_with(HashMap::new);
    if swapped
        .get(index)
        .is_some_and(|last| now.duration_since(*last) < SWAP_INTERVAL)
    {
        return false;
    }
    // Forget checkouts that have not been read for a while, so the map
    // stays as small as the set of checkouts being watched.
    if swapped.len() >= 256 {
        swapped.retain(|_, last| now.duration_since(*last) < SWAP_INTERVAL);
    }
    swapped.insert(index.to_path_buf(), now);
    true
}

/// The whole second of `path`'s mtime.
fn mtime_second(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_secs())
}

/// Refreshes a new checkout's index once, before anything else uses it
/// (t3code #21341).
///
/// A checkout stamps most files in the second it writes the index, and git
/// re-reads every file stamped in the index's own second or later ("racily
/// clean") on each status, diff and add, so every read of a fresh worktree
/// would hash the whole checkout. A rewrite in a later second fixes that for
/// good. If the refresh finishes within the checkout's second, its index is
/// just as racy, so it waits that second out and refreshes again.
///
/// Best effort: a failure only leaves git re-reading files, as before.
pub(crate) fn refresh_new_checkout(dir: &Path, limit: Duration) {
    let started = Instant::now();
    let Some(index) = index_path(dir, limit) else {
        return;
    };
    let refresh = |remaining: Duration| {
        let mut refresh = command(dir);
        refresh.args(REFRESH_CONFIG).args([
            "update-index",
            "-q",
            "--refresh",
            // Older git (2.30) skips the write when the racy entries merely
            // check out clean.
            "--force-write-index",
        ]);
        run_raw_command(&mut refresh, remaining)
    };
    let checkout_second = mtime_second(&index);
    if let Err(error) = refresh(limit.saturating_sub(started.elapsed())) {
        tracing::debug!(%error, "new worktree index refresh failed");
        return;
    }
    let (Some(checkout_second), Some(refreshed_second)) = (checkout_second, mtime_second(&index))
    else {
        return;
    };
    if refreshed_second > checkout_second {
        return;
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis())
        .unwrap_or_default();
    // File timestamps can trail the clock by a kernel tick. Two seconds or
    // more means this clock does not match the file timestamps (a share
    // stamped by another machine), so it cannot say when that second ends.
    let end = u128::from(checkout_second + 1) * 1000 + 50;
    let delay = end.saturating_sub(now_ms);
    if delay >= 2_000 {
        return;
    }
    std::thread::sleep(Duration::from_millis(
        u64::try_from(delay).unwrap_or_default(),
    ));
    if let Err(error) = refresh(limit.saturating_sub(started.elapsed())) {
        tracing::debug!(%error, "new worktree index refresh failed");
    }
}

/// One record of a working-tree plumbing diff's `--raw -z` output.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RawRecord {
    /// The status letter (`M`, `A`, `D`, `T`, `U`, `R`, `C`).
    pub(crate) status: u8,
    /// The path, as git printed it (relative with `--relative`).
    pub(crate) path: Vec<u8>,
    src_mode: Vec<u8>,
    dst_mode: Vec<u8>,
    src_oid: Vec<u8>,
    dst_oid: Vec<u8>,
}

/// Parses `--raw -z` output: `:<mode> <mode> <oid> <oid> <status>\0<path>\0`,
/// with a second path after a rename or copy (the new one is kept).
fn parse_raw(out: &[u8]) -> Vec<RawRecord> {
    let mut fields = out.split(|byte| *byte == 0);
    let mut records = Vec::new();
    while let Some(meta) = fields.next() {
        let Some(meta) = meta.strip_prefix(b":") else {
            continue;
        };
        let parts: Vec<&[u8]> = meta.split(|byte| *byte == b' ').collect();
        let [src_mode, dst_mode, src_oid, dst_oid, status] = parts[..] else {
            break;
        };
        let Some(&letter) = status.first() else {
            break;
        };
        let Some(mut path) = fields.next() else {
            break;
        };
        if matches!(letter, b'R' | b'C') {
            let Some(new) = fields.next() else {
                break;
            };
            path = new;
        }
        records.push(RawRecord {
            status: letter,
            path: path.to_vec(),
            src_mode: src_mode.to_vec(),
            dst_mode: dst_mode.to_vec(),
            src_oid: src_oid.to_vec(),
            dst_oid: dst_oid.to_vec(),
        });
    }
    records
}

/// The records of a working-tree plumbing diff (`diff-files` or
/// `diff-index <commit>`, with `--raw -z`, run in `dir`) whose content really
/// changed, as porcelain `git diff` decides it.
///
/// A refresh only re-hashes a stat-dirty file whose size still matches the
/// index. One whose size changed but whose content did not, once git's
/// conversion is applied (an LF file rewritten with CRLF line endings under
/// `text=auto`), stays listed as modified. Porcelain `git diff` re-reads such
/// files and drops them, so this asks `git hash-object` for each modified
/// regular file's content id the same way, in one call, and drops the ones
/// that match. When git cannot say, the record is kept.
pub(crate) fn content_changes(dir: &Path, raw: &[u8], limit: Duration) -> Vec<RawRecord> {
    let mut records = parse_raw(raw);
    let unknown = |oid: &[u8]| oid.iter().all(|byte| *byte == b'0');
    let regular = |mode: &[u8]| mode == b"100644" || mode == b"100755";
    let candidates: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| {
            record.status == b'M'
                && record.src_mode == record.dst_mode
                && regular(&record.src_mode)
                && !unknown(&record.src_oid)
                && unknown(&record.dst_oid)
                && !record.path.contains(&b'\n')
        })
        .map(|(at, _)| at)
        .collect();
    if candidates.is_empty() {
        return records;
    }
    let mut input = Vec::new();
    for &at in &candidates {
        input.extend_from_slice(&records[at].path);
        input.push(b'\n');
    }
    let mut hash = command(dir);
    hash.args(["hash-object", "--stdin-paths"]);
    let Ok((status, stdout, _)) = super::run_raw_command_with_input(&mut hash, Some(&input), limit)
    else {
        return records;
    };
    let ids: Vec<&[u8]> = stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .collect();
    if !status.success() || ids.len() != candidates.len() {
        return records;
    }
    let same: std::collections::HashSet<usize> = candidates
        .iter()
        .zip(ids)
        .filter(|(at, id)| records[**at].src_oid.as_slice() == *id)
        .map(|(at, _)| *at)
        .collect();
    let mut at = 0;
    records.retain(|_| {
        let keep = !same.contains(&at);
        at += 1;
        keep
    });
    records
}

/// Test-only: no read swaps a refresh into `dir`'s index for the next
/// [`SWAP_INTERVAL`], so a test can watch the read alone.
#[cfg(test)]
pub(crate) fn hold_swaps(dir: &Path) {
    let index = index_path(dir, Duration::from_secs(10)).expect("index path");
    SWAPPED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(index, Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktrees::git::{run, run_bytes_with_index};

    /// A repository with `a.txt` and `b.txt` committed, then `a.txt` touched
    /// (an older mtime, same content) and `b.txt` edited.
    fn touched_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        run(repo, ["config", "user.name", "rein test"]).expect("config");
        run(repo, ["config", "user.email", "test@example.invalid"]).expect("config");
        run(repo, ["config", "commit.gpgsign", "false"]).expect("config");
        std::fs::write(repo.join("a.txt"), "one\n").expect("write");
        std::fs::write(repo.join("b.txt"), "two\n").expect("write");
        run(repo, ["add", "."]).expect("add");
        run(repo, ["commit", "-qm", "init"]).expect("commit");
        touch(&repo.join("a.txt"));
        std::fs::write(repo.join("b.txt"), "changed\n").expect("write");
        dir
    }

    /// Gives `path` a different mtime without changing its content, as a
    /// formatter no-op or a branch switch and back would.
    fn touch(path: &Path) {
        let file = std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open");
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .expect("set mtime");
    }

    fn index_of(repo: &Path) -> PathBuf {
        index_path(repo, Duration::from_secs(10)).expect("index path")
    }

    fn unstaged(repo: &Path, index: Option<&Path>) -> String {
        let out = match index {
            Some(index) => run_bytes_with_index(
                repo,
                index,
                &["diff-files", "--name-only"],
                Duration::from_secs(10),
            )
            .expect("diff-files"),
            None => run(repo, ["diff-files", "--name-only"])
                .expect("diff-files")
                .into_bytes(),
        };
        String::from_utf8(out).expect("utf8").trim().to_owned()
    }

    #[test]
    fn a_read_through_the_private_index_sees_only_real_changes_and_writes_nothing() {
        let dir = touched_repo();
        let repo = dir.path();
        let index = index_of(repo);
        // Without a refresh, plumbing reports the touched file too.
        assert_eq!(unstaged(repo, None), "a.txt\nb.txt");
        hold_swaps(repo);
        let before = (
            Stamp::of(&index).expect("stamp"),
            std::fs::read(&index).expect("read"),
        );

        let read = refreshed_index(repo, Duration::from_secs(10)).expect("refreshed");
        assert_eq!(unstaged(repo, Some(read.path())), "b.txt");
        let private = read.path().to_path_buf();
        drop(read);

        assert!(!private.exists(), "the private copy was left behind");
        assert_eq!(
            (
                Stamp::of(&index).expect("stamp"),
                std::fs::read(&index).expect("read")
            ),
            before,
            "the checkout's index was written"
        );
    }

    #[test]
    fn a_due_refresh_is_swapped_in_and_releases_the_lock() {
        let dir = touched_repo();
        let repo = dir.path();
        let index = index_of(repo);
        let before = Stamp::of(&index).expect("stamp");

        let read = refreshed_index(repo, Duration::from_secs(10)).expect("refreshed");
        drop(read);

        assert_ne!(Stamp::of(&index).expect("stamp"), before, "not swapped in");
        assert_eq!(
            unstaged(repo, None),
            "b.txt",
            "the swapped index is not refreshed"
        );
        assert!(
            !with_suffix(&index, ".lock").exists(),
            "index.lock left behind"
        );
        // The index git sees is whole: the commit still lists both files.
        assert_eq!(run(repo, ["ls-files"]).expect("ls-files"), "a.txt\nb.txt");
    }

    #[test]
    fn a_held_lock_is_left_alone_and_the_read_still_works() {
        let dir = touched_repo();
        let repo = dir.path();
        let index = index_of(repo);
        let lock = with_suffix(&index, ".lock");
        std::fs::write(&lock, "held by another git").expect("lock");
        let before = (
            Stamp::of(&index).expect("stamp"),
            std::fs::read(&index).expect("read"),
        );

        let read = refreshed_index(repo, Duration::from_secs(10)).expect("refreshed");
        assert_eq!(unstaged(repo, Some(read.path())), "b.txt");
        drop(read);

        assert_eq!(
            std::fs::read_to_string(&lock).expect("lock"),
            "held by another git"
        );
        assert_eq!(
            (
                Stamp::of(&index).expect("stamp"),
                std::fs::read(&index).expect("read")
            ),
            before
        );
    }

    #[test]
    fn an_index_changed_after_the_link_is_never_overwritten() {
        let dir = touched_repo();
        let repo = dir.path();
        let index = index_of(repo);
        let private = private_path(&index);
        std::fs::hard_link(&index, &private).expect("link");
        let linked = Stamp::of(&private).expect("stamp");
        let mut refresh = command(repo);
        refresh
            .env("GIT_INDEX_FILE", &private)
            .args(REFRESH_CONFIG)
            .args(["update-index", "-q", "--refresh"]);
        run_raw_command(&mut refresh, Duration::from_secs(10)).expect("refresh");
        // Someone stages a change meanwhile.
        run(repo, ["add", "b.txt"]).expect("add");
        let staged = std::fs::read(&index).expect("read");

        save_refresh(&index, linked, &private);
        let _ = std::fs::remove_file(&private);

        assert_eq!(
            std::fs::read(&index).expect("read"),
            staged,
            "the staged change was lost"
        );
        assert!(
            !with_suffix(&index, ".lock").exists(),
            "index.lock left behind"
        );
    }

    #[test]
    fn a_line_ending_flip_with_the_same_content_is_not_a_change() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        std::fs::write(repo.join(".gitattributes"), "*.txt text=auto\n").expect("write");
        std::fs::write(repo.join("crlf.txt"), "one\ntwo\n").expect("write");
        std::fs::write(repo.join("b.txt"), "two\n").expect("write");
        run(repo, ["add", "."]).expect("add");
        std::fs::write(repo.join("crlf.txt"), "one\r\ntwo\r\n").expect("write");
        std::fs::write(repo.join("b.txt"), "changed\n").expect("write");
        hold_swaps(repo);

        let read = refreshed_index(repo, Duration::from_secs(10)).expect("refreshed");
        let raw = run_bytes_with_index(
            repo,
            read.path(),
            &["diff-files", "--raw", "-z"],
            Duration::from_secs(10),
        )
        .expect("diff-files");
        // The refresh alone keeps the CRLF file: its size changed.
        let listed: Vec<_> = parse_raw(&raw)
            .into_iter()
            .map(|record| record.path)
            .collect();
        assert!(listed.contains(&b"crlf.txt".to_vec()), "{listed:?}");
        let changed: Vec<_> = content_changes(repo, &raw, Duration::from_secs(10))
            .into_iter()
            .map(|record| String::from_utf8(record.path).expect("utf8"))
            .collect();
        assert_eq!(changed, ["b.txt"]);
    }

    #[test]
    fn raw_records_parse_with_renames() {
        let zero = "0".repeat(40);
        let oid = "1".repeat(40);
        let raw = format!(
            ":100644 100644 {oid} {zero} M\0a b.txt\0:100644 100644 {oid} {oid} R090\0old\0new\0:000000 100644 {zero} {zero} A\0added\0"
        );
        let records = parse_raw(raw.as_bytes());
        let summary: Vec<_> = records
            .iter()
            .map(|record| {
                (
                    record.status,
                    String::from_utf8_lossy(&record.path).into_owned(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (b'M', "a b.txt".to_owned()),
                (b'R', "new".to_owned()),
                (b'A', "added".to_owned())
            ]
        );
    }

    #[test]
    fn a_new_checkout_has_no_racily_clean_entries() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        for n in 0..20 {
            std::fs::write(repo.join(format!("f{n}.txt")), format!("{n}\n")).expect("write");
        }
        // Written in the same second as the files: every entry is racy.
        run(repo, ["add", "."]).expect("add");

        refresh_new_checkout(repo, Duration::from_secs(10));

        let index_second = mtime_second(&index_of(repo)).expect("index mtime");
        for n in 0..20 {
            let file_second = mtime_second(&repo.join(format!("f{n}.txt"))).expect("mtime");
            assert!(
                index_second > file_second,
                "f{n}.txt is racily clean: index {index_second}, file {file_second}"
            );
        }
    }
}
