//! Removing a checkout by moving it aside first (ADR-208).
//!
//! `git worktree remove` deletes in place: it stops at the first entry it
//! cannot delete (a locked file on Windows, a read-only folder, a dev server
//! still writing) and then deletes the registration anyway, leaving a
//! half-deleted folder whose tracked files look like edits and whose ignored
//! files (`.env.local`) are already gone (t3code #53508, #44406).
//!
//! A clear instead renames the whole checkout into `<root>/.rein-trash/<id>`,
//! where `<root>` is the worktree location or the daemon's data directory
//! holding it. The rename is atomic on one filesystem and fails up front when
//! the folder is in use, so either nothing moved or everything did.
//!
//! Nothing is moved, kept or deleted on a guess:
//!
//! - Before the rename the checkout must prove it is the registration's own
//!   ([`prove`]): a plain `.git` file naming exactly the admin dir the
//!   registration snapshot found, whose `gitdir` names that file back. A
//!   folder that replaced the checkout (another repository on the same
//!   branch, a symlink, a junction) is refused.
//! - A record (`<id>.json`, owner-only, written atomically) says where the
//!   checkout came from, its admin dir, the exact link bytes, and how far
//!   the removal got, before anything moves. The registration is locked
//!   (`rein: clearing`) for the whole window, so neither `git worktree prune`
//!   nor another clear drops it meanwhile.
//! - The startup sweep acts only on recorded entries in a private trash
//!   folder that is not a link: it deletes only what its record says lost its
//!   registration, puts back only what still matches its record, and keeps
//!   anything else (an offline drive, an admin name reused by a later
//!   checkout, a folder taken back).
//! - A checkout something wrote to after the last check is kept in the
//!   trash, not deleted: a file modified since, or any folder's entries (the
//!   checkout's own folder included) differing from when the check began, so
//!   a file renamed in with its old modification time counts too.
//! - A checked checkout's grace period ends at a deadline in its record, so
//!   a restart inside it waits for the same moment instead of deleting early.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::git;

/// The folder, inside a worktree location or the data directory, that holds
/// checkouts on their way out. Watchers and the file search skip it.
pub(crate) const TRASH_DIR: &str = ".rein-trash";

/// The lock reason a clear puts on a registration while its checkout is in
/// the trash. Only a lock with exactly this reason is ever removed by rein.
pub(crate) const LOCK_REASON: &str = "rein: clearing";

/// How long a checkout that passed the clean check waits in the trash before
/// it is deleted. A write that reached it meanwhile (a shell whose working
/// directory was inside) keeps it there instead (ADR-208).
const DELETE_GRACE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(5 * 60)
};

/// How often a delete waiting for its deadline looks at the clock again, so
/// a clock set forward (or a test's) is noticed.
const WAIT_STEP: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(1)
};

/// The record format this daemon writes.
const RECORD_VERSION: u32 = 1;

/// The trash folder for a checkout at `path`: `<root>/.rein-trash` for the
/// deepest of `roots` that holds `path` (strictly), or `None` when none does.
/// A checkout outside rein's folders (a person's own worktree) is never
/// given a trash folder beside it.
pub(crate) fn trash_dir_for(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let normal = git::norm(path);
    roots
        .iter()
        .filter(|root| {
            let root = git::norm(root);
            normal != root && normal.starts_with(&root)
        })
        .max_by_key(|root| git::norm(root).components().count())
        .map(|root| root.join(TRASH_DIR))
}

/// What proves a checkout folder is its registration's own, read before it
/// moves and compared again after.
#[derive(Debug, Clone)]
pub(crate) struct Identity {
    /// The registration's admin dir, as the snapshot found it.
    pub(crate) admin: PathBuf,
    /// The checkout's `.git` file, byte for byte.
    gitfile: Vec<u8>,
    /// The admin dir's `gitdir` file, byte for byte.
    backlink: Vec<u8>,
    /// The checkout folder's device and inode.
    #[cfg(unix)]
    dir: (u64, u64),
}

/// Whether `meta` is a symlink, or on Windows any reparse point (a
/// junction), which must never be moved, followed or deleted through.
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// What is at `path`, without following it.
enum Entry {
    Missing,
    Dir(std::fs::Metadata),
    /// A file, a link, or something that could not be looked at.
    Other,
}

fn entry_at(path: &Path) -> Entry {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => Entry::Dir(meta),
        Ok(_) => Entry::Other,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Entry::Missing,
        Err(_) => Entry::Other,
    }
}

/// A `.git` file's bytes, only when it is a plain regular file (not a
/// link) of a gitfile's size.
fn plain_gitfile(dir: &Path) -> Option<Vec<u8>> {
    let file = dir.join(".git");
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || is_link(&meta) {
        return None;
    }
    git::read_bounded(&file)
}

/// A link file's target bytes, without the line ending git wrote.
fn link_target(bytes: &[u8]) -> &[u8] {
    let mut target = bytes;
    while let Some(rest) = target
        .strip_suffix(b"\n")
        .or_else(|| target.strip_suffix(b"\r"))
    {
        target = rest;
    }
    target
}

/// Whether `a` and `b` name the same file or folder (following links, as
/// git does when it reads a link).
fn same_object(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (a.metadata(), b.metadata()) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
    }
}

/// Proves the folder at `path` is the checkout of the registration whose
/// admin dir is `admin`: a real folder (not a link or junction) holding a
/// plain `.git` file whose link (resolved from `path`, where it is now, so a
/// relative link works) names exactly `admin`, and `admin`'s `gitdir` (resolved
/// from `admin`) names that file back. `Err` says what did not match.
pub(crate) fn prove(path: &Path, admin: &Path) -> Result<Identity, String> {
    let Entry::Dir(meta) = entry_at(path) else {
        return Err("the checkout is not a real folder".into());
    };
    let gitfile = plain_gitfile(path).ok_or("its .git is not a plain gitfile")?;
    let target = link_target(
        gitfile
            .strip_prefix(b"gitdir: ")
            .ok_or("its .git is not a gitfile")?,
    );
    if target.is_empty() {
        return Err("its .git names nothing".into());
    }
    let named = path.join(git::path_from_bytes(target));
    if !admin.is_dir() || !same_object(&named, admin) {
        return Err("its .git names another admin dir".into());
    }
    let backlink =
        git::read_bounded_following(&admin.join("gitdir")).ok_or("its admin dir has no gitdir")?;
    let back = admin.join(git::path_from_bytes(link_target(&backlink)));
    if !same_object(&back, &path.join(".git")) {
        return Err("its admin dir names another checkout".into());
    }
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let _ = meta;
    Ok(Identity {
        admin: admin.to_path_buf(),
        gitfile,
        backlink,
        #[cfg(unix)]
        dir,
    })
}

