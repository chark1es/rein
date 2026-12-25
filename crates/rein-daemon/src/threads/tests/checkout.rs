//! Threads whose worktree was removed (ADR-264).

use rein_protocol::WorktreeRestore;

use super::*;

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A thread that finished a turn on `feat/x`, in the worktree rein made for
/// it, with one commit there.
struct Fixture {
    repo: tempfile::TempDir,
    _data: tempfile::TempDir,
    /// The data folder, as the creator has it.
    root: std::path::PathBuf,
    creator: Arc<crate::worktrees::create::WorktreeCreator>,
    manager: ThreadManager,
    events: broadcast::Receiver<WireEvent>,
    thread_id: ThreadId,
    turn_id: TurnId,
    path: std::path::PathBuf,
    starts: rein_harness::SessionStarts,
}

impl Fixture {
    async fn new() -> Self {
        let data = tempfile::tempdir().expect("data");
        // Without links, which a temporary folder may be behind.
        let root = crate::worktrees::git::norm(data.path());
        Self::in_data(data, root).await
    }

    /// With the worktrees in the data folder `root`, which `data` holds.
    async fn in_data(data: tempfile::TempDir, root: std::path::PathBuf) -> Self {
        let repo = worktree_repo();
        let (harness, starts) = FakeHarness::new().with_session_starts();
        let manager = open_test_manager(harness, HostId::new("host_test")).await;
        let creator = Arc::new(crate::worktrees::create::WorktreeCreator::new(
            root.clone(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        ));
        manager.set_worktree_creator(Arc::clone(&creator));
        let mut events = manager.subscribe();
        let mut request = new_thread(HostId::new("host_test"), repo.path(), "start");
        request.worktree = Some(rein_protocol::WorktreeRequest::Named("feat/x".into()));
        let created = manager.create_thread(request).await.expect("thread");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        let path = std::path::PathBuf::from(&created.summary.workspace_path);
        std::fs::write(path.join("work.txt"), "work\n").expect("work");
        git(&path, &["add", "."]);
        git(&path, &["commit", "-q", "-m", "work"]);
        manager.note_checkout(&created.thread_id).await;
        Self {
            repo,
            _data: data,
            root,
            creator,
            manager,
            events,
            thread_id: created.thread_id,
            turn_id: created.turn_id,
            path,
            starts,
        }
    }

    /// What clearing the worktree in Settings leaves.
    fn clear(&self) {
        let path = self.path.to_str().expect("path");
        git(self.repo.path(), &["worktree", "remove", "--force", path]);
        assert!(!self.path.exists());
    }

    /// Leaves the thread's row as a version before the record wrote it.
    async fn forget_checkout(&self) {
        let handle = self.manager.inner.handle(&self.thread_id).await;
        handle.expect("thread").lock().await.meta.checkout = None;
    }

    async fn meta(&self, thread_id: &ThreadId) -> ThreadMeta {
        self.manager.thread_meta(thread_id).await.expect("meta")
    }

    /// Waits until nothing of a restore is left to do.
    async fn finished(&self) {
        for _ in 0..500 {
            let checkout = self.meta(&self.thread_id).await.checkout;
            if checkout.expect("record").restoring.is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the restore was never finished");
    }

    /// The reason the thread's worktree cannot come back.
    async fn blocked(&self) -> String {
        match self.manager.missing_worktree(&self.thread_id).await {
            Some(rein_protocol::MissingWorktree {
                restore: WorktreeRestore::Blocked { reason },
                ..
            }) => reason,
            other => panic!("not blocked: {other:?}"),
        }
    }

    /// Every worktree git has registered, with its branch and commit.
    fn registered(&self) -> String {
        crate::worktrees::git::run(self.repo.path(), ["worktree", "list", "--porcelain"])
            .expect("list")
    }

    async fn send(&mut self) -> TurnStatus {
        self.manager
            .send_message(&self.thread_id, "go on".into(), Vec::new())
            .await
            .expect("send");
        next_turn_status(&mut self.events).await
    }
}

#[tokio::test]
async fn a_message_brings_a_removed_worktree_back() {
    let mut fixture = Fixture::new().await;
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&told);
    fixture.manager.set_worktree_restored(Arc::new(
        move |thread_id: ThreadId, path: std::path::PathBuf| {
            seen.lock().unwrap().push((thread_id, path));
        },
    ));
    fixture.clear();
    let missing = fixture
        .manager
        .missing_worktree(&fixture.thread_id)
        .await
        .expect("missing");
    assert_eq!(missing.restore, WorktreeRestore::Ready);
    assert_eq!(missing.branch.as_deref(), Some("feat/x"));

    assert_eq!(fixture.send().await, TurnStatus::Completed);
    assert!(fixture.path.join("work.txt").is_file());
    assert!(
        fixture
            .manager
            .missing_worktree(&fixture.thread_id)
            .await
            .is_none()
    );
    let summary = fixture
        .manager
        .thread_summary(&fixture.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.branch.as_deref(), Some("feat/x"));
    assert_eq!(
        *told.lock().unwrap(),
        [(fixture.thread_id.clone(), fixture.path.clone())]
    );
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_deleted_branch_fails_the_turn_until_the_person_makes_it_again() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    git(fixture.repo.path(), &["branch", "-q", "-D", "feat/x"]);
    assert_eq!(fixture.send().await, TurnStatus::Failed);
    assert!(!fixture.path.exists());

    let missing = fixture
        .manager
        .missing_worktree(&fixture.thread_id)
        .await
        .expect("missing");
    let WorktreeRestore::BranchGone {
        commit: Some(commit),
    } = missing.restore
    else {
        panic!("{missing:?}");
    };
    fixture
        .manager
        .restore_worktree(&fixture.thread_id, Some(commit))
        .await
        .expect("restore");
    assert!(fixture.path.join("work.txt").is_file());
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    fixture.manager.shutdown().await;
}

/// Whatever took the removed checkout's place is not the thread's: nothing
/// runs in it, a request to restore says so, and it is left as it is.
#[tokio::test]
async fn a_folder_in_the_worktrees_place_is_never_worked_in() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    let path = fixture.path.clone();
    let repo = fixture.repo.path().to_path_buf();
    let started = fixture.starts.get().len();
    let sibling = repo.join("sibling");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sibling",
            sibling.to_str().expect("path"),
        ],
    );
    type Fill<'a> = &'a dyn Fn(&Path);
    let fills: [(&str, Fill<'_>); 4] = [
        ("an empty folder", &|_| {}),
        ("a build's output", &|path| {
            std::fs::write(path.join("out.js"), "x").expect("file");
        }),
        ("another repository", &|path| git(path, &["init", "-q"])),
        ("a copy of another worktree", &|path| {
            std::fs::copy(sibling.join(".git"), path.join(".git")).expect("copy");
        }),
    ];
    for (what, fill) in fills {
        std::fs::create_dir(&path).expect("folder");
        fill(&path);
        let entries = || std::fs::read_dir(&path).expect("folder").count();
        let before = entries();
        let missing = fixture
            .manager
            .missing_worktree(&fixture.thread_id)
            .await
            .unwrap_or_else(|| panic!("{what} passed for the worktree"));
        assert!(
            matches!(&missing.restore, WorktreeRestore::Blocked { reason }
                if reason.contains("something else is at")),
            "{what}: {missing:?}"
        );
        let error = fixture
            .manager
            .restore_worktree(&fixture.thread_id, None)
            .await
            .expect_err(what);
        assert!(
            error.to_string().contains("something else is at"),
            "{error}"
        );
        assert_eq!(fixture.send().await, TurnStatus::Failed, "{what}");
        assert_eq!(fixture.starts.get().len(), started, "{what}");
        assert_eq!(entries(), before, "{what}");
        std::fs::remove_dir_all(&path).expect("remove");
    }
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    assert!(path.join("work.txt").is_file());
    fixture.manager.shutdown().await;
}

