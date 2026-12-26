//! `git worktree add`, one registration at a time per repository.
//!
//! Git writes a new worktree's record (`<common>/worktrees/<id>`) file by
//! file, and `commondir` last. Every git that lists worktrees meanwhile, a
//! second `worktree add` among them, dies with `failed to read …/commondir`.
//! So rein's own adds take turns, and only for that moment: the checkout and
//! its hook run after it, and other repositories never wait.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::process_tree::Cancel;

/// How long one add may keep others of its repository waiting. A git that has
/// not registered its worktree by then hangs somewhere else (a hook of the
/// repository, a stalled drive), and must not hold up everyone.
const TURN: Duration = Duration::from_secs(10);

/// How often an add looks whether its worktree is registered.
const LOOK: Duration = Duration::from_millis(5);

/// How often, and how far apart, a read that met a half-written record of
/// somebody else's add is tried again.
pub(super) const RECORD_TRIES: u32 = 25;
pub(super) const RECORD_PAUSE: Duration = Duration::from_millis(20);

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
    add_worktree_of(repo, dest, args, limit, false)
}

/// [`add_worktree`]; the checkout of `foreign` code is held, and nothing of it
/// runs while it is made (ADR-266).
pub(crate) fn add_worktree_of<I, S>(
    repo: &Path,
    dest: &Path,
    args: I,
    limit: Duration,
    foreign: bool,
) -> Result<(), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let common = super::common_dir(repo, limit).unwrap_or_else(|_| super::norm(repo));
    let mut command = super::command(repo);
    if foreign {
        super::held::guard_always(&mut command, repo, None);
    }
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
    })?;
    if foreign {
        let admin = super::registration_of(dest).ok_or("git did not register the checkout")?;
        super::hold(&admin)?;
    }
    Ok(())
}

/// Writes the files of the worktree at `dest` that `git worktree add
/// --no-checkout` just registered, and runs the project's checkout hooks, as a
/// plain `git worktree add` in `repo` does. The caller has marked the worktree
/// meanwhile.
///
/// `still_there` is asked in between: a checkout can take minutes (LFS), and what
/// is at `dest` by then may be somebody's.
///
/// `git read-tree` runs no checkout hook, neither from a folder nor from the
/// config, and refuses to replace a file that somebody saved there, unless git
/// ignores that one, as `git checkout` does. Never into
/// submodules: with `submodule.recurse=true` git would enter ones this worktree
/// does not have yet and fail (t3code #45839).
pub(crate) fn populate_worktree(
    repo: &Path,
    dest: &Path,
    still_there: &dyn Fn() -> Result<(), String>,
    cancel: &Cancel,
    limit: Duration,
) -> Result<(), String> {
    let mut command = super::command(dest);
    command.args(["-c", "submodule.recurse=false"]);
    command.args(["read-tree", "-m", "-u", "HEAD"]);
    super::run_long_write(&mut command, cancel, limit).and_then(super::into_text)?;
    still_there()?;
    run_new_worktree_hooks(repo, dest, cancel, limit)
}

/// The first git that runs hooks named in its config (`hook.<name>.event`).
const CONFIG_HOOKS_GIT: (u32, u32) = (2, 54);

/// Whether git runs `post-checkout` hooks that its config names in `dest`. When its
/// version could not be read, it is asked for them within `limit`: it exits with 1
/// when there is none or it has no `git hook`, and with 129 when that has no `list`.
/// Any other failure is an error, since there may be some.
fn runs_config_hooks(
    dest: &Path,
    version: Option<(u32, u32)>,
    limit: Duration,
) -> Result<bool, String> {
    if let Some(version) = version {
        return Ok(version >= CONFIG_HOOKS_GIT);
    }
    let list = ["-c", super::NO_HOOKS, "hook", "list", "post-checkout"];
    let (status, _, stderr) = super::run_raw(dest, list, limit)?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1 | 129) => Ok(false),
        _ => Err(super::failure_message(status, &stderr)),
    }
}

