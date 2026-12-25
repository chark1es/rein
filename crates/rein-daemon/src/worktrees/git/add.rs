//! `git worktree add`, one registration at a time per repository.
//!
//! Git writes a new worktree's record (`<common>/worktrees/<id>`) file by
//! file, and `commondir` last. Every git that lists worktrees meanwhile, a
//! second `worktree add` among them, dies with `failed to read …/commondir`.
//! So rein's own adds take turns, and only for that moment: the checkout and
//! its hook run after it, and other repositories never wait.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long one add may keep others of its repository waiting. A git that has
/// not registered its worktree by then hangs somewhere else (a hook of the
/// repository, a stalled drive), and must not hold up everyone.
const TURN: Duration = Duration::from_secs(10);

/// How often an add looks whether its worktree is registered.
const LOOK: Duration = Duration::from_millis(5);

/// How often, and how far apart, a read that met a half-written record of
/// somebody else's add is tried again.
const RECORD_TRIES: u32 = 25;
const RECORD_PAUSE: Duration = Duration::from_millis(20);

/// Who is registering a worktree in each common dir, and until when the
/// others wait for it.
static TURNS: Mutex<BTreeMap<PathBuf, (u64, Instant)>> = Mutex::new(BTreeMap::new());
static ENDED: Condvar = Condvar::new();

fn turns() -> MutexGuard<'static, BTreeMap<PathBuf, (u64, Instant)>> {
    TURNS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One add's turn in its repository; it ends when dropped, or lapses.
struct Turn {
    common: PathBuf,
    id: u64,
}

impl Turn {
    /// Waits for the turn in `common`, and keeps it for `length` at most.
    fn take(common: PathBuf, length: Duration) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut turns = turns();
        while let Some(until) = turns.get(&common).map(|(_, until)| *until) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            turns = ENDED
                .wait_timeout(turns, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        turns.insert(common.clone(), (id, Instant::now() + length));
        Self { common, id }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut turns = turns();
        // A turn that lapsed may be somebody else's by now.
        if turns
            .get(&self.common)
            .is_some_and(|(id, _)| *id == self.id)
        {
            turns.remove(&self.common);
        }
        drop(turns);
        ENDED.notify_all();
    }
}

/// Runs `git worktree add <args>`, which makes a worktree of `repo` at
/// `dest`. Safe beside other adds in the same repository. Blocking.
pub(crate) fn add_worktree<I, S>(
    repo: &Path,
    dest: &Path,
    args: I,
    limit: Duration,
) -> Result<(), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let common = super::common_dir(repo, limit).unwrap_or_else(|_| super::norm(repo));
    let mut command = super::command(repo);
    command.args(["worktree", "add"]).args(args);
    let turn = Turn::take(common.clone(), TURN);
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _turn = turn;
            while !ended.load(Ordering::Acquire) && !is_checkout_of(dest, &common) {
                std::thread::sleep(LOOK);
            }
        });
        let added = super::run_command(&mut command, limit);
        ended.store(true, Ordering::Release);
        added.map(drop)
    })
}

/// Whether `path` is a linked checkout that the repository with the common
/// dir `common` has registered there, on whatever branch.
///
/// Read from git's own files, which must name each other: the checkout's
/// `.git` its record, and the record both the repository and `path`. So
/// neither a folder inside another checkout, nor a copy of one, nor another
/// repository counts. No git runs, so a status can ask.
pub(crate) fn is_checkout_of(path: &Path, common: &Path) -> bool {
    let Some(admin) = super::gitfile_target(&path.join(".git")) else {
        return false;
    };
    let names = |file: &str, wanted: &Path| {
        super::read_bounded_following(&admin.join(file)).is_some_and(|bytes| {
            let target = super::path_from_bytes(bytes.trim_ascii_end());
            super::norm(&admin.join(target)) == super::norm(wanted)
        })
    };
    names("commondir", common) && names("gitdir", &path.join(".git"))
}

/// Whether git gave up on the half-written record of a worktree being added
/// (by an agent or a person; rein's own adds take turns).
pub(super) fn record_half_written(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.strip_prefix("fatal: failed to read ")
            .is_some_and(|rest| rest.contains("commondir: "))
    })
}

/// Runs the git read `read` again while it meets a half-written record. A
/// record that stays that way is reported as git reports it.
pub(super) fn past_half_written<T>(
    mut read: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let mut tries = 1;
    loop {
        match read() {
            Err(error) if tries < RECORD_TRIES && record_half_written(&error) => {
                tries += 1;
                std::thread::sleep(RECORD_PAUSE);
            }
            answer => return answer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        super::super::run(dir, args).unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    }

    fn repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().expect("repo");
        git(repo.path(), &["init", "-q", "-b", "main"]);
        git(repo.path(), &["config", "user.email", "t@rein.invalid"]);
        git(repo.path(), &["config", "user.name", "t"]);
        git(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );
        repo
    }

    #[test]
    fn a_turn_is_one_repositorys_and_lapses() {
        let long = Duration::from_secs(60);
        let dir = tempfile::tempdir().expect("dir");
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        let started = Instant::now();
        let stuck = Turn::take(one.clone(), Duration::from_millis(50));
        let _other = Turn::take(two, long);
        let next = Turn::take(one.clone(), long);
        assert!(started.elapsed() < Duration::from_secs(30));
        // The one that lapsed ends without ending the turn after it.
        drop(stuck);
        assert_eq!(turns().get(&one).map(|(id, _)| *id), Some(next.id));
        drop(next);
        assert!(!turns().contains_key(&one));
    }

    /// Another git's add, seen between two of its writes, does not fail a
    /// listing; a record that stays broken does.
    #[test]
    fn a_listing_waits_out_a_record_being_written() {
        let repo = repo();
        let admin = repo.path().join(".git/worktrees/half");
        std::fs::create_dir_all(&admin).expect("admin");
        std::fs::write(admin.join("gitdir"), "/nowhere/half/.git\n").expect("gitdir");
        std::fs::write(admin.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::write(admin.join("commondir"), "").expect("commondir");
        let error = super::super::registrations(repo.path()).expect_err("half written");
        assert!(record_half_written(&error), "{error}");

        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                std::fs::write(admin.join("commondir"), "../..\n").expect("commondir");
            });
            super::super::registrations(repo.path()).expect("written meanwhile");
        });
    }

    #[test]
    fn only_a_registered_checkout_of_the_repository_counts() {
        let repo = repo();
        let common = repo.path().join(".git");
        let dir = tempfile::tempdir().expect("dir");
        let linked = dir.path().join("linked");
        let limit = Duration::from_secs(30);
        let path = linked.to_str().expect("path");
        add_worktree(repo.path(), &linked, ["-b", "x", path], limit).expect("add");
        assert!(is_checkout_of(&linked, &common));
        git(&linked, &["checkout", "-q", "--detach"]);
        assert!(is_checkout_of(&linked, &common), "on any branch or none");

        assert!(!is_checkout_of(repo.path(), &common), "the main checkout");
        let inside = linked.join("inside");
        std::fs::create_dir(&inside).expect("dir");
        assert!(!is_checkout_of(&inside, &common), "a folder in a checkout");
        let copy = dir.path().join("copy");
        std::fs::create_dir(&copy).expect("dir");
        std::fs::copy(linked.join(".git"), copy.join(".git")).expect("copy");
        assert!(!is_checkout_of(&copy, &common), "a copy of a checkout");
        let other = self::repo();
        assert!(!is_checkout_of(&linked, &other.path().join(".git")));
    }
}