/// A link to another checkout of the same repository, in the worktree's place
/// or in that of a folder above it, is not the thread's: nothing runs there,
/// and nothing about it is recorded.
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_another_checkout_is_never_worked_in() {
    use std::os::unix::fs::symlink;

    let mut fixture = Fixture::new().await;
    fixture.clear();
    let path = fixture.path.clone();
    let repo = fixture.repo.path().to_path_buf();
    let started = fixture.starts.get().len();
    // The same last name: git gives it the removed checkout's record name.
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let sibling = elsewhere.path().join(path.file_name().expect("name"));
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sibling",
            sibling.to_str().expect("path"),
        ],
    );
    let parent = path.parent().expect("parent").to_path_buf();
    let aside = parent.with_extension("aside");
    for above in [false, true] {
        if above {
            std::fs::rename(&parent, &aside).expect("aside");
            symlink(elsewhere.path(), &parent).expect("link");
        } else {
            symlink(&sibling, &path).expect("link");
        }
        assert!(path.join(".git").is_file(), "the sibling shows there");

        let missing = fixture
            .manager
            .missing_worktree(&fixture.thread_id)
            .await
            .unwrap_or_else(|| panic!("above {above}: the link passed for the worktree"));
        assert!(
            matches!(&missing.restore, WorktreeRestore::Blocked { reason }
                if reason.contains("something else is at")),
            "above {above}: {missing:?}"
        );
        fixture
            .manager
            .restore_worktree(&fixture.thread_id, None)
            .await
            .expect_err("nothing is restored through it");
        fixture.manager.note_checkout(&fixture.thread_id).await;
        assert_eq!(fixture.send().await, TurnStatus::Failed, "above {above}");
        assert_eq!(fixture.starts.get().len(), started, "above {above}");
        assert!(!sibling.join("work.txt").exists());

        if above {
            std::fs::remove_file(&parent).expect("unlink");
            std::fs::rename(&aside, &parent).expect("back");
        } else {
            std::fs::remove_file(&path).expect("unlink");
        }
    }
    // Its own branch, not the sibling's.
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    assert!(path.join("work.txt").is_file());
    fixture.manager.shutdown().await;
}