/// Runs the project's `post-checkout` hooks in the new worktree at `dest` the way
/// `git worktree add` in `repo` does (githooks(5)): with the null ref, the commit
/// and `1`, in the worktree. Fails when one does.
///
/// The one in the hooks folder is started by git itself, by an alias: that works
/// in every version, finds the shell on Windows, and gives the hook git's own
/// environment without the `GIT_DIR` that `git hook run` sets in a linked
/// worktree. Only that command runs the ones named in the config, which git has
/// since [`CONFIG_HOOKS_GIT`]; it is given no folder, so each hook runs once.
///
/// In a checkout that is held ([`super::held`]) it runs none, unless a person
/// asked for the setup: no setting keeps an alias from starting one.
pub(crate) fn run_new_worktree_hooks(
    repo: &Path,
    dest: &Path,
    cancel: &Cancel,
    limit: Duration,
) -> Result<(), String> {
    if super::held::holds_back(dest) {
        return Ok(());
    }
    const RUN: &str = "alias.rein-hook=!f() { unset GIT_DIR GIT_WORK_TREE; hook=$1; shift; \
        [ ! -x \"$hook\" ] || exec \"$hook\" \"$@\" </dev/null >&2; }; f";
    let read = super::OBSERVATION_GIT_TIMEOUT;
    let commit = super::run_with_timeout(dest, ["rev-parse", "--verify", "HEAD"], read)?;
    let null = "0".repeat(commit.len());
    let run = |command: &mut Command| {
        command.args([&null, &commit, "1"]);
        super::run_long_write(command, cancel, limit)
            .and_then(super::into_text)
            .map(drop)
    };
    if runs_config_hooks(dest, super::repack::git_version(dest), read)? {
        let mut command = super::command(dest);
        command.args(["-c", super::NO_HOOKS, "hook", "run", "--ignore-missing"]);
        run(command.args(["post-checkout", "--"]))?;
    }
    // Git looks from the top of the checkout it adds from, where a relative
    // `core.hooksPath` leads. From a repository's own folder, that is its main one.
    let from = super::toplevel(repo)
        .or_else(|| super::repo_of(repo))
        .unwrap_or_else(|| repo.to_path_buf());
    let find = ["rev-parse", "--git-path", "hooks/post-checkout"];
    let hook = super::run_path_with_timeout(&from, find, read)?;
    let mut command = super::command(dest);
    run(command.args(["-c", RUN, "rein-hook"]).arg(from.join(hook)))
}

/// A checkout found at a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckoutAt {
    /// The checkout's record in the repository.
    pub(crate) admin: PathBuf,
    /// The repository's common dir, where the record is now: a repository that
    /// was moved and repaired is at another place than when it was recorded.
    pub(crate) common: PathBuf,
    /// Whether the record names the path as it is written. Otherwise it names
    /// where the path's folders lead: a link or junction is among them, which
    /// may have been put there since, and lead to another checkout.
    pub(crate) in_place: bool,
}

/// The linked checkout at `path` that a repository has registered there, on
/// whatever branch. Whose it is, [`crate::worktrees::ownership`] says.
///
/// Read from git's own files, which must name each other: the checkout's
/// `.git` its record, and the record both the repository and `path`. So
/// neither a folder inside another checkout nor a copy of one counts. `path`
/// itself must be the folder: a link or junction there is another checkout's
/// folder under this name, or could be. No git runs, so a status can ask.
pub(crate) fn checkout_at(path: &Path) -> Option<CheckoutAt> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return None;
    }
    let gitfile = path.join(".git");
    let admin = super::gitfile_target(&gitfile)?;
    let common = common_of(&admin)?;
    let in_place = names(&admin, path)?;
    Some(CheckoutAt {
        admin,
        common,
        in_place,
    })
}

/// Whether something is at `file`, or could be.
fn is_there(file: &Path) -> bool {
    !matches!(file.symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound)
}

