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
//! reads stop re-hashing: only while nobody holds `index.lock`, the index is
//! unchanged and the copy stages exactly what the index stages, holding the
//! lock for one link and one rename. No refresh runs a repository hook.
//!
//! A refresh that fails or runs out of time still leaves the private copy as
//! it was, so the read goes through it unrefreshed and [`content_changes`]
//! drops what only the stat data says changed. Porcelain is used only when no
//! private copy can be made at all.
//!
//! A commit that fails after rein staged for it gets its index back the same
//! way ([`IndexBackup`], t3code #48959): links to the index before and after
//! the staging, and a rename under `index.lock`.
//!
//! A new worktree's index gets one refresh right after its checkout
//! ([`refresh_new_checkout`], t3code #21341), before anyone else uses it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{LockRetry, command, path_output, run_raw_command, run_raw_command_with_input};

/// The shortest time between two swaps into one index.
pub(crate) const SWAP_INTERVAL: Duration = Duration::from_secs(10);

/// The largest index a refresh is swapped into. Before a swap both versions
/// are listed in full and compared, which costs about the index's size in
/// memory twice over; past this, reads keep refreshing their private copy.
const MAX_SWAP_INDEX_BYTES: u64 = 64 * 1024 * 1024;

/// The largest file [`content_changes`] reads to tell a stat-only change
/// from an edit. A larger one keeps its record, as an edit.
const MAX_HASH_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The most bytes one [`content_changes`] call reads, over every file.
const MAX_HASH_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

/// The most symbolic links one [`content_changes`] call compares.
#[cfg(unix)]
const MAX_LINKS: usize = 256;

/// A hooks directory that cannot exist: no repository hook runs.
#[cfg(not(windows))]
pub(crate) const NO_HOOKS: &str = "core.hooksPath=/dev/null";
#[cfg(windows)]
pub(crate) const NO_HOOKS: &str = "core.hooksPath=NUL";

/// Config for every refresh, after the daemon's own ([`super::NO_MONITOR_CONFIG`]
/// turns the untracked cache off, and a later `-c` wins):
///
/// - `core.untrackedCache=keep` leaves the untracked cache extension as it
///   is, rather than dropping it from the refreshed copy;
/// - `splitIndex.sharedIndexExpire=never`: with a split index the real index
///   keeps naming its shared index until the swap, which may never happen,
///   so the refresh must not expire it;
/// - no hooks ([`NO_HOOKS`]): `update-index` runs a repository's
///   `post-index-change` hook after it writes, with `GIT_INDEX_FILE` naming
///   the private copy, and a hook that stages a file there would change what
///   the swap installs. Porcelain reads ran no hook either.
const REFRESH_CONFIG: [&str; 6] = [
    "-c",
    "core.untrackedCache=keep",
    "-c",
    "splitIndex.sharedIndexExpire=never",
    "-c",
    NO_HOOKS,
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

/// How `diff.renames` asks porcelain `git diff` to pair files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Renames {
    Off,
    On,
    Copies,
}

/// The diff config porcelain `git diff` reads itself and plumbing ignores,
/// so a plumbing read lists what porcelain listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiffPolicy {
    /// `diff.renames` (on unless set false, as in git since 2.9).
    renames: Renames,
    /// `core.autocrlf` is `true` or `input`: any text file may be converted.
    autocrlf: bool,
    reuse: bool,
}

impl DiffPolicy {
    /// When the config cannot be read: git's defaults, and every file treated
    /// as one git may convert (which only costs a read).
    const UNKNOWN: Self = Self {
        renames: Renames::On,
        autocrlf: true,
        reuse: false,
    };

    fn read(dir: &Path, limit: Duration) -> Self {
        let mut config = command(dir);
        config.args([
            "config",
            "--get-regexp",
            r"^(diff\.renames|core\.(autocrlf|checkstat|trustctime))$",
        ]);
        match run_raw_command(&mut config, limit) {
            Ok((status, stdout, _)) if status.success() => {
                Self::parse(&String::from_utf8_lossy(&stdout))
            }
            // None of them is set.
            Ok((status, _, _)) if status.code() == Some(1) => Self::parse(""),
            _ => Self::UNKNOWN,
        }
    }

    /// `git config --get-regexp` output: one `key value` line per setting
    /// (lower-case keys), a bare `key` for a value-less boolean, the last
    /// one winning.
    fn parse(text: &str) -> Self {
        let mut policy = Self {
            renames: Renames::On,
            autocrlf: false,
            reuse: true,
        };
        for line in text.lines() {
            let (key, value) = match line.split_once(' ') {
                Some((key, value)) => (key, Some(value.trim())),
                None => (line.trim(), None),
            };
            let lower = value.map(str::to_ascii_lowercase);
            match key {
                "diff.renames" => {
                    policy.renames = match lower.as_deref() {
                        Some("copies" | "copy") => Renames::Copies,
                        Some(value) if config_false(value) => Renames::Off,
                        _ => Renames::On,
                    };
                }
                "core.checkstat" if lower.as_deref() != Some("default") => policy.reuse = false,
                "core.trustctime" if lower.as_deref().is_some_and(config_false) => {
                    policy.reuse = false
                }
                "core.autocrlf" => {
                    policy.autocrlf = match lower.as_deref() {
                        None => true,
                        Some("input") => true,
                        Some(value) => !config_false(value),
                    };
                }
                _ => {}
            }
        }
        policy
    }
}

/// Whether git reads a boolean config value as false.
fn config_false(value: &str) -> bool {
    matches!(value, "" | "false" | "no" | "off") || value.parse::<i64>() == Ok(0)
}

/// A private, refreshed copy of a checkout's index for one read. Point a
/// working-tree read at it with `GIT_INDEX_FILE` ([`ReadIndex::path`]). The
/// file is removed when this is dropped.
#[derive(Debug)]
pub(crate) struct ReadIndex {
    path: PathBuf,
    /// The refresh finished; otherwise the copy is the index as it was, and
    /// every stat-dirty entry reads as changed until [`content_changes`]
    /// looks at its content.
    refreshed: bool,
    /// The end of the budget the read was given.
    deadline: Instant,
    policy: DiffPolicy,
}