/// A link above the path that leads to where another worktree is, or was, gives
/// the thread nothing of it: not its folder, its branch or its registration.
/// Neither the name git reuses nor the same branch makes it the thread's.
#[cfg(unix)]
#[tokio::test]
async fn a_redirected_parent_never_leads_to_a_siblings_worktree() {
    use std::os::unix::fs::symlink;

    for (older_row, folder_gone, branch) in [
        (false, false, "sibling"),
        (false, false, "feat/x"),
        (false, true, "sibling"),
        (false, true, "feat/x"),
        (true, false, "sibling"),
        (true, false, "feat/x"),
        (true, true, "sibling"),
        (true, true, "feat/x"),
    ] {
        let case = format!("older row {older_row}, folder gone {folder_gone}, on {branch}");
        let mut fixture = Fixture::new().await;
        if older_row {
            fixture.forget_checkout().await;
        }
        fixture.clear();
        let path = fixture.path.clone();
        let started = fixture.starts.get().len();
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let sibling = elsewhere.path().join(path.file_name().expect("name"));
        let at = sibling.to_str().expect("path");
        if branch == "feat/x" {
            git(fixture.repo.path(), &["worktree", "add", "-q", at, branch]);
        } else {
            git(
                fixture.repo.path(),
                &["worktree", "add", "-q", "-b", branch, at],
            );
        }
        if folder_gone {
            std::fs::remove_dir_all(&sibling).expect("rm -rf");
        }
        let parent = path.parent().expect("parent").to_path_buf();
        let aside = parent.with_extension("aside");
        std::fs::rename(&parent, &aside).expect("aside");
        symlink(elsewhere.path(), &parent).expect("link");
        let registered = fixture.registered();
        let before = fixture.meta(&fixture.thread_id).await;

        let reason = fixture.blocked().await;
        let expected = if folder_gone {
            "git has another worktree on branch"
        } else {
            "something else is at"
        };
        assert!(reason.contains(expected), "{case}: {reason}");
        fixture
            .manager
            .restore_worktree(&fixture.thread_id, None)
            .await
            .expect_err(&case);
        fixture.manager.note_checkout(&fixture.thread_id).await;
        assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
        assert_eq!(fixture.starts.get().len(), started, "{case}");
        assert_eq!(fixture.registered(), registered, "{case}");
        let after = fixture.meta(&fixture.thread_id).await;
        assert_eq!(after.checkout, before.checkout, "{case}");
        assert_eq!(after.worktree_identity, before.worktree_identity, "{case}");
        assert_eq!(sibling.exists(), !folder_gone, "{case}");

        // With the way back and the branch free, it is the thread's again.
        std::fs::remove_file(&parent).expect("unlink");
        std::fs::rename(&aside, &parent).expect("back");
        git(fixture.repo.path(), &["worktree", "remove", "--force", at]);
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
        assert!(path.join("work.txt").is_file(), "{case}");
        fixture.manager.shutdown().await;
    }
}

