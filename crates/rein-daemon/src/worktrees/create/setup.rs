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
        let submodules = self.submodules();
        let done = tokio::task::spawn_blocking(crate::server::checked_worker(move || {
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
                    return crate::server::check_effect().map_err(|e| e.message);
                }
                Err(
                    "something else took the place of the worktree meanwhile, and was left as it is"
                        .to_owned(),
                )
            };
            // A git that does not answer has not said that there is none.
            let project = git::find_repo_of(&path, step_limit())?;
            let project = project.unwrap_or_else(|| begun.common.clone());
            let submodules = submodules(&project);
            // The mark goes last: a setup that fails, or is killed, leaves the
            // code held.
            git::released(|| run_setup(&project, &path, submodules, &still_there, &cancel))?;
            git::release(&begun.admin)?;
            Ok((true, folder))
        }))
        .await
        .map_err(|error| format!("the setup task failed: {error}"))?;
        drop(running);
        done
    }
}

/// Does the steps of [`WorktreeCreator::set_up`] in the worktree of `project` at
/// `path`. The hook runs as for a new worktree, and by itself: a checkout, even
/// of what is there, would end a merge in progress and forget its second
/// parent. After each one `still_there` is
/// asked whether `path` is that checkout yet: nothing is done in another one.
fn run_setup(
    project: &Path,
    path: &Path,
    submodules: rein_protocol::WorktreeSubmodules,
    still_there: &dyn Fn() -> Result<(), String>,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), String> {
    crate::server::check_effect().map_err(|e| e.message)?;
    git::run_new_worktree_hooks(project, path, cancel, LONG_WRITE)
        .map_err(|error| long_step_error("the project's checkout hook", error))?;
    still_there()?;
    init_left_out_submodules(path, submodules, still_there, cancel)?;
    still_there()?;
    fetch_lfs_files(path, cancel)?;
    still_there()
}

/// Checks the submodules out that a held checkout was made without.
/// `still_there` is asked before each clone, whether `dest` is that checkout.
///
/// One that was made by now stays on whatever commit it is on. One that is there
/// in part was cut short, and is not continued (ADR-264).
fn init_left_out_submodules(
    dest: &Path,
    mode: rein_protocol::WorktreeSubmodules,
    still_there: &dyn Fn() -> Result<(), String>,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), String> {
    use rein_protocol::WorktreeSubmodules::{None as Never, Recursive};
    if mode == Never || !dest.join(".gitmodules").is_file() {
        return Ok(());
    }
    let listed = git::run_bytes_with_timeout(dest, ["ls-files", "-s", "-z"], step_limit())?;
    let mut unmade = Vec::new();
    for (name, _) in git::pinned_submodules(&listed) {
        let folder = dest.join(&name);
        let empty = match std::fs::read_dir(&folder) {
            Ok(mut entries) => entries.next().is_none(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(format!("could not read {}: {error}", folder.display())),
        };
        if empty {
            unmade.push(name);
            continue;
        }
        let link = folder.join(".git");
        let repository = Some(link.clone())
            .filter(|link| link.is_dir())
            .or_else(|| git::gitfile_target(&link));
        if !repository.is_some_and(|repository| ownership::has_index(&repository)) {
            return Err(format!(
                "the submodule at {} was cut short, and rein leaves it as it is. Move out what you need and delete that folder first",
                folder.display()
            ));
        }
        if mode == Recursive {
            init_left_out_submodules(&folder, mode, still_there, cancel)?;
        }
    }
    if unmade.is_empty() {
        return Ok(());
    }
    still_there()?;
    init_submodules(dest, mode, unmade.iter().map(PathBuf::as_path), cancel).map(drop)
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
        git::released(|| {
            run_setup(
                repo,
                repo,
                rein_protocol::WorktreeSubmodules::Recursive,
                &|| Ok(()),
                &crate::process_tree::Cancel::new(),
            )
        })
    }

    #[tokio::test]
    async fn revoked_setup_never_runs_the_checkout_hook() {
        let repo = repo();
        let denied = crate::server::Permission::new(|| {
            Err(rein_protocol::ProtoError::plain(
                rein_protocol::ProtoErrorCode::Forbidden,
                "revoked",
            ))
        });
        let result = crate::server::checked_task(Some(denied), async { set_up(repo.path()) }).await;
        assert_eq!(result.unwrap_err(), "revoked");
        assert!(!repo.path().join("hook-ran").exists());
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

    /// A held checkout runs the hook for a person who asks for the setup, and
    /// for nobody else, whichever way it is reached.
    #[test]
    fn only_the_setup_runs_the_hook_of_a_held_checkout() {
        let repo = repo();
        let dir = tempfile::tempdir().expect("dir");
        let linked = dir.path().join("a tree");
        let at = linked.to_str().expect("path");
        git::run(
            repo.path(),
            ["worktree", "add", "-q", "--no-checkout", "-b", "side", at],
        )
        .expect("add");
        let admin = git::registration_of(&linked).expect("registration");
        git::hold(&admin).expect("mark");
        let ran = || std::fs::read_to_string(linked.join("hook-ran")).ok();
        let _ = std::fs::remove_file(linked.join("hook-ran"));
        let cancel = crate::process_tree::Cancel::new();
        let there = || Ok(());
        git::populate_worktree(repo.path(), &linked, &there, &cancel, LONG_WRITE)
            .expect("checkout");
        assert!(linked.join("a.txt").is_file());
        git::run_new_worktree_hooks(repo.path(), &linked, &cancel, LONG_WRITE).expect("nothing");
        assert_eq!(ran(), None);

        let mode = rein_protocol::WorktreeSubmodules::Recursive;
        git::released(|| run_setup(repo.path(), &linked, mode, &there, &cancel)).expect("setup");
        assert_eq!(ran().as_deref(), Some("1\n"));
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
