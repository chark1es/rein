use super::*;

fn run(dir: &Path, args: &[&str]) {
    let output = git::git_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read(dir: &Path, args: &[&str]) -> String {
    git::run(dir, args).expect("git")
}

/// A repository, a data folder, and the worktree a thread got there with one
/// commit of its own.
struct Fixture {
    repo: tempfile::TempDir,
    data: tempfile::TempDir,
    target: Target,
    commit: String,
}

impl Fixture {
    fn new() -> Self {
        let repo = tempfile::tempdir().expect("repo");
        run(repo.path(), &["init", "-q", "-b", "main"]);
        run(
            repo.path(),
            &["config", "user.email", "restore@example.invalid"],
        );
        run(repo.path(), &["config", "user.name", "restore test"]);
        std::fs::write(repo.path().join("a.txt"), "a\n").expect("file");
        run(repo.path(), &["add", "."]);
        run(repo.path(), &["commit", "-q", "-m", "init"]);
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feat/x".into()),
            "",
            &rein_protocol::WorktreeSettings {
                branch_prefix: "rein/".into(),
                location: None,
            },
            data.path(),
            None,
        )
        .expect("create");
        created.keep();
        std::fs::write(created.path.join("work.txt"), "work\n").expect("work");
        run(&created.path, &["add", "."]);
        run(&created.path, &["commit", "-q", "-m", "work"]);
        let (checkout, _) = checked_out(&created.path).expect("a linked worktree");
        let commit = checkout.head.clone().expect("head");
        Self {
            target: Target {
                path: created.path,
                common_dir: PathBuf::from(checkout.common_dir),
                branch: checkout.branch,
                head: checkout.head,
                owner: checkout.owner,
                restoring: None,
                whole: false,
                minted: None,
            },
            repo,
            data,
            commit,
        }
    }

    /// Removes the worktree the way a clear leaves it: no folder, no
    /// registration, the branch kept.
    fn clear(&self) {
        run(
            self.repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                self.target.path.to_str().expect("path"),
            ],
        );
    }

    fn plan(&self) -> Plan {
        plan(&self.target, self.data.path())
    }

    fn blocked(&self) -> String {
        match self.plan().restore {
            WorktreeRestore::Blocked { reason } => reason,
            other => panic!("not blocked: {other:?}"),
        }
    }

    fn restore(&self, commit: Option<&str>) -> Result<CreatedWorktree, RestoreError> {
        restore_blocking(
            &self.target,
            commit,
            self.data.path(),
            |_| rein_protocol::WorktreeSubmodules::Recursive,
            &crate::process_tree::Cancel::new(),
        )
    }

    fn assert_back(&self) {
        let path = &self.target.path;
        assert_eq!(read(path, &["symbolic-ref", "HEAD"]), "refs/heads/feat/x");
        assert_eq!(read(path, &["rev-parse", "HEAD"]), self.commit);
        assert_eq!(read(path, &["status", "--porcelain"]), "");
        assert!(path.join("work.txt").is_file());
    }
}

#[test]
fn a_cleared_worktree_comes_back_with_its_commits() {
    let fixture = Fixture::new();
    fixture.clear();
    assert!(fixture.target.is_missing());
    assert_eq!(fixture.plan().restore, WorktreeRestore::Ready);
    fixture.restore(None).expect("restore").keep();
    fixture.assert_back();
    assert!(
        std::fs::read_dir(pending_dir(fixture.data.path()))
            .expect("records")
            .next()
            .is_none(),
        "no recovery record is left for a sweep to act on"
    );
}

/// A folder deleted by hand leaves git's registration, whose `HEAD` is newer
/// than what the thread recorded.
#[test]
fn a_folder_deleted_by_hand_comes_back_on_the_branch_git_still_names() {
    let mut fixture = Fixture::new();
    fixture.target.branch = Some("older".into());
    std::fs::remove_dir_all(&fixture.target.path).expect("rm -rf");
    fixture.restore(None).expect("restore").keep();
    fixture.assert_back();
}