/// The record of a linked worktree that the `.git` in `path` leads to, itself a link
/// or not, and whatever place the record names: a folder that was moved by hand, or a
/// copy, leads to one that names another. A plain repository or submodule has none,
/// and what a gitfile names may be gone.
pub(crate) fn led_to(path: &Path) -> Option<PathBuf> {
    let gitfile = path.join(".git");
    let admin = if gitfile.is_dir() {
        super::norm(&gitfile)
    } else {
        super::target_in(&gitfile, &super::read_bounded_following(&gitfile)?)?
    };
    (is_there(&admin.join("commondir")) || is_there(&admin.join("gitdir"))).then_some(admin)
}

/// Whether [`checkout_at`], which found none at `path`, can have missed one: its
/// `.git` cannot be read, or leads to a linked worktree's record all the same.
pub(crate) fn is_unreadable(path: &Path) -> bool {
    let gitfile = path.join(".git");
    led_to(path).is_some()
        || (super::read_bounded_following(&gitfile).is_none() && is_there(&gitfile))
}

/// The common dir of the repository that the record `admin` is in.
pub(crate) fn common_of(admin: &Path) -> Option<PathBuf> {
    Some(super::norm(&named_by(admin, "commondir")?))
}

/// The path a file of the record `admin` holds.
fn named_by(admin: &Path, file: &str) -> Option<PathBuf> {
    let bytes = super::read_bounded_following(&admin.join(file))?;
    Some(admin.join(super::path_from_bytes(bytes.trim_ascii_end())))
}

/// Whether the record `admin` names `path`, whether or not anything is there:
/// as it is written, or (`false`) only where its folders lead. A folder moved
/// with a link left in its place keeps its record, so the path as git wrote it
/// counts too.
pub(crate) fn names(admin: &Path, path: &Path) -> Option<bool> {
    let registered = super::fold(named_by(admin, "gitdir")?);
    if registered == path.join(".git") {
        return Some(true);
    }
    if registered.file_name().is_none_or(|name| name != ".git") {
        return None;
    }
    let location = super::norm_listed(path);
    (super::norm_listed(registered.parent()?) == location).then(|| location == path)
}

/// Whether [`checkout_at`] finds a checkout of the repository `common` at
/// `path`.
fn is_checkout_of(path: &Path, common: &Path) -> bool {
    checkout_at(path).is_some_and(|found| found.common == super::norm(common))
}