/// Checks that the folder now at `moved` is the one [`prove`] looked at,
/// and that its registration is unchanged.
pub(crate) fn verify_moved(moved: &Path, identity: &Identity) -> Result<(), String> {
    let Entry::Dir(meta) = entry_at(moved) else {
        return Err("the moved checkout is not a real folder".into());
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != identity.dir {
            return Err("another folder was moved than the one checked".into());
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    if plain_gitfile(moved).as_deref() != Some(identity.gitfile.as_slice()) {
        return Err("the moved checkout's .git changed".into());
    }
    if git::read_bounded_following(&identity.admin.join("gitdir")).as_deref()
        != Some(identity.backlink.as_slice())
    {
        return Err("the registration changed".into());
    }
    Ok(())
}

/// How far a removal through the trash got, as its record says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    /// The registration is (or may still be) there, locked: the entry is
    /// put back if it still matches, kept otherwise, never deleted.
    Moving,
    /// The registration drop finished: the entry may be deleted.
    Dropped,
    /// Something wrote to the entry after its last check: kept for a person
    /// to look at, never deleted by rein.
    Kept,
}

/// The owner-only `<trash>/<id>.json` beside a moved checkout.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    version: u32,
    /// Where the checkout lived.
    path: PathBuf,
    /// Its registration's admin dir.
    admin: PathBuf,
    /// Its `.git` file, exactly.
    gitfile: String,
    /// Its admin dir's `gitdir` file, exactly.
    backlink: String,
    phase: Phase,
    /// When the last check before the drop began (nanoseconds since the
    /// Unix epoch, on the trash's own filesystem clock); `None` for a forced
    /// clear by an older daemon, or of a tree that cannot be read whole, which
    /// deletes whatever is there.
    #[serde(default)]
    checked_at: Option<u64>,
    /// Every folder's entries in the checkout, its own folder included, as
    /// the last check began ([`scan`]); `None` when they could not be read,
    /// which is never read as unchanged.
    #[serde(default)]
    listing: Option<String>,
    /// When a checked entry may be deleted, its grace period over
    /// (nanoseconds since the Unix epoch, system clock). A checked record
    /// without one waits a whole grace period from the start that finds it.
    #[serde(default)]
    delete_after: Option<u64>,
}

impl Record {
    fn checked_at(&self) -> Option<SystemTime> {
        UNIX_EPOCH.checked_add(Duration::from_nanos(self.checked_at?))
    }

    /// When the startup sweep, at `now`, may delete this dropped entry: at
    /// once after a forced clear, at its recorded deadline after a checked
    /// one, and a whole grace period from `now` when none was recorded.
    fn due(&self, now: SystemTime) -> SystemTime {
        if self.checked_at.is_none() {
            return UNIX_EPOCH;
        }
        self.delete_after
            .and_then(|nanos| UNIX_EPOCH.checked_add(Duration::from_nanos(nanos)))
            .unwrap_or_else(|| now + DELETE_GRACE)
    }
}