impl ReadIndex {
    /// The copy, for `GIT_INDEX_FILE`.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// What is left of the read's budget, for the reads through the copy:
    /// together they take no longer than the one porcelain read they replace.
    pub(crate) fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// The rename detection porcelain `git diff` applies by itself
    /// (`diff.renames`): a moved file staged with `add -N` is one rename.
    pub(crate) fn rename_args(&self) -> &'static [&'static str] {
        match self.policy.renames {
            Renames::Off => &[],
            Renames::On => &["-M"],
            Renames::Copies => &["-C"],
        }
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
pub(crate) fn index_path(dir: &Path, limit: Duration) -> Option<PathBuf> {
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

/// Copies `index` to the new file `to` with the index's own mtime, read from
/// the open file. Git re-reads an entry stamped in the index's second or
/// later ("racily clean"); a copy stamped now would make an edit from the
/// second the index was written read as clean. An error when that mtime
/// cannot be kept exactly (a filesystem with coarser timestamps).
fn copy_keeping_mtime(index: &Path, to: &Path) -> std::io::Result<()> {
    let mut source = std::fs::File::open(index)?;
    let modified = source.metadata()?.modified()?;
    {
        let mut copy = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(to)?;
        std::io::copy(&mut source, &mut copy)?;
        copy.set_modified(modified)?;
    }
    if std::fs::metadata(to)?.modified()? != modified {
        return Err(std::io::Error::other("the copy's mtime could not be kept"));
    }
    Ok(())
}

/// A fault a test injects into [`refreshed_index`].
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The filesystem takes no hard links: the read copies the index.
    NoHardLinks,
    /// The refresh runs out of time at once.
    Timeout,
    /// Something holds the copy's lock, so the refresh dies (exit 128).
    LockedCopy,
}

#[cfg(test)]
thread_local! {
    static FAULT: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
}

/// Test-only: injects `fault` into this thread's later reads.
#[cfg(test)]
pub(crate) fn inject(fault: Option<Fault>) {
    FAULT.with(|cell| cell.set(fault));
}

#[cfg(test)]
fn fault() -> Option<Fault> {
    FAULT.with(std::cell::Cell::get)
}

/// A refreshed private copy of `dir`'s index, for one working-tree read
/// within `budget`.
///
/// The refresh takes at most half the budget, so the reads through the copy
/// ([`ReadIndex::remaining`]) still have time when it runs out. A refresh
/// that runs out of time or fails leaves the copy unrefreshed, and the read
/// still goes through it: it never falls back to a porcelain read, which
/// would save its refresh to the real index under `index.lock`. Exit 1 is
/// not a failure: `update-index --refresh` exits 1 for an unmerged entry
/// ("needs merge") after refreshing and writing every other entry.
///
/// `None` only when no copy can be made: the checkout has no index yet, or
/// its git directory takes neither a hard link nor a copy that keeps the
/// index's mtime (a read-only mount, where git could not save a refresh
/// either). The caller then reads the porcelain way.
pub(crate) fn refreshed_index(dir: &Path, budget: Duration) -> Option<ReadIndex> {
    refresh(dir, budget, true)
}

/// A passive read never contends with a writer for the real index lock.
pub(crate) fn private_index(dir: &Path, budget: Duration) -> Option<ReadIndex> {
    refresh(dir, budget, false)
}

// A private refresh is useful on the next read too. Cache the two index
// images, never a list of changed files. Git still stats the worktree on
// every read, including the racily-clean check against the private mtime.
// Bytes keep the cache bounded and leave no files behind on daemon exit.
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const CACHE_SLOTS: usize = 16;
struct CachedRefresh {
    index: PathBuf,
    source: Stamp,
    original: Vec<u8>,
    refreshed: Vec<u8>,
    modified: SystemTime,
}

static PRIVATE: Mutex<Vec<std::sync::Arc<CachedRefresh>>> = Mutex::new(Vec::new());

fn image(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if size > CACHE_BYTES / 2 {
        return None;
    }
    let mut bytes = vec![0; size];
    file.take(size as u64).read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn seed(index: &Path, path: &Path) -> Option<(Stamp, Stamp)> {
    use std::io::Write;
    let source = Stamp::of(index).ok()?;
    let cached = PRIVATE
        .lock()
        .ok()?
        .iter()
        .find(|item| item.index == index && item.source == source)?
        .clone();
    if image(index)? != cached.original {
        return None;
    }
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut copy = options.create_new(true).write(true).open(path).ok()?;
    let write = copy
        .write_all(&cached.refreshed)
        .and_then(|()| copy.set_modified(cached.modified));
    drop(copy);
    if write.is_ok()
        && let Ok(stamp) = Stamp::of(path)
        && stamp.modified == Some(cached.modified)
        && Stamp::of(index).ok() == Some(source)
    {
        return Some((source, stamp));
    }
    let _ = std::fs::remove_file(path);
    None
}

fn remember(
    dir: &Path,
    index: &Path,
    source: Stamp,
    private: &Path,
    initial: Stamp,
    limit: Duration,
) -> Option<()> {
    let after = Stamp::of(private).ok()?;
    if initial == after
        || source.size > CACHE_BYTES as u64 / 2
        || after.size > CACHE_BYTES as u64 / 2
        || !same_entries(dir, index, private, limit)
    {
        return None;
    }
    let item = CachedRefresh {
        index: index.to_owned(),
        source,
        original: image(index)?,
        refreshed: image(private)?,
        modified: after.modified?,
    };
    if Stamp::of(index).ok() != Some(source) || Stamp::of(private).ok() != Some(after) {
        return None;
    }
    let mut cache = PRIVATE.lock().ok()?;
    cache.retain(|old| old.index != index);
    cache.push(std::sync::Arc::new(item));
    while cache.len() > CACHE_SLOTS
        || cache
            .iter()
            .map(|i| i.original.len() + i.refreshed.len())
            .sum::<usize>()
            > CACHE_BYTES
    {
        cache.remove(0);
    }
    Some(())
}

fn refresh(dir: &Path, budget: Duration, publish: bool) -> Option<ReadIndex> {
    let started = Instant::now();
    let refresh_by = started + budget / 2;
    let left = || refresh_by.saturating_duration_since(Instant::now());
    let index = index_path(dir, left())?;
    let policy = DiffPolicy::read(dir, left());
    let path = private_path(&index);
    // A copy a crashed daemon with this same process id left behind.
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(with_suffix(&path, ".lock"));
    let mut read = ReadIndex {
        path,
        refreshed: false,
        deadline: started + budget,
        policy,
    };
    #[cfg(test)]
    let links = fault() != Some(Fault::NoHardLinks);
    #[cfg(not(test))]
    let links = true;
    // A filesystem without hard links (FAT, some network shares) gets a
    // copy: still private, but it is never swapped in. A link is the same
    // file as the index, so it is the version it was linked from.
    let cached = if publish || !policy.reuse {
        None
    } else {
        seed(&index, &read.path)
    };
    let linked = if cached.is_some() {
        None
    } else if links && std::fs::hard_link(&index, &read.path).is_ok() {
        Some(Stamp::of(&read.path).ok())
    } else {
        copy_keeping_mtime(&index, &read.path).ok()?;
        None
    };
    #[cfg(test)]
    if fault() == Some(Fault::LockedCopy) {
        std::fs::write(with_suffix(&read.path, ".lock"), "held").expect("lock the copy");
    }
    #[cfg(test)]
    let limit = if fault() == Some(Fault::Timeout) {
        Duration::ZERO
    } else {
        left()
    };
    #[cfg(not(test))]
    let limit = left();
    let mut refresh = command(dir);
    refresh
        .env("GIT_INDEX_FILE", &read.path)
        .args(REFRESH_CONFIG)
        .args(["update-index", "-q", "--ignore-submodules", "--refresh"]);
    read.refreshed = match run_raw_command(&mut refresh, limit) {
        Ok((status, _, _)) => matches!(status.code(), Some(0 | 1)),
        Err(_) => false,
    };
    if !read.refreshed {
        tracing::debug!("a status read's index refresh did not finish; reading unrefreshed");
    }
    if publish && let (true, Some(Some(stamp))) = (read.refreshed, linked) {
        save_refresh(dir, &index, stamp, &read.path, left());
    } else if !publish
        && policy.reuse
        && read.refreshed
        && let Some((source, initial)) =
            cached.or_else(|| linked.flatten().map(|stamp| (stamp, stamp)))
    {
        let _ = remember(dir, &index, source, &read.path, initial, left());
    }
    Some(read)
}

/// Swaps the refreshed copy at `refreshed` into `index` when that is safe and
/// due. `linked` is the index as it was when the copy was linked.
fn save_refresh(dir: &Path, index: &Path, linked: Stamp, refreshed: &Path, limit: Duration) {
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
    if after.size != linked.size || after.size > MAX_SWAP_INDEX_BYTES {
        return;
    }
    if !swap_due(index) {
        return;
    }
    // A refresh rewrites only stat data. Anything else that changed in the
    // copy must never reach the index, so the copy has to stage exactly what
    // the index stages: the same paths, modes, blobs, stages and flags.
    if !same_entries(dir, index, refreshed, limit) {
        return;
    }
    let lock = with_suffix(index, ".lock");
    // Creating the lock as a hard link fails when it exists, as git's own
    // exclusive create does, so a git that holds it is never disturbed.
    if std::fs::hard_link(refreshed, &lock).is_err() {
        return;
    }
    // Under the lock nobody else may replace the index; it must still be
    // the version the copy was refreshed from (and listed above).
    let swapped =
        Stamp::of(index).is_ok_and(|now| now == linked) && std::fs::rename(&lock, index).is_ok();
    if !swapped {
        let _ = std::fs::remove_file(&lock);
    }
}

/// Whether the index files `a` and `b` stage the same entries
/// ([`entries`]). An empty or failed listing counts as different.
fn same_entries(dir: &Path, a: &Path, b: &Path, limit: Duration) -> bool {
    let started = Instant::now();
    let Some(first) = entries(dir, a, limit).filter(|listing| !listing.is_empty()) else {
        return false;
    };
    let left = || limit.saturating_sub(started.elapsed());
    if entries(dir, b, left()).as_ref() != Some(&first) {
        return false;
    }
    // A hook can turn a staged empty file into intent-to-add without
    // changing the listing. A refresh must preserve that distinction too.
    visible(dir, a, left()).is_some_and(|old| visible(dir, b, left()).as_ref() == Some(&old))
}

/// Everything the index file `index` stages, as one `ls-files --stage -v`
/// listing: path (from the top folder), mode, blob, stage, and the
/// assume-unchanged and skip-worktree tags. `None` when git cannot read it in
/// time.
fn entries(dir: &Path, index: &Path, limit: Duration) -> Option<Vec<u8>> {
    let mut listing = command(dir);
    // `:/` lists the whole index from a subfolder too; an inherited
    // literal-pathspec setting would make it match nothing.
    listing
        .env_remove("GIT_LITERAL_PATHSPECS")
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS")
        .env("GIT_INDEX_FILE", index)
        .args(["ls-files", "--stage", "-v", "-z", "--full-name", "--", ":/"]);
    match run_raw_command(&mut listing, limit) {
        Ok((status, stdout, _)) if status.success() => Some(stdout),
        _ => None,
    }
}

// Unlike ls-files --stage, an intent-to-add entry is absent from this
// diff. Together the two views distinguish it from a staged empty blob.
fn visible(dir: &Path, index: &Path, limit: Duration) -> Option<Vec<u8>> {
    let mut diff = command(dir);
    diff.env("GIT_INDEX_FILE", index).args([
        "diff",
        "--cached",
        "--ita-invisible-in-index",
        "--no-renames",
        "--raw",
        "--no-abbrev",
        "--no-relative",
        "--ignore-submodules=none",
        "-z",
    ]);
    let (status, bytes, _) = run_raw_command(&mut diff, limit).ok()?;
    status.success().then_some(bytes)
}

/// A private name for one version of an index: a hard link, or a copy with
/// the index's mtime where the filesystem takes no links. Removed on drop.
#[derive(Debug)]
struct KeptIndex(PathBuf);

impl KeptIndex {
    fn matches(&self, index: &Path) -> bool {
        use std::io::Read;
        let (Ok(a), Ok(b)) = (Stamp::of(&self.0), Stamp::of(index)) else {
            return false;
        };
        #[cfg(unix)]
        if a == b {
            return true;
        }
        // A filesystem without links gives the backup a different inode.
        if a.size != b.size || a.modified != b.modified {
            return false;
        }
        let (Ok(mut original), Ok(mut current)) =
            (std::fs::File::open(&self.0), std::fs::File::open(index))
        else {
            return false;
        };
        let (mut first, mut second) = ([0; 8192], [0; 8192]);
        let mut left = a.size;
        while left > 0 {
            let n = left.min(8192) as usize;
            if original.read_exact(&mut first[..n]).is_err()
                || current.read_exact(&mut second[..n]).is_err()
                || first[..n] != second[..n]
            {
                return false;
            }
            left -= n as u64;
        }
        Stamp::of(index).ok() == Some(b)
    }

    fn of(index: &Path) -> Option<Self> {
        let kept = Self(private_path(index));
        // One a crashed daemon with this same process id left behind.
        let _ = std::fs::remove_file(&kept.0);
        place(index, &kept.0).ok()?;
        Some(kept)
    }
}

impl Drop for KeptIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Makes the new file `to` the same index as `from`: a hard link, else a copy
/// that keeps its mtime. Fails with `AlreadyExists` when `to` exists; after
/// any other failure `to` does not.
fn place(from: &Path, to: &Path) -> std::io::Result<()> {
    let exists = |error: &std::io::Error| error.kind() == std::io::ErrorKind::AlreadyExists;
    #[cfg(test)]
    let linked = if fault() == Some(Fault::NoHardLinks) {
        Err(std::io::Error::other("no hard links here"))
    } else {
        std::fs::hard_link(from, to)
    };
    #[cfg(not(test))]
    let linked = std::fs::hard_link(from, to);
    match linked {
        Err(error) if !exists(&error) => copy_keeping_mtime(from, to).inspect_err(|error| {
            if !exists(error) {
                let _ = std::fs::remove_file(to);
            }
        }),
        done => done,
    }
}

// Parse only ordinary stage-zero entries. For a sparse, unmerged or
// otherwise ambiguous index we keep the conservative refusal.
fn by_path(listing: &[u8]) -> Option<HashMap<&[u8], &[u8]>> {
    let mut paths = HashMap::new();
    for line in listing
        .split(|&byte| byte == 0)
        .filter(|line| !line.is_empty())
    {
        let tab = line.iter().position(|&byte| byte == b'\t')?;
        let info = line[..tab].strip_prefix(b"H ")?;
        let path = &line[tab + 1..];
        if !info.ends_with(b" 0") || path.is_empty() || paths.insert(path, info).is_some() {
            return None;
        }
    }
    Some(paths)
}

// Rebuild only entries whose staged contents are still our own. The
// candidate starts at the latest index so a hook's changes remain staged.
// Listing it again also catches file/directory collisions and case folding.
fn restore_paths(
    dir: &Path,
    index: &Path,
    before: &KeptIndex,
    expected: &[u8],
    staged: &[u8],
    current: &[u8],
    left: impl Fn() -> Duration,
) -> Option<KeptIndex> {
    let original = entries(dir, &before.0, left())?;
    let before = by_path(&original)?;
    let expected = by_path(expected)?;
    let staged = by_path(staged)?;
    let mut desired = by_path(current)?;
    let mut input = Vec::new();
    // An intent-to-add entry is listed like a staged empty blob. Do not
    // reconstruct or remove it using --index-info, which loses that flag.
    let mut hash = command(dir);
    hash.args(["hash-object", "--stdin"])
        .stdin(std::process::Stdio::null());
    let (status, out, _) = run_raw_command(&mut hash, left()).ok()?;
    if !status.success() {
        return None;
    }
    let empty = out
        .strip_suffix(b"\n")
        .filter(|oid| matches!(oid.len(), 40 | 64))?;
    let remove = format!("0 {}\t", "0".repeat(empty.len()));
    let changed = before
        .keys()
        .chain(staged.keys().filter(|path| !before.contains_key(*path)));
    for &path in changed {
        let old = before.get(path).copied();
        let ours = staged.get(path).copied();
        if old == ours || expected.get(path).copied() != ours || desired.get(path).copied() != ours
        {
            continue;
        }
        if [old, ours]
            .into_iter()
            .flatten()
            .any(|info| info.split(|&b| b == b' ').nth(1) == Some(empty))
        {
            return None;
        }
        if let Some(info) = old {
            input.extend_from_slice(info);
            input.push(b'\t');
            desired.insert(path, info);
        } else {
            input.extend_from_slice(remove.as_bytes());
            desired.remove(path);
        }
        input.extend_from_slice(path);
        input.push(0);
    }
    if input.is_empty() {
        return None;
    }
    let candidate = KeptIndex::of(index)?;
    let root = super::toplevel_within(dir, left())?;
    let mut update = command(&root);
    update
        .env("GIT_INDEX_FILE", &candidate.0)
        .args(REFRESH_CONFIG)
        .args(["update-index", "-z", "--index-info"]);
    let result = run_raw_command_with_input(&mut update, Some(&input), left());
    let _ = std::fs::remove_file(with_suffix(&candidate.0, ".lock"));
    if !result.ok()?.0.success() {
        return None;
    }
    let actual = entries(dir, &candidate.0, left())?;
    (by_path(&actual)? == desired).then_some(candidate)
}

/// Only a successful hook-free add can serve as its own prediction.
/// An unavailable preview is never interchangeable with a hook-free add.
#[derive(Debug, Default)]
enum Prediction {
    #[default]
    HookFree,
    Preview(Option<KeptIndex>),
}

/// The index as it was before rein staged files for a commit, to put back
/// when that commit fails (t3code #48959). Staging everything flattens hunks
/// chosen with `git add -p` and stages untracked files, which the next plain
/// `git commit` in the checkout would then sweep in.
///
/// Git replaces an index by renaming a new file into place, so a hard link
/// keeps the old version for the cost of a directory entry.
#[derive(Debug)]
pub(crate) struct IndexBackup {
    index: PathBuf,
    /// The index before rein staged anything; `None` when there was none yet
    /// (an unborn repository).
    before: Option<KeptIndex>,
    /// Prediction through the last successful batch. A retry must start
    /// from here, not from the result of a batch that failed.
    expected: Prediction,
    pending: Prediction,
    /// The index right after rein's own staging; `None` until it staged.
    staged: Option<KeptIndex>,
    /// Another git wrote the index between two of rein's `add` runs, so what
    /// is staged now is not only rein's to undo.
    shared: bool,
}

/// What became of an [`IndexBackup::restore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Restore {
    /// The index stages what it did before rein staged anything.
    Restored,
    /// Unambiguous paths were restored, keeping other staging intact.
    Partial,
    /// Something else staged or unstaged files since, so the index is left
    /// as it is.
    Changed,
    /// Another git holds `index.lock`; the index is left as it is.
    Locked,
    /// No `add` of rein's finished, yet the index changed: one that failed
    /// staged some files first (`add.ignoreErrors`), or another git did.
    Unsure,
    /// The old index could not be read or put back.
    Failed,
}

impl IndexBackup {
    /// Remembers `dir`'s index. `None` when it cannot be named, or its folder
    /// takes neither a link nor a copy. An absent index needs no backup.
    pub(crate) fn take(dir: &Path, limit: Duration) -> Option<Self> {
        let index = index_path(dir, limit)?;
        let before = if index.try_exists().ok()? {
            Some(KeptIndex::of(&index)?)
        } else {
            None
        };
        Some(Self {
            index,
            before,
            expected: Prediction::HookFree,
            pending: Prediction::HookFree,
            staged: None,
            shared: false,
        })
    }

    /// Called right before each `add`, a rerun after a held lock included:
    /// another git may have staged files since the index was kept, which are
    /// not rein's to undo.
    pub(crate) fn before_add(&mut self) {
        let current = |kept: &KeptIndex| kept.matches(&self.index);
        match &self.staged {
            None if self.before.as_ref().is_some_and(current) => {}
            None => {
                self.before = KeptIndex::of(&self.index);
                self.shared = self.shared
                    || (self.before.is_none() && !matches!(self.index.try_exists(), Ok(false)));
            }
            Some(staged) => self.shared = self.shared || !current(staged),
        }
    }

    /// Only a hook that can stage or reject justifies hashing the
    /// worktree twice. Resolve hooks through Git, including core.hooksPath
    /// relative to the worktree root, and allow configured hooks too.
    fn needs_preview(dir: &Path, limit: Duration) -> bool {
        let start = Instant::now();
        let mut settings = command(dir);
        settings.args(["config", "--get-regexp", r"^hook\..*\.command$"]);
        if !matches!(run_raw_command(&mut settings,limit), Ok((status,_,_)) if status.code()==Some(1))
        {
            return true;
        }
        let Some(root) = super::toplevel_within(dir, limit.saturating_sub(start.elapsed())) else {
            return true;
        };
        let mut lookup = command(&root);
        lookup.args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "hooks/pre-commit",
        ]);
        let Ok((status, out, _)) =
            run_raw_command(&mut lookup, limit.saturating_sub(start.elapsed()))
        else {
            return true;
        };
        let Ok(hooks) = path_output(out) else {
            return true;
        };
        let Some(hooks) = hooks.parent() else {
            return true;
        };
        !status.success()
            || !hooks.is_absolute()
            || [
                "post-index-change",
                "pre-commit",
                "prepare-commit-msg",
                "commit-msg",
            ]
            .iter()
            .any(|name| match std::fs::metadata(hooks.join(name)) {
                Ok(meta) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        meta.permissions().mode() & 0o111 != 0
                    }
                    #[cfg(not(unix))]
                    {
                        meta.is_file()
                    }
                }
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            })
    }

    pub(crate) fn prepare_add(
        &mut self,
        dir: &Path,
        args: &[&str],
        input: Option<&[u8]>,
        limit: Duration,
    ) {
        let start = Instant::now();
        self.before_add();
        // Once any batch required a preview, keep using its independent
        // result even if the hook removes itself.
        if matches!(self.expected, Prediction::Preview(_)) || Self::needs_preview(dir, limit) {
            self.preview_add(dir, args, input, limit.saturating_sub(start.elapsed()));
        } else {
            self.pending = Prediction::HookFree;
        }
    }

    /// Immediately before the real add, also on a lock retry. An index
    /// installed during the preview may contain a new selection of hunks.
    pub(crate) fn unchanged(&self) -> bool {
        !self.shared
            && match self.staged.as_ref().or(self.before.as_ref()) {
                Some(baseline) => baseline.matches(&self.index),
                None => matches!(self.index.try_exists(), Ok(false)),
            }
    }

    /// A post-index-change hook can stage work of its own before add
    /// returns. Predict each batch from the previous hook-free batch.
    /// A filter can be expensive or have side effects. Make it required
    /// and unavailable in the preview: if Git would use one, leave all
    /// staging alone on failure. Only the real add runs the filter.
    pub(crate) fn preview_add(
        &mut self,
        dir: &Path,
        args: &[&str],
        input: Option<&[u8]>,
        limit: Duration,
    ) {
        self.pending = Prediction::Preview(self.predict_add(dir, args, input, limit));
    }

    fn predict_add(
        &self,
        dir: &Path,
        args: &[&str],
        input: Option<&[u8]>,
        limit: Duration,
    ) -> Option<KeptIndex> {
        let copy = match &self.staged {
            Some(staged) => match &self.expected {
                Prediction::HookFree => KeptIndex::of(&staged.0)?,
                Prediction::Preview(copy) => KeptIndex::of(&copy.as_ref()?.0)?,
            },
            None => match &self.before {
                Some(old) => KeptIndex::of(&old.0)?,
                None if self.index.try_exists().ok()? => return None,
                None => {
                    let copy = KeptIndex(private_path(&self.index));
                    if copy.0.try_exists().ok()? {
                        return None;
                    }
                    copy
                }
            },
        };
        let started = Instant::now();
        let mut settings = command(dir);
        settings.args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^(filter\..*\.(clean|process)|hook\..*\.command)$",
        ]);
        let (status, names, _) = run_raw_command(&mut settings, limit).ok()?;
        if !status.success() && status.code() != Some(1) {
            return None;
        }
        let mut add = command(dir);
        add.env("GIT_INDEX_FILE", &copy.0).args(REFRESH_CONFIG);
        for name in std::str::from_utf8(&names).ok()?.split_terminator('\0') {
            let (key, _) = name.rsplit_once('.')?;
            if key.contains('=') {
                return None;
            }
            if key.starts_with("filter.") {
                for setting in ["process=", "clean=", "required=true"] {
                    add.arg("-c").arg(format!("{key}.{setting}"));
                }
            } else if key.starts_with("hook.") {
                add.arg("-c").arg(format!("{key}.enabled=false"));
            } else {
                return None;
            }
        }
        add.args(args);
        let result =
            run_raw_command_with_input(&mut add, input, limit.saturating_sub(started.elapsed()));
        let _ = std::fs::remove_file(with_suffix(&copy.0, ".lock"));
        result.ok()?.0.success().then_some(copy)
    }

    /// Called right after each `add` that succeeded.
    pub(crate) fn staged(&mut self) {
        self.expected = std::mem::take(&mut self.pending);
        self.staged = KeptIndex::of(&self.index);
        self.shared = self.shared || self.staged.is_none();
    }

    pub(crate) fn added(&self) -> bool {
        self.staged.is_some() || self.shared
    }

    /// Whether the index still stages what it did before rein's first `add`.
    pub(crate) fn untouched(&self, dir: &Path, limit: Duration) -> bool {
        let Some(before) = &self.before else {
            return !self.index.exists();
        };
        before.matches(&self.index) || same_entries(dir, &before.0, &self.index, limit)
    }

    /// Whether files rein staged are still staged against today's `HEAD`,
    /// whatever branch or commit that is by now. `None` when that cannot be
    /// told.
    pub(crate) fn still_staged(&self, dir: &Path, limit: Duration) -> Option<bool> {
        let started = Instant::now();
        let left = || limit.saturating_sub(started.elapsed());
        let Some(staged) = &self.staged else {
            return self.untouched(dir, left()).then_some(false);
        };
        let before = match &self.before {
            Some(before) => entries(dir, &before.0, left())?,
            None => Vec::new(),
        };
        let after = entries(dir, &staged.0, left())?;
        let split = |listing: &[u8]| -> HashSet<Vec<u8>> {
            listing
                .split(|byte| *byte == 0)
                .map(<[u8]>::to_vec)
                .collect()
        };
        // `<tag> <mode> <blob> <stage>\t<path>`: what differs is rein's.
        let ours: HashSet<Vec<u8>> = split(&before)
            .symmetric_difference(&split(&after))
            .filter_map(|entry| {
                let tab = entry.iter().position(|byte| *byte == b'\t')?;
                Some(entry[tab + 1..].to_vec())
            })
            .collect();
        let mut diff = command(dir);
        diff.args([
            "diff-index",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            "HEAD",
        ]);
        let (status, stdout, _) = run_raw_command(&mut diff, left()).ok()?;
        if !status.success() {
            return None;
        }
        let found = stdout
            .split(|byte| *byte == 0)
            .any(|path| ours.contains(path));
        // With another git's `add` in between, whose files they are is open.
        (!found || !self.shared).then_some(found)
    }

    pub(crate) fn recovery(&self, root: &Path, base: Option<&str>) -> Option<String> {
        let before = self.before.as_ref()?;
        Some(
            match crate::worktrees::staging::save(root, &self.index, &before.0) {
                Ok(path) => {
                    let path = path.to_string_lossy().replace('\'', "'\\''");
                    let inspect = match base {
                        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) => {
                            format!("diff --cached {id} --")
                        }
                        _ => "ls-files --stage".to_owned(),
                    };
                    format!(
                        "To inspect the original staging from this checkout, run in Git Bash or a POSIX shell: GIT_INDEX_FILE='{path}' git {inspect}"
                    )
                }
                Err(error) => format!("Could not save the original index for inspection: {error}"),
            },
        )
    }

    /// Prepare rollback on a private index, then revalidate both the checkout
    /// and the current index while holding Git's index lock.
    pub(crate) fn restore(
        &self,
        dir: &Path,
        limit: Duration,
        unchanged: impl FnOnce() -> bool,
    ) -> Restore {
        let started = Instant::now();
        let left = || limit.saturating_sub(started.elapsed());
        if self.shared {
            return Restore::Changed;
        }
        let Some(staged) = &self.staged else {
            return if self.untouched(dir, left()) {
                Restore::Restored
            } else {
                Restore::Unsure
            };
        };
        let Ok(now) = Stamp::of(&self.index) else {
            return Restore::Changed;
        };
        if let Some(before) = &self.before {
            if before.matches(&self.index) {
                // The staging changed nothing.
                return Restore::Restored;
            }
            // With a split index the old version names a shared file git may
            // have expired; an index git cannot read is never installed.
            if entries(dir, &before.0, left()).is_none() {
                return Restore::Failed;
            }
        }
        // A commit rewrites the index when it refreshes it, so what it stages
        // is compared, not the file.
        let Some(observed) = entries(dir, &staged.0, left()) else {
            return Restore::Failed;
        };
        let preview = match &self.expected {
            Prediction::HookFree => None,
            Prediction::Preview(None) => return Restore::Changed,
            Prediction::Preview(Some(copy)) => {
                let Some(listing) = entries(dir, &copy.0, left()) else {
                    return Restore::Failed;
                };
                Some((copy, listing))
            }
        };
        let expected = preview.as_ref().map_or(&observed, |(_, listing)| listing);
        let Some(current) = entries(dir, &self.index, left()) else {
            return Restore::Failed;
        };
        let Some(visible_now) = visible(dir, &self.index, left()) else {
            return Restore::Failed;
        };
        let partial = if *expected == observed && observed == current {
            if preview.as_ref().is_some_and(|(copy, _)| {
                visible(dir, &copy.0, left()).as_ref() != Some(&visible_now)
            }) || visible(dir, &staged.0, left()).as_ref() != Some(&visible_now)
            {
                return Restore::Changed;
            }
            None
        } else {
            let Some(candidate) = self.before.as_ref().and_then(|before| {
                restore_paths(
                    dir,
                    &self.index,
                    before,
                    expected,
                    &observed,
                    &current,
                    left,
                )
            }) else {
                return Restore::Changed;
            };
            Some(candidate)
        };
        let replacement = partial.as_ref().or(self.before.as_ref());
        let lock = with_suffix(&self.index, ".lock");
        let mut retry = LockRetry::new(left());
        loop {
            let taken = match replacement {
                Some(before) => place(&before.0, &lock),
                None => std::fs::File::options()
                    .write(true)
                    .create_new(true)
                    .open(&lock)
                    .map(drop),
            };
            match taken {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !retry.again(true) {
                        return Restore::Locked;
                    }
                }
                Err(_) => return Restore::Failed,
            }
        }
        // Under the lock no other git replaces the index; it must still be
        // the version compared above.
        if Stamp::of(&self.index).ok() != Some(now)
            || index_path(dir, left()).as_deref() != Some(self.index.as_path())
            || entries(dir, &self.index, left()).as_ref() != Some(&current)
            || visible(dir, &self.index, left()).as_ref() != Some(&visible_now)
            || !unchanged()
        {
            let _ = std::fs::remove_file(&lock);
            return Restore::Changed;
        }
        let restored = if replacement.is_some() {
            std::fs::rename(&lock, &self.index)
        } else {
            std::fs::remove_file(&self.index).and_then(|()| std::fs::remove_file(&lock))
        };
        if restored.is_err() {
            let _ = std::fs::remove_file(&lock);
            return Restore::Failed;
        }
        if partial.is_some() {
            Restore::Partial
        } else {
            Restore::Restored
        }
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
/// `diff-index <commit>`, with `--raw -z --relative`, run in `dir` through
/// `index`) whose content really changed, as porcelain `git diff` decides it.
///
/// After a refresh, a file that is still listed with its content unknown
/// changed size. Without a conversion that is an edit, but with one (an LF
/// file rewritten with CRLF line endings under `text=auto`) the content may
/// be the same. Porcelain `git diff` re-reads such files and drops them, so
/// this asks `git hash-object` for the content id of each file git converts
/// (`git check-attr`, or `core.autocrlf`) in one call, and drops the ones
/// that match. Without a refresh every stat-dirty file is listed, so every
/// listed file is hashed, and each symbolic link's target is compared with
/// its blob. A file too large to read here ([`MAX_HASH_FILE_BYTES`]), a path
/// `hash-object` cannot take literally, or anything git cannot say keeps its
/// record.
pub(crate) fn content_changes(dir: &Path, index: &ReadIndex, raw: &[u8]) -> Vec<RawRecord> {
    let mut records = parse_raw(raw);
    let unknown = |oid: &[u8]| oid.iter().all(|byte| *byte == b'0');
    let listed = |mode: fn(&[u8]) -> bool| -> Vec<usize> {
        records
            .iter()
            .enumerate()
            .filter(|(_, record)| {
                record.status == b'M'
                    && record.src_mode == record.dst_mode
                    && mode(&record.src_mode)
                    && !unknown(&record.src_oid)
                    && unknown(&record.dst_oid)
            })
            .map(|(at, _)| at)
            .collect()
    };
    let files = listed(|mode: &[u8]| mode == b"100644" || mode == b"100755");
    let links = if index.refreshed {
        // A refresh re-reads a link whose stat data changed.
        Vec::new()
    } else {
        listed(|mode: &[u8]| mode == b"120000")
    };
    let mut same = same_files(dir, index, &records, files);
    same.extend(same_links(dir, index, &records, &links));
    if same.is_empty() {
        return records;
    }
    let mut at = 0;
    records.retain(|_| {
        let keep = !same.contains(&at);
        at += 1;
        keep
    });
    records
}