/// Whether one of rein's own adds is registering a worktree in `common`.
pub(super) fn registering(common: &Path) -> bool {
    turns()
        .get(common)
        .is_some_and(|(_, until)| Instant::now() < *until)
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

    /// The project's checkout hooks, from its folder and from its config, run once
    /// each for a new worktree, and just as a plain `git worktree add` from the same
    /// checkout runs them: from the main one or a linked one, with a hooks folder of
    /// its own, also by a relative `core.hooksPath` and without a `#!` line. One
    /// that is not executable is none, and a failing one fails the add.
    #[cfg(unix)]
    #[test]
    fn a_new_worktrees_hooks_run_as_git_runs_them() {
        use std::os::unix::fs::PermissionsExt;
        let repo = repo();
        let dir = tempfile::tempdir().expect("elsewhere");
        let log = dir.path().join("log");
        let write = |checkout: &Path, body: &str, mode: u32| {
            let hook = checkout.join(".husky/post-checkout");
            std::fs::create_dir_all(checkout.join(".husky")).expect("folder");
            std::fs::write(&hook, body).expect("hook");
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        let says = |who: &str| format!("echo \"{who} $* $PWD $GIT_DIR\" >> {}\n", log.display());
        git(repo.path(), &["config", "core.hooksPath", ".husky"]);
        let linked = dir.path().join("linked");
        let at = linked.to_str().expect("path");
        git(repo.path(), &["worktree", "add", "-q", "-b", "linked", at]);
        write(repo.path(), &says("main's"), 0o755);
        write(&linked, &says("the linked one's"), 0o755);
        // An older git knows no such hooks, and runs none.
        git(repo.path(), &["config", "hook.mine.event", "post-checkout"]);
        // Git puts the arguments behind the command, so it is one line.
        let named = says("named").replace(" $GIT_DIR", "");
        let named = ["config", "hook.mine.command", named.trim_end()];
        git(repo.path(), &named);
        let known = super::super::run(repo.path(), ["hook", "list", "post-checkout"])
            .is_ok_and(|hooks| hooks.lines().any(|hook| hook == "mine"));
        // Also when git's version cannot be read; the folder's hook is not one.
        let asked = |dir: &Path, limit| runs_config_hooks(dir, None, limit);
        let limit = Duration::from_secs(30);
        assert_eq!(asked(repo.path(), limit), Ok(known));
        // No answer is not a no.
        let held = dir.path().join("held-git");
        std::fs::write(&held, "#!/bin/sh\nexec sleep 60\n").expect("fake git");
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let slow = super::super::network_unix_tests::with_git(held, || {
            asked(repo.path(), Duration::from_secs(1))
        });
        let slow = slow.expect_err("it never answers");
        assert!(super::super::timed_out(&slow), "{slow}");
        asked(&repo.path().join("gone"), limit).expect_err("git could not run there");

        let ran = || -> Vec<String> {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            text.lines()
                .map(|line| line.trim_end().to_owned())
                .collect()
        };
        let limit = Duration::from_secs(30);
        // As rein adds one, at the same path that a plain add used before.
        let dest = dir.path().join("new");
        let at = dest.to_str().expect("path").to_owned();
        let add = |from: &Path| {
            add_worktree(from, &dest, ["--no-checkout", "-b", "new", &at], limit).expect("add");
            assert_eq!(ran(), Vec::<String>::new(), "nothing is checked out yet");
            populate_worktree(from, &dest, &|| Ok(()), &Cancel::new(), limit)
        };
        let remove = || {
            git(repo.path(), &["worktree", "remove", "--force", &at]);
            git(repo.path(), &["branch", "-q", "-D", "new"]);
        };
        for (from, whose) in [(repo.path(), "main's"), (&linked, "the linked one's")] {
            git(from, &["worktree", "add", "-q", "-b", "new", &at]);
            let expected = ran();
            assert_eq!(expected.len(), 1 + usize::from(known), "{expected:?}");
            assert!(expected.iter().any(|line| line.starts_with(whose)));
            assert!(expected.iter().all(|line| line.contains(&"0".repeat(40))));
            remove();
            add(from).expect("checked out");
            assert_eq!(ran(), expected);
            remove();
        }
        // The repository's own folder, as a restore has it, has no checkout.
        add(&repo.path().join(".git")).expect("checked out");
        assert!(ran().iter().any(|line| line.starts_with("main's")));
        remove();

        // Its own failure is one, whatever it says.
        let fails = r#"sh -c 'echo "git: x is not a git command" >&2; exit 1'"#;
        git(repo.path(), &["config", "hook.mine.command", fails]);
        let failed = add(repo.path());
        assert_eq!(failed.is_err(), known, "{failed:?}");
        let _ = ran();
        remove();
        git(repo.path(), &["config", "--remove-section", "hook.mine"]);
        assert_eq!(asked(repo.path(), limit), Ok(false));
        write(repo.path(), &says("main's"), 0o644);
        add(repo.path()).expect("not executable");
        assert_eq!(ran(), Vec::<String>::new());
        remove();
        write(repo.path(), "echo no >&2; exit 3", 0o755);
        assert!(add(repo.path()).expect_err("it failed").contains("no"));
        remove();
        std::fs::remove_dir_all(repo.path().join(".husky")).expect("remove");
        add(repo.path()).expect("no hook");
    }

    /// The files are git's; one that somebody saved there meanwhile is theirs.
    #[test]
    fn checking_out_never_replaces_a_file_that_is_there() {
        let repo = repo();
        std::fs::write(repo.path().join("a.txt"), "a\n").expect("file");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "file"]);
        let dir = tempfile::tempdir().expect("elsewhere");
        let limit = Duration::from_secs(30);
        for saved in [false, true] {
            let name = if saved { "saved" } else { "clean" };
            let dest = dir.path().join(name);
            let at = dest.to_str().expect("path");
            add_worktree(repo.path(), &dest, ["--no-checkout", "-b", name, at], limit)
                .expect("add");
            if saved {
                std::fs::write(dest.join("a.txt"), "mine").expect("save");
            }
            let done = populate_worktree(repo.path(), &dest, &|| Ok(()), &Cancel::new(), limit);
            assert_eq!(done.is_err(), saved, "{done:?}");
            let text = std::fs::read_to_string(dest.join("a.txt")).expect("read");
            assert_eq!(text, if saved { "mine" } else { "a\n" });
            let status = super::super::run(&dest, ["status", "--porcelain"]).expect("status");
            assert_eq!(status.is_empty(), !saved, "{status}");
        }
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

    /// One read that meets a record between two of git's writes, or lists the
    /// worktrees just before one is there, is not the answer. A record that
    /// stays unreadable is, at once, and never counts as no record.
    #[test]
    fn a_snapshot_waits_out_a_record_being_written() {
        let repo = repo();
        let admin = repo.path().join(".git/worktrees/half");
        std::fs::create_dir_all(&admin).expect("admin");
        std::fs::write(admin.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::write(admin.join("commondir"), "../..\n").expect("commondir");
        std::fs::write(admin.join("gitdir"), "").expect("gitdir");
        let list = || super::super::registrations(repo.path()).expect("list");
        let from_metadata = || {
            super::super::registrations_from_metadata(repo.path(), Duration::from_secs(30))
                .expect("list")
        };
        assert!(!list().complete, "it stays half written");
        assert!(!from_metadata().complete);
        let read = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                std::fs::write(admin.join("gitdir"), "/nowhere/half/.git\n").expect("gitdir");
            });
            list()
        });
        assert!(read.complete, "written meanwhile");
        let half = Path::new("/nowhere/half");
        assert!(read.iter().any(|found| found.path == half));

        // One that broke long ago does not hold up every read.
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::write(admin.join("gitdir"), "").expect("gitdir");
        std::fs::File::open(&admin)
            .and_then(|dir| dir.set_modified(long_ago))
            .expect("age");
        let started = Instant::now();
        for _ in 0..5 {
            assert!(!list().complete);
        }
        assert!(started.elapsed() < Duration::from_secs(5));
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

    /// A link says where another folder is. At the checkout's own path it is
    /// never the checkout; among the folders above it, it is named.
    #[cfg(unix)]
    #[test]
    fn a_link_is_never_the_checkout_and_one_above_it_is_named() {
        use std::os::unix::fs::symlink;

        let repo = repo();
        let dir = tempfile::tempdir().expect("dir");
        let dir = dir.path().canonicalize().expect("dir");
        let limit = Duration::from_secs(30);
        let real = dir.join("real");
        std::fs::create_dir(&real).expect("dir");
        let linked = real.join("one");
        let path = linked.to_str().expect("path");
        add_worktree(repo.path(), &linked, ["-b", "one", path], limit).expect("add");
        let in_place = |path: &Path| checkout_at(path).map(|found| found.in_place);
        assert_eq!(in_place(&linked), Some(true));

        for (name, target) in [
            ("absolute", linked.clone()),
            ("relative", "real/one".into()),
        ] {
            let link = dir.join(name);
            symlink(target, &link).expect("link");
            assert_eq!(checkout_at(&link), None, "{name}");
        }
        symlink(&real, dir.join("above")).expect("link");
        let through = dir.join("above").join("one");
        assert_eq!(in_place(&through), Some(false));
        let admin = checkout_at(&linked).expect("found").admin;
        assert_eq!(names(&admin, &linked), Some(true));
        assert_eq!(names(&admin, &through), Some(false));
        assert_eq!(names(&admin, &dir), None);

        // Moved, with a link left behind: git's record still names the old
        // path, which leads to the folder it is in now.
        let moved = dir.join("moved");
        std::fs::rename(&real, &moved).expect("move");
        symlink(&moved, &real).expect("link");
        assert_eq!(in_place(&linked), Some(true));
        assert_eq!(in_place(&moved.join("one")), Some(true));
    }
}
