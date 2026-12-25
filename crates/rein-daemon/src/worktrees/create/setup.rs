//! Running what a stranger's checkout was made without (ADR-266).

use super::restore::{FolderHold, Target};
use super::*;

/// A setup that a person asked for, from the press to its record. Another one
/// for the same folder is refused until this is dropped.
pub(crate) struct AskedSetup {
    asked: Arc<std::sync::Mutex<std::collections::BTreeSet<PathBuf>>>,
    path: PathBuf,
}

impl Drop for AskedSetup {
    fn drop(&mut self) {
        lock(&self.asked).remove(&self.path);
    }
}

impl WorktreeCreator {
    /// Claims the setup of the worktree at `path` for one request; `None`
    /// while another one runs it.
    pub(crate) fn ask_setup(&self, path: &Path) -> Option<AskedSetup> {
        lock(&self.asked)
            .insert(path.to_path_buf())
            .then(|| AskedSetup {
                asked: Arc::clone(&self.asked),
                path: path.to_path_buf(),
            })
    }

    /// Runs the post-checkout hook, checks the submodules out and fetches the
    /// Git LFS files in the worktree `target`, for a person who asked, and
    /// then stops holding its code back. `false` when it is not there:
    /// whatever took its place is not what they asked about. The index, the
    /// branch and an unfinished merge stay as they are.
    ///
    /// `target` is read under `folder`, the hold on its path, which comes back
    /// for the caller to record the setup under: neither a cleanup, a restore
    /// nor another setup may come in between.
    pub(crate) async fn set_up(
        &self,
        folder: FolderHold,
        target: Target,
    ) -> Result<(bool, FolderHold), String> {
        let admission = self.admit()?;
        let running = self.pending.running();
        let cancel = running.cancel.clone();
        let project_config = self.project_config.clone();
        let done = tokio::task::spawn_blocking(move || {
            // Held to the end even when nobody waits for the answer any more.
            let (folder, _admission) = (folder, admission);
            if target.is_missing() {
                return Ok((false, folder));
            }
            let path = target.path;
            // Nothing to release would leave it held with no way out of it.
            let begun = git::checkout_at(&path)
                .ok_or("could not read which repository the checkout belongs to")?;
            let identity = ownership::identity(&begun.admin);
            let still_there = || {
                let now = git::checkout_at(&path);
                if identity.is_some()
                    && now.as_ref() == Some(&begun)
                    && ownership::identity(&begun.admin) == identity
                {
                    return Ok(());
                }
                Err(
                    "something else took the place of the worktree meanwhile, and was left as it is"
                        .to_owned(),
                )
            };
            let submodules = match project_config {
                Some(store) => {
                    let project = git::find_repo_of(&path, step_limit())?;
                    let project = project.as_deref().unwrap_or(&path);
                    ProjectWorktreeOptions::resolve(&store, project).submodules
                }
                None => Default::default(),
            };
            // The mark goes last: a setup that fails, or is killed, leaves the
            // code held.
            git::released(|| run_setup(&path, submodules, &still_there, &cancel))?;
            git::release(&begun.admin)?;
            Ok((true, folder))
        })
        .await
        .map_err(|error| format!("the setup task failed: {error}"))?;
        drop(running);
        done
    }
}

/// Does the steps of [`WorktreeCreator::set_up`]. After each one `still_there` is
/// asked whether `path` is that checkout yet: nothing is done in another one.
fn run_setup(
    path: &Path,
    submodules: rein_protocol::WorktreeSubmodules,
    still_there: &dyn Fn() -> Result<(), String>,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), String> {
    run_checkout_hook(path, cancel)?;
    still_there()?;
    restore::init_unmade_submodules(path, submodules, still_there, cancel)?;
    still_there()?;
    fetch_lfs_files(path, cancel)?;
    still_there()
}

/// Runs the post-checkout hook as a checkout of `HEAD` would, without one: a
/// checkout, even of what is there, ends a merge in progress and forgets its
/// second parent.
fn run_checkout_hook(path: &Path, cancel: &crate::process_tree::Cancel) -> Result<(), String> {
    run_checkout_hook_with(git::has_hook_command(path), path, cancel)
}

/// Finds the hook and runs it, for a git older than 2.36, which has no `git
/// hook`. As an alias, so git itself sets the hook's folder, environment and
/// shell, on Windows too. It adds the arguments.
const HOOK_ALIAS: &str = r#"alias.rein-post-checkout=!hook=$(git rev-parse --git-path hooks/post-checkout) || exit; [ -x "$hook" ] || exit 0; case $hook in */*) ;; *) hook=./$hook ;; esac; "$hook""#;

fn run_checkout_hook_with(
    has_hook_command: bool,
    path: &Path,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), String> {
    let head = git::run_with_timeout(path, ["rev-parse", "HEAD"], step_limit())?;
    let mut hook = git::command_in(path);
    if has_hook_command {
        hook.args(["hook", "run", "--ignore-missing", "post-checkout", "--"]);
    } else {
        hook.args(["-c", HOOK_ALIAS, "rein-post-checkout"]);
    }
    hook.args([&head, &head, "1"]);
    git::run_long_write(&mut hook, cancel, LONG_WRITE)
        .and_then(git::into_text)
        .map(drop)
        .map_err(|error| long_step_error("the project's checkout hook", error))
}

