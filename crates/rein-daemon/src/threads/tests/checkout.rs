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
    manager: ThreadManager,
    events: broadcast::Receiver<WireEvent>,
    thread_id: ThreadId,
    turn_id: TurnId,
    path: std::path::PathBuf,
    starts: rein_harness::SessionStarts,
}

impl Fixture {
    async fn new() -> Self {
        let repo = worktree_repo();
        let data = tempfile::tempdir().expect("data");
        let (harness, starts) = FakeHarness::new().with_session_starts();
        let manager = open_test_manager(harness, HostId::new("host_test")).await;
        manager.set_worktree_creator(Arc::new(crate::worktrees::create::WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        )));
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