/// Another worktree at the thread's own path is not the thread's either, with
/// or without its folder, unless it is on the thread's branch.
#[tokio::test]
async fn another_branch_in_the_threads_place_is_left_alone() {
    for older_row in [false, true] {
        let mut fixture = Fixture::new().await;
        if older_row {
            fixture.forget_checkout().await;
        }
        fixture.clear();
        let path = fixture.path.clone();
        let at = path.to_str().expect("path");
        git(
            fixture.repo.path(),
            &["worktree", "add", "-q", "-b", "other", at],
        );
        let registered = fixture.registered();
        assert!(fixture.blocked().await.contains("something else is at"));
        assert_eq!(fixture.send().await, TurnStatus::Failed);

        std::fs::remove_dir_all(&path).expect("rm -rf");
        let reason = fixture.blocked().await;
        assert!(
            reason.contains("another worktree on branch `other`"),
            "{reason}"
        );
        assert!(reason.contains("git worktree remove"), "{reason}");
        assert_eq!(fixture.send().await, TurnStatus::Failed);
        // Only what `git worktree list` calls prunable changed.
        assert!(fixture.registered().contains("refs/heads/other"));
        assert!(registered.contains("refs/heads/other"));

        // What the reason says to do helps.
        git(fixture.repo.path(), &["worktree", "remove", at]);
        assert_eq!(fixture.send().await, TurnStatus::Completed);
        assert!(path.join("work.txt").is_file());
        fixture.manager.shutdown().await;
    }
}

/// A person who checked the thread's branch out again at its path goes on
/// there. From then on it is the thread's on any branch, but its files are
/// not the ones a rewind knows.
#[tokio::test]
async fn a_checkout_made_again_by_hand_is_adopted() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    let at = fixture.path.to_str().expect("path").to_owned();
    git(
        fixture.repo.path(),
        &["worktree", "add", "-q", &at, "feat/x"],
    );
    let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
    assert_eq!(missing, None);
    let handle = fixture.manager.inner.handle(&fixture.thread_id).await;
    let handle = handle.expect("thread");
    let target =
        crate::worktrees::create::restore::Target::of(&handle.lock().await.meta).expect("target");
    assert_eq!(
        crate::worktrees::create::restore::identity_now(Some(&target), &fixture.path),
        None,
        "nothing is rewound in it"
    );
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    assert_eq!(
        fixture.meta(&fixture.thread_id).await.worktree_identity,
        None
    );

    git(&fixture.path, &["checkout", "-q", "-b", "feat/y"]);
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    fixture.manager.note_checkout(&fixture.thread_id).await;
    let checkout = fixture.meta(&fixture.thread_id).await.checkout;
    assert_eq!(checkout.expect("record").branch.as_deref(), Some("feat/y"));
    fixture.manager.shutdown().await;
}