/// `at` as nanoseconds since the Unix epoch, when it fits.
fn epoch_nanos(at: SystemTime) -> Option<u64> {
    u64::try_from(at.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()
}

/// A checkout on its way through the trash: its record and where it goes.
pub(crate) struct Aside {
    trash: PathBuf,
    id: String,
    record: Record,
}

/// How a move into the trash went.
#[derive(Debug)]
pub(crate) enum MoveAside {
    /// Everything is now at [`Aside::moved`].
    Moved,
    /// The trash is on another filesystem: nothing moved, and the caller
    /// removes the checkout the old way.
    CrossDevice,
    /// Something holds the folder open (Windows) or it is a mount point:
    /// nothing moved.
    InUse(io::Error),
    /// Any other failure: nothing moved.
    Failed(io::Error),
}

impl Aside {
    /// Prepares a move of the checkout at `path` into `trash`: makes sure the
    /// trash folder is private and not a link, and writes the record (phase
    /// [`Phase::Moving`]) before anything moves.
    pub(crate) fn begin(path: &Path, trash: &Path, identity: &Identity) -> Result<Self, String> {
        let text = |bytes: &[u8]| {
            String::from_utf8(bytes.to_vec())
                .map_err(|_| "its links are not valid UTF-8".to_owned())
        };
        if path.to_str().is_none() || identity.admin.to_str().is_none() {
            return Err("its path is not valid UTF-8".into());
        }
        ensure_private_dir(trash)?;
        let aside = Self {
            trash: trash.to_path_buf(),
            id: uuid::Uuid::now_v7().simple().to_string(),
            record: Record {
                version: RECORD_VERSION,
                path: path.to_path_buf(),
                admin: identity.admin.clone(),
                gitfile: text(&identity.gitfile)?,
                backlink: text(&identity.backlink)?,
                phase: Phase::Moving,
                checked_at: None,
                listing: None,
                delete_after: None,
            },
        };
        aside
            .save()
            .map_err(|error| format!("could not write its trash record: {error}"))?;
        Ok(aside)
    }

    /// Where the checkout is once moved.
    pub(crate) fn moved(&self) -> PathBuf {
        self.trash.join(&self.id)
    }

    fn record_path(&self) -> PathBuf {
        record_path(&self.trash, &self.id)
    }

    fn save(&self) -> io::Result<()> {
        save_record(&self.record_path(), &self.record)
    }

    /// Renames the checkout at `path` into the trash.
    pub(crate) fn move_from(&self, path: &Path) -> MoveAside {
        match std::fs::rename(path, self.moved()) {
            Ok(()) => MoveAside::Moved,
            Err(error) if crosses_devices(&error) => MoveAside::CrossDevice,
            Err(error) if in_use(&error) => MoveAside::InUse(error),
            Err(error) => MoveAside::Failed(error),
        }
    }

    /// Gives up before anything moved: drops rein's lock and the record.
    pub(crate) fn abandon(self) {
        unlock_if_ours(&self.record.admin);
        let _ = std::fs::remove_file(self.record_path());
    }

    /// Marks the start of the last check before the drop and returns it: the
    /// record is rewritten now, so its modification time is that moment on
    /// the trash's own filesystem (the same one the checkout is on, with the
    /// same clock and granularity). Anything in the checkout modified at or
    /// after it was written after the check.
    ///
    /// Every folder's entries are read first, the checkout's own folder
    /// included: a file renamed into any of them from here on keeps its old
    /// modification time, and only changes what the folder holds.
    pub(crate) fn stamp(&mut self) -> io::Result<SystemTime> {
        self.record.listing = scan(&self.moved(), None);
        self.save()?;
        let at = std::fs::metadata(self.record_path())?.modified()?;
        let nanos = at
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        self.record.checked_at = Some(u64::try_from(nanos).map_err(io::Error::other)?);
        self.save()?;
        Ok(at)
    }

    /// Puts the moved checkout back at `path`, then drops rein's lock and the
    /// record. A failure keeps both, so the startup sweep tries again (and
    /// the lock keeps every other clear and `git worktree prune` away).
    pub(crate) fn put_back(self, path: &Path) -> io::Result<()> {
        std::fs::rename(self.moved(), path)?;
        self.abandon();
        Ok(())
    }

    /// Records that the registration is gone, so the checkout may be
    /// deleted, and deletes it on its own thread, keeping it instead if
    /// anything wrote to it since the last check: at the end of
    /// [`DELETE_GRACE`] (a deadline the record keeps, so a restart waits for it
    /// too), or at once with `now`, when a person gave up what it held. A
    /// failure is logged and left for the next start.
    pub(crate) fn finish(mut self, now: bool) -> Option<std::thread::JoinHandle<()>> {
        let due = if now {
            SystemTime::now()
        } else {
            SystemTime::now() + DELETE_GRACE
        };
        if now && self.record.listing.is_none() {
            // A folder in it cannot be read. That was given up, too.
            self.record.checked_at = None;
        }
        if let Err(error) = self.mark_dropped(due) {
            // Still `Moving` on disk: a later sweep keeps it (its admin dir
            // is gone), which leaks the folder but loses nothing.
            tracing::warn!(%error, "could not record a dropped worktree registration");
            return None;
        }
        let pending = Pending {
            moved: self.moved(),
            record_path: self.record_path(),
            record: self.record,
            due,
        };
        claim(&pending.moved);
        spawn_deletes("worktree-trash", vec![pending], SystemTime::now)
    }

    /// Records the registration as dropped, to be deleted at `delete_after`.
    fn mark_dropped(&mut self, delete_after: SystemTime) -> io::Result<()> {
        self.record.delete_after = epoch_nanos(delete_after);
        self.record.phase = Phase::Dropped;
        self.save()
    }
}

/// A dropped entry waiting for its delete.
struct Pending {
    moved: PathBuf,
    record_path: PathBuf,
    record: Record,
    /// When it may be deleted ([`Record::due`]).
    due: SystemTime,
}

/// Trash entries a delete thread of this daemon is waiting on, so a second
/// sweep (or a sweep during a clear's own grace period) never schedules the
/// same one twice.
static SCHEDULED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn scheduled() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    SCHEDULED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Marks `moved` as waited on; `false` when a delete already waits on it.
fn claim(moved: &Path) -> bool {
    let mut scheduled = scheduled();
    if scheduled.iter().any(|entry| entry == moved) {
        return false;
    }
    scheduled.push(moved.to_path_buf());
    true
}

fn release(moved: &Path) {
    scheduled().retain(|entry| entry != moved);
}

/// Deletes each of `pending` (all [`claim`]ed) on one thread `name`, in
/// deadline order, each once `now` reaches its deadline.
fn spawn_deletes<F>(
    name: &str,
    mut pending: Vec<Pending>,
    now: F,
) -> Option<std::thread::JoinHandle<()>>
where
    F: Fn() -> SystemTime + Send + 'static,
{
    pending.sort_by_key(|entry| entry.due);
    let claimed: Vec<PathBuf> = pending.iter().map(|entry| entry.moved.clone()).collect();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            for entry in pending {
                wait_until(entry.due, &now);
                delete_entry(&entry.moved, &entry.record_path, entry.record);
                release(&entry.moved);
            }
        })
        .map_err(|error| {
            for moved in &claimed {
                release(moved);
            }
            tracing::warn!(%error, "could not start the worktree trash delete");
        })
        .ok()
}

/// Returns once `now()` reaches `due`, looking at the clock again at least
/// every [`WAIT_STEP`].
fn wait_until(due: SystemTime, now: &impl Fn() -> SystemTime) {
    while let Ok(left) = due.duration_since(now()) {
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(WAIT_STEP));
    }
}

/// `<trash>/<id>.json`.
fn record_path(trash: &Path, id: &str) -> PathBuf {
    trash.join(format!("{id}.json"))
}

fn save_record(path: &Path, record: &Record) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(record).map_err(io::Error::other)?;
    crate::text_generation::write_atomic(path, &bytes)
}

/// A record rein wrote, or `None` for anything else (a link, a big or
/// unreadable file, another format).
fn load_record(path: &Path) -> Option<Record> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || is_link(&meta) || meta.len() > 64 * 1024 {
        return None;
    }
    let record: Record = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (record.version == RECORD_VERSION).then_some(record)
}

/// Removes the registration lock at `admin` when it is rein's own
/// ([`LOCK_REASON`]); `git worktree unlock` does no more than this. A lock
/// a person set is never touched.
fn unlock_if_ours(admin: &Path) {
    let locked = admin.join("locked");
    if is_own_lock(&locked) {
        let _ = std::fs::remove_file(locked);
    }
}

/// Whether the lock file `locked` is the one a clear puts there.
pub(crate) fn is_own_lock(locked: &Path) -> bool {
    git::read_bounded(locked).is_some_and(|reason| link_target(&reason) == LOCK_REASON.as_bytes())
}

/// Deletes a recorded entry whose registration is gone, unless something
/// wrote to it after its last check or a program still has it open; then
/// the record says so and the entry is kept.
fn delete_entry(moved: &Path, record_path: &Path, record: Record) {
    delete_with(moved, record_path, record, remove_tree)
}

fn delete_with(
    moved: &Path,
    record_path: &Path,
    mut record: Record,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) {
    let changed = record
        .checked_at()
        .is_some_and(|at| changed_since(moved, at, record.listing.as_deref()));
    if changed || in_use_by_process(moved) {
        record.phase = Phase::Kept;
        let _ = save_record(record_path, &record);
        tracing::warn!(
            path = %moved.display(),
            "kept a removed worktree in the trash: something wrote to it after its last check"
        );
        return;
    }
    // Once the first unlink happens the old listing is no longer proof
    // that a retry is safe. A crash during removal must leave a kept entry.
    record.phase = Phase::Kept;
    if let Err(error) = save_record(record_path, &record) {
        tracing::warn!(%error,path=%moved.display(),"could not protect an interrupted trash removal");
        return;
    }
    match remove(moved) {
        Ok(()) => {
            let _ = std::fs::remove_file(record_path);
        }
        Err(error) => {
            tracing::warn!(%error,path=%moved.display(),"kept a partially removed worktree for inspection")
        }
    }
}