/// `path`, relative to `dir`, as a path on disk.
fn worktree_path(dir: &Path, path: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    let relative = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(path);
    #[cfg(not(unix))]
    let relative = std::str::from_utf8(path).ok()?;
    Some(dir.join(relative))
}

/// Which of `candidates` (regular files) hold the content their record's
/// source blob holds.
fn same_files(
    dir: &Path,
    index: &ReadIndex,
    records: &[RawRecord],
    mut candidates: Vec<usize>,
) -> HashSet<usize> {
    if candidates.is_empty() {
        return HashSet::new();
    }
    if index.refreshed && !index.policy.autocrlf {
        if let Some(converted) = converted(dir, records, &candidates, index.remaining()) {
            candidates.retain(|at| converted.contains(at));
        }
    }
    let mut total = 0_u64;
    candidates.retain(|&at| {
        let Some(size) = worktree_path(dir, &records[at].path)
            .and_then(|path| std::fs::symlink_metadata(path).ok())
            .filter(std::fs::Metadata::is_file)
            .map(|meta| meta.len())
        else {
            return false;
        };
        if size > MAX_HASH_FILE_BYTES || total + size > MAX_HASH_TOTAL_BYTES {
            return false;
        }
        total += size;
        true
    });
    if candidates.is_empty() {
        return HashSet::new();
    }
    // `hash-object --stdin-paths` reads each line as a path from the top of
    // the work tree, whatever the working directory, C-unquotes a line that
    // starts with `"` and drops a CR before the newline.
    let Some(prefix) = show_prefix(dir, index.remaining()) else {
        return HashSet::new();
    };
    let mut input = Vec::new();
    let mut sent = Vec::new();
    for at in candidates {
        let mut path = prefix.clone();
        path.extend_from_slice(&records[at].path);
        if path.first() == Some(&b'"') || path.last() == Some(&b'\r') || path.contains(&b'\n') {
            continue;
        }
        input.extend_from_slice(&path);
        input.push(b'\n');
        sent.push(at);
    }
    if sent.is_empty() {
        return HashSet::new();
    }
    let mut hash = command(dir);
    hash.args(["hash-object", "--stdin-paths"]);
    let Ok((status, stdout, _)) =
        run_raw_command_with_input(&mut hash, Some(&input), index.remaining())
    else {
        return HashSet::new();
    };
    let ids: Vec<&[u8]> = stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .collect();
    if !status.success() || ids.len() != sent.len() {
        return HashSet::new();
    }
    sent.into_iter()
        .zip(ids)
        .filter(|(at, id)| records[*at].src_oid.as_slice() == *id)
        .map(|(at, _)| at)
        .collect()
}