/// Two branches can have one folder name. The thread that had the folder first
/// takes nothing from the one there now, and bringing one's worktree back does
/// not rewrite the other's record.
#[tokio::test]
async fn threads_that_had_the_same_path_keep_their_own_branches() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    let mut request = new_thread(HostId::new("host_test"), fixture.repo.path(), "start");
    request.worktree = Some(rein_protocol::WorktreeRequest::Named("feat-x".into()));
    let other = fixture.manager.create_thread(request).await.expect("other");
    assert_eq!(
        next_turn_status(&mut fixture.events).await,
        TurnStatus::Completed
    );
    assert_eq!(Path::new(&other.summary.workspace_path), fixture.path);
    assert!(fixture.blocked().await.contains("something else is at"));
    assert_eq!(fixture.send().await, TurnStatus::Failed);

    fixture.clear();
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    let own = fixture.meta(&fixture.thread_id).await.checkout;
    assert_eq!(own.expect("record").branch.as_deref(), Some("feat/x"));
    let theirs = fixture.meta(&other.thread_id).await.checkout;
    assert_eq!(theirs.expect("record").branch.as_deref(), Some("feat-x"));
    let missing = fixture.manager.missing_worktree(&other.thread_id).await;
    assert!(matches!(
        missing.expect("missing").restore,
        WorktreeRestore::Blocked { .. }
    ));
    fixture.manager.shutdown().await;
}

/// A data folder that was behind a link all along: rows from before the record
/// go on there, on any branch, and come back after a clear.
#[cfg(unix)]
#[tokio::test]
async fn a_worktrees_folder_that_always_was_a_link_works_for_older_rows() {
    let data = tempfile::tempdir().expect("data");
    let root = data.path().join("link");
    let real = data.path().join("real");
    std::fs::create_dir(&real).expect("real");
    std::os::unix::fs::symlink(&real, &root).expect("link");
    let mut fixture = Fixture::in_data(data, root).await;
    git(&fixture.path, &["checkout", "-q", "-b", "feat/y"]);
    fixture.forget_checkout().await;
    let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
    assert_eq!(missing, None);
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    fixture.manager.note_checkout(&fixture.thread_id).await;
    fixture.clear();
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    let checkout = fixture.meta(&fixture.thread_id).await.checkout;
    assert_eq!(checkout.expect("record").branch.as_deref(), Some("feat/y"));
    fixture.manager.shutdown().await;
}

/// A worktrees folder that moved to another disk behind a link still holds the
/// thread's checkout, whether or not git was told of the move.
#[cfg(unix)]
#[tokio::test]
async fn a_worktrees_folder_behind_a_link_keeps_working() {
    let mut fixture = Fixture::new().await;
    let parent = fixture.path.parent().expect("parent").to_path_buf();
    let disk = tempfile::tempdir().expect("disk");
    let moved = disk.path().join("worktrees");
    let status = std::process::Command::new("cp")
        .arg("-a")
        .args([&parent, &moved])
        .status()
        .expect("cp");
    assert!(status.success());
    std::fs::remove_dir_all(&parent).expect("remove");
    std::os::unix::fs::symlink(&moved, &parent).expect("link");
    let real = moved.join(fixture.path.file_name().expect("name"));

    for repaired in [false, true] {
        if repaired {
            let real = real.to_str().expect("path");
            git(fixture.repo.path(), &["worktree", "repair", real]);
        }
        let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
        assert_eq!(missing, None, "repaired {repaired}");
        assert_eq!(fixture.send().await, TurnStatus::Completed);
        fixture.manager.note_checkout(&fixture.thread_id).await;
    }
    // Recorded as it is now, so another branch there is the thread's too.
    git(&fixture.path, &["checkout", "-q", "-b", "feat/y"]);
    let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
    assert_eq!(missing, None);
    fixture.manager.shutdown().await;
}

/// The checkout is the thread's on any branch: one the agent switched to, or
/// none.
#[tokio::test]
async fn a_worktree_on_another_branch_is_still_the_threads() {
    let mut fixture = Fixture::new().await;
    for switch in [
        &["checkout", "-q", "-b", "feat/y"][..],
        &["checkout", "-q", "--detach"][..],
    ] {
        git(&fixture.path, switch);
        let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
        assert_eq!(missing, None, "{switch:?}");
        fixture
            .manager
            .restore_worktree(&fixture.thread_id, None)
            .await
            .expect("nothing to do");
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{switch:?}");
    }
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_branch_in_use_elsewhere_fails_the_turn_and_stays_there() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    git(fixture.repo.path(), &["checkout", "-q", "feat/x"]);
    assert_eq!(fixture.send().await, TurnStatus::Failed);
    assert!(!fixture.path.exists());
    let error = fixture
        .manager
        .restore_worktree(&fixture.thread_id, None)
        .await
        .expect_err("the branch is in use");
    assert!(error.to_string().contains("checked out at"), "{error}");
    fixture.manager.shutdown().await;
}