/// Whether anything in the checkout at `root` changed after its last check
/// began at `since`: an entry under it (the root itself aside, whose times
/// the move changed) modified at or after `since`, any folder's entries (the
/// root's own included) differing from `listing`, no `listing` taken, or
/// anything that could not be looked at (never read as "unchanged").
fn changed_since(root: &Path, since: SystemTime, listing: Option<&str>) -> bool {
    let Some(listing) = listing else {
        return true;
    };
    scan(root, Some(since)).as_deref() != Some(listing)
}

/// A digest of what every folder under `root` holds, `root` included: each
/// entry's name, kind and identity (device and inode on Unix; size and
/// times elsewhere), so an entry added, removed, or renamed into or over one
/// in any folder changes it, even when it keeps its old modification time.
/// Links are listed, never followed.
///
/// `None` when anything could not be looked at, and, given `since`, as soon
/// as an entry under `root` was modified at or after it.
fn scan(root: &Path, since: Option<SystemTime>) -> Option<String> {
    let mut digest = blake3::Hasher::new();
    let mut put = |bytes: &[u8]| {
        digest.update(&(bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    };
    let mut stack = vec![PathBuf::new()];
    while let Some(relative) = stack.pop() {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(root.join(&relative)).ok()? {
            let entry = entry.ok()?;
            let meta = entry.path().symlink_metadata().ok()?;
            if let Some(since) = since
                && !meta.modified().is_ok_and(|modified| modified < since)
            {
                return None;
            }
            entries.push((entry.file_name(), meta));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        put(relative.as_os_str().as_encoded_bytes());
        put(&(entries.len() as u64).to_le_bytes());
        for (name, meta) in entries {
            let real_dir = meta.is_dir() && !is_link(&meta);
            put(name.as_encoded_bytes());
            put(&[u8::from(real_dir) | (u8::from(is_link(&meta)) << 1)]);
            put(&identity_bytes(&meta));
            if real_dir {
                stack.push(relative.join(name));
            }
        }
    }
    Some(digest.finalize().to_hex().to_string())
}

/// What tells one file from another at the same name: its device and inode.
#[cfg(unix)]
pub(crate) fn identity_bytes(meta: &std::fs::Metadata) -> Vec<u8> {
    use std::os::unix::fs::MetadataExt;
    [meta.dev(), meta.ino()]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Without an inode to compare: its size and its creation and modification
/// times, which a file renamed over another keeps from where it came from.
#[cfg(not(unix))]
pub(crate) fn identity_bytes(meta: &std::fs::Metadata) -> Vec<u8> {
    let nanos = |at: io::Result<SystemTime>| at.ok().and_then(epoch_nanos).unwrap_or(0);
    [meta.len(), nanos(meta.created()), nanos(meta.modified())]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Whether a running program (other than this daemon) works in `dir`
/// ([`processes_in`]). A process table that cannot be read says yes: something
/// may.
pub(crate) fn in_use_by_process(dir: &Path) -> bool {
    #[cfg(windows)]
    if held_open(dir) {
        return true;
    }
    match processes_in(dir) {
        Ok(found) => !found.is_empty(),
        Err(error) => {
            tracing::warn!(%error, folder = %dir.display(), "could not look for programs in a folder; taking it to be in use");
            true
        }
    }
}

/// Whether a program works in `dir` on Windows: it holds the folder in a way
/// that lets nobody delete it.
#[cfg(windows)]
fn held_open(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_ALL: u32 = 0x7;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .is_err()
}

/// The running programs, other than this daemon, that have their working
/// directory, or on Linux an open file, inside `dir`: a terminal, an agent, a
/// dev server that could still write there. Linux reads `/proc`, macOS asks
/// for each process's working directory. A process of somebody else's that the
/// system does not show is left out.
#[cfg(target_os = "linux")]
pub(crate) fn processes_in(dir: &Path) -> io::Result<Vec<u32>> {
    let dir = std::fs::canonicalize(dir)?;
    let me = std::process::id();
    let inside =
        |link: &Path| std::fs::read_link(link).is_ok_and(|target| target.starts_with(&dir));
    let mut found = Vec::new();
    for process in std::fs::read_dir("/proc")? {
        let process = process?;
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let base = process.path();
        if inside(&base.join("cwd"))
            || std::fs::read_dir(base.join("fd"))
                .is_ok_and(|fds| fds.flatten().any(|fd| inside(&fd.path())))
        {
            found.push(pid);
        }
    }
    Ok(found)
}

/// See the Linux [`processes_in`]: working directories only.
#[cfg(target_os = "macos")]
pub(crate) fn processes_in(dir: &Path) -> io::Result<Vec<u32>> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::fs::canonicalize(dir)?;
    // SAFETY: a null buffer only asks for the count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let count = match usize::try_from(count) {
        Ok(count) if count > 0 => count,
        _ => return Err(io::Error::last_os_error()),
    };
    let mut pids: Vec<libc::pid_t> = vec![0; count + 64];
    let bytes =
        libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())).map_err(io::Error::other)?;
    // SAFETY: the buffer is `bytes` long and holds pid_t values.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    let listed = match usize::try_from(listed) {
        Ok(listed) if listed > 0 => listed,
        _ => return Err(io::Error::last_os_error()),
    };
    let me = std::process::id();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>();
    let wanted = libc::c_int::try_from(size).map_err(io::Error::other)?;
    let mut found = Vec::new();
    for &pid in pids.iter().take(listed.min(pids.len())) {
        let Ok(id) = u32::try_from(pid) else {
            continue;
        };
        if id == 0 || id == me {
            continue;
        }
        // SAFETY: an all-zero proc_vnodepathinfo is a valid out-parameter.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is `wanted` bytes long.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                std::ptr::addr_of_mut!(info).cast(),
                wanted,
            )
        };
        if got != wanted {
            continue;
        }
        // SAFETY: `vip_path` is a plain array of MAXPATHLEN chars.
        let raw = unsafe {
            std::slice::from_raw_parts(
                info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&info.pvi_cdir.vip_path),
            )
        };
        let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
        if Path::new(std::ffi::OsStr::from_bytes(&raw[..end])).starts_with(&dir) {
            found.push(id);
        }
    }
    Ok(found)
}

/// See the Linux [`processes_in`]. Windows does not say which programs work in
/// a folder, only that one does ([`in_use_by_process`]); no other system is
/// asked.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn processes_in(_dir: &Path) -> io::Result<Vec<u32>> {
    Ok(Vec::new())
}