/// The working directory's path from the top of the work tree (`sub/`, or
/// empty at the top).
fn show_prefix(dir: &Path, limit: Duration) -> Option<Vec<u8>> {
    let mut prefix = command(dir);
    prefix.args(["rev-parse", "--show-prefix"]);
    let (status, mut stdout, _) = run_raw_command(&mut prefix, limit).ok()?;
    if !status.success() {
        return None;
    }
    if stdout.last() == Some(&b'\n') {
        stdout.pop();
    }
    Some(stdout)
}

/// The attributes under which git converts a file's content when it reads
/// it: line endings, a clean filter, `$Id$` expansion or an encoding.
const CONVERSION_ATTRIBUTES: [&str; 6] = [
    "text",
    "eol",
    "crlf",
    "filter",
    "ident",
    "working-tree-encoding",
];

/// Which of `candidates` git converts, from one `git check-attr` call (paths
/// relative to `dir`, as `check-attr` takes them). `None` when git cannot
/// say.
fn converted(
    dir: &Path,
    records: &[RawRecord],
    candidates: &[usize],
    limit: Duration,
) -> Option<HashSet<usize>> {
    let mut input = Vec::new();
    for &at in candidates {
        input.extend_from_slice(&records[at].path);
        input.push(0);
    }
    let mut check = command(dir);
    check
        .args(["check-attr", "--stdin", "-z"])
        .args(CONVERSION_ATTRIBUTES);
    let (status, stdout, _) = run_raw_command_with_input(&mut check, Some(&input), limit).ok()?;
    if !status.success() {
        return None;
    }
    // `<path>\0<attribute>\0<value>\0`, attribute by attribute, path by path.
    let fields: Vec<&[u8]> = stdout.split(|byte| *byte == 0).collect();
    let width = CONVERSION_ATTRIBUTES.len();
    if fields.len() < candidates.len() * width * 3 {
        return None;
    }
    let mut converted = HashSet::new();
    for (n, &at) in candidates.iter().enumerate() {
        for triple in fields[n * width * 3..(n + 1) * width * 3].chunks(3) {
            if triple[0] != records[at].path.as_slice() {
                return None;
            }
            if triple[2] != b"unspecified" && triple[2] != b"unset" {
                converted.insert(at);
            }
        }
    }
    Some(converted)
}

