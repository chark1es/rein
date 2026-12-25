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
}

impl Fixture {
    async fn new() -> Self {
        let repo = worktree_repo();
        let data = tempfile::tempdir().expect("data");
        let manager = open_test_manager(FakeHarness::new(), HostId::new("host_test")).await;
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