/// Finishes what a stopped daemon left in each root's trash, acting only on
/// what rein recorded there ([`Aside`]):
///
/// - The trash folder must be a private real folder (never a link or a
///   junction); otherwise it is left alone entirely.
/// - An entry whose record says the registration drop finished is deleted
///   on a background thread, not before the deadline its record keeps (the
///   end of a checked clear's grace period), after the same "written since
///   its last check" look as a clear's own delete.
/// - An entry whose record says the drop never finished is put back where it
///   came from, now, before this returns, when its `.git` file, its admin
///   dir's `gitdir` and rein's lock all still match the record and nothing is
///   at its old path; otherwise it is kept (an offline drive, an admin name a
///   later checkout reused, a folder taken back).
/// - A folder without a record, and an entry recorded as kept, are kept.
pub(crate) fn sweep(roots: &[PathBuf]) -> Option<std::thread::JoinHandle<()>> {
    sweep_with(roots, SystemTime::now)
}

/// [`sweep`] with the clock deadlines are read against.
fn sweep_with<F>(roots: &[PathBuf], now: F) -> Option<std::thread::JoinHandle<()>>
where
    F: Fn() -> SystemTime + Send + 'static,
{
    let started = now();
    let mut deletes = Vec::new();
    for root in roots {
        let trash = root.join(TRASH_DIR);
        match private_dir(&trash) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(why) => {
                tracing::warn!(path = %trash.display(), "left a worktree trash folder alone: {why}");
                continue;
            }
        }
        let Ok(entries) = std::fs::read_dir(&trash) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .filter(|id| is_trash_id(id))
            else {
                if name.to_str().is_some_and(is_trash_id)
                    && !record_path(&trash, &name.to_string_lossy()).exists()
                {
                    tracing::warn!(path = %entry.path().display(), "kept a worktree trash entry rein has no record of");
                }
                continue;
            };
            let record_path = entry.path();
            let Some(record) = load_record(&record_path) else {
                tracing::warn!(path = %record_path.display(), "kept a worktree trash entry whose record could not be read");
                continue;
            };
            let moved = trash.join(id);
            match record.phase {
                Phase::Moving => settle_interrupted(&moved, &record_path, &record),
                Phase::Dropped => match entry_at(&moved) {
                    Entry::Missing => {
                        let _ = std::fs::remove_file(&record_path);
                    }
                    Entry::Dir(_) => {
                        // Unless a delete of this daemon already waits on it.
                        if claim(&moved) {
                            deletes.push(Pending {
                                due: record.due(started),
                                moved,
                                record_path,
                                record,
                            });
                        }
                    }
                    Entry::Other => tracing::warn!(
                        path = %moved.display(),
                        "kept a worktree trash entry that is not a real folder"
                    ),
                },
                Phase::Kept => {}
            }
        }
    }
    if deletes.is_empty() {
        return None;
    }
    spawn_deletes("worktree-trash-sweep", deletes, now)
}

/// Settles an entry whose clear stopped before its registration was
/// dropped. Never deletes anything but rein's own lock and record.
fn settle_interrupted(moved: &Path, record_path: &Path, record: &Record) {
    let registration_ours = || {
        git::read_bounded_following(&record.admin.join("gitdir")).as_deref()
            == Some(record.backlink.as_bytes())
            && is_own_lock(&record.admin.join("locked"))
    };
    match entry_at(moved) {
        Entry::Missing => {
            // The rename never happened (or a put-back finished): the
            // checkout is where it was. Lift rein's lock if it is still
            // there for exactly this checkout, then forget the record.
            if plain_gitfile(&record.path).as_deref() == Some(record.gitfile.as_bytes())
                && registration_ours()
            {
                unlock_if_ours(&record.admin);
                let _ = std::fs::remove_file(record_path);
            } else if git::read_bounded(&record.admin.join("locked")).is_none()
                && record.admin.symlink_metadata().is_ok()
            {
                // Nothing of rein's is left to lift.
                let _ = std::fs::remove_file(record_path);
            }
        }
        Entry::Dir(_) => {
            let matches = plain_gitfile(moved).as_deref() == Some(record.gitfile.as_bytes())
                && registration_ours();
            if !matches {
                tracing::warn!(
                    path = %moved.display(),
                    "kept a worktree an interrupted clear had moved aside: it no longer matches its registration"
                );
                return;
            }
            if !matches!(entry_at(&record.path), Entry::Missing) {
                tracing::warn!(
                    path = %moved.display(),
                    "kept a worktree an interrupted clear had moved aside: its old folder is taken"
                );
                return;
            }
            match std::fs::rename(moved, &record.path) {
                Ok(()) => {
                    unlock_if_ours(&record.admin);
                    let _ = std::fs::remove_file(record_path);
                    tracing::info!(
                        path = %record.path.display(),
                        "put back a worktree an interrupted clear had moved aside"
                    );
                }
                Err(error) => tracing::warn!(
                    %error,
                    path = %moved.display(),
                    "could not put back a worktree an interrupted clear had moved aside"
                ),
            }
        }
        Entry::Other => tracing::warn!(
            path = %moved.display(),
            "kept a worktree trash entry that is not a real folder"
        ),
    }
}

/// Whether `name` is one this module gives a moved checkout (32 hex digits).
fn is_trash_id(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Deletes `path` and everything in it, without following symlinks. A first
/// failure (a read-only folder or file) makes the tree writable and tries
/// once more.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => {
            make_writable(path);
            match std::fs::remove_dir_all(path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        }
    }
}

/// Lets the owner delete every entry under `path`: folders get owner write
/// and search (Unix), files lose their read-only flag (Windows). Symlinks are
/// never followed.
fn make_writable(path: &Path) {
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() || is_link(&meta) {
            continue;
        }
        writable(&dir, &meta);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                writable(&entry.path(), &meta);
            }
        }
    }
}

#[cfg(unix)]
fn writable(path: &Path, meta: &std::fs::Metadata) {
    use std::os::unix::fs::PermissionsExt;
    // Unlinking needs write and search on the folder; a file's own mode
    // does not matter on Unix.
    if meta.is_dir() {
        let mode = meta.permissions().mode();
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700));
    }
}