#[test]
fn a_path_that_exists_is_never_written_to() {
    let fixture = Fixture::new();
    fixture.clear();
    std::fs::create_dir(&fixture.target.path).expect("someone's folder");
    let mine = fixture.target.path.join("mine.txt");
    std::fs::write(&mine, "mine").expect("someone's file");
    assert!(fixture.target.is_missing(), "a folder is no checkout");
    assert!(matches!(
        fixture.restore(None),
        Err(RestoreError::Refused(_))
    ));
    assert_eq!(std::fs::read_to_string(&mine).expect("kept"), "mine");
    assert!(!fixture.target.path.join("a.txt").exists());

    // A file, or a link to nowhere, is something too.
    std::fs::remove_dir_all(&fixture.target.path).expect("remove");
    std::fs::write(&fixture.target.path, "a file").expect("file");
    assert!(fixture.target.is_missing());
    assert!(fixture.blocked().contains("something else is at"));
}

#[test]
fn a_branch_checked_out_elsewhere_stays_there() {
    let fixture = Fixture::new();
    fixture.clear();
    run(fixture.repo.path(), &["checkout", "-q", "feat/x"]);
    let Err(RestoreError::Refused(missing)) = fixture.restore(None) else {
        panic!("the branch was taken");
    };
    let WorktreeRestore::BranchInUse { path } = &missing.restore else {
        panic!("{missing:?}");
    };
    assert_eq!(
        git::norm(Path::new(path)),
        git::norm(fixture.repo.path()),
        "the refusal names the checkout that has it"
    );
    assert_eq!(
        read(fixture.repo.path(), &["symbolic-ref", "HEAD"]),
        "refs/heads/feat/x"
    );
    assert!(!fixture.target.path.exists());

    run(fixture.repo.path(), &["checkout", "-q", "main"]);
    fixture.restore(None).expect("free again").keep();
    fixture.assert_back();
}

/// A deleted branch is made again only when asked, and only at the commit
/// the thread last had there.
#[test]
fn a_deleted_branch_is_offered_at_its_last_commit() {
    let fixture = Fixture::new();
    fixture.clear();
    run(fixture.repo.path(), &["branch", "-q", "-D", "feat/x"]);
    let gone = WorktreeRestore::BranchGone {
        commit: Some(fixture.commit.clone()),
    };
    assert_eq!(fixture.plan().restore, gone);
    assert!(fixture.restore(None).is_err());
    let main = read(fixture.repo.path(), &["rev-parse", "main"]);
    assert!(fixture.restore(Some(&main)).is_err(), "not just any commit");
    assert!(!branch_exists(fixture.repo.path(), "feat/x"));

    fixture
        .restore(Some(&fixture.commit))
        .expect("restore")
        .keep();
    fixture.assert_back();
}

#[test]
fn a_deleted_branch_with_no_known_commit_offers_nothing() {
    let mut fixture = Fixture::new();
    fixture.clear();
    run(fixture.repo.path(), &["branch", "-q", "-D", "feat/x"]);
    fixture.target.head = Some("1".repeat(40));
    assert_eq!(
        fixture.plan().restore,
        WorktreeRestore::BranchGone { commit: None }
    );
    fixture.target.branch = None;
    fixture.target.head = None;
    assert!(fixture.blocked().contains("did not record its branch"));
}

/// Dropping a registration deletes its index, so staged work keeps it.
#[test]
fn a_registration_that_still_holds_work_is_left_alone() {
    let fixture = Fixture::new();
    let path = fixture.target.path.clone();
    std::fs::write(path.join("staged.txt"), "staged\n").expect("file");
    run(&path, &["add", "staged.txt"]);
    let admin = worktree_gitdir(&path).expect("admin dir");
    std::fs::remove_dir_all(&path).expect("rm -rf");
    assert!(fixture.blocked().contains("has staged changes"));
    assert!(fixture.restore(None).is_err());
    assert!(admin.join("index").is_file());
}