/// A fork works in the same folder, so it can bring it back as well.
#[tokio::test]
async fn a_fork_carries_its_source_s_worktree() {
    let fixture = Fixture::new().await;
    let source = fixture
        .manager
        .thread_meta(&fixture.thread_id)
        .await
        .expect("meta");
    assert!(source.checkout.is_some());
    let fork = fixture
        .manager
        .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
        .await
        .expect("fork");
    let meta = fixture
        .manager
        .thread_meta(&fork.summary.thread_id)
        .await
        .expect("meta");
    assert_eq!(meta.checkout, source.checkout);
    fixture.manager.shutdown().await;
}

/// Counts the worktree setups it was asked for.
#[derive(Default)]
struct Setups(std::sync::atomic::AtomicUsize);

impl Setups {
    fn count(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl WorktreeHook for Setups {
    async fn worktree_created(self: Arc<Self>, _thread_id: &ThreadId, _worktree: &Path) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A daemon killed at any step of a restore loses nothing: the next message
/// has the branch git's dropped registration named, whole files with their
/// submodules, and the setup, whether or not the startup sweep came first.
#[tokio::test]
async fn a_restore_killed_at_any_step_is_finished_by_the_next_message() {
    let library = worktree_repo();
    let url = library.path().to_str().expect("path").to_owned();
    for step in [
        "registration dropped",
        "folder made",
        "intent recorded",
        "registered",
        "marked",
        "checked out",
        "whole",
    ] {
        for swept in [false, true] {
            let case = format!("killed at `{step}`, swept {swept}");
            let mut fixture = Fixture::new().await;
            let setups = Arc::new(Setups::default());
            fixture
                .manager
                .set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
            let path = fixture.path.clone();
            // In a terminal, after the last turn: the thread's row says feat/x.
            git(&path, &["checkout", "-q", "-b", "feat/y"]);
            let allow = "protocol.file.allow=always";
            git(
                &path,
                &["-c", allow, "submodule", "--quiet", "add", &url, "library"],
            );
            git(&path, &["commit", "-q", "-m", "library"]);
            std::fs::remove_dir_all(&path).expect("rm -rf");

            crate::worktrees::create::test_hooks::kill_at(path.clone(), step);
            assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
            assert_eq!(setups.count(), 0, "{case}");
            if swept {
                crate::worktrees::create::sweep_pending(
                    &fixture.root,
                    &[path.display().to_string()],
                );
            }

            assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
            let head = crate::worktrees::git::run(&path, ["symbolic-ref", "HEAD"]);
            assert_eq!(head.expect("HEAD"), "refs/heads/feat/y", "{case}");
            let status = crate::worktrees::git::run(&path, ["status", "--porcelain"]);
            assert_eq!(status.expect("status"), "", "{case}");
            assert!(path.join("work.txt").is_file(), "{case}");
            assert!(path.join("library/README.md").is_file(), "{case}");
            fixture.finished().await;
            assert_eq!(setups.count(), 1, "{case}");
            fixture.manager.shutdown().await;
        }
    }
}

/// A daemon killed before the project's setup ended runs it again, and leaves
/// what a person did in the checkout meanwhile as it is.
#[tokio::test]
async fn a_restore_killed_before_its_setup_ended_runs_it_again() {
    let fixture = Fixture::new().await;
    let setups = Arc::new(Setups::default());
    fixture
        .manager
        .set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
    fixture.clear();
    let restore = async || {
        fixture
            .manager
            .restore_worktree(&fixture.thread_id, None)
            .await
            .expect("restore");
        fixture.finished().await;
    };
    restore().await;
    assert_eq!(setups.count(), 1);

    // As the row was while the setup ran.
    let handle = fixture.manager.inner.handle(&fixture.thread_id).await;
    let handle = handle.expect("thread");
    {
        let mut record = handle.lock().await;
        let checkout = record.meta.checkout.as_mut().expect("record");
        checkout.restoring = checkout.owner.clone();
    }
    fixture.creator.forget_setups();
    git(&fixture.path, &["checkout", "-q", "-b", "mine"]);
    std::fs::write(fixture.path.join("work.txt"), "mine\n").expect("edit");
    restore().await;
    assert_eq!(setups.count(), 2);
    let text = std::fs::read_to_string(fixture.path.join("work.txt")).expect("read");
    assert_eq!(text, "mine\n");
    let checkout = fixture.meta(&fixture.thread_id).await.checkout;
    assert_eq!(checkout.expect("record").branch.as_deref(), Some("mine"));

    restore().await;
    assert_eq!(setups.count(), 2, "nothing is left to do");
    fixture.manager.shutdown().await;
}

/// Threads that share the folder bring it back once, and both know the new
/// checkout for theirs. Only the source may have its files rewound.
#[tokio::test]
async fn threads_that_share_a_folder_restore_it_once() {
    let fixture = Fixture::new().await;
    let fork = fixture
        .manager
        .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
        .await
        .expect("fork")
        .summary
        .thread_id;
    let told = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&told);
    fixture.manager.set_worktree_restored(Arc::new(move |_, _| {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    fixture.clear();
    let (source, copy) = tokio::join!(
        fixture.manager.restore_worktree(&fixture.thread_id, None),
        fixture.manager.restore_worktree(&fork, None),
    );
    source.expect("the source goes on");
    copy.expect("the fork goes on");
    assert_eq!(told.load(std::sync::atomic::Ordering::SeqCst), 1);
    let source = fixture.meta(&fixture.thread_id).await;
    let fork = fixture.meta(&fork).await;
    assert_eq!(source.checkout, fork.checkout);
    assert!(source.worktree_identity.is_some());
    assert!(fork.worktree_identity.is_none());
    // The record is of the new checkout, so it is theirs on another branch.
    git(&fixture.path, &["checkout", "-q", "--detach"]);
    for id in [&source.thread_id, &fork.thread_id] {
        assert_eq!(fixture.manager.missing_worktree(id).await, None);
    }
    fixture.manager.shutdown().await;
}

/// A folder rein did not make is never made again.
#[tokio::test]
async fn a_thread_in_a_plain_folder_has_nothing_to_restore() {
    let workspace = tempfile::tempdir().expect("workspace");
    let folder = workspace.path().join("project");
    std::fs::create_dir(&folder).expect("project");
    let manager = open_test_manager(FakeHarness::new(), HostId::new("host_test")).await;
    let data = tempfile::tempdir().expect("data");
    manager.set_worktree_creator(Arc::new(crate::worktrees::create::WorktreeCreator::new(
        data.path().to_path_buf(),
        Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
    )));
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(HostId::new("host_test"), &folder, "start"))
        .await
        .expect("thread")
        .thread_id;
    next_turn_status(&mut events).await;
    std::fs::remove_dir(&folder).expect("remove");
    assert!(manager.missing_worktree(&id).await.is_none());
    assert!(manager.restore_worktree(&id, None).await.is_err());
    assert!(!folder.exists());
    manager.shutdown().await;
}

/// A row from before the record still knows its repository, and its branch
/// when the person named it. A generated name was never kept, and is not
/// guessed.
#[tokio::test]
async fn an_older_row_comes_back_only_on_a_branch_the_person_named() {
    let fixture = Fixture::new().await;
    fixture.clear();
    let handle = fixture
        .manager
        .inner
        .handle(&fixture.thread_id)
        .await
        .expect("thread");
    handle.lock().await.meta.checkout = None;
    let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
    assert_eq!(missing.expect("missing").restore, WorktreeRestore::Ready);

    handle.lock().await.meta.worktree = Some(rein_protocol::WorktreeRequest::Generated(true));
    let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
    assert!(matches!(
        missing.expect("missing").restore,
        WorktreeRestore::Blocked { .. }
    ));
    fixture.manager.shutdown().await;
}
