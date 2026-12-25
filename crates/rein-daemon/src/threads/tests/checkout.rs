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

/// Threads on a pull request (ADR-266). Its commit brings a checkout hook
/// where the project looks for one, and a submodule.
#[cfg(unix)]
mod pull_request {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    use super::*;
    use crate::worktrees::create::{PullRequestBase, WorktreeCreator};
    use crate::worktrees::settings::WorktreeSettingsStore;

    /// The project setups that were started, by folder.
    #[derive(Default)]
    struct Setups(std::sync::Mutex<Vec<PathBuf>>);

    #[async_trait::async_trait]
    impl WorktreeHook for Setups {
        async fn worktree_created(self: Arc<Self>, _thread_id: &ThreadId, worktree: &Path) {
            self.0.lock().unwrap().push(worktree.to_path_buf());
        }
    }

    /// What of a checkout ran: its hook, its submodule, the project's setup.
    type Ran = (bool, bool, bool);
    const NOTHING: Ran = (false, false, false);
    const EVERYTHING: Ran = (true, true, true);

    /// A manager that makes worktrees in `data`, and what it set up.
    async fn manager(host: &str, data: &Path) -> (ThreadManager, Arc<Setups>) {
        let manager = open_test_manager(FakeHarness::new(), HostId::new(host)).await;
        manager.set_worktree_creator(Arc::new(WorktreeCreator::new(
            data.to_path_buf(),
            Arc::new(WorktreeSettingsStore::in_memory()),
        )));
        let setups = Arc::new(Setups::default());
        manager.set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
        (manager, setups)
    }

    /// A clone of `upstream` whose hooks are the checkout's own.
    fn clone(upstream: &Path, project: &Path) {
        let (from, to) = (upstream.to_str().unwrap(), project.to_str().unwrap());
        git(upstream, &["clone", "-q", from, to]);
        git(project, &["config", "core.hooksPath", "hooks"]);
    }

    struct Pull {
        dir: tempfile::TempDir,
        manager: ThreadManager,
        events: broadcast::Receiver<WireEvent>,
        setups: Arc<Setups>,
        thread_id: ThreadId,
        turn_id: TurnId,
        path: PathBuf,
    }

    impl Pull {
        /// A thread that finished its first turn on pull request #7.
        async fn start(fork: bool, submodule: bool) -> Self {
            let dir = tempfile::tempdir().expect("dir");
            let library = dir.path().join("library");
            let upstream = dir.path().join("upstream");
            for repo in [&library, &upstream] {
                std::fs::create_dir(repo).expect("repo");
                git(repo, &["init", "-q", "-b", "main"]);
                git(repo, &["config", "user.email", "wt@rein.invalid"]);
                git(repo, &["config", "user.name", "rein test"]);
                std::fs::write(repo.join("code.txt"), "code\n").expect("file");
                git(repo, &["add", "."]);
                git(repo, &["commit", "-q", "-m", "init"]);
            }
            let project = dir.path().join("project");
            clone(&upstream, &project);

            git(&upstream, &["checkout", "-q", "-b", "fix"]);
            std::fs::create_dir(upstream.join("hooks")).expect("hooks");
            let hook = upstream.join("hooks/post-checkout");
            std::fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").expect("hook");
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("mode");
            if submodule {
                let library = library.to_str().unwrap();
                let allow = "protocol.file.allow=always";
                git(
                    &upstream,
                    &["-c", allow, "submodule", "add", "-q", library, "library"],
                );
            }
            git(&upstream, &["add", "."]);
            git(&upstream, &["commit", "-q", "-m", "fix"]);
            git(&upstream, &["update-ref", "refs/pull/7/head", "HEAD"]);
            let commit =
                crate::worktrees::git::run(&upstream, ["rev-parse", "HEAD"]).expect("head");
            git(&upstream, &["checkout", "-q", "main"]);

            let (manager, setups) = manager("host_test", &dir.path().join("data")).await;
            let mut events = manager.subscribe();
            let created = manager
                .create_thread_on_pull_request(
                    new_thread(HostId::new("host_test"), &project, "start"),
                    PullRequestBase {
                        number: 7,
                        remote: "origin".into(),
                        head_ref: "refs/pull/7/head".into(),
                        commit,
                        fork,
                    },
                )
                .await
                .expect("thread");
            assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
            manager.note_checkout(&created.thread_id).await;
            let path = PathBuf::from(&created.summary.workspace_path);
            Self {
                dir,
                manager,
                events,
                setups,
                thread_id: created.thread_id,
                turn_id: created.turn_id,
                path,
            }
        }