/// Which of `candidates` (symbolic links) still point where their record's
/// source blob says, from one `git cat-file --batch` call for the blobs.
#[cfg(unix)]
fn same_links(
    dir: &Path,
    index: &ReadIndex,
    records: &[RawRecord],
    candidates: &[usize],
) -> HashSet<usize> {
    use std::os::unix::ffi::OsStrExt;
    let targets: Vec<(usize, Vec<u8>)> = candidates
        .iter()
        .filter_map(|&at| {
            let target = std::fs::read_link(worktree_path(dir, &records[at].path)?).ok()?;
            Some((at, target.as_os_str().as_bytes().to_vec()))
        })
        .take(MAX_LINKS)
        .collect();
    if targets.is_empty() {
        return HashSet::new();
    }
    let mut input = Vec::new();
    for (at, _) in &targets {
        input.extend_from_slice(&records[*at].src_oid);
        input.push(b'\n');
    }
    let mut batch = command(dir);
    batch.args(["cat-file", "--batch"]);
    let Ok((status, stdout, _)) =
        run_raw_command_with_input(&mut batch, Some(&input), index.remaining())
    else {
        return HashSet::new();
    };
    if !status.success() {
        return HashSet::new();
    }
    let mut same = HashSet::new();
    let mut rest = stdout.as_slice();
    for (at, target) in targets {
        // `<oid> blob <size>\n<content>\n`, or `<oid> missing\n`.
        let Some(end) = rest.iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        let mut words = header.split(' ').skip(1);
        let size = match (words.next(), words.next()) {
            (Some("blob"), Some(size)) => size.parse::<usize>().ok(),
            (Some("missing"), None) => continue,
            _ => None,
        };
        let Some(size) = size else {
            break;
        };
        if rest.len() < size + 1 {
            break;
        }
        if rest[..size] == target[..] {
            same.insert(at);
        }
        rest = &rest[size + 1..];
    }
    same
}

