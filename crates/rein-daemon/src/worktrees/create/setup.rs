//! Running what a stranger's checkout was made without (ADR-266).

use super::restore::Target;
use super::*;

impl WorktreeCreator {
    /// Runs the post-checkout hook and checks the submodules out in the
    /// worktree `target`, as a new worktree's create does, for a person who
    /// asked. `false` when it is not there: whatever took its place is not
    /// what they asked about. The files and the branch stay as they are.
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
            run_setup(&path, submodules, &cancel).map(|()| true)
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
    // Checking `HEAD` out where it is changes no file and no branch, and
    // runs the hook.
    checkout(path, "HEAD", false, cancel)?;
    if submodules != rein_protocol::WorktreeSubmodules::None && path.join(".gitmodules").is_file() {
        init_submodules(path, submodules, cancel)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// The hook runs, and the work in the checkout stays: its edits, its new
    /// files and its branch.
    #[test]
    fn setup_runs_the_hook_and_keeps_the_work() {
        let repo = tempfile::tempdir().expect("repo");
        let run = |args: &[&str]| git::run(repo.path(), args).expect("git");
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "setup@example.invalid"]);
        run(&["config", "user.name", "setup test"]);
        run(&["config", "core.hooksPath", "hooks"]);
        std::fs::create_dir(repo.path().join("hooks")).expect("hooks");
        let hook = repo.path().join("hooks/post-checkout");
        std::fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("mode");
        std::fs::write(repo.path().join("a.txt"), "a\n").expect("file");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        std::fs::write(repo.path().join("a.txt"), "edited\n").expect("edit");
        std::fs::write(repo.path().join("new.txt"), "new\n").expect("new");
        assert!(!repo.path().join("hook-ran").exists());

        run_setup(
            repo.path(),
            rein_protocol::WorktreeSubmodules::Recursive,
            &crate::process_tree::Cancel::new(),
        )
        .expect("setup");
        assert!(repo.path().join("hook-ran").exists());
        let read = |name: &str| std::fs::read_to_string(repo.path().join(name)).expect("kept");
        assert_eq!(
            (read("a.txt"), read("new.txt")),
            ("edited\n".into(), "new\n".into())
        );
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/main");
    }
}