/// Fetches the Git LFS files, which are pointers so far, when the person's git
/// does that at a checkout. A file somebody changed stays. A git that cannot
/// say whether there are any fails the setup: the pointers may still be there.
fn fetch_lfs_files(path: &Path, cancel: &crate::process_tree::Cancel) -> Result<(), String> {
    let owed = owes_lfs_files(path).map_err(|error| {
        format!("could not tell whether there are Git LFS files to fetch: {error}")
    })?;
    if !owed {
        return Ok(());
    }
    let mut pull = git::network_command(path, true, git::uses_default_ssh(path));
    pull.args(["lfs", "pull"]);
    git::run_long_write(&mut pull, cancel, LONG_WRITE)
        .and_then(git::into_text)
        .map(drop)
        .map_err(|error| long_step_error("fetching the Git LFS files", error))
}

/// Whether a checkout by the person's git would have fetched Git LFS files.
fn owes_lfs_files(path: &Path) -> Result<bool, String> {
    let limit = step_limit();
    let command = |key| git::config_value(path, key, limit);
    // Git runs the first of the two that is set.
    let mut filter = command("filter.lfs.process")?;
    if filter.is_none() {
        filter = command("filter.lfs.smudge")?;
    }
    // `git lfs install --skip-smudge`: a checkout leaves the pointers.
    if filter.is_none_or(|filter| filter.split_whitespace().any(|word| word == "--skip")) {
        return Ok(false);
    }
    let files = ["ls-files", "--", ":(top,attr:filter=lfs)"];
    Ok(!git::run_with_timeout(path, files, limit)?.is_empty())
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
            &|| Ok(()),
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

    /// The hook runs the same way with a git that has no `git hook`: in the top
    /// folder, with the same arguments and repository, wherever the hook is.
    #[test]
    fn the_hook_runs_with_an_older_git_too() {
        let repo = repo();
        let run = |args: &[&str]| git::run(repo.path(), args).expect("git");
        let linked = tempfile::tempdir().expect("linked");
        let linked = linked.path().join("a tree");
        std::fs::write(
            repo.path().join("hooks/post-checkout"),
            "#!/bin/sh\n{ pwd; echo \"$@\"; echo \"$GIT_DIR\"; git rev-parse --absolute-git-dir; } > hook-ran\n",
        )
        .expect("hook");
        run(&["commit", "-qam", "hook"]);
        let at = linked.to_str().expect("path");
        run(&["worktree", "add", "-q", "-b", "side", at]);
        let cancel = crate::process_tree::Cancel::new();
        let ran = |new: bool| {
            let _ = std::fs::remove_file(linked.join("hook-ran"));
            run_checkout_hook_with(new, &linked, &cancel).expect("hook");
            std::fs::read_to_string(linked.join("hook-ran")).ok()
        };
        let old = ran(false);
        assert!(
            old.as_deref().is_some_and(|ran| ran.contains(" 1\n")),
            "{old:?}"
        );
        if git::has_hook_command(repo.path()) {
            assert_eq!(old, ran(true));
        }

        run(&["config", "core.hooksPath", "my hooks"]);
        assert_eq!(ran(false), None, "there is none");
        std::fs::rename(linked.join("hooks"), linked.join("my hooks")).expect("move");
        assert_eq!(ran(false), old);
        std::fs::write(linked.join("my hooks/post-checkout"), "#!/bin/sh\nexit 3\n").expect("hook");
        run_checkout_hook_with(false, &linked, &cancel).expect_err("it failed");
    }

    /// `git lfs install --skip-smudge` leaves the pointers at a checkout.
    #[test]
    fn lfs_files_are_not_fetched_for_a_person_who_skips_them() {
        let repo = repo();
        let run = |args: &[&str]| git::run(repo.path(), args).expect("git");
        std::fs::write(repo.path().join(".gitattributes"), "*.txt filter=lfs\n").expect("file");
        let owed = || owes_lfs_files(repo.path()).expect("known");
        run(&["config", "filter.lfs.smudge", "git-lfs smudge -- %f"]);
        run(&[
            "config",
            "filter.lfs.process",
            "git-lfs filter-process --skip",
        ]);
        assert!(!owed(), "git runs `process` where both are set");
        run(&["config", "filter.lfs.process", "git-lfs filter-process"]);
        assert!(owed());
    }

    /// A git that cannot say whether there are files to fetch, or whether the
    /// person's git fetches them, has not said that there are none.
    #[test]
    fn a_failed_look_for_lfs_files_fails_the_setup() {
        let repo = repo();
        let run = |args: &[&str]| git::run(repo.path(), args).expect("git");
        let git_dir = repo.path().join(".git");
        set_up(repo.path()).expect("no filter is set");

        run(&["config", "filter.lfs.smudge", "cat"]);
        set_up(repo.path()).expect("no file has the filter");
        let index = std::fs::read(git_dir.join("index")).expect("index");
        std::fs::write(git_dir.join("index"), "junk").expect("break");
        let error = set_up(repo.path()).expect_err("the listing failed");
        assert!(error.contains("Git LFS"), "{error}");
        std::fs::write(git_dir.join("index"), index).expect("mend");
        set_up(repo.path()).expect("mended");

        let config = std::fs::read_to_string(git_dir.join("config")).expect("config");
        std::fs::write(git_dir.join("config"), format!("{config}[broken")).expect("break");
        fetch_lfs_files(repo.path(), &crate::process_tree::Cancel::new())
            .expect_err("the config could not be read");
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