/// Windows links are kept as changes: their targets are not compared here.
#[cfg(not(unix))]
fn same_links(
    _dir: &Path,
    _index: &ReadIndex,
    _records: &[RawRecord],
    _candidates: &[usize],
) -> HashSet<usize> {
    HashSet::new()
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
    fn absent_and_copied_indexes_can_be_used_for_staging() {
        let empty = tempfile::tempdir().unwrap();
        run(empty.path(), ["init", "-q"]).unwrap();
        let limit = Duration::from_secs(10);
        let mut first = IndexBackup::take(empty.path(), limit).unwrap();
        assert!(first.before.is_none());
        first.before_add();
        assert!(first.unchanged());
        let repo = touched_repo();
        inject(Some(Fault::NoHardLinks));
        let mut backup = IndexBackup::take(repo.path(), limit).unwrap();
        backup.before_add();
        inject(None);
        assert!(backup.unchanged());
        run(repo.path(), ["add", "b.txt"]).unwrap();
        assert!(!backup.unchanged());
    }

    #[test]
    fn reduced_stat_checks_cannot_hide_a_same_size_replacement() {
        for (key, value) in [("core.checkStat", "minimal"), ("core.trustctime", "false")] {
            let dir = touched_repo();
            let repo = dir.path();
            let read = || {
                let index = private_index(repo, Duration::from_secs(10)).unwrap();
                unstaged(repo, Some(index.path()))
            };
            assert_eq!(read(), "b.txt");
            run(repo, ["config", key, value]).unwrap();
            std::fs::write(repo.join("a.txt"), "two\n").unwrap();
            touch(&repo.join("a.txt"));
            assert_eq!(read(), "a.txt\nb.txt");
        }
    }

    #[cfg(unix)]
    #[test]
    fn passive_refresh_reuses_filter_results_until_files_or_staging_change() {
        let dir = touched_repo();
        let repo = dir.path();
        let index = index_of(repo);
        std::fs::write(repo.join(".gitattributes"), "a.txt filter=count\n").unwrap();
        run(
            repo,
            [
                "config",
                "filter.count.clean",
                "echo hit >> .git/count; cat",
            ],
        )
        .unwrap();
        let before = std::fs::read(&index).unwrap();
        let read = || {
            let copy = private_index(repo, Duration::from_secs(10)).unwrap();
            unstaged(repo, Some(copy.path()))
        };
        assert_eq!(read(), "b.txt");
        let hits = std::fs::read(repo.join(".git/count")).unwrap();
        assert_eq!(read(), "b.txt");
        assert_eq!(std::fs::read(repo.join(".git/count")).unwrap(), hits);
        assert_eq!(std::fs::read(&index).unwrap(), before);
        std::fs::write(repo.join("a.txt"), "a new edit\n").unwrap();
        assert_eq!(read(), "a.txt\nb.txt");
        run(repo, ["add", "a.txt"]).unwrap();
        assert_eq!(read(), "b.txt");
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

        save_refresh(repo, &index, linked, &private, Duration::from_secs(10));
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
        let changed: Vec<_> = content_changes(repo, &read, &raw)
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

    /// The unstaged paths a status read finds through a fresh private index
    /// from `workspace`, and whether its refresh finished.
    #[cfg(unix)]
    fn unstaged_through(workspace: &Path) -> (Vec<String>, bool) {
        let read = refreshed_index(workspace, Duration::from_secs(20)).expect("private index");
        let mut args = vec!["diff-files", "--relative", "--raw", "-z"];
        args.extend(read.rename_args());
        args.push("--ignore-submodules=dirty");
        let raw = run_bytes_with_index(workspace, read.path(), &args, read.remaining())
            .expect("diff-files");
        let mut paths: Vec<String> = content_changes(workspace, &read, &raw)
            .into_iter()
            .map(|record| String::from_utf8(record.path).expect("utf8"))
            .collect();
        paths.sort();
        (paths, read.refreshed)
    }

    /// Gives `path` the mtime `secs` after the epoch, content unchanged.
    fn touch_at(path: &Path, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .expect("set mtime");
    }

    /// Whether a private copy or its lock is left beside `index`.
    fn private_files_left(index: &Path) -> Vec<String> {
        std::fs::read_dir(index.parent().expect("git dir"))
            .expect("list")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("rein-read"))
            .collect()
    }

    #[cfg(unix)]
    fn write_hook(repo: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let hook = repo.join(".git/hooks").join(name);
        std::fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks dir");
        std::fs::write(&hook, body).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// `update-index` runs `post-index-change` after it writes. No refresh a
    /// read or a new checkout makes may run a repository hook.
    #[cfg(unix)]
    #[test]
    fn a_refresh_runs_no_repository_hook() {
        let dir = touched_repo();
        let repo = dir.path();
        let marker = repo.join("hook-ran");
        write_hook(
            repo,
            "post-index-change",
            &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );

        let (paths, refreshed) = unstaged_through(repo);
        assert!(refreshed);
        assert_eq!(paths, ["b.txt"]);
        touch_at(&repo.join("a.txt"), 1_100_000_000);
        refresh_new_checkout(repo, Duration::from_secs(10));
        assert!(!marker.exists(), "a refresh ran the repository's hook");

        // The hook is live: the person's own refresh runs it.
        touch_at(&repo.join("a.txt"), 1_200_000_000);
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["update-index", "-q", "--refresh"])
            .output()
            .expect("git");
        assert!(output.status.success() || output.status.code() == Some(1));
        assert!(
            marker.exists(),
            "the hook never runs; the test proves nothing"
        );
    }

    /// A hook that stages a file during the refresh would stage it in the
    /// private copy, and the swap would install it: the work-tree version
    /// replaced what the person staged. Hooks never run, and a swap never
    /// changes what is staged.
    #[cfg(unix)]
    #[test]
    fn a_hook_that_stages_a_file_cannot_change_what_is_staged() {
        let dir = touched_repo();
        let repo = dir.path();
        // `edit` staged and `next` in the work tree: the same length, so a
        // re-stage keeps the index's size.
        std::fs::write(repo.join("f.txt"), "edit\n").expect("write");
        run(repo, ["add", "f.txt"]).expect("add");
        std::fs::write(repo.join("f.txt"), "next\n").expect("write");
        touch_at(&repo.join("f.txt"), 1_100_000_000);
        let staged = run(repo, ["ls-files", "--stage", "f.txt"]).expect("ls-files");
        write_hook(repo, "post-index-change", "#!/bin/sh\ngit add f.txt\n");

        let (paths, _) = unstaged_through(repo);

        assert_eq!(paths, ["b.txt", "f.txt"]);
        assert_eq!(
            run(repo, ["ls-files", "--stage", "f.txt"]).expect("ls-files"),
            staged,
            "the read changed what is staged"
        );
    }

    /// The swap guard compares what both versions stage, not only their
    /// size: a copy that stages another blob in the same space is never
    /// swapped in.
    #[test]
    fn a_copy_that_stages_something_else_is_never_swapped_in() {
        let dir = touched_repo();
        let repo = dir.path();
        // Staging a new file first invalidates the cache tree, so staging
        // b.txt in the copy changes a blob and nothing else in the file.
        std::fs::write(repo.join("c.txt"), "c\n").expect("write");
        run(repo, ["add", "c.txt"]).expect("add");
        let index = index_of(repo);
        let private = private_path(&index);
        std::fs::hard_link(&index, &private).expect("link");
        let linked = Stamp::of(&private).expect("stamp");
        let mut stage = command(repo);
        stage
            .env("GIT_INDEX_FILE", &private)
            .args(REFRESH_CONFIG)
            .args(["add", "b.txt"]);
        let (status, _, stderr) =
            run_raw_command(&mut stage, Duration::from_secs(10)).expect("add");
        assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
        assert_eq!(
            Stamp::of(&private).expect("stamp").size,
            linked.size,
            "the copy changed size; the test would pass on the size check alone"
        );
        let before = std::fs::read(&index).expect("read");

        save_refresh(repo, &index, linked, &private, Duration::from_secs(10));
        let _ = std::fs::remove_file(&private);

        assert_eq!(std::fs::read(&index).expect("read"), before);
        assert!(!with_suffix(&index, ".lock").exists());
    }

    /// Without hard links the read copies the index. The copy keeps the
    /// index's mtime, so git still re-reads an entry stamped in the index's
    /// second: with `core.checkStat=minimal` an equal-length edit in that
    /// second is otherwise invisible.
    #[test]
    fn a_copied_index_keeps_its_mtime_so_an_edit_in_its_second_is_seen() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        run(repo, ["config", "core.checkStat", "minimal"]).expect("config");
        let file = repo.join("f.txt");
        let second = 1_500_000_000;
        std::fs::write(&file, "aaaa\n").expect("write");
        touch_at(&file, second);
        run(repo, ["add", "f.txt"]).expect("add");
        // Overwritten with the same length in the second the index was
        // written.
        std::fs::write(&file, "bbbb\n").expect("write");
        touch_at(&file, second);
        let index = index_of(repo);
        touch_at(&index, second);
        let before = std::fs::read(&index).expect("read");

        inject(Some(Fault::NoHardLinks));
        let read = refreshed_index(repo, Duration::from_secs(20));
        inject(None);
        let read = read.expect("a copy");
        assert_eq!(unstaged(repo, Some(read.path())), "f.txt");
        drop(read);

        assert_eq!(std::fs::read(&index).expect("read"), before);
        assert!(private_files_left(&index).is_empty());
    }

    /// A refresh that runs out of time, or dies (another process holds the
    /// copy's lock: exit 128), still leaves a valid copy. The read goes
    /// through it unrefreshed, never through porcelain against the real
    /// index, and drops the files and links whose content did not change.
    #[cfg(unix)]
    #[test]
    fn a_refresh_that_times_out_or_dies_still_reads_through_the_copy() {
        for fault in [Fault::Timeout, Fault::LockedCopy] {
            let dir = touched_repo();
            let repo = dir.path();
            std::os::unix::fs::symlink("a.txt", repo.join("link")).expect("symlink");
            run(repo, ["add", "link"]).expect("add");
            run(repo, ["commit", "-qm", "link"]).expect("commit");
            // Recreated: new stat data, same target.
            std::fs::remove_file(repo.join("link")).expect("remove");
            std::os::unix::fs::symlink("a.txt", repo.join("link")).expect("symlink");
            touch_at(&repo.join("a.txt"), 1_100_000_000);
            hold_swaps(repo);
            let index = index_of(repo);
            let before = std::fs::read(&index).expect("read");

            inject(Some(fault));
            let (paths, refreshed) = unstaged_through(repo);
            inject(None);

            assert!(!refreshed, "{fault:?}: the failed refresh counted");
            assert_eq!(paths, ["b.txt"], "{fault:?}");
            assert_eq!(std::fs::read(&index).expect("read"), before, "{fault:?}");
            assert!(private_files_left(&index).is_empty(), "{fault:?}");
        }
    }

    /// `hash-object --stdin-paths` reads paths from the top of the work tree
    /// and C-unquotes a leading `"`. A subfolder read hashes its own file,
    /// not a same-named twin at the top; a name starting with `"` is never
    /// read as another file and never aborts the call for the rest.
    #[cfg(unix)]
    #[test]
    fn hash_object_reads_the_listed_file_and_never_a_twin() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        std::fs::create_dir(repo.join("sub")).expect("sub");
        std::fs::write(repo.join(".gitattributes"), "* text=auto\n").expect("write");
        for name in ["file", "sub/file", "\"file\""] {
            std::fs::write(repo.join(name), "same\n").expect("write");
        }
        std::fs::write(repo.join("\"q"), "q\n").expect("write");
        std::fs::write(repo.join("crlf.txt"), "one\ntwo\n").expect("write");
        run(repo, ["add", "."]).expect("add");
        std::fs::write(repo.join("sub/file"), "same, but longer\n").expect("write");
        std::fs::write(repo.join("\"file\""), "same plus\n").expect("write");
        // Line-ending flips: the same content once converted.
        std::fs::write(repo.join("\"q"), "q\r\n").expect("write");
        std::fs::write(repo.join("crlf.txt"), "one\r\ntwo\r\n").expect("write");
        hold_swaps(repo);

        assert_eq!(unstaged_through(&repo.join("sub")).0, ["file"]);
        // `"q` cannot be passed literally, so it keeps its record; the
        // CRLF-only change to `crlf.txt` is still dropped.
        assert_eq!(unstaged_through(repo).0, ["\"file\"", "\"q", "sub/file"]);
    }

    /// After a refresh only a file git converts can be listed with its
    /// content unchanged, so only those are read.
    #[test]
    fn only_files_git_converts_are_hashed() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        std::fs::write(
            repo.join(".gitattributes"),
            "*.txt text=auto\n*.bin -text\n*.lfs filter=lfs\n",
        )
        .expect("write");
        let zero = "0".repeat(40);
        let oid = "1".repeat(40);
        let raw: String = ["a.txt", "b.bin", "c.dat", "d.lfs"]
            .iter()
            .map(|path| format!(":100644 100644 {oid} {zero} M\0{path}\0"))
            .collect();
        let records = parse_raw(raw.as_bytes());
        let converted =
            converted(repo, &records, &[0, 1, 2, 3], Duration::from_secs(10)).expect("attrs");
        let mut converted: Vec<usize> = converted.into_iter().collect();
        converted.sort_unstable();
        assert_eq!(converted, [0, 3]);
    }

    #[test]
    fn diff_config_is_read_as_porcelain_reads_it() {
        let parse = |text: &str| {
            let policy = DiffPolicy::parse(text);
            (policy.renames, policy.autocrlf)
        };
        assert_eq!(parse(""), (Renames::On, false));
        assert_eq!(parse("diff.renames false\n").0, Renames::Off);
        assert_eq!(parse("diff.renames 0\n").0, Renames::Off);
        assert_eq!(parse("diff.renames copies\n").0, Renames::Copies);
        assert_eq!(parse("diff.renames\n").0, Renames::On);
        assert_eq!(
            parse("diff.renames false\ndiff.renames yes\n").0,
            Renames::On
        );
        assert!(parse("core.autocrlf input\n").1);
        assert!(parse("core.autocrlf true\n").1);
        assert!(!parse("core.autocrlf false\n").1);
    }
}
