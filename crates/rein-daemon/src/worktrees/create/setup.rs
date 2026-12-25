//! Running what a stranger's checkout was made without (ADR-266).

use super::restore::Target;
use super::*;

impl WorktreeCreator {
    /// Runs the post-checkout hook, checks the submodules out and fetches the
    /// Git LFS files in the worktree `target`, for a person who asked, and
    /// then stops holding its code back. `false` when it is not there:
    /// whatever took its place is not what they asked about. The index, the
    /// branch and an unfinished merge stay as they are.
    pub(crate) async fn set_up(&self, target: Target) -> Result<bool, String> {
        // Neither a cleanup nor a restore may take or make the folder now.
        let folder = self.hold_folder(&target.path).await;
        let admission = self.admit()?;
        let running = self.pending.running();
        let cancel = running.cancel.clone();
        let project_config = self.project_config.clone();
        let done = tokio::task::spawn_blocking(move || {
            // Held to the end even when nobody waits for the answer any more.
            let _held = (folder, admission);
            if target.is_missing() {
                return Ok(false);
            }
            let path = target.path;
            let submodules = project_config
                .map(|store| {
                    let project = git::repo_of(&path).unwrap_or_else(|| path.clone());
                    ProjectWorktreeOptions::resolve(&store, &project).submodules
                })
                .unwrap_or_default();
            // The mark goes last: a setup that fails, or is killed, leaves the
            // code held.
            git::released(|| run_setup(&path, submodules, &cancel))?;
            if let Some(admin) = git::registration_of(&path) {
                git::release(&admin)?;
            }
            Ok(true)
        })
        .await
        .map_err(|error| format!("the setup task failed: {error}"))?;
        drop(running);
        done
    }
}

/// [`WorktreeCreator::set_up`] as a blocking call.
fn run_setup(
    path: &Path,
    submodules: rein_protocol::WorktreeSubmodules,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), String> {
    run_checkout_hook(path, cancel)?;
    if submodules != rein_protocol::WorktreeSubmodules::None && path.join(".gitmodules").is_file() {
        init_submodules(path, submodules, cancel)?;
    }
    fetch_lfs_files(path, cancel)
}

/// Runs the post-checkout hook as a checkout of `HEAD` would, without one: a
/// checkout, even of what is there, ends a merge in progress and forgets its
/// second parent.
fn run_checkout_hook(path: &Path, cancel: &crate::process_tree::Cancel) -> Result<(), String> {
    let head = git::run_with_timeout(path, ["rev-parse", "HEAD"], step_limit())?;
    let mut hook = git::command_in(path);
    hook.args(["hook", "run", "--ignore-missing", "post-checkout", "--"])
        .args([&head, &head, "1"]);
    git::run_long_write(&mut hook, cancel, LONG_WRITE)
        .and_then(git::into_text)
        .map(drop)
        .map_err(|error| long_step_error("the project's checkout hook", error))
}

/// Fetches the Git LFS files, which are pointers so far, when the person's git
/// does that at a checkout. A file somebody changed stays.
fn fetch_lfs_files(path: &Path, cancel: &crate::process_tree::Cancel) -> Result<(), String> {
    let has = |args: &[&str]| {
        git::run_with_timeout(path, args, step_limit()).is_ok_and(|found| !found.is_empty())
    };
    if !has(&["ls-files", "--", ":(top,attr:filter=lfs)"])
        || !has(&["config", "--get-regexp", r"^filter\.lfs\.(smudge|process)$"])
    {
        return Ok(());
    }
    let mut pull = git::network_command(path, true, git::uses_default_ssh(path));
    pull.args(["lfs", "pull"]);
    git::run_long_write(&mut pull, cancel, LONG_WRITE)
        .and_then(git::into_text)
        .map(drop)
        .map_err(|error| long_step_error("fetching the Git LFS files", error))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A repository whose checkout hook is in its own `hooks` folder.
    fn repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().expect("repo");
        let run = |args: &[&str]| git::run(repo.path(), args).expect("git");
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "setup@example.invalid"]);
        run(&["config", "user.name", "setup test"]);
        run(&["config", "core.hooksPath", "hooks"]);
        std::fs::create_dir(repo.path().join("hooks")).expect("hooks");
        let hook = repo.path().join("hooks/post-checkout");
        std::fs::write(&hook, "#!/bin/sh\necho \"$3\" > hook-ran\n").expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("mode");
        std::fs::write(repo.path().join("a.txt"), "a\n").expect("file");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        repo
    }

    fn set_up(repo: &Path) -> Result<(), String> {
        run_setup(
            repo,
            rein_protocol::WorktreeSubmodules::Recursive,
            &crate::process_tree::Cancel::new(),
        )
    }

    /// The hook runs, and the work in the checkout stays: its edits, its new
    /// files and its branch.
    #[test]
    fn setup_runs_the_hook_and_keeps_the_work() {
        let repo = repo();
        std::fs::write(repo.path().join("a.txt"), "edited\n").expect("edit");
        std::fs::write(repo.path().join("new.txt"), "new\n").expect("new");
        assert!(!repo.path().join("hook-ran").exists());

        set_up(repo.path()).expect("setup");
        let read = |name: &str| std::fs::read_to_string(repo.path().join(name)).expect("kept");
        assert_eq!(read("hook-ran"), "1\n", "told it was a branch checkout");
        assert_eq!(
            (read("a.txt"), read("new.txt")),
            ("edited\n".into(), "new\n".into())
        );
        let branch = git::run(repo.path(), ["symbolic-ref", "HEAD"]).expect("branch");
        assert_eq!(branch, "refs/heads/main");
    }

    /// A merge that is resolved and staged, and not committed, is still one
    /// afterwards.
    #[test]
    fn setup_keeps_a_merge_in_progress() {
        let repo = repo();
        let run = |args: &[&str]| git::run(repo.path(), args).expect("git");
        run(&["checkout", "-q", "-b", "side"]);
        std::fs::write(repo.path().join("b.txt"), "b\n").expect("file");
        run(&["add", "b.txt"]);
        run(&["commit", "-q", "-m", "side"]);
        run(&["checkout", "-q", "main"]);
        run(&["merge", "-q", "--no-ff", "--no-commit", "side"]);
        std::fs::write(repo.path().join("a.txt"), "resolved\n").expect("edit");
        run(&["add", "a.txt"]);
        let state = || {
            let git_dir = repo.path().join(".git");
            let read = |name: &str| std::fs::read(git_dir.join(name)).expect(name);
            (
                read("index"),
                read("HEAD"),
                read("MERGE_HEAD"),
                read("MERGE_MSG"),
            )
        };
        let _ = std::fs::remove_file(repo.path().join("hook-ran"));
        let before = state();

        set_up(repo.path()).expect("setup");
        assert!(repo.path().join("hook-ran").exists());
        assert!(
            state() == before,
            "the index, HEAD and the merge are untouched"
        );
        run(&["commit", "-q", "-m", "merged"]);
        let parents = run(&["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(parents.split(' ').count(), 3, "a merge commit: {parents}");
    }

    #[test]
    fn a_hook_that_fails_fails_the_setup() {
        let repo = repo();
        std::fs::write(
            repo.path().join("hooks/post-checkout"),
            "#!/bin/sh\nexit 3\n",
        )
        .expect("hook");
        set_up(repo.path()).expect_err("failed");
    }
}