#[test]
fn a_locked_registration_is_left_alone() {
    let fixture = Fixture::new();
    let path = fixture.target.path.to_str().expect("path");
    run(fixture.repo.path(), &["worktree", "lock", path]);
    std::fs::remove_dir_all(path).expect("rm -rf");
    assert!(fixture.blocked().contains("locked"));
}

/// Outside rein's data folder, a missing project folder reads as a drive that
/// is not there.
#[test]
fn a_missing_drive_is_not_filled_in() {
    let fixture = Fixture::new();
    fixture.clear();
    std::fs::remove_dir_all(fixture.target.path.parent().expect("parent")).expect("remove");
    assert_eq!(fixture.plan().restore, WorktreeRestore::Ready);
    let elsewhere = tempfile::tempdir().expect("another data folder");
    let WorktreeRestore::Blocked { reason } = plan(&fixture.target, elsewhere.path()).restore
    else {
        panic!("it would have been made");
    };
    assert!(reason.contains("drive"), "{reason}");
}

/// A git that fails or runs out of time says nothing about the commit, so the
/// record keeps the one it has. A branch without a commit has none.
#[cfg(unix)]
#[test]
fn a_commit_git_cannot_read_is_no_new_record() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let path = &fixture.target.path;
    let dir = tempfile::tempdir().expect("script");
    let failing = dir.path().join("git");
    std::fs::write(
        &failing,
        "#!/bin/sh\ncase \"$*\" in *'--verify --quiet HEAD'*) exit 128;; esac\nexec git \"$@\"\n",
    )
    .expect("script");
    std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let failed = git::network_unix_tests::with_git(failing, || checked_out(path));
    assert_eq!(failed, None);

    run(path, &["checkout", "-q", "--orphan", "fresh"]);
    let (unborn, _) = checked_out(path).expect("git answers");
    assert_eq!(unborn.branch.as_deref(), Some("fresh"));
    assert_eq!(unborn.head, None);
}

/// A failed checkout leaves the path free and the branch where it was.
#[test]
fn a_cancelled_restore_keeps_the_branch_and_nothing_else() {
    let fixture = Fixture::new();
    fixture.clear();
    let cancel = crate::process_tree::Cancel::new();
    cancel.cancel();
    let error = restore_blocking(
        &fixture.target,
        None,
        fixture.data.path(),
        |_| rein_protocol::WorktreeSubmodules::Recursive,
        &cancel,
    )
    .expect_err("cancelled");
    assert!(
        matches!(&error, RestoreError::Failed { branch, .. } if branch.as_deref() == Some("feat/x")),
        "{error:?}"
    );
    assert!(!fixture.target.path.exists());
    assert_eq!(
        read(fixture.repo.path(), &["rev-parse", "refs/heads/feat/x"]),
        fixture.commit
    );
    fixture.restore(None).expect("again").keep();
    fixture.assert_back();
}

/// The thread uses the path all along, so its use alone must not make the
/// sweep keep a checkout that was killed before its files were written.
#[test]
fn a_restore_killed_before_its_checkout_is_swept() {
    let fixture = Fixture::new();
    fixture.clear();
    let restored = fixture.restore(None).expect("restore");
    let admin = restored.registration.clone().expect("registration");
    let in_use = [fixture.target.path.display().to_string()];
    std::fs::remove_file(admin.join("index")).expect("as before the checkout");
    assert_eq!(
        sweep_pending(fixture.data.path(), &in_use),
        std::slice::from_ref(&fixture.target.path)
    );
    assert!(fixture.target.is_missing());
    assert!(branch_exists(fixture.repo.path(), "feat/x"));

    // One whose files are there is the thread's, whatever its record says, and
    // whether or not the thread is still there.
    for in_use in [&in_use[..], &[]] {
        let whole = fixture.restore(None).expect("again");
        assert!(whole.record.is_some());
        assert!(sweep_pending(fixture.data.path(), in_use).is_empty());
        fixture.assert_back();
        fixture.clear();
    }
}