#[cfg(not(unix))]
fn writable(path: &Path, meta: &std::fs::Metadata) {
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

/// Whether `dir` is a trash folder rein may use: `Ok(false)` when it does
/// not exist, `Ok(true)` for a real folder (not a link or junction) that on
/// Unix belongs to this user and no one else can write to or read, `Err`
/// with why otherwise.
fn private_dir(dir: &Path) -> Result<bool, String> {
    let meta = match dir.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    if !meta.is_dir() || is_link(&meta) {
        return Err("it is not a real folder".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me || meta.mode() & 0o077 != 0 {
            return Err("it is not private to this user".into());
        }
    }
    Ok(true)
}

/// Creates `dir` readable only by its owner, or checks the one there is
/// ([`private_dir`]).
fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    if private_dir(dir)? {
        return Ok(());
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        // Made meanwhile: it must pass the same check.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            private_dir(dir).and_then(|ok| ok.then_some(()).ok_or_else(|| "it vanished".into()))
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Whether a rename failed because source and target are on different
/// filesystems (`EXDEV`; `ERROR_NOT_SAME_DEVICE` on Windows).
fn crosses_devices(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::EXDEV)
    }
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

/// Whether a rename failed because something holds the folder: an open
/// handle on Windows (sharing or lock violation, or access denied, which is
/// what renaming a folder with an open file in it reports), or a mount point
/// on Unix (`EBUSY`).
fn in_use(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::EBUSY)
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn the_deepest_holding_root_gets_the_trash_and_outside_paths_none() {
        let base = tempfile::tempdir().expect("base");
        let data = base.path().join("data");
        let location = data.join("worktrees");
        std::fs::create_dir_all(location.join("proj/branch")).expect("dirs");
        let roots = vec![data.clone(), location.clone()];
        assert_eq!(
            trash_dir_for(&location.join("proj/branch"), &roots),
            Some(location.join(TRASH_DIR))
        );
        assert_eq!(
            trash_dir_for(&data.join("subagents/sa/x"), &roots),
            Some(data.join(TRASH_DIR))
        );
        assert_eq!(trash_dir_for(&location, &roots), Some(data.join(TRASH_DIR)));
        assert_eq!(trash_dir_for(&data, &roots), None, "a root itself");
        assert_eq!(
            trash_dir_for(&base.path().join("elsewhere/wt"), &roots),
            None,
            "a person's own worktree gets no trash beside it"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_with_a_read_only_folder_is_still_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().expect("base");
        let tree = base.path().join("tree");
        let locked = tree.join("locked");
        std::fs::create_dir_all(&locked).expect("dirs");
        std::fs::write(locked.join("file"), "x").expect("file");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        remove_tree(&tree).expect("removed");
        assert!(!tree.exists());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=wt@rein.invalid", "-c", "user.name=rein"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repository with one linked checkout three levels under `root`
    /// (`<root>/worktrees/proj/<name>`), as rein's default location lays
    /// them out; the trash entry is two levels under it.
    struct Linked {
        _base: tempfile::TempDir,
        repo: PathBuf,
        root: PathBuf,
        wt: PathBuf,
        admin: PathBuf,
    }

    fn linked(name: &str) -> Linked {
        let base = tempfile::tempdir().expect("base");
        let top = git::norm(base.path());
        let repo = top.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "# wt\n").expect("readme");
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let root = top.join("data");
        let wt = root.join("worktrees/proj").join(name);
        std::fs::create_dir_all(wt.parent().expect("parent")).expect("location");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                name,
                wt.to_str().expect("utf-8"),
            ],
        );
        let admin = git::gitfile_target(&wt.join(".git")).expect("admin");
        Linked {
            _base: base,
            repo,
            root,
            wt,
            admin,
        }
    }

    impl Linked {
        fn trash(&self) -> PathBuf {
            self.root.join(TRASH_DIR)
        }

        /// A clear that locked the registration and moved the checkout,
        /// then stopped (the daemon was killed): returns where the checkout
        /// and its record are.
        fn interrupted(&self) -> (PathBuf, PathBuf) {
            let identity = prove(&self.wt, &self.admin).expect("proves");
            let aside = Aside::begin(&self.wt, &self.trash(), &identity).expect("record");
            git(
                &self.repo,
                &[
                    "worktree",
                    "lock",
                    "--reason",
                    LOCK_REASON,
                    self.wt.to_str().expect("utf-8"),
                ],
            );
            assert!(matches!(aside.move_from(&self.wt), MoveAside::Moved));
            (aside.moved(), aside.record_path())
        }

        fn locked(&self) -> bool {
            self.admin.join("locked").exists()
        }
    }

    /// The relative path from folder `from` to `to` (both absolute).
    fn relative(from: &Path, to: &Path) -> PathBuf {
        let from: Vec<_> = from.components().collect();
        let to: Vec<_> = to.components().collect();
        let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
        let mut path = PathBuf::new();
        for _ in common..from.len() {
            path.push("..");
        }
        for part in &to[common..] {
            path.push(part.as_os_str());
        }
        path
    }

    /// Rewrites both links of `l` as git 2.48's `worktree.useRelativePaths`
    /// writes them: relative to the checkout and to the admin dir.
    fn make_links_relative(l: &Linked) {
        std::fs::write(
            l.wt.join(".git"),
            format!("gitdir: {}\n", relative(&l.wt, &l.admin).display()),
        )
        .expect("gitfile");
        std::fs::write(
            l.admin.join("gitdir"),
            format!("{}\n", relative(&l.admin, &l.wt.join(".git")).display()),
        )
        .expect("backlink");
    }

    /// A clear stopped between its move and the registration drop: the
    /// sweep puts the checkout back, ignored files included, and lifts the
    /// lock before it returns (no delete thread can race it).
    #[test]
    fn an_interrupted_clear_is_put_back_before_the_sweep_returns() {
        let l = linked("interrupted");
        std::fs::write(l.wt.join(".env.local"), "TOKEN=kept").expect("ignored file");
        let (moved, record) = l.interrupted();
        assert!(!l.wt.exists() && moved.is_dir() && l.locked());
        let sweep = sweep(std::slice::from_ref(&l.root));
        assert!(l.wt.join(".env.local").is_file(), "put back synchronously");
        assert!(!moved.exists() && !record.exists());
        assert!(!l.locked(), "rein's lock is lifted");
        if let Some(sweep) = sweep {
            sweep.join().expect("sweep");
        }
        // git works in it again, and sees only the untracked file it kept.
        assert_eq!(
            git(&l.wt, &["status", "--porcelain"]).trim(),
            "?? .env.local"
        );
    }

    /// Relative links (git 2.48) resolve from the checkout's original folder
    /// when the identity is proven, and a moved checkout at another depth is
    /// matched by its recorded bytes, never by resolving its link from the
    /// trash.
    #[test]
    fn an_interrupted_clear_with_relative_links_is_put_back() {
        let l = linked("relative");
        git(
            &l.repo,
            &[
                "worktree",
                "lock",
                "--reason",
                LOCK_REASON,
                l.wt.to_str().expect("utf-8"),
            ],
        );
        make_links_relative(&l);
        let identity = prove(&l.wt, &l.admin).expect("a relative link proves");
        let aside = Aside::begin(&l.wt, &l.trash(), &identity).expect("record");
        assert!(matches!(aside.move_from(&l.wt), MoveAside::Moved));
        let moved = aside.moved();
        verify_moved(&moved, &identity).expect("still the same checkout");
        drop(aside);
        let _ = sweep(std::slice::from_ref(&l.root)).map(|sweep| sweep.join());
        assert!(l.wt.join("README.md").is_file(), "put back");
        assert!(!moved.exists());
        assert!(!l.locked());
    }

    /// An admin dir that cannot be reached (its drive is offline) leaves the
    /// entry where it is: nothing deleted, nothing guessed.
    #[test]
    fn an_entry_whose_admin_dir_is_offline_is_kept() {
        let l = linked("offline");
        let (moved, record) = l.interrupted();
        let away = l.admin.with_extension("offline");
        std::fs::rename(&l.admin, &away).expect("drive gone");
        let _ = sweep(std::slice::from_ref(&l.root)).map(|sweep| sweep.join());
        assert!(moved.join("README.md").is_file(), "kept in the trash");
        assert!(record.is_file(), "its record is kept");
        assert!(!l.wt.exists(), "not guessed back");
        // The drive comes back: the next start puts it back.
        std::fs::rename(&away, &l.admin).expect("drive back");
        let _ = sweep(std::slice::from_ref(&l.root)).map(|sweep| sweep.join());
        assert!(l.wt.join("README.md").is_file());
    }

    /// An admin name a later checkout reused (its `gitdir` names another
    /// folder now) is not this entry's registration: kept, never restored
    /// into the other checkout's place.
    #[test]
    fn an_entry_whose_admin_name_was_reused_is_kept() {
        let l = linked("reused");
        let (moved, record) = l.interrupted();
        let other = l.root.join("worktrees/proj/other");
        std::fs::write(
            l.admin.join("gitdir"),
            format!("{}\n", other.join(".git").display()),
        )
        .expect("reused");
        let _ = sweep(std::slice::from_ref(&l.root)).map(|sweep| sweep.join());
        assert!(moved.is_dir() && record.is_file(), "kept");
        assert!(!l.wt.exists() && !other.exists());
    }

    #[test]
    fn a_partial_deletion_stays_kept_across_a_restart() {
        let l = linked("partial");
        let identity = prove(&l.wt, &l.admin).unwrap();
        let mut aside = Aside::begin(&l.wt, &l.trash(), &identity).unwrap();
        assert!(matches!(aside.move_from(&l.wt), MoveAside::Moved));
        aside.mark_dropped(SystemTime::now()).unwrap();
        let moved = aside.moved();
        let path = aside.record_path();
        delete_with(&moved, &path, aside.record, |folder| {
            std::fs::remove_file(folder.join("README.md"))?;
            Err(io::Error::other("interrupted"))
        });
        assert!(!moved.join("README.md").exists());
        assert_eq!(load_record(&path).unwrap().phase, Phase::Kept);
        std::fs::write(moved.join("new"), "new work").unwrap();
        let _ = sweep(std::slice::from_ref(&l.root)).map(|task| task.join());
        assert_eq!(
            std::fs::read_to_string(moved.join("new")).unwrap(),
            "new work"
        );
    }

    /// A dropped entry is deleted; one written to after its last check is
    /// kept and recorded as kept, so no later start deletes it either.
    #[test]
    fn a_dropped_entry_is_deleted_unless_written_after_its_check() {
        let l = linked("dropped");
        let identity = prove(&l.wt, &l.admin).expect("proves");
        let mut clean = Aside::begin(&l.wt, &l.trash(), &identity).expect("record");
        assert!(matches!(clean.move_from(&l.wt), MoveAside::Moved));
        // Past the filesystem clock's tick that wrote the checkout: a clear
        // stamps after several git runs, never right after the checkout.
        std::thread::sleep(Duration::from_millis(50));
        clean.stamp().expect("stamp");
        let clean_moved = clean.moved();
        clean
            .finish(false)
            .expect("delete thread")
            .join()
            .expect("deleted");
        assert!(!clean_moved.exists(), "deleted after the (test) grace");

        let l = linked("written");
        let identity = prove(&l.wt, &l.admin).expect("proves");
        let mut written = Aside::begin(&l.wt, &l.trash(), &identity).expect("record");
        assert!(matches!(written.move_from(&l.wt), MoveAside::Moved));
        written.stamp().expect("stamp");
        let moved = written.moved();
        let record = written.record_path();
        std::fs::write(moved.join("late.txt"), "written after the check").expect("late");
        written
            .finish(false)
            .expect("delete thread")
            .join()
            .expect("finished");
        assert!(moved.join("late.txt").is_file(), "kept");
        assert_eq!(load_record(&record).expect("record").phase, Phase::Kept);
        let _ = sweep(std::slice::from_ref(&l.root)).map(|sweep| sweep.join());
        assert!(moved.join("late.txt").is_file(), "a kept entry stays kept");
    }

    /// Sets `path`'s modification time to an hour ago, as a file kept from
    /// older work has.
    fn age(path: &Path) -> SystemTime {
        let old = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(old)
            .expect("an old time");
        old
    }

    /// A file renamed into the checkout after its last check keeps its old
    /// modification time, yet still keeps the entry: into the checkout's own
    /// folder, over a file already there, or into a subfolder.
    #[test]
    fn a_rename_after_the_check_keeps_the_entry_even_with_an_old_time() {
        for (case, target) in [
            ("top", "moved-in.txt"),
            ("over", "README.md"),
            ("nested", "sub/moved-in.txt"),
        ] {
            let l = linked(case);
            std::fs::create_dir(l.wt.join("sub")).expect("subfolder");
            let outside = l.root.join(format!("{case}.txt"));
            std::fs::write(&outside, "older work").expect("outside");
            let old = age(&outside);
            let identity = prove(&l.wt, &l.admin).expect("proves");
            let mut aside = Aside::begin(&l.wt, &l.trash(), &identity).expect("record");
            assert!(matches!(aside.move_from(&l.wt), MoveAside::Moved));
            // Past the filesystem clock's tick that wrote the checkout.
            std::thread::sleep(Duration::from_millis(50));
            aside.stamp().expect("stamp");
            let moved = aside.moved();
            let record = aside.record_path();
            std::fs::rename(&outside, moved.join(target)).expect("renamed in");
            let kept_time = moved
                .join(target)
                .metadata()
                .and_then(|meta| meta.modified());
            assert!(
                kept_time.is_ok_and(|time| time < old + Duration::from_secs(1)),
                "{case}: the rename kept its old time"
            );
            aside
                .finish(false)
                .expect("delete thread")
                .join()
                .expect("finished");
            assert!(moved.join(target).is_file(), "{case}: kept");
            assert_eq!(
                load_record(&record).expect("record").phase,
                Phase::Kept,
                "{case}"
            );
        }
    }

    /// A restart inside a checked entry's grace period does not delete it
    /// early: the deadline is in its record, and the sweep waits for it on
    /// its own clock. A second start meanwhile schedules nothing more.
    #[test]
    fn a_restart_before_the_deadline_waits_for_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        let l = linked("deadline");
        let identity = prove(&l.wt, &l.admin).expect("proves");
        let mut aside = Aside::begin(&l.wt, &l.trash(), &identity).expect("record");
        assert!(matches!(aside.move_from(&l.wt), MoveAside::Moved));
        std::thread::sleep(Duration::from_millis(50));
        aside.stamp().expect("stamp");
        let cleared = SystemTime::now();
        let deadline = cleared + Duration::from_secs(5 * 60);
        aside.mark_dropped(deadline).expect("dropped");
        let (moved, record) = (aside.moved(), aside.record_path());
        // The daemon stops before its own delete runs.
        drop(aside);

        let clock = Arc::new(AtomicU64::new(
            epoch_nanos(cleared + Duration::from_secs(10)).expect("now"),
        ));
        let now = {
            let clock = Arc::clone(&clock);
            move || UNIX_EPOCH + Duration::from_nanos(clock.load(Ordering::SeqCst))
        };
        let sweep =
            sweep_with(std::slice::from_ref(&l.root), now.clone()).expect("a delete is scheduled");
        std::thread::sleep(Duration::from_millis(300));
        assert!(moved.join("README.md").is_file(), "kept until its deadline");
        assert_eq!(load_record(&record).expect("record").phase, Phase::Dropped);
        assert!(
            sweep_with(std::slice::from_ref(&l.root), now).is_none(),
            "a second start leaves it to the delete already waiting"
        );

        clock.store(epoch_nanos(deadline).expect("deadline"), Ordering::SeqCst);
        sweep.join().expect("sweep");
        assert!(!moved.exists(), "deleted at its deadline");
        assert!(!record.exists());
    }

    /// A trash folder that is a link (or holds links), pointing somewhere
    /// that holds names and records just like rein's, is never followed.
    #[cfg(unix)]
    #[test]
    fn a_linked_trash_folder_or_entry_is_never_followed() {
        let base = tempfile::tempdir().expect("base");
        let external = base.path().join("external");
        let id = "0123456789abcdef0123456789abcdef";
        std::fs::create_dir_all(external.join(id).join("src")).expect("external entry");
        let record = Record {
            version: RECORD_VERSION,
            path: base.path().join("nowhere"),
            admin: base.path().join("admin"),
            gitfile: String::new(),
            backlink: String::new(),
            phase: Phase::Dropped,
            checked_at: None,
            listing: None,
            delete_after: None,
        };
        save_record(&record_path(&external, id), &record).expect("planted record");
        let root = base.path().join("root");
        std::fs::create_dir_all(&root).expect("root");
        std::os::unix::fs::symlink(&external, root.join(TRASH_DIR)).expect("linked trash");
        let _ = sweep(std::slice::from_ref(&root)).map(|sweep| sweep.join());
        assert!(
            external.join(id).join("src").is_dir(),
            "a linked trash folder is left alone"
        );

        // A real, private trash folder whose entry is a link.
        let other = base.path().join("other");
        std::fs::create_dir_all(&other).expect("other root");
        ensure_private_dir(&other.join(TRASH_DIR)).expect("private trash");
        std::os::unix::fs::symlink(external.join(id), other.join(TRASH_DIR).join(id))
            .expect("linked entry");
        save_record(&record_path(&other.join(TRASH_DIR), id), &record).expect("record");
        let _ = sweep(std::slice::from_ref(&other)).map(|sweep| sweep.join());
        assert!(
            external.join(id).join("src").is_dir(),
            "a linked entry is left alone"
        );

        // A trash folder others can read or write is not trusted either.
        use std::os::unix::fs::PermissionsExt;
        let open = base.path().join("open");
        std::fs::create_dir_all(open.join(TRASH_DIR).join(id)).expect("open trash");
        std::fs::set_permissions(open.join(TRASH_DIR), std::fs::Permissions::from_mode(0o777))
            .expect("chmod");
        save_record(&record_path(&open.join(TRASH_DIR), id), &record).expect("record");
        let _ = sweep(std::slice::from_ref(&open)).map(|sweep| sweep.join());
        assert!(
            open.join(TRASH_DIR).join(id).is_dir(),
            "a shared trash folder is left alone"
        );
    }

    /// A folder with a trash name but no record rein wrote is kept.
    #[test]
    fn an_entry_without_a_record_is_kept() {
        let base = tempfile::tempdir().expect("base");
        let trash = base.path().join(TRASH_DIR);
        ensure_private_dir(&trash).expect("trash");
        let entry = trash.join("fedcba9876543210fedcba9876543210");
        std::fs::create_dir_all(entry.join("src")).expect("entry");
        let _ = sweep(&[base.path().to_path_buf()]).map(|sweep| sweep.join());
        assert!(entry.join("src").is_dir());
    }

    /// A folder that replaced the checkout (another repository on the same
    /// path, its `.git` a folder) or a symlink to the checkout never proves
    /// to be the registration's own.
    #[test]
    fn a_replacement_or_a_link_does_not_prove_its_identity() {
        let l = linked("replaced");
        let away = l.wt.with_extension("away");
        std::fs::rename(&l.wt, &away).expect("moved away");
        std::fs::create_dir_all(&l.wt).expect("replacement");
        git(&l.wt, &["init", "-q", "-b", "replaced"]);
        assert!(prove(&l.wt, &l.admin).is_err(), "another repository");
        std::fs::remove_dir_all(l.wt.join(".git")).expect("drop the replacement's git");
        std::fs::write(
            l.wt.join(".git"),
            format!("gitdir: {}\n", l.repo.join(".git").display()),
        )
        .expect("gitfile to another admin");
        assert!(
            prove(&l.wt, &l.admin).is_err(),
            "a gitfile naming another admin dir"
        );
        #[cfg(unix)]
        {
            std::fs::remove_dir_all(&l.wt).expect("clear");
            std::os::unix::fs::symlink(&away, &l.wt).expect("link");
            assert!(prove(&l.wt, &l.admin).is_err(), "a symlink to the checkout");
        }
    }
}
