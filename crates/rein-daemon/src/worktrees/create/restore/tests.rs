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
                ..rein_protocol::WorktreeSettings::default()
            },
            data.path(),
            None,
        )
        .expect("create");
        created.keep();
        std::fs::write(created.path.join("work.txt"), "work\n").expect("work");
        run(&created.path, &["add", "."]);
        run(&created.path, &["commit", "-q", "-m", "work"]);
        let checkout = checked_out(&created.path, None).expect("a linked worktree");
        let commit = checkout.head.clone().expect("head");
        Self {
            target: Target {
                path: created.path,
                common_dir: PathBuf::from(checkout.common_dir),
                branch: checkout.branch,
                head: checkout.head,
                owner: checkout.owner,
                restoring: None,
                made: None,
                foreign: false,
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

/// A row from before the token still knows the registration it was made with:
/// not a later one of the same name, nor one another folder's create made.
#[test]
fn a_row_without_the_token_knows_its_own_registration() {
    let mut fixture = Fixture::new();
    let admin = worktree_gitdir(&fixture.target.path).expect("admin dir");
    let owner = fixture.target.owner.take().expect("token");
    let at = minted(&owner).expect("a time");
    fixture.target.branch = None;
    assert!(!fixture.target.is_own(), "nothing is known of it");

    let made = |by| {
        Some(Made {
            admin: admin.clone(),
            by,
        })
    };
    fixture.target.made = made(at);
    assert!(fixture.target.is_own());
    fixture.target.made = made(at - 1);
    assert!(!fixture.target.is_own(), "made after the thread");
    fixture.target.made = Some(Made {
        admin: admin.with_extension("other"),
        by: at,
    });
    assert!(!fixture.target.is_own(), "git's name is another's");

    fixture.target.made = made(at);
    let folder = fixture.target.path.clone();
    let (parent, name) = (folder.parent().unwrap(), folder.file_name().unwrap());
    let claim = claim_path(
        parent.parent().unwrap(),
        parent.file_name().unwrap().to_str().unwrap(),
        Path::new(name),
    );
    std::fs::write(claim, "another create").expect("claim");
    assert!(
        !fixture.target.is_own(),
        "the folder's last create is another"
    );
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
    let failed = git::network_unix_tests::with_git(failing, || checked_out(path, None));
    assert_eq!(failed, None);

    run(path, &["checkout", "-q", "--orphan", "fresh"]);
    let unborn = checked_out(path, None).expect("git answers");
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

    // One whose files are there is the thread's, whatever its record says.
    let whole = fixture.restore(None).expect("again");
    assert!(whole.record.is_some());
    assert!(sweep_pending(fixture.data.path(), &in_use).is_empty());
    fixture.assert_back();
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