/// A restore that fails after its files were written goes only as far as it is
/// rein's: what a person saved there meanwhile stays, and the error says where.
#[cfg(unix)]
#[test]
fn a_failed_restore_leaves_what_a_person_saved_meanwhile() {
    use std::os::unix::fs::PermissionsExt;
    for saved in [false, true] {
        let fixture = Fixture::new();
        fixture.clear();
        let hook = fixture.repo.path().join(".git/hooks/post-checkout");
        let save = if saved {
            "echo mine > notes.md"
        } else {
            "true"
        };
        std::fs::write(&hook, format!("#!/bin/sh\n{save}\nexit 1\n")).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let error = fixture.restore(None).expect_err("the hook fails");
        let RestoreError::Failed { error, .. } = error else {
            panic!("{error:?}");
        };
        let path = &fixture.target.path;
        assert_eq!(path.join("notes.md").is_file(), saved, "{error}");
        assert_eq!(path.exists(), saved, "{error}");
        assert_eq!(error.contains("was left there"), saved, "{error}");
        assert_eq!(error.contains("notes.md"), saved, "{error}");
    }
}

/// Git gives a cleared worktree's record name to the next one of the same
/// folder name, so a link at the old path shows the very identity the thread
/// recorded. Its files are still another worktree's, never to be rewound.
#[cfg(unix)]
#[test]
fn a_link_with_the_recorded_identity_is_not_the_threads_worktree() {
    let fixture = Fixture::new();
    let path = &fixture.target.path;
    let recorded = git::linked_identity(path).expect("identity");
    assert_eq!(
        identity_now(Some(&fixture.target), path).as_ref(),
        Some(&recorded)
    );
    fixture.clear();
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let other = elsewhere.path().join(path.file_name().expect("name"));
    run(
        fixture.repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            other.to_str().expect("path"),
        ],
    );
    std::os::unix::fs::symlink(&other, path).expect("link");
    assert_eq!(git::linked_identity(path).as_ref(), Some(&recorded));
    assert_eq!(identity_now(Some(&fixture.target), path), None);
}

impl Fixture {
    /// Adds the repository of `library` as a submodule at each of `paths`, in
    /// the thread's worktree.
    fn add_submodules(&self, library: &Path, paths: &[&str]) {
        let url = library.to_str().expect("path");
        let add = [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
        ];
        for path in paths {
            run(&self.target.path, &[&add[..], &[url, path]].concat());
        }
        run(&self.target.path, &["commit", "-q", "-m", "submodules"]);
    }

    fn admin(&self) -> PathBuf {
        git::checkout_at(&self.target.path).expect("checkout").admin
    }

    fn finish(&self) -> Result<(), RestoreError> {
        self.finish_with(rein_protocol::WorktreeSubmodules::Recursive)
    }

    fn finish_with(&self, mode: rein_protocol::WorktreeSubmodules) -> Result<(), RestoreError> {
        let target = Target {
            restoring: self.target.owner.clone(),
            ..self.target.clone()
        };
        finish_blocking(&target, |_| mode, &crate::process_tree::Cancel::new())
    }
}

/// A commit in a submodule is only in the repository git keeps for it with the
/// worktree's registration, also when the worktree's folder was deleted. So no
/// restore drops that registration: it says how to give it up, and then goes on.
#[test]
fn a_registration_that_keeps_a_submodules_commit_is_left_alone() {
    let fixture = Fixture::new();
    let library = Fixture::new();
    fixture.add_submodules(library.repo.path(), &["library"]);
    let path = &fixture.target.path;
    let inside = path.join("library");
    run(
        &inside,
        &["config", "user.email", "restore@example.invalid"],
    );
    run(&inside, &["config", "user.name", "restore test"]);
    run(&inside, &["checkout", "-q", "-b", "mine"]);
    run(
        &inside,
        &["commit", "-q", "--allow-empty", "-m", "only here"],
    );
    let commit = read(&inside, &["rev-parse", "HEAD"]);
    let kept = fixture.admin().join("modules/library");
    std::fs::remove_dir_all(path).expect("deleted by hand");

    let reason = fixture.blocked();
    assert!(reason.contains("contains submodules"), "{reason}");
    let command = format!("git worktree remove --force {}", path.display());
    assert!(reason.contains(&command), "{reason}");
    fixture.restore(None).expect_err("it is kept");
    // Its own record names the folder that is gone.
    let git_dir = format!("--git-dir={}", kept.display());
    let bare = ["--work-tree=.", &git_dir, "rev-parse"];
    let read_kept = |what: &str| read(fixture.repo.path(), &[&bare[..], &[what]].concat());
    assert_eq!(read_kept("refs/heads/mine"), commit);
    assert_eq!(read_kept(&format!("{commit}^{{commit}}")), commit);

    fixture.clear();
    assert_eq!(fixture.plan().restore, WorktreeRestore::Ready);
}