        fn project(&self) -> PathBuf {
            self.dir.path().join("project")
        }

        fn ran_in(&self, path: &Path) -> Ran {
            assert!(path.join("code.txt").is_file(), "it is checked out");
            (
                path.join("hook-ran").exists(),
                path.join("library/code.txt").exists(),
                self.setups
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|done| done == path),
            )
        }

        /// What ran in the thread's folder, and starts counting again.
        async fn ran(&self) -> Ran {
            // The setup starts in a task of its own.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let ran = self.ran_in(&self.path);
            self.setups.0.lock().unwrap().clear();
            ran
        }

        fn clear(&self) {
            let path = self.path.to_str().expect("path");
            git(&self.project(), &["worktree", "remove", "--force", path]);
            assert!(!self.path.exists());
        }

        async fn send(&mut self, thread_id: &ThreadId) -> TurnStatus {
            self.manager
                .send_message(thread_id, "go on".into(), Vec::new())
                .await
                .expect("send");
            next_turn_status(&mut self.events).await
        }

        async fn foreign(&self, thread_id: &ThreadId) -> bool {
            let meta = self.manager.thread_meta(thread_id).await.expect("meta");
            meta.has_foreign_code()
        }
    }

    /// The repository's own pull request is code like any other. It also shows
    /// that what the tests below find missing would have run.
    #[tokio::test]
    async fn an_own_pull_request_comes_back_with_its_setup() {
        let mut pull = Pull::start(false, true).await;
        assert_eq!(pull.ran().await, EVERYTHING);
        assert!(!pull.manager.setup_held(&pull.thread_id).await);
        pull.clear();
        let id = pull.thread_id.clone();
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.ran().await, EVERYTHING);
        pull.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_forks_worktree_comes_back_without_running_anything() {
        let mut pull = Pull::start(true, true).await;
        let id = pull.thread_id.clone();
        assert_eq!(pull.ran().await, NOTHING);

        pull.clear();
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.ran().await, NOTHING, "a message");

        pull.clear();
        pull.manager
            .restore_worktree(&id, None)
            .await
            .expect("restore");
        assert_eq!(pull.ran().await, NOTHING, "Restore now");

        pull.manager.note_checkout(&id).await;
        pull.clear();
        git(&pull.project(), &["branch", "-q", "-D", "rein/pr-7"]);
        let missing = pull.manager.missing_worktree(&id).await.expect("missing");
        let WorktreeRestore::BranchGone { commit } = missing.restore else {
            panic!("{missing:?}");
        };
        assert!(commit.is_some());
        pull.manager
            .restore_worktree(&id, commit)
            .await
            .expect("recreate");
        assert_eq!(pull.ran().await, NOTHING, "Recreate branch");

        assert!(pull.foreign(&id).await);
        assert!(pull.manager.setup_held(&id).await);
        assert_eq!(pull.manager.settle_actions_workspace(&id).await, None);
        pull.manager.shutdown().await;
    }

    /// Without its record the thread is still known to be on a pull request.
    #[tokio::test]
    async fn a_pull_request_thread_that_lost_its_record_runs_nothing() {
        let mut pull = Pull::start(true, true).await;
        let id = pull.thread_id.clone();
        let handle = pull.manager.inner.handle(&id).await.expect("thread");
        handle.lock().await.meta.checkout = None;
        assert_eq!(pull.manager.settle_actions_workspace(&id).await, None);
        // Git's registration still names the branch.
        std::fs::remove_dir_all(&pull.path).expect("deleted by hand");
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.ran().await, NOTHING);
        // The next look at the folder does not make it the project's own.
        handle.lock().await.meta.checkout = None;
        pull.manager.note_checkout(&id).await;
        assert!(handle.lock().await.meta.checkout.is_some());
        assert!(pull.foreign(&id).await);
        pull.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_fork_and_a_side_chat_hold_the_same_code() {
        let pull = Pull::start(true, true).await;
        for title in [None, Some("Side".to_owned())] {
            let fork = pull
                .manager
                .fork_thread_as(&pull.thread_id, &pull.turn_id, title.clone())
                .await
                .expect("fork");
            let id = fork.summary.thread_id;
            let meta = pull.manager.thread_meta(&id).await.expect("meta");
            assert!(meta.has_foreign_code() && meta.on_pull_request, "{title:?}");
            pull.clear();
            pull.manager
                .restore_worktree(&id, None)
                .await
                .expect("restore");
            assert_eq!(pull.ran().await, NOTHING, "{title:?}");
        }
        pull.manager.shutdown().await;
    }

    /// Running the setup is one choice, for the folder and whoever works in
    /// it, and it lasts.
    #[tokio::test]
    async fn a_person_runs_the_setup_once_and_it_counts_from_then_on() {
        let mut pull = Pull::start(true, true).await;
        let id = pull.thread_id.clone();
        let fork = pull
            .manager
            .fork_thread_as(&id, &pull.turn_id, None)
            .await
            .expect("fork")
            .summary
            .thread_id;
        // Past the events of the copied turns.
        pull.events = pull.manager.subscribe();
        pull.manager.set_up_worktree(&id).await.expect("set up");
        assert_eq!(pull.ran().await, EVERYTHING);
        for thread in [&id, &fork] {
            assert!(!pull.foreign(thread).await);
            assert!(!pull.manager.setup_held(thread).await);
        }
        let settles = pull.manager.settle_actions_workspace(&id).await;
        assert_eq!(settles.as_ref(), Some(&pull.path));
        assert!(!pull.manager.holds_foreign_code(&pull.path).await);
        pull.manager
            .set_up_worktree(&id)
            .await
            .expect_err("nothing is held back any more");

        // A turn's own record of the checkout keeps the choice.
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        pull.manager.note_checkout(&id).await;
        pull.clear();
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.ran().await, EVERYTHING);
        pull.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_removed_worktree_can_come_back_with_its_setup() {
        let pull = Pull::start(true, true).await;
        assert_eq!(pull.ran().await, NOTHING);
        pull.clear();
        pull.manager
            .set_up_worktree(&pull.thread_id)
            .await
            .expect("set up");
        assert_eq!(pull.ran().await, EVERYTHING);
        assert!(!pull.foreign(&pull.thread_id).await);
        pull.manager.shutdown().await;
    }

    /// A new worktree from inside the fork's, or on the branch it had, starts
    /// at the same commit. One from the project does not.
    #[tokio::test]
    async fn a_new_worktree_at_a_forks_commit_runs_nothing() {
        let mut pull = Pull::start(true, true).await;
        let host = HostId::new("host_test");
        let named = |workspace: &Path, branch: &str| {
            let mut request = new_thread(host.clone(), workspace, "start");
            request.worktree = Some(WorktreeRequest::Named(branch.into()));
            request
        };
        let had = "rein/pr-7";
        for (request, foreign) in [
            (named(&pull.path, "mine"), true),
            (named(&pull.project(), had), true),
            (named(&pull.project(), "own"), false),
        ] {
            let what = request.worktree.clone();
            if what == Some(WorktreeRequest::Named(had.into())) {
                pull.clear();
            }
            let created = pull.manager.create_thread(request).await.expect("thread");
            assert_eq!(
                next_turn_status(&mut pull.events).await,
                TurnStatus::Completed
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
            let path = PathBuf::from(&created.summary.workspace_path);
            assert_eq!(pull.foreign(&created.thread_id).await, foreign, "{what:?}");
            // The project's own commit has neither the hook nor the submodule.
            assert_eq!(pull.ran_in(&path), (false, false, !foreign), "{what:?}");
        }
        pull.manager.shutdown().await;
    }

    /// A subagent works on its parent's code, in a checkout of its own too.
    #[tokio::test]
    async fn a_subagent_of_a_forks_thread_holds_its_code() {
        let mut pull = Pull::start(true, false).await;
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let mut request = new_thread(HostId::new("host_test"), elsewhere.path(), "help");
        request.parent_thread_id = Some(pull.thread_id.clone());
        request.subagent_id = Some(SubagentId::new("sa_help"));
        let child = pull.manager.create_thread(request).await.expect("child");
        assert_eq!(
            next_turn_status(&mut pull.events).await,
            TurnStatus::Completed
        );
        assert!(
            pull.manager
                .holds_foreign_code(&pull.path.join("hooks"))
                .await
        );
        assert!(pull.manager.holds_foreign_code(elsewhere.path()).await);
        assert!(!pull.manager.holds_foreign_code(&pull.project()).await);
        assert!(!pull.manager.setup_held(&child.thread_id).await);
        pull.manager.shutdown().await;
    }

    /// The thread's code stays a stranger's on another computer.
    #[tokio::test]
    async fn a_moved_thread_still_runs_nothing_of_a_fork() {
        const REPO: &str = "github.com/example/move";
        let pull = Pull::start(true, false).await;
        let target = pull.dir.path().join("target");
        clone(&pull.dir.path().join("upstream"), &target);
        for repo in [&pull.project(), &target] {
            let url = "https://github.com/example/move.git";
            git(repo, &["config", "remote.origin.url", url]);
        }
        let (there, setups) = manager("studio", &pull.dir.path().join("studio")).await;
        for manager in [&pull.manager, &there] {
            manager.set_thread_moves_enabled(true).await.expect("moves");
        }
        let attempt = rein_protocol::ComputerMove {
            id: "move".into(),
            computer: HostId::new("studio"),
            name: "Studio".into(),
            project_id: "project".into(),
            phase: rein_protocol::MovePhase::Pending,
        };
        pull.manager
            .begin_move(&pull.thread_id, attempt)
            .await
            .expect("move");
        let (workspace, conversation) = pull
            .manager
            .export_move(&pull.thread_id)
            .await
            .expect("export");
        // As it travels.
        let conversation = serde_json::to_value(conversation).expect("json");
        assert_eq!(conversation["foreign"], true);
        let conversation = serde_json::from_value(conversation).expect("conversation");
        let (branch, bytes) =
            crate::thread_move_git::pack(Path::new(&workspace), REPO).expect("pack");
        let snapshot =
            crate::thread_move_git::unpack(&target, REPO, &branch, &bytes).expect("unpack");
        let project = target.to_str().expect("path");
        let id = there
            .accept_move("move:laptop:move", project, snapshot, conversation)
            .await
            .expect("arrived");

        let meta = there.thread_meta(&id).await.expect("meta");
        assert!(meta.has_foreign_code() && meta.on_pull_request);
        assert!(there.setup_held(&id).await);
        assert_eq!(there.settle_actions_workspace(&id).await, None);
        there.note_checkout(&id).await;
        git(
            &target,
            &["worktree", "remove", "--force", &meta.workspace_path],
        );
        there.restore_worktree(&id, None).await.expect("restore");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let path = Path::new(&meta.workspace_path);
        assert!(path.join("hooks/post-checkout").exists());
        assert!(!path.join("hook-ran").exists());
        assert!(setups.0.lock().unwrap().is_empty());
        there.shutdown().await;
        pull.manager.shutdown().await;
    }

    /// A thread that leaves the fork's folder leaves its code behind.
    #[tokio::test]
    async fn a_thread_moved_to_its_project_is_on_the_projects_code() {
        let pull = Pull::start(true, false).await;
        let project = pull.project();
        pull.manager
            .move_thread_to_project(&pull.thread_id, project.to_str().expect("path"))
            .await
            .expect("move");
        assert!(!pull.foreign(&pull.thread_id).await);
        assert!(!pull.manager.holds_foreign_code(&project).await);
        pull.manager.shutdown().await;
    }
}