/// A restore that was cut short checks out just the submodules that never were,
/// whatever pattern their names make, and whatever a killed git left of them. One
/// with files in it is named first, and what the message says to do is enough.
#[test]
fn only_submodules_never_checked_out_are_finished() {
    const UNMADE: &str = "lib[1]";
    let library = Fixture::new();
    for left in ["nothing", "gitfile", "files"] {
        let fixture = Fixture::new();
        fixture.add_submodules(library.repo.path(), &[UNMADE, "lib1"]);
        let path = &fixture.target.path;
        let (unmade, made) = (path.join(UNMADE), path.join("lib1"));
        run(&made, &["config", "user.email", "restore@example.invalid"]);
        run(&made, &["config", "user.name", "restore test"]);
        run(&made, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        std::fs::write(made.join("a.txt"), "mine\n").expect("edit");
        let head = read(&made, &["rev-parse", "HEAD"]);

        let admin = fixture.admin().join("modules").join(UNMADE);
        if left == "nothing" {
            std::fs::remove_dir_all(&admin).expect("never cloned");
            std::fs::remove_dir_all(&unmade).expect("remove");
            std::fs::create_dir(&unmade).expect("as git leaves it");
        } else {
            std::fs::rename(admin.join("index"), admin.join("index.lock")).expect("killed");
            if left == "gitfile" {
                std::fs::remove_file(unmade.join("a.txt")).expect("remove");
            }
        }
        if left == "files" {
            let (error, _) = fixture.finish().expect_err("cut short").explain();
            assert!(error.contains(&unmade.display().to_string()), "{error}");
            assert!(unmade.join("a.txt").is_file(), "{error}");
            std::fs::remove_dir_all(&unmade).expect("as the message says");
        }
        fixture
            .finish()
            .unwrap_or_else(|error| panic!("{left}: {error:?}"));
        assert!(unmade.join("a.txt").is_file(), "{left}");
        assert_eq!(read(&unmade, &["status", "--porcelain"]), "", "{left}");
        let edited = std::fs::read_to_string(made.join("a.txt")).expect("read");
        assert_eq!(edited, "mine\n", "{left}");
        assert_eq!(read(&made, &["rev-parse", "HEAD"]), head, "{left}");
    }
}

/// A ref that only the worktree has goes with git's record of it, so a message
/// sent after the folder was deleted by hand does not take it along.
#[test]
fn a_registration_with_a_ref_of_its_own_is_left_alone() {
    let fixture = Fixture::new();
    let path = &fixture.target.path;
    run(path, &["checkout", "-q", "--detach"]);
    run(path, &["commit", "-q", "--allow-empty", "-m", "only here"]);
    let commit = read(path, &["rev-parse", "HEAD"]);
    run(path, &["update-ref", "refs/worktree/keep", "HEAD"]);
    run(path, &["checkout", "-q", "feat/x"]);
    let admin = fixture.admin();
    std::fs::remove_dir_all(path).expect("deleted by hand");

    let reason = fixture.blocked();
    assert!(reason.contains("refs/worktree/keep"), "{reason}");
    fixture.restore(None).expect_err("it is kept");
    let git_dir = format!("--git-dir={}", admin.display());
    let kept = [git_dir.as_str(), "rev-parse", "refs/worktree/keep"];
    assert_eq!(read(fixture.repo.path(), &kept), commit);

    run(fixture.repo.path(), &[kept[0], "update-ref", "-d", kept[2]]);
    fixture.restore(None).expect("nothing is left in it").keep();
    fixture.assert_back();
}

/// Git writes the link and the repository of a submodule when its clone begins.
/// Killed there, every later git takes it for cloned and fails. The next message
/// clones it again.
#[test]
fn a_submodule_killed_during_its_clone_is_cloned_again() {
    let library = Fixture::new();
    for folder_gone in [false, true] {
        let fixture = Fixture::new();
        fixture.add_submodules(library.repo.path(), &["vendor/lib"]);
        let path = &fixture.target.path;
        let inside = path.join("vendor/lib");
        let repository = fixture.admin().join("modules/vendor/lib");
        // As git 2.56 leaves it, killed while it fetches.
        std::fs::remove_dir_all(&repository).expect("remove");
        let half = tempfile::tempdir().expect("half");
        run(half.path(), &["init", "-q", "--bare", "."]);
        std::fs::rename(half.path(), &repository).expect("half cloned");
        std::fs::write(repository.join("HEAD"), "ref: refs/heads/.invalid\n").expect("HEAD");
        std::fs::remove_file(inside.join("a.txt")).expect("no files yet");
        if folder_gone {
            std::fs::remove_dir_all(&inside).expect("remove");
        }
        fixture
            .finish()
            .unwrap_or_else(|error| panic!("folder gone {folder_gone}: {error:?}"));
        assert!(inside.join("a.txt").is_file(), "folder gone {folder_gone}");
        assert_eq!(read(&inside, &["status", "--porcelain"]), "");
    }
}

/// With only the repository's own submodules to check out, the ones inside them
/// are none of the restore's.
#[test]
fn a_restore_touches_nothing_in_the_submodules_it_does_not_make() {
    let inner = Fixture::new();
    let library = Fixture::new();
    library.add_submodules(inner.repo.path(), &["inner"]);
    let library_repo = library.target.path.clone();
    let fixture = Fixture::new();
    fixture.add_submodules(&library_repo, &["made", "unmade"]);
    let path = &fixture.target.path;
    let allow = "protocol.file.allow=always";
    let update = ["-c", allow, "submodule", "--quiet", "update", "--init"];
    run(&path.join("made"), &update);
    let modules = fixture.admin().join("modules");
    let nested = modules.join("made/modules/inner");
    std::fs::rename(nested.join("index"), nested.join("index.lock")).expect("a candidate index");
    let before = std::fs::read(nested.join("index.lock")).expect("lock");
    std::fs::remove_dir_all(modules.join("unmade")).expect("never cloned");
    std::fs::remove_dir_all(path.join("unmade")).expect("remove");

    fixture
        .finish_with(rein_protocol::WorktreeSubmodules::TopLevel)
        .expect("finish");
    assert!(path.join("unmade/a.txt").is_file());
    let after = std::fs::read(nested.join("index.lock")).expect("still there");
    assert_eq!(after, before);
}

/// Whose a new worktree is does not depend on git's answer in time, only on what
/// rein wrote into it: the thread gets its record without the commit.
#[cfg(unix)]
#[test]
fn a_new_worktree_is_the_threads_when_git_does_not_answer() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fixture.clear();
    let created = fixture.restore(None).expect("restore");
    let (whole, identity) = created.accept().expect("its own");
    assert_eq!(whole.head.as_ref(), Some(&fixture.commit));
    let dir = tempfile::tempdir().expect("script");
    let failing = dir.path().join("git");
    std::fs::write(&failing, "#!/bin/sh\nexit 128\n").expect("script");
    std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let unread = git::network_unix_tests::with_git(failing, || created.accept());
    let (checkout, same) = unread.expect("its own");
    assert_eq!(same, identity);
    assert_eq!(checkout.owner, created.owner());
    assert_eq!(
        checkout,
        ThreadCheckout {
            head: None,
            ..whole
        }
    );
}
