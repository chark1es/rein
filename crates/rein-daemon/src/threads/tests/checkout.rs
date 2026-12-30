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
        let journal = SqliteJournal::in_memory().await.expect("journal");
        Self::with_journal(data, root, Arc::new(journal)).await
    }

    async fn with_journal(
        data: tempfile::TempDir,
        root: std::path::PathBuf,
        journal: Arc<dyn Journal>,
    ) -> Self {
        let repo = worktree_repo();
        let (harness, starts) = FakeHarness::new().with_session_starts();
        let host = HostId::new("host_test");
        let manager = open_test_manager_with_journal(harness, host, journal).await;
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

    /// Leaves the thread's row as a version before the record wrote it, and
    /// nothing else of when its worktree was made.
    async fn forget_checkout(&self) {
        self.forget_checkout_of(&self.thread_id).await;
    }

    async fn forget_checkout_of(&self, thread_id: &ThreadId) {
        let handle = self.manager.inner.handle(thread_id).await;
        handle.expect("thread").lock().await.meta.checkout = None;
    }

    /// What a start after the update makes of a thread's older row: an older
    /// version noted the new worktree for Settings right after it made it.
    async fn update_older_row(&self, thread_id: &ThreadId, noted: DateTime<Utc>) {
        self.forget_checkout_of(thread_id).await;
        let path = self.meta(thread_id).await.workspace_path;
        self.manager
            .note_minted(thread_id, &path, noted, None, None)
            .await;
    }

    async fn meta(&self, thread_id: &ThreadId) -> ThreadMeta {
        self.manager.thread_meta(thread_id).await.expect("meta")
    }

    /// Moves the repository and connects the worktree to it again.
    fn move_repository(&mut self) {
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        for entry in std::fs::read_dir(self.repo.path()).expect("read") {
            let entry = entry.expect("entry");
            std::fs::rename(entry.path(), elsewhere.path().join(entry.file_name())).expect("move");
        }
        self.repo = elsewhere;
        let path = self.path.to_str().expect("path");
        git(self.repo.path(), &["worktree", "repair", path]);
    }

    /// What a restore that was cut short left, for the person to decide about.
    async fn interrupted(&self) -> Option<rein_protocol::InterruptedWorktree> {
        let missing = self.manager.missing_worktree(&self.thread_id).await;
        missing.expect("missing").interrupted
    }

    /// Uses what is there as it is, as the one that was shown as `identity`.
    async fn use_as_it_is(&self, identity: &str) -> Result<(), ManagerError> {
        let choice = RestoreChoice {
            commit: None,
            as_it_is: Some(identity.to_owned()),
        };
        self.manager.restore_worktree(&self.thread_id, choice).await
    }

    /// Starts to bring the removed worktree back, and kills that at `step`.
    async fn cut_short_at(&mut self, step: &'static str) {
        crate::worktrees::create::test_hooks::kill_at(self.path.clone(), step);
        assert_eq!(self.send().await, TurnStatus::Failed, "killed at `{step}`");
    }

    /// Adds the repository at `library` as a submodule to the thread's branch.
    fn add_submodule(&self, library: &Path) {
        let url = library.to_str().expect("path");
        let allow = "protocol.file.allow=always";
        let add = ["-c", allow, "submodule", "--quiet", "add", url, "library"];
        git(&self.path, &add);
        git(&self.path, &["commit", "-q", "-m", "library"]);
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

    /// A startup that carries a turn and has not looked at the folder yet.
    async fn starting(&self) -> (ThreadHandle, u64, Arc<TurnDispatch>) {
        let handle = self.manager.inner.handle(&self.thread_id).await;
        let handle = handle.expect("thread");
        let mut record = handle.lock().await;
        if let Some(previous) = record.session.generation() {
            drop(record.detach_session(previous));
        }
        let generation = record.next_session_gen();
        record.session = SessionSlot::Starting(generation);
        let turn = record.begin_turn(
            self.manager.now(),
            UserInput {
                text: "go on".into(),
                attachments: Vec::new(),
            },
        );
        drop(record);
        (handle, generation, turn)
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
async fn stop_while_waiting_for_the_folder_leaves_the_worktree_removed() {
    let fixture = Fixture::new().await;
    fixture.clear();
    let manager = &fixture.manager;
    let (handle, generation, turn) = fixture.starting().await;
    let folder = fixture.creator.hold_folder(&fixture.path).await;
    let mut ready = std::pin::pin!(manager.inner.worktree_ready(&handle, generation));
    tokio::select! {
        biased;
        _ = &mut ready => panic!("the folder is held"),
        _ = std::future::ready(()) => {}
    }
    // Stop after the startup captured its dispatch, before it gets the folder.
    assert!(matches!(turn.stop(), StopOutcome::StoppedBeforeSend));
    drop(folder);
    ready.await;
    assert!(!fixture.path.exists());
    manager.shutdown().await;
}

/// A Stop between writing the restore intent and starting git cancels
/// the restore. The next turn can check it out and set it up normally.
#[tokio::test]
async fn stop_at_the_start_of_the_checkout_leaves_the_folder_removed() {
    let fixture = Fixture::new().await;
    let setups = Arc::new(Setups::default());
    let manager = &fixture.manager;
    manager.set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
    fixture.clear();
    let (handle, generation, turn) = fixture.starting().await;
    // Told as the restore begins, and once more as it is done.
    manager.set_worktree_restored(Arc::new(move |_, checkout| {
        if checkout.restoring.is_some() {
            assert!(matches!(turn.stop(), StopOutcome::StoppedBeforeSend));
        }
    }));
    manager.inner.worktree_ready(&handle, generation).await;
    assert!(!fixture.path.exists());
    assert_eq!(setups.count(), 0);
    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stop_interrupts_a_running_checkout_hook_and_allows_a_retry() {
    use std::os::unix::fs::PermissionsExt;
    let mut fixture = Fixture::new().await;
    fixture.clear();
    let hook = fixture.repo.path().join(".git/hooks/post-checkout");
    let ran = fixture.root.join("checking-out");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\nsleep 60\n", ran.display()),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (handle, generation, _) = fixture.starting().await;
    let manager = &fixture.manager;
    let stop = async {
        while !ran.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        manager.interrupt(&fixture.thread_id).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(manager.inner.worktree_ready(&handle, generation), stop);
    })
    .await
    .expect("Stop ends the checkout before the hook returns");
    assert!(!fixture.path.exists());
    std::fs::remove_file(hook).unwrap();
    assert_eq!(
        next_turn_status(&mut fixture.events).await,
        TurnStatus::Interrupted
    );
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    assert!(fixture.path.join("work.txt").is_file());
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_message_brings_a_removed_worktree_back() {
    let mut fixture = Fixture::new().await;
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&told);
    fixture
        .manager
        .set_worktree_restored(Arc::new(move |thread_id, checkout| {
            let path = std::path::PathBuf::from(checkout.path);
            let begun = checkout.restoring.is_some();
            seen.lock().unwrap().push((thread_id, path, begun));
        }));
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
        [true, false].map(|begun| (fixture.thread_id.clone(), fixture.path.clone(), begun)),
        "listed from the start of it"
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
        .restore_worktree(
            &fixture.thread_id,
            RestoreChoice {
                commit: Some(commit),
                as_it_is: None,
            },
        )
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
            .restore_worktree(&fixture.thread_id, RestoreChoice::default())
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
            .restore_worktree(&fixture.thread_id, RestoreChoice::default())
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
            .restore_worktree(&fixture.thread_id, RestoreChoice::default())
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
/// takes nothing from the one there now, with or without its folder, and
/// bringing one's worktree back does not rewrite the other's record. That holds
/// for rows from an older version as well, however soon one came after the
/// other: git reuses the name of the registration, and the claim of the folder
/// is the later one's.
#[tokio::test]
async fn threads_that_had_the_same_path_keep_their_own_branches() {
    for older in ["none", "without a time", "with its time"] {
        let mut fixture = Fixture::new().await;
        let first = fixture.thread_id.clone();
        let noted = Utc::now();
        match older {
            "none" => {}
            "without a time" => fixture.forget_checkout().await,
            _ => fixture.update_older_row(&first, noted).await,
        }
        fixture.clear();
        let mut request = new_thread(HostId::new("host_test"), fixture.repo.path(), "start");
        request.worktree = Some(rein_protocol::WorktreeRequest::Named("feat-x".into()));
        let other = fixture.manager.create_thread(request).await.expect("other");
        assert_eq!(
            next_turn_status(&mut fixture.events).await,
            TurnStatus::Completed
        );
        assert_eq!(
            Path::new(&other.summary.workspace_path),
            fixture.path,
            "{older}"
        );
        let theirs = fixture.meta(&other.thread_id).await;
        let registered = fixture.registered();
        for folder_gone in [false, true] {
            let case = format!("{older}, folder gone {folder_gone}");
            let away = fixture.path.with_extension("away");
            if folder_gone {
                std::fs::rename(&fixture.path, &away).expect("away");
            }
            let expected = if folder_gone {
                "another worktree on branch `feat-x`"
            } else {
                "something else is at"
            };
            let reason = fixture.blocked().await;
            assert!(reason.contains(expected), "{case}: {reason}");
            fixture.manager.note_checkout(&first).await;
            assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
            if folder_gone {
                std::fs::rename(&away, &fixture.path).expect("back");
            }
            assert_eq!(fixture.registered(), registered, "{case}");
            let after = fixture.meta(&other.thread_id).await;
            assert_eq!(after.checkout, theirs.checkout, "{case}");
            assert_eq!(after.worktree_identity, theirs.worktree_identity, "{case}");
            assert_eq!(
                fixture.manager.missing_worktree(&other.thread_id).await,
                None,
                "{case}"
            );
        }

        fixture.clear();
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{older}");
        let own = fixture.meta(&first).await.checkout;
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
}

/// A thread that worked before the update goes on after it, whatever it did to
/// its worktree since: it is on another branch or none, its branch was never
/// recorded, or its repository was moved and repaired. Its files stay its own,
/// so its turns can still be rewound.
#[tokio::test]
async fn a_thread_from_an_older_version_goes_on_in_its_worktree() {
    for (moved, switch) in [
        (false, &["checkout", "-q", "feat/x"][..]),
        (false, &["checkout", "-q", "-b", "feat/y"][..]),
        (false, &["checkout", "-q", "--detach"][..]),
        (true, &["checkout", "-q", "-b", "feat/y"][..]),
    ] {
        let case = format!("moved {moved}, {switch:?}");
        let mut fixture = Fixture::new().await;
        let id = fixture.thread_id.clone();
        git(&fixture.path, switch);
        fixture.update_older_row(&id, Utc::now()).await;
        {
            let handle = fixture.manager.inner.handle(&id).await.expect("thread");
            let mut record = handle.lock().await;
            record.meta.worktree = Some(rein_protocol::WorktreeRequest::Generated(true));
            record.meta.checkout.as_mut().expect("noted").branch = None;
        }
        if moved {
            fixture.move_repository();
        }
        let missing = fixture.manager.missing_worktree(&id).await;
        assert_eq!(missing, None, "{case}");
        // What a session start does; the update ended the one from before.
        let start = fixture
            .manager
            .restore_worktree(&id, RestoreChoice::default())
            .await;
        start.expect(&case);
        let meta = fixture.meta(&id).await;
        let checkout = meta.checkout.expect("record");
        assert!(
            checkout.owner.is_some() && checkout.minted.is_none(),
            "{case}"
        );
        assert_eq!(
            meta.worktree_identity,
            crate::worktrees::git::linked_identity(&fixture.path),
            "{case}"
        );
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
        fixture.manager.note_checkout(&id).await;
        let branch = fixture.meta(&id).await.checkout.expect("record").branch;
        assert_eq!(
            branch,
            crate::worktrees::git::current_branch(&fixture.path, Duration::from_secs(30))
                .expect("branch"),
            "{case}"
        );
        if branch.is_some() {
            fixture.clear();
            assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
        }
        fixture.manager.shutdown().await;
    }
}

/// A thread an older version moved here from another computer is as old as it
/// was there, and was never noted for Settings. Its id is from right after its
/// worktree was made, which tells it from a later create in the folder.
#[tokio::test]
async fn an_older_row_of_a_moved_thread_knows_its_worktree_by_its_id() {
    use crate::worktrees::create::restore::Target;
    let fixture = Fixture::new().await;
    git(&fixture.path, &["checkout", "-q", "-b", "feat/y"]);
    let mut meta = fixture.meta(&fixture.thread_id).await;
    meta.checkout = None;
    meta.created_at -= chrono::TimeDelta::days(30);
    meta.moves.project = Some(fixture.repo.path().display().to_string());
    let own = |meta: &ThreadMeta| Target::of(meta).expect("a worktree").is_own();
    assert!(!own(&meta), "its worktree came after this id");
    meta.thread_id = ThreadId::new_uuid_v7();
    assert!(own(&meta));
    fixture.manager.shutdown().await;
}

/// `git worktree repair` connects a worktree again after its repository was
/// moved. The token went with the registration, so the thread goes on, and its
/// worktree comes back from the repository's new place after a clear.
#[tokio::test]
async fn a_worktree_whose_repository_was_moved_and_repaired_is_still_the_threads() {
    let mut fixture = Fixture::new().await;
    let id = fixture.thread_id.clone();
    fixture.move_repository();
    assert_eq!(fixture.manager.missing_worktree(&id).await, None);
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    // As the watcher does after every turn.
    fixture.manager.note_checkout(&id).await;
    let meta = fixture.meta(&id).await;
    let now = crate::worktrees::git::linked_identity(&fixture.path).expect("identity");
    assert_eq!(meta.checkout.expect("record").common_dir, now.common_dir);
    assert_eq!(meta.worktree_identity, Some(now), "its files are its own");

    fixture.clear();
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    assert!(fixture.path.join("work.txt").is_file());
    fixture.manager.shutdown().await;
}

/// A data folder that was behind a link all along: git names the checkout by
/// where the link leads. An older row goes on there by when it was made. One
/// that nothing says that of is refused, and says what to do.
#[cfg(unix)]
#[tokio::test]
async fn a_worktrees_folder_that_always_was_a_link_works_for_older_rows() {
    let data = tempfile::tempdir().expect("data");
    let root = data.path().join("link");
    let real = data.path().join("real");
    std::fs::create_dir(&real).expect("real");
    std::os::unix::fs::symlink(&real, &root).expect("link");
    let mut fixture = Fixture::in_data(data, root).await;
    let id = fixture.thread_id.clone();
    git(&fixture.path, &["checkout", "-q", "-b", "feat/y"]);
    fixture.forget_checkout().await;
    assert!(fixture.blocked().await.contains("something else is at"));

    fixture.update_older_row(&id, Utc::now()).await;
    let missing = fixture.manager.missing_worktree(&id).await;
    assert_eq!(missing, None);
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    fixture.manager.note_checkout(&id).await;
    fixture.clear();
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    let checkout = fixture.meta(&id).await.checkout;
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
            .restore_worktree(&fixture.thread_id, RestoreChoice::default())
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
        .restore_worktree(&fixture.thread_id, RestoreChoice::default())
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

/// Forks, a fork of a fork and a side chat from before the record share the
/// worktree of the thread they were made from. After the update each knows that
/// one, also when it is the first to go on there: it brings it back, and works
/// in nothing else that is in its place.
#[tokio::test]
async fn an_older_versions_forks_know_their_source_s_worktree() {
    let mut fixture = Fixture::new().await;
    let source = fixture.thread_id.clone();
    let fork = async |of: &ThreadId, title: Option<&str>| {
        let turns = fixture.manager.inner.journal.read_journaled_turns(of).await;
        let turn = turns.expect("turns").pop().expect("a turn").turn_id;
        let title = title.map(str::to_owned);
        let forked = fixture.manager.fork_thread_as(of, &turn, title).await;
        forked.expect("fork").summary.thread_id
    };
    let first = fork(&source, None).await;
    let nested = fork(&first, None).await;
    let side = fork(&source, Some("aside")).await;
    // Another thread's fork, in the project itself.
    let host = HostId::new("host_test");
    let plain = new_thread(host, fixture.repo.path(), "plain");
    let plain = fixture.manager.create_thread(plain).await.expect("thread");
    let done = settled_turn(&mut fixture.events, &plain.turn_id).await;
    assert_eq!(done, TurnStatus::Completed);
    let plain = fork(&plain.thread_id, None).await;
    fixture.events = fixture.manager.subscribe();

    for thread_id in [&first, &nested, &side] {
        fixture.forget_checkout_of(thread_id).await;
    }
    fixture.update_older_row(&source, Utc::now()).await;
    fixture.manager.note_forked_checkouts(None).await;
    let record = fixture.meta(&source).await.checkout;
    assert!(
        record
            .as_ref()
            .is_some_and(|record| record.minted.is_some())
    );
    for thread_id in [&first, &nested, &side] {
        let meta = fixture.meta(thread_id).await;
        assert_eq!(meta.checkout, record);
        assert_eq!(meta.worktree_identity, None, "not its files to rewind");
    }
    assert_eq!(fixture.meta(&plain).await.checkout, None);

    let send = async |fixture: &mut Fixture, thread_id: &ThreadId| {
        let sent = fixture
            .manager
            .send_message(thread_id, "go on".into(), Vec::new())
            .await;
        sent.expect("send");
        next_turn_status(&mut fixture.events).await
    };
    assert_eq!(send(&mut fixture, &plain).await, TurnStatus::Completed);
    // Another worktree in its place, then a folder that is no checkout.
    fixture.clear();
    let at = fixture.path.to_str().expect("path").to_owned();
    let theirs = ["worktree", "add", "-q", "-b", "theirs", &at];
    git(fixture.repo.path(), &theirs);
    let started = fixture.starts.get().len();
    for replaced in [false, true] {
        if replaced {
            fixture.clear();
            std::fs::create_dir(&fixture.path).expect("folder");
            std::fs::write(fixture.path.join("mine.txt"), "mine").expect("file");
        }
        for thread_id in [&first, &nested, &side] {
            assert_eq!(send(&mut fixture, thread_id).await, TurnStatus::Failed);
        }
    }
    assert_eq!(fixture.starts.get().len(), started, "nothing was started");
    std::fs::remove_dir_all(&fixture.path).expect("remove");
    assert_eq!(send(&mut fixture, &nested).await, TurnStatus::Completed);
    assert!(fixture.path.join("work.txt").is_file());
    fixture.manager.shutdown().await;
}

/// A fork whose source left the worktree before the update knows it by the folder's
/// claim and the token, which are older than the fork itself: it goes on there.
/// Once something else is in the folder there is no such proof. The fork is not let
/// in, and hears what to do.
#[tokio::test]
async fn a_fork_without_proof_of_its_worktree_is_refused() {
    let mut fixture = Fixture::new().await;
    let mut forks = Vec::new();
    for _ in 0..2 {
        let forked = fixture
            .manager
            .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
            .await;
        forks.push(forked.expect("fork").summary.thread_id);
    }
    let owner = fixture
        .meta(&forks[0])
        .await
        .checkout
        .expect("record")
        .owner;
    let project = fixture.repo.path().display().to_string();
    fixture
        .manager
        .move_thread_to_project(&fixture.thread_id, &project)
        .await
        .expect("move");
    fixture.events = fixture.manager.subscribe();
    let update = async |fixture: &Fixture| {
        for fork in &forks {
            fixture.forget_checkout_of(fork).await;
        }
        fixture.manager.note_forked_checkouts(None).await;
    };
    let send = async |fixture: &mut Fixture, fork: &ThreadId| {
        let sent = fixture
            .manager
            .send_message(fork, "go on".into(), Vec::new())
            .await;
        sent.expect("send");
        next_turn_status(&mut fixture.events).await
    };

    let at = fixture.path.to_str().expect("path").to_owned();
    let away = fixture.root.join("away").to_str().expect("path").to_owned();
    git(fixture.repo.path(), &["worktree", "move", &at, &away]);
    let theirs = ["worktree", "add", "-q", "-b", "theirs", &at];
    git(fixture.repo.path(), &theirs);
    update(&fixture).await;
    let started = fixture.starts.get().len();
    for fork in &forks {
        assert_eq!(fixture.meta(fork).await.checkout, None);
        assert_eq!(send(&mut fixture, fork).await, TurnStatus::Failed);
    }
    assert_eq!(fixture.starts.get().len(), started, "nothing was started");
    // The way on that the refusal names.
    let moved = fixture.manager.move_thread_to_project(&forks[1], &project);
    moved.await.expect("move");
    assert_eq!(send(&mut fixture, &forks[1]).await, TurnStatus::Completed);

    git(fixture.repo.path(), &["worktree", "remove", "--force", &at]);
    git(fixture.repo.path(), &["worktree", "move", &away, &at]);
    // Git may answer only later: what proves it at the launch is recorded, too.
    fixture.forget_checkout_of(&forks[0]).await;
    assert_eq!(send(&mut fixture, &forks[0]).await, TurnStatus::Completed);
    let known = fixture.meta(&forks[0]).await;
    assert_eq!(known.checkout.expect("proven").owner, owner);
    assert_eq!(known.worktree_identity, None, "not its files to rewind");
    update(&fixture).await;
    let known = fixture.meta(&forks[0]).await;
    assert_eq!(known.checkout.expect("proven").owner, owner);
    assert_eq!(fixture.meta(&forks[1]).await.checkout, None);

    // Proven only as it leaves for another computer: what takes the folder while
    // its files are read is seen all the same.
    fixture.forget_checkout_of(&forks[0]).await;
    let on = fixture.manager.set_thread_moves_enabled(true);
    on.await.expect("on");
    let attempt = rein_protocol::ComputerMove {
        id: "move".into(),
        computer: HostId::new("studio"),
        name: "Studio".into(),
        project_id: "project".into(),
        phase: rein_protocol::MovePhase::Pending,
    };
    let begun = fixture.manager.begin_move(&forks[0], attempt);
    begun.await.expect("begin");
    let exported = fixture.manager.export_move(&forks[0]).await;
    assert_eq!(exported.err(), None);
    let checked = fixture.manager.check_moved_files(&forks[0]).await;
    assert_eq!(checked, Ok(()));
    git(fixture.repo.path(), &["worktree", "move", &at, &away]);
    std::fs::create_dir(&fixture.path).expect("folder");
    let checked = fixture.manager.check_moved_files(&forks[0]).await;
    assert_eq!(checked, Err(rein_protocol::MoveFailure::Repository));
    fixture.manager.shutdown().await;
}

/// 2.9.1 kept no repository for a new worktree when git did not answer in time. The
/// request says that rein made one: while the checkout is there it proves itself,
/// and anything else in its place is neither worked in nor sent to another
/// computer, by the thread or its fork.
#[tokio::test]
async fn a_requested_worktree_without_a_record_is_no_ordinary_folder() {
    let mut fixture = Fixture::new().await;
    let source = fixture.thread_id.clone();
    let forked = fixture
        .manager
        .fork_thread_as(&source, &fixture.turn_id, None)
        .await;
    let fork = forked.expect("fork").summary.thread_id;
    let owner = fixture.meta(&source).await.checkout.expect("record").owner;
    let forget = async |fixture: &Fixture| {
        for thread_id in [&source, &fork] {
            let handle = fixture.manager.inner.handle(thread_id).await;
            let handle = handle.expect("thread");
            let mut record = handle.lock().await;
            record.meta.worktree_identity = None;
            // No session outlives an update.
            record.session = SessionSlot::None;
        }
        fixture.forget_checkout_of(&fork).await;
        fixture.update_older_row(&source, Utc::now()).await;
        fixture.manager.note_forked_checkouts(None).await;
    };
    forget(&fixture).await;
    for thread_id in [&source, &fork] {
        let meta = fixture.meta(thread_id).await;
        assert_eq!(meta.checkout.expect("proven").owner, owner);
        assert_eq!(meta.worktree_identity, None);
    }

    fixture.clear();
    std::fs::create_dir(&fixture.path).expect("folder");
    std::fs::write(fixture.path.join("mine.txt"), "mine").expect("file");
    forget(&fixture).await;
    fixture
        .manager
        .set_thread_moves_enabled(true)
        .await
        .expect("on");
    fixture.events = fixture.manager.subscribe();
    let started = fixture.starts.get().len();
    for thread_id in [&source, &fork] {
        assert_eq!(fixture.meta(thread_id).await.checkout, None);
        let sent = fixture
            .manager
            .send_message(thread_id, "go on".into(), Vec::new());
        sent.await.expect("send");
        assert_eq!(
            next_turn_status(&mut fixture.events).await,
            TurnStatus::Failed
        );
        let attempt = rein_protocol::ComputerMove {
            id: format!("move-{thread_id}"),
            computer: HostId::new("studio"),
            name: "Studio".into(),
            project_id: "project".into(),
            phase: rein_protocol::MovePhase::Pending,
        };
        fixture
            .manager
            .begin_move(thread_id, attempt)
            .await
            .expect("begin");
        let exported = fixture.manager.export_move(thread_id).await;
        assert_eq!(exported.err(), Some(rein_protocol::MoveFailure::Repository));
    }
    assert_eq!(fixture.starts.get().len(), started, "nothing was started");
    let events = fixture
        .manager
        .inner
        .journal
        .read_wire_since(&source, 0)
        .await;
    let said = format!("{:?}", events.expect("events"));
    assert!(said.contains("its record of it is incomplete"));
    fixture.manager.shutdown().await;
}

/// Somebody can put another checkout, or a plain folder, in the worktree's place
/// while git or the project's hook is at work on it. That one is never the
/// thread's: no record names it, its fork does not get it either, and neither the
/// setup nor an agent runs in it.
#[tokio::test]
async fn what_takes_the_place_during_a_restore_is_never_the_threads() {
    for step in ["checked out", "whole"] {
        for plain in [false, true] {
            let case = format!("at `{step}`, plain {plain}");
            let mut fixture = Fixture::new().await;
            let setups = Arc::new(Setups::default());
            fixture
                .manager
                .set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
            let forked = fixture
                .manager
                .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
                .await;
            let fork = forked.expect("fork").summary.thread_id;
            let identity = fixture.meta(&fixture.thread_id).await.worktree_identity;
            fixture.clear();
            let send = async |fixture: &mut Fixture| {
                let sent = fixture
                    .manager
                    .send_message(&fork, "go on".into(), Vec::new());
                sent.await.expect("send");
                next_turn_status(&mut fixture.events).await
            };
            fixture.events = fixture.manager.subscribe();
            let path = fixture.path.clone();
            let away = fixture.root.join("away");
            let swap = {
                let repo = fixture.repo.path().to_owned();
                let (path, away) = (path.clone(), away.clone());
                move || {
                    let [at, to] = [&path, &away].map(|path| path.to_str().expect("path"));
                    git(&repo, &["worktree", "move", at, to]);
                    if plain {
                        std::fs::create_dir(&path).expect("folder");
                    } else {
                        git(&repo, &["worktree", "add", "-q", "-b", "theirs", at]);
                        let theirs = crate::worktrees::git::checkout_at(&path).expect("checkout");
                        assert!(crate::worktrees::ownership::mark(&theirs.admin, "theirs"));
                    }
                    std::fs::write(path.join("mine.txt"), "mine").expect("file");
                }
            };
            crate::worktrees::create::test_hooks::meanwhile(path.clone(), step, Box::new(swap));
            let started = fixture.starts.get().len();
            assert_eq!(send(&mut fixture).await, TurnStatus::Failed, "{case}");
            assert!(away.join("work.txt").is_file(), "{case}");
            for thread_id in [&fixture.thread_id, &fork] {
                let meta = fixture.meta(thread_id).await;
                let checkout = meta.checkout.expect("record");
                assert_ne!(checkout.owner.as_deref(), Some("theirs"), "{case}");
                assert_eq!(checkout.branch.as_deref(), Some("feat/x"), "{case}");
                if *thread_id == fixture.thread_id {
                    assert_eq!(meta.worktree_identity, identity, "{case}");
                }
                assert!(
                    fixture.manager.missing_worktree(thread_id).await.is_some(),
                    "{case}"
                );
            }
            assert_eq!(send(&mut fixture).await, TurnStatus::Failed, "{case}");
            assert_eq!(fixture.starts.get().len(), started, "{case}");
            assert_eq!(setups.count(), 0, "{case}");
            let mine = std::fs::read_to_string(path.join("mine.txt"));
            assert_eq!(mine.expect("kept"), "mine", "{case}");
            assert!(!path.join("work.txt").exists(), "{case}");
            fixture.manager.shutdown().await;
        }
    }
}

/// Counts the worktree setups it was asked for.
#[derive(Default)]
struct Setups(std::sync::atomic::AtomicUsize);

impl Setups {
    fn count(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits for the setup that runs beside an agent's turn.
    async fn reach(&self, count: usize) {
        for _ in 0..500 {
            if self.count() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(self.count(), count);
    }
}

#[async_trait::async_trait]
impl WorktreeHook for Setups {
    async fn worktree_created(self: Arc<Self>, _thread_id: &ThreadId, _worktree: &Path) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A daemon killed at any step of a restore loses nothing, whether or not the startup
/// sweep came first. Once git registered the worktree, no message and no sweep
/// touches it, not even without anybody's file in it: a person decides. Before that,
/// or once they removed it, the next message starts over on the branch git's dropped
/// registration named, and all of it is done once, the setup included.
#[tokio::test]
async fn a_restore_killed_at_any_step_removes_nothing() {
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
            std::fs::remove_dir_all(&path).expect("rm -rf");

            fixture.cut_short_at(step).await;
            assert_eq!(setups.count(), 0, "{case}");
            if swept {
                let in_use = [path.display().to_string()];
                let gone = crate::worktrees::create::sweep_pending(&fixture.root, &in_use);
                assert!(gone.is_empty(), "{case}");
            }
            let left = crate::worktrees::git::checkout_at(&path).map(|found| {
                // One made again has another token.
                crate::worktrees::ownership::token_of(&found.admin)
            });
            if left.is_some() {
                let registered = fixture.registered();
                let shown = fixture.interrupted().await.expect(&case);
                assert!(shown.reason.contains("nothing is in it but"), "{shown:?}");
                assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
                assert_eq!(fixture.interrupted().await, Some(shown), "{case}");
                assert_eq!(fixture.registered(), registered, "{case}");
                fixture.clear();
            }
            let missing = fixture.manager.missing_worktree(&fixture.thread_id).await;
            assert_eq!(
                missing.expect(&case).restore,
                WorktreeRestore::Ready,
                "{case}"
            );

            assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
            let head = crate::worktrees::git::run(&path, ["symbolic-ref", "HEAD"]);
            assert_eq!(head.expect("HEAD"), "refs/heads/feat/y", "{case}");
            let status = crate::worktrees::git::run(&path, ["status", "--porcelain"]);
            assert_eq!(status.expect("status"), "", "{case}");
            assert!(path.join("work.txt").is_file(), "{case}");
            let checkout = fixture.meta(&fixture.thread_id).await.checkout;
            let checkout = checkout.expect("record");
            assert_eq!(checkout.restoring, None, "{case}");
            assert_ne!(Some(checkout.owner), left, "{case}");
            setups.reach(1).await;
            let again = fixture
                .manager
                .restore_worktree(&fixture.thread_id, RestoreChoice::default());
            again.await.expect("nothing to do");
            assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
            assert_eq!(setups.count(), 1, "{case}");
            fixture.manager.shutdown().await;
        }
    }
}

/// Nothing is ever run a second time in a checkout that was cut short: its hook
/// may have ended, and a person may have worked there since. No agent gets in
/// either, until the person used it as it is, with nothing more run in it, or gave
/// it up, and the next message made it afresh.
#[cfg(unix)]
#[tokio::test]
async fn what_a_cut_short_restore_left_is_the_persons_to_decide_about() {
    use std::os::unix::fs::PermissionsExt;
    for use_it in [true, false] {
        for step in ["checked out", "whole"] {
            let case = format!("cut short at `{step}`, used {use_it}");
            let mut fixture = Fixture::new().await;
            let setups = Arc::new(Setups::default());
            fixture
                .manager
                .set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
            let told = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = Arc::clone(&told);
            fixture.manager.set_worktree_restored(Arc::new(move |_, _| {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }));
            let forked = fixture
                .manager
                .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
                .await;
            let fork = forked.expect("fork").summary.thread_id;
            let path = fixture.path.clone();
            let env = path.join(".env");
            // Copies a template into a new worktree only, over what is there.
            let ran = fixture.root.join("hook-ran");
            let hook = fixture.repo.path().join(".git/hooks/post-checkout");
            let script = format!(
                "#!/bin/sh\ncase $1 in *[!0]*) exit 0;; esac\necho template > .env\necho >> '{}'\n",
                ran.display()
            );
            std::fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks");
            std::fs::write(&hook, script).expect("hook");
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&hook, mode).expect("chmod");
            let exclude = fixture.repo.path().join(".git/info/exclude");
            std::fs::create_dir_all(exclude.parent().expect("info")).expect("info");
            std::fs::write(exclude, ".env\n").expect("exclude");
            let hooks_run = || {
                std::fs::read_to_string(&ran)
                    .unwrap_or_default()
                    .lines()
                    .count()
            };

            fixture.clear();
            fixture.cut_short_at(step).await;
            std::fs::write(&env, "mine\n").expect("edit");
            let started = fixture.starts.get().len();
            assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
            let left = fixture.interrupted().await.expect("to decide about");
            assert!(left.reason.contains(".env"), "{case}: {left:?}");
            let old_app = fixture.blocked().await;
            assert!(
                old_app.contains("Settings → Worktrees"),
                "{case}: {old_app}"
            );
            let events = &fixture.manager.inner.journal;
            let said = events.read_wire_since(&fixture.thread_id, 0).await;
            let said = format!("{:?}", said.expect("events"));
            for choice in ["Use it as it is", "Remove anyway", "Move to project"] {
                assert!(said.contains(choice), "{case}");
            }

            // A choice about another checkout decides nothing.
            fixture
                .use_as_it_is("another")
                .await
                .expect_err("not shown");
            assert!(fixture.interrupted().await.is_some(), "{case}");
            assert_eq!(fixture.starts.get().len(), started, "{case}");
            assert_eq!(told.load(std::sync::atomic::Ordering::SeqCst), 1, "{case}");

            if use_it {
                fixture.use_as_it_is(&left.identity).await.expect(&case);
                assert_eq!(told.load(std::sync::atomic::Ordering::SeqCst), 2, "{case}");
                // From a second window: the same decision about the same checkout.
                fixture.use_as_it_is(&left.identity).await.expect(&case);
            } else {
                fixture.clear();
            }
            for thread_id in [&fixture.thread_id, &fork] {
                let missing = fixture.manager.missing_worktree(thread_id).await;
                assert_eq!(missing.is_none(), use_it, "{case}: {missing:?}");
            }
            assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
            let expected = if use_it { "mine\n" } else { "template\n" };
            assert_eq!(
                std::fs::read_to_string(&env).expect("read"),
                expected,
                "{case}"
            );
            assert_eq!(hooks_run(), if use_it { 1 } else { 2 }, "{case}");
            if use_it {
                assert_eq!(setups.count(), 0, "{case}");
            } else {
                setups.reach(1).await;
            }
            let checkout = fixture.meta(&fixture.thread_id).await.checkout;
            assert_eq!(checkout.expect("record").restoring, None, "{case}");
            fixture.manager.shutdown().await;
        }
    }
}

/// The person hears that a checkout has submodules, whose commits may be nowhere
/// else. Used as it is, it is the thread's on the branch it is on by then, with
/// nothing more done in it.
#[tokio::test]
async fn a_cut_short_restore_says_that_it_has_submodules() {
    let library = worktree_repo();
    for step in ["checked out", "whole"] {
        let mut fixture = Fixture::new().await;
        fixture.add_submodule(library.path());
        fixture.manager.note_checkout(&fixture.thread_id).await;
        fixture.clear();
        fixture.cut_short_at(step).await;
        let readme = fixture.path.join("library/README.md");
        let left = fixture.interrupted().await.expect(step);
        let cloned = left.reason == "contains submodules";
        assert_eq!(cloned, step == "whole", "{step}: {left:?}");
        assert_eq!(readme.is_file(), cloned, "{step}");
        assert_eq!(fixture.send().await, TurnStatus::Failed);
        git(&fixture.path, &["checkout", "-q", "-b", "mine"]);
        let _ = std::fs::remove_file(&readme);
        fixture.use_as_it_is(&left.identity).await.expect("used");
        let checkout = fixture.meta(&fixture.thread_id).await.checkout;
        let checkout = checkout.expect("record");
        assert_eq!(checkout.branch.as_deref(), Some("mine"));
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{step}");
        assert!(!readme.exists(), "{step}");
        fixture.manager.shutdown().await;
    }
}

/// What somebody put into a checkout after the restore was killed is not the
/// restore's to delete, nor is one git has locked: the turn fails and says what
/// is there. Moved out or unlocked, it is still theirs to remove, and the next
/// message then starts over. With a file git itself wrote, only its content tells.
/// Used as it is, it is the thread's, also when the restore was killed before it
/// could write its mark.
#[tokio::test]
async fn a_half_made_checkout_somebody_wrote_to_stays() {
    type Change<'a> = &'a dyn Fn(&Fixture);
    let changes: [(&str, &str, Change<'_>, Change<'_>); 3] = [
        (
            "a new file",
            "notes.md",
            &|fixture| std::fs::write(fixture.path.join("notes.md"), "mine").expect("save"),
            &|fixture| std::fs::remove_file(fixture.path.join("notes.md")).expect("move out"),
        ),
        (
            "an edited file of a partial checkout",
            "work.txt",
            &|fixture| {
                std::fs::write(fixture.path.join("README.md"), "hello\n").expect("as git did");
                std::fs::write(fixture.path.join("work.txt"), "mine").expect("save");
            },
            &|fixture| std::fs::remove_file(fixture.path.join("work.txt")).expect("move out"),
        ),
        (
            "a lock",
            "git has it locked",
            &|fixture| {
                let at = fixture.path.to_str().expect("path");
                git(fixture.repo.path(), &["worktree", "lock", at]);
            },
            &|fixture| {
                let at = fixture.path.to_str().expect("path");
                git(fixture.repo.path(), &["worktree", "unlock", at]);
            },
        ),
    ];
    for step in ["registered", "marked"] {
        for swept in [false, true] {
            for (what, named, change, undo) in &changes {
                let case = format!("killed at `{step}`, swept {swept}, {what}");
                let mut fixture = Fixture::new().await;
                fixture.clear();
                crate::worktrees::create::test_hooks::kill_at(fixture.path.clone(), step);
                assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
                change(&fixture);
                let path = fixture.path.clone();
                let files = || -> std::collections::BTreeMap<_, _> {
                    std::fs::read_dir(&path)
                        .expect("read")
                        .map(|entry| {
                            let path = entry.expect("entry").path();
                            let text = std::fs::read(&path).expect("read");
                            (path, text)
                        })
                        .collect()
                };
                let before = files();
                let registered = fixture.registered();
                if swept {
                    let in_use = [fixture.path.display().to_string()];
                    let gone = crate::worktrees::create::sweep_pending(&fixture.root, &in_use);
                    assert!(gone.is_empty(), "{case}");
                }
                let error = fixture
                    .manager
                    .restore_worktree(&fixture.thread_id, RestoreChoice::default())
                    .await
                    .expect_err(&case)
                    .to_string();
                assert!(error.contains(named), "{case}: {error}");
                assert!(error.contains("was cut short"), "{case}: {error}");
                assert_eq!(files(), before, "{case}");
                assert_eq!(fixture.registered(), registered, "{case}");
                assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
                assert_eq!(files(), before, "{case}");

                if swept {
                    let left = fixture.interrupted().await.expect(&case);
                    fixture.use_as_it_is(&left.identity).await.expect(&case);
                    assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
                    assert_eq!(files(), before, "{case}");
                    fixture.manager.shutdown().await;
                    continue;
                }
                undo(&fixture);
                assert_eq!(fixture.send().await, TurnStatus::Failed, "{case}");
                fixture.clear();
                assert_eq!(fixture.send().await, TurnStatus::Completed, "{case}");
                let text = std::fs::read_to_string(fixture.path.join("work.txt"));
                assert_eq!(text.expect("whole"), "work\n", "{case}");
                fixture.manager.shutdown().await;
            }
        }
    }
}

/// A record that cannot be written stops a restore with nothing changed: only
/// git's registration names the branch that was switched to in a terminal, and
/// the restore would drop it. Killed right after that drop, the daemon that
/// starts next knows the branch from the journal alone.
#[tokio::test]
async fn a_restore_begins_only_once_its_record_is_on_disk() {
    let dir = tempfile::tempdir().expect("dir");
    let journal = async || {
        let journal = SqliteJournal::connect(dir.path().join("events.db")).await;
        Arc::new(journal.expect("journal")) as Arc<dyn Journal>
    };
    let data = tempfile::tempdir().expect("data");
    let root = crate::worktrees::git::norm(data.path());
    let fixture = Fixture::with_journal(data, root, journal().await).await;
    git(&fixture.path, &["checkout", "-q", "-b", "feat/y"]);
    let away = dir.path().join("away");
    std::fs::rename(&fixture.path, &away).expect("the folder is gone");
    let registered = fixture.registered();
    let before = fixture.meta(&fixture.thread_id).await;

    fixture.manager.fail_append_after(0, "the disk is full");
    let error = fixture
        .manager
        .restore_worktree(&fixture.thread_id, RestoreChoice::default())
        .await
        .expect_err("not recorded");
    assert!(error.to_string().contains("the disk is full"), "{error}");
    assert_eq!(fixture.registered(), registered);
    assert!(!fixture.path.exists());
    let after = fixture.meta(&fixture.thread_id).await;
    assert_eq!(after.checkout, before.checkout, "as it is on disk");

    // The next try is not held up by it.
    let step = "registration dropped";
    crate::worktrees::create::test_hooks::kill_at(fixture.path.clone(), step);
    // A killed daemon writes nothing after the first record, either.
    fixture.manager.fail_append_after(1, "killed");
    fixture
        .manager
        .restore_worktree(&fixture.thread_id, RestoreChoice::default())
        .await
        .expect_err("killed");
    assert!(
        !fixture.registered().contains("feat/y"),
        "nothing else has it"
    );

    // The process is gone; only the file is left.
    let (id, path, creator) = (
        fixture.thread_id.clone(),
        fixture.path.clone(),
        Arc::clone(&fixture.creator),
    );
    let second = open_test_manager_with_journal(
        FakeHarness::new(),
        HostId::new("host_test"),
        journal().await,
    )
    .await;
    second.set_worktree_creator(creator);
    second
        .restore_worktree(&id, RestoreChoice::default())
        .await
        .expect("restore");
    let head = crate::worktrees::git::run(&path, ["symbolic-ref", "HEAD"]);
    assert_eq!(head.expect("HEAD"), "refs/heads/feat/y");
    second.shutdown().await;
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
        fixture
            .manager
            .restore_worktree(&fixture.thread_id, RestoreChoice::default()),
        fixture
            .manager
            .restore_worktree(&fork, RestoreChoice::default()),
    );
    source.expect("the source goes on");
    copy.expect("the fork goes on");
    let told = told.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(told, 2, "begun and done, once");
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

/// What one of the threads that share a worktree recorded as done is done for all of
/// them: a daemon killed between their records leaves no unfinished restore, of a
/// checkout or of the choice to use one as it is.
#[tokio::test]
async fn a_restore_one_thread_recorded_as_done_is_done_for_its_forks() {
    for chosen in [false, true] {
        let mut fixture = Fixture::new().await;
        let forked = fixture
            .manager
            .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
            .await;
        let fork = forked.expect("fork").summary.thread_id;
        fixture.clear();
        // The source's record of the end is written, and the fork's is not.
        if chosen {
            fixture.cut_short_at("checked out").await;
            let left = fixture.interrupted().await.expect("cut short");
            fixture.manager.fail_append_after(1, "killed");
            let used = fixture.use_as_it_is(&left.identity).await;
            used.expect_err("killed between the two");
        } else {
            fixture.manager.fail_append_after(3, "killed");
            let restored = fixture
                .manager
                .restore_worktree(&fixture.thread_id, RestoreChoice::default());
            restored.await.expect_err("killed between the two");
        }
        let of = async |id: &ThreadId| fixture.meta(id).await.checkout.expect("record");
        assert_eq!(of(&fixture.thread_id).await.restoring, None, "{chosen}");
        assert!(of(&fork).await.restoring.is_some(), "{chosen}");
        let admin = || {
            let found = crate::worktrees::git::checkout_at(&fixture.path);
            crate::worktrees::ownership::identity(&found.expect("checkout").admin)
        };
        let before = admin();

        assert_eq!(fixture.manager.missing_worktree(&fork).await, None);
        let again = fixture
            .manager
            .restore_worktree(&fork, RestoreChoice::default());
        again.await.expect("it is done");
        assert_eq!(admin(), before, "{chosen}: the same one");
        assert_eq!(of(&fork).await, of(&fixture.thread_id).await, "{chosen}");
        fixture.manager.shutdown().await;
    }
}

/// What a restore left that was cut short is its own thread's to decide about. Another
/// thread that had the same branch at the same path does not take it for a checkout
/// somebody made there, before or after git's record of it has the token: it is told
/// which thread to go to, and what it would have recorded ends no choice.
#[tokio::test]
async fn another_threads_cut_short_restore_is_never_accepted() {
    for step in ["registered", "marked", "checked out"] {
        let mut fixture = Fixture::new().await;
        let first = fixture.thread_id.clone();
        fixture.clear();
        let mut request = new_thread(HostId::new("host_test"), fixture.repo.path(), "theirs");
        request.worktree = Some(rein_protocol::WorktreeRequest::Named("feat/x".into()));
        let other = fixture.manager.create_thread(request).await.expect("other");
        let done = next_turn_status(&mut fixture.events).await;
        assert_eq!(done, TurnStatus::Completed);
        assert_eq!(Path::new(&other.summary.workspace_path), fixture.path);
        fixture.clear();
        fixture.thread_id = other.thread_id.clone();
        fixture.cut_short_at(step).await;
        let left = fixture.interrupted().await.expect("cut short");
        let started = fixture.starts.get().len();
        let before = (
            fixture.meta(&first).await.checkout,
            fixture.meta(&other.thread_id).await.checkout,
        );

        // The first one has no restore of its own under way.
        assert_eq!(before.0.as_ref().expect("record").restoring, None);
        fixture.thread_id = first.clone();
        let reason = fixture.blocked().await;
        assert!(reason.contains("in another thread, \"theirs\""), "{reason}");
        assert_eq!(fixture.interrupted().await, None, "{step}");
        let used = fixture.use_as_it_is(&left.identity).await;
        used.expect_err("not its own");
        assert_eq!(fixture.send().await, TurnStatus::Failed, "{step}");
        assert_eq!(fixture.starts.get().len(), started, "{step}");
        let now = (
            fixture.meta(&first).await.checkout,
            fixture.meta(&other.thread_id).await.checkout,
        );
        assert_eq!(now, before, "{step}");

        // The choice is still there, and once it is made both can go on, the first one
        // only when git's index says that the files are all there.
        fixture.thread_id = other.thread_id.clone();
        assert_eq!(fixture.interrupted().await, Some(left.clone()), "{step}");
        fixture.use_as_it_is(&left.identity).await.expect("used");
        fixture.thread_id = first;
        if step != "checked out" {
            let reason = fixture.blocked().await;
            assert!(reason.contains("are not complete"), "{step}: {reason}");
            assert_eq!(fixture.send().await, TurnStatus::Failed, "{step}");
            git(&fixture.path, &["reset", "-q", "--hard"]);
        }
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{step}");
        fixture.manager.shutdown().await;
    }
}

/// When the thread whose restore was cut short moves away, the decision stays with the
/// other one that had the same branch at the same path, also after a restart: no agent
/// starts there, and it has the choice. So it is for a checkout git finished and the
/// project's hook did not. A move never comes between the steps of a running restore.
#[cfg(unix)]
#[tokio::test]
async fn a_cut_short_restore_outlives_the_move_of_its_thread() {
    use std::os::unix::fs::PermissionsExt;
    for hook_failed in [false, true] {
        let dir = tempfile::tempdir().expect("dir");
        let journal = async || {
            let journal = SqliteJournal::connect(dir.path().join("events.db")).await;
            Arc::new(journal.expect("journal")) as Arc<dyn Journal>
        };
        let data = tempfile::tempdir().expect("data");
        let root = crate::worktrees::git::norm(data.path());
        let mut fixture = Fixture::with_journal(data, root, journal().await).await;
        let first = fixture.thread_id.clone();
        fixture.clear();
        let mut request = new_thread(HostId::new("host_test"), fixture.repo.path(), "theirs");
        request.worktree = Some(rein_protocol::WorktreeRequest::Named("feat/x".into()));
        let other = fixture.manager.create_thread(request).await.expect("other");
        let done = next_turn_status(&mut fixture.events).await;
        assert_eq!(done, TurnStatus::Completed);
        fixture.clear();
        fixture.thread_id = other.thread_id.clone();
        if hook_failed {
            let hook = fixture.repo.path().join(".git/hooks/post-checkout");
            std::fs::create_dir_all(hook.parent().expect("hooks")).expect("folder");
            std::fs::write(&hook, "#!/bin/sh\necho made > made.txt\nexit 1\n").expect("hook");
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("mode");
            assert_eq!(fixture.send().await, TurnStatus::Failed);
        } else {
            fixture.cut_short_at("marked").await;
        }
        let left = fixture.interrupted().await.expect("cut short");
        let admin = crate::worktrees::git::checkout_at(&fixture.path).expect("left");
        assert_eq!(
            crate::worktrees::ownership::has_index(&admin.admin),
            hook_failed
        );

        let project = fixture.repo.path().display().to_string();
        let running = fixture.creator.hold_folder(&fixture.path).await;
        let moved = fixture
            .manager
            .move_thread_to_project(&other.thread_id, &project)
            .await;
        let refused = moved.expect_err("a restore runs").to_string();
        assert!(refused.contains("is being checked out"), "{refused}");
        drop(running);
        assert!(fixture.meta(&first).await.worktree_identity.is_some());
        fixture
            .manager
            .move_thread_to_project(&other.thread_id, &project)
            .await
            .expect("move");
        assert_eq!(fixture.meta(&other.thread_id).await.checkout, None);

        // Only the file is left of the daemon.
        fixture.manager.shutdown().await;
        let (harness, starts) = FakeHarness::new().with_session_starts();
        let host = HostId::new("host_test");
        fixture.manager = open_test_manager_with_journal(harness, host, journal().await).await;
        fixture
            .manager
            .set_worktree_creator(Arc::clone(&fixture.creator));
        fixture.events = fixture.manager.subscribe();
        fixture.starts = starts;
        fixture.thread_id = first;
        assert_eq!(fixture.interrupted().await, Some(left.clone()));
        assert_eq!(fixture.send().await, TurnStatus::Failed, "{hook_failed}");
        assert_eq!(fixture.starts.get().len(), 0, "{hook_failed}");
        assert_eq!(fixture.interrupted().await, Some(left.clone()));
        fixture.use_as_it_is(&left.identity).await.expect("used");
        assert_eq!(fixture.send().await, TurnStatus::Completed, "{hook_failed}");
        // Its earlier turns were in another checkout.
        let identity = fixture.meta(&fixture.thread_id).await.worktree_identity;
        assert_eq!(identity, None, "nothing is rewound in it");
        fixture.manager.shutdown().await;
    }
}

/// A fork that moves away leaves its source what that had: the restore was of its own
/// checkout, in which it can still rewind files.
#[tokio::test]
async fn a_fork_that_moves_away_leaves_its_source_the_rewinds() {
    let mut fixture = Fixture::new().await;
    let forked = fixture
        .manager
        .fork_thread_as(&fixture.thread_id, &fixture.turn_id, None)
        .await;
    let fork = forked.expect("fork").summary.thread_id;
    fixture.clear();
    fixture.cut_short_at("marked").await;
    let left = fixture.interrupted().await.expect("cut short");
    let project = fixture.repo.path().display().to_string();
    let moved = fixture.manager.move_thread_to_project(&fork, &project);
    moved.await.expect("move");
    fixture.use_as_it_is(&left.identity).await.expect("used");
    let meta = fixture.meta(&fixture.thread_id).await;
    let now = crate::worktrees::git::linked_identity(&fixture.path);
    assert!(now.is_some());
    assert_eq!(meta.worktree_identity, now);
    fixture.manager.shutdown().await;
}

/// A checkout at the thread's path that no thread knows anything of is not gone on in
/// before git wrote its index: some of its files are not there.
#[tokio::test]
async fn a_checkout_without_an_index_is_never_accepted() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    let at = fixture.path.to_str().expect("path");
    let add = ["worktree", "add", "-q", "--no-checkout", at, "feat/x"];
    git(fixture.repo.path(), &add);
    let before = fixture.meta(&fixture.thread_id).await.checkout;
    let started = fixture.starts.get().len();
    let reason = fixture.blocked().await;
    assert!(reason.contains("are not complete"), "{reason}");
    assert_eq!(fixture.send().await, TurnStatus::Failed);
    assert_eq!(fixture.starts.get().len(), started);
    assert_eq!(fixture.meta(&fixture.thread_id).await.checkout, before);
    git(&fixture.path, &["reset", "-q", "--hard"]);
    assert_eq!(fixture.send().await, TurnStatus::Completed);
    fixture.manager.shutdown().await;
}

/// A fork that missed the end of one restore knows that it is done, and still does not
/// accept what the next one left, which began without it.
#[tokio::test]
async fn a_fork_that_missed_a_restores_end_does_not_accept_the_next_ones_rest() {
    let mut fixture = Fixture::new().await;
    let source = fixture.thread_id.clone();
    let forked = fixture
        .manager
        .fork_thread_as(&source, &fixture.turn_id, None)
        .await;
    let fork = forked.expect("fork").summary.thread_id;
    fixture.clear();
    fixture.manager.fail_append_after(3, "killed");
    let restored = fixture
        .manager
        .restore_worktree(&source, RestoreChoice::default());
    restored.await.expect_err("killed between the two");
    fixture.clear();
    fixture.cut_short_at("marked").await;
    let left = fixture.interrupted().await.expect("cut short");
    let before = fixture.meta(&fork).await.checkout;
    let of_source = fixture.meta(&source).await;
    let started = fixture.starts.get().len();

    fixture.thread_id = fork.clone();
    let reason = fixture.blocked().await;
    let named = format!("in another thread, \"{}\"", of_source.title);
    assert!(reason.contains(&named), "{reason}");
    assert_eq!(fixture.send().await, TurnStatus::Failed);
    assert_eq!(fixture.starts.get().len(), started);
    assert_eq!(fixture.meta(&fork).await.checkout, before);
    assert_eq!(fixture.meta(&source).await.checkout, of_source.checkout);
    fixture.thread_id = source;
    assert_eq!(fixture.interrupted().await, Some(left));
    fixture.manager.shutdown().await;
}

/// The claim of a folder says which restore used it last, not what is in it now.
/// Another repository's worktree there is not the interrupted one, however alike it
/// looks: nothing removes or marks it, with a file in it or without.
#[tokio::test]
async fn another_repositorys_worktree_in_a_cut_short_restores_place_stays() {
    for saved in [false, true] {
        let mut fixture = Fixture::new().await;
        fixture.clear();
        fixture.cut_short_at("registered").await;
        let shown = fixture.interrupted().await.expect("cut short");
        fixture.clear();
        let other = worktree_repo();
        let at = fixture.path.to_str().expect("path");
        let add = ["worktree", "add", "-q", "--no-checkout", "-b", "feat/x", at];
        git(other.path(), &add);
        if saved {
            std::fs::write(fixture.path.join("notes.md"), "mine").expect("save");
        }
        let found = crate::worktrees::git::checkout_at(&fixture.path).expect("theirs");
        let theirs = crate::worktrees::ownership::identity(&found.admin).expect("identity");

        assert_eq!(fixture.send().await, TurnStatus::Failed, "{saved}");
        assert!(fixture.blocked().await.contains("something else is at"));
        assert_eq!(fixture.interrupted().await, None, "{saved}");
        for identity in [&shown.identity, &theirs] {
            let used = fixture.use_as_it_is(identity).await;
            used.expect_err("not the thread's");
        }
        assert_eq!(crate::worktrees::ownership::token_of(&found.admin), None);
        let now = crate::worktrees::git::checkout_at(&fixture.path);
        assert_eq!(now.as_ref(), Some(&found), "{saved}");
        assert_eq!(fixture.path.join("notes.md").is_file(), saved);
        fixture.manager.shutdown().await;
    }
}

/// A choice is about the checkout that was shown. One somebody made by hand in its
/// place, on the same branch, is not that one: the choice changes nothing, and the
/// next message goes on there as in any such checkout.
#[tokio::test]
async fn a_choice_about_a_replaced_checkout_decides_nothing() {
    let mut fixture = Fixture::new().await;
    fixture.clear();
    fixture.cut_short_at("checked out").await;
    let shown = fixture.interrupted().await.expect("cut short");
    fixture.clear();
    let at = fixture.path.to_str().expect("path");
    git(
        fixture.repo.path(),
        &["worktree", "add", "-q", at, "feat/x"],
    );
    let before = fixture.meta(&fixture.thread_id).await.checkout;
    let used = fixture.use_as_it_is(&shown.identity).await;
    let error = used.expect_err("another one").to_string();
    assert!(error.contains("may not be the checkout"), "{error}");
    let found = crate::worktrees::git::checkout_at(&fixture.path).expect("by hand");
    assert_eq!(crate::worktrees::ownership::token_of(&found.admin), None);
    assert_eq!(fixture.meta(&fixture.thread_id).await.checkout, before);
    assert_eq!(fixture.send().await, TurnStatus::Completed);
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
    assert!(
        manager
            .restore_worktree(&id, RestoreChoice::default())
            .await
            .is_err()
    );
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
    async fn manager(host: &str, data: &Path) -> (ThreadManager, Arc<Setups>, Sessions) {
        let (harness, starts) = FakeHarness::new().with_session_starts();
        let (harness, mcp) = harness.with_mcp_injection();
        let manager = open_test_manager(harness, HostId::new(host)).await;
        manager.set_worktree_creator(Arc::new(WorktreeCreator::new(
            data.to_path_buf(),
            Arc::new(WorktreeSettingsStore::in_memory()),
        )));
        let setups = Arc::new(Setups::default());
        manager.set_worktree_hook(Arc::clone(&setups) as Arc<dyn WorktreeHook>);
        (manager, setups, Sessions(starts, mcp))
    }

    /// What the sessions of a manager were started with.
    struct Sessions(rein_harness::SessionStarts, rein_harness::SessionMcp);

    impl Sessions {
        fn count(&self) -> usize {
            self.0.get().len()
        }

        /// Whether the last one was told that the code is a stranger's, and
        /// got the environment that holds git back.
        fn last_is_held(&self) -> bool {
            let told = self.0.get().last().expect("a session").foreign;
            let env = self.1.get().last().expect("a session").env.clone();
            assert_eq!(env.contains_key("GIT_CONFIG_PARAMETERS"), told);
            assert_eq!(env.contains_key("GIT_LFS_SKIP_SMUDGE"), told);
            told
        }
    }

    /// A clone of `upstream` whose hooks are the checkout's own.
    fn clone(upstream: &Path, project: &Path) {
        let (from, to) = (upstream.to_str().unwrap(), project.to_str().unwrap());
        git(upstream, &["clone", "-q", from, to]);
        git(project, &["config", "core.hooksPath", "hooks"]);
        git(project, &["config", "user.email", "wt@rein.invalid"]);
        git(project, &["config", "user.name", "rein test"]);
        for command in ["clean", "smudge"] {
            git(
                project,
                &["config", &format!("filter.own.{command}"), "./hooks/filter"],
            );
        }
    }

    /// The hooks git runs by itself, and a filter, all the checkout's own.
    const OWN: [&str; 4] = [
        "filter",
        "post-index-change",
        "pre-commit",
        "reference-transaction",
    ];

    struct Pull {
        dir: tempfile::TempDir,
        manager: ThreadManager,
        events: broadcast::Receiver<WireEvent>,
        setups: Arc<Setups>,
        sessions: Sessions,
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
            // A new worktree gets the hook of the project's own checkout.
            for repo in [&upstream, &project] {
                std::fs::create_dir(repo.join("hooks")).expect("hooks");
                let hook = repo.join("hooks/post-checkout");
                std::fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").expect("hook");
                std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
                    .expect("mode");
            }
            let log = dir.path().join("git-ran");
            for name in OWN {
                let hook = upstream.join("hooks").join(name);
                let script = format!("#!/bin/sh\necho {name} >> '{}'\nexec cat\n", log.display());
                std::fs::write(&hook, script).expect("hook");
                std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
                    .expect("mode");
            }
            std::fs::write(upstream.join(".gitattributes"), "*.own filter=own\n").expect("file");
            std::fs::write(upstream.join("some.own"), "own\n").expect("file");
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

            let (manager, setups, sessions) = manager("host_test", &dir.path().join("data")).await;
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
                sessions,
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

        /// Which of [`OWN`] ran since the last look.
        fn git_ran(&self) -> Vec<String> {
            let log = self.dir.path().join("git-ran");
            let ran = std::fs::read_to_string(&log).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            let ran: std::collections::BTreeSet<_> = ran.lines().map(str::to_owned).collect();
            ran.into_iter().collect()
        }

        /// What rein's git does in the thread's folder: a status, the fetch
        /// when the window gets the focus, a checkpoint, and then a commit
        /// from the git button.
        fn use_git(&self) -> (Vec<String>, Vec<String>) {
            use crate::worktrees::git as worktree_git;
            self.git_ran();
            std::fs::write(self.path.join("some.own"), "edited\n").expect("edit");
            let checkpoint = worktree_git::checkpoint_commit(&self.path);
            let checkpoint = checkpoint.expect("checkpoint").expect("a repository");
            let name = "refs/rein/checkpoints/test/one";
            worktree_git::keep_checkpoint_ref(&self.path, name, &checkpoint.tree).expect("ref");
            let bookkeeping = self.git_ran();
            crate::git_actions::status_blocking(&self.path).expect("status");
            crate::git_actions::fetch_when_due(&self.path);
            let seen = format!(
                "{:?}",
                worktree_git::run(&self.path, ["for-each-ref", "refs/rein"])
            );
            assert!(seen.contains("refs/rein/remote/"), "it fetched: {seen}");
            let id = uuid::Uuid::now_v7().to_string();
            std::fs::write(self.path.join("some.own"), id).expect("edit");
            crate::git_actions::commit_blocking(&self.path, "work", true, None).expect("commit");
            (bookkeeping, self.git_ran())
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
            .restore_worktree(&id, RestoreChoice::default())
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
            .restore_worktree(
                &id,
                RestoreChoice {
                    commit,
                    ..RestoreChoice::default()
                },
            )
            .await
            .expect("recreate");
        assert_eq!(pull.ran().await, NOTHING, "Recreate branch");

        assert!(pull.foreign(&id).await);
        assert!(pull.manager.setup_held(&id).await);
        assert_eq!(pull.manager.settle_actions_workspace(&id).await, None);
        pull.manager.shutdown().await;
    }

    /// What a killed restore left stays as it is. Once the person removed it, the
    /// next message starts over, and a fork's code is held again, with nothing
    /// of it run.
    #[tokio::test]
    async fn a_killed_restore_of_a_forks_worktree_starts_over_held() {
        for step in ["registered", "marked", "checked out", "whole"] {
            let mut pull = Pull::start(true, true).await;
            let id = pull.thread_id.clone();
            pull.clear();
            crate::worktrees::create::test_hooks::kill_at(pull.path.clone(), step);
            assert_eq!(pull.send(&id).await, TurnStatus::Failed, "{step}");
            let checkout = async || pull.manager.thread_meta(&id).await.unwrap().checkout;
            let begun = checkout().await.expect("record");
            assert!(begun.restoring.is_some(), "{step}");
            assert_eq!(begun.foreign, Some(true), "{step}");

            assert_eq!(pull.send(&id).await, TurnStatus::Failed, "{step}");
            assert!(pull.path.exists(), "{step}: rein removes nothing by itself");
            pull.clear();
            assert_eq!(pull.send(&id).await, TurnStatus::Completed, "{step}");
            assert_eq!(pull.ran().await, NOTHING, "{step}");
            let meta = pull.manager.thread_meta(&id).await.expect("meta");
            assert_eq!(meta.checkout.expect("record").restoring, None, "{step}");
            assert!(pull.manager.setup_held(&id).await, "{step}");
            pull.manager.set_up_worktree(&id).await.expect("set up");
            assert_eq!(pull.ran().await, EVERYTHING, "{step}");
            pull.manager.shutdown().await;
        }
    }

    /// What a killed restore left and a person then uses as it is stays a
    /// fork's, also when it was killed before it was marked as one. Only Run
    /// setup lets the code go.
    #[tokio::test]
    async fn a_forks_checkout_that_is_used_as_it_is_stays_held() {
        for step in ["registered", "marked", "checked out", "whole"] {
            let mut pull = Pull::start(true, false).await;
            let id = pull.thread_id.clone();
            pull.clear();
            crate::worktrees::create::test_hooks::kill_at(pull.path.clone(), step);
            assert_eq!(pull.send(&id).await, TurnStatus::Failed, "{step}");
            std::fs::write(pull.path.join("mine.txt"), "mine").expect("save");
            assert_eq!(pull.send(&id).await, TurnStatus::Failed, "{step}");
            let missing = pull.manager.missing_worktree(&id).await.expect("missing");
            let choice = RestoreChoice {
                as_it_is: Some(missing.interrupted.expect("the choice").identity),
                ..RestoreChoice::default()
            };
            pull.manager
                .restore_worktree(&id, choice)
                .await
                .expect("used as it is");
            assert!(crate::worktrees::git::is_held(&pull.path), "{step}");
            assert!(pull.foreign(&id).await, "{step}");
            assert!(pull.manager.setup_held(&id).await, "{step}");
            assert!(!pull.path.join("hook-ran").exists(), "{step}");
            assert_eq!(pull.send(&id).await, TurnStatus::Completed, "{step}");
            assert!(pull.sessions.last_is_held(), "{step}");
            assert!(pull.setups.0.lock().unwrap().is_empty(), "{step}");

            pull.manager.set_up_worktree(&id).await.expect("set up");
            assert!(pull.path.join("hook-ran").exists(), "{step}");
            assert!(!crate::worktrees::git::is_held(&pull.path), "{step}");
            let mine = std::fs::read_to_string(pull.path.join("mine.txt")).expect("kept");
            assert_eq!(mine, "mine", "{step}");
            pull.manager.shutdown().await;
        }
    }

    /// Two branches can have one folder name. Trusting the code there now says
    /// nothing about the code another thread had there before.
    #[tokio::test]
    async fn running_the_setup_trusts_one_worktree_not_its_path() {
        let mut pull = Pull::start(true, false).await;
        let host = HostId::new("host_test");
        // From inside the fork's folder, so both hold a stranger's code.
        let mut from = pull.path.clone();
        let mut last = None;
        for branch in ["mine", "rein-pr-7"] {
            let mut request = new_thread(host.clone(), &from, "start");
            request.worktree = Some(WorktreeRequest::Named(branch.into()));
            let created = pull.manager.create_thread(request).await.expect("thread");
            assert_eq!(
                next_turn_status(&mut pull.events).await,
                TurnStatus::Completed
            );
            from = PathBuf::from(&created.summary.workspace_path);
            last = Some(created.thread_id);
            if branch == "mine" {
                pull.clear();
            }
        }
        assert_eq!(from, pull.path, "the folder is reused");
        let there = last.expect("thread");
        assert!(pull.foreign(&there).await && pull.foreign(&pull.thread_id).await);

        pull.manager.set_up_worktree(&there).await.expect("set up");
        assert!(!pull.foreign(&there).await);
        assert!(pull.foreign(&pull.thread_id).await);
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
        // Nothing proves that what git still has registered is the thread's.
        std::fs::remove_dir_all(&pull.path).expect("deleted by hand");
        assert_eq!(pull.send(&id).await, TurnStatus::Failed);
        assert!(!pull.path.exists());
        // As for a row from before the record, the time it was made does.
        let path = pull.path.to_str().expect("path").to_owned();
        pull.manager
            .note_minted(&id, &path, chrono::Utc::now(), Some("rein/pr-7"), None)
            .await;
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.ran().await, NOTHING);
        assert!(pull.sessions.last_is_held());
        // The next look at the folder does not make it the project's own.
        handle.lock().await.meta.checkout = None;
        pull.manager
            .note_minted(&id, &path, chrono::Utc::now(), Some("rein/pr-7"), None)
            .await;
        pull.manager.note_checkout(&id).await;
        let owner = handle
            .lock()
            .await
            .meta
            .checkout
            .clone()
            .and_then(|it| it.owner);
        assert!(owner.is_some(), "it was looked at");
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
                .restore_worktree(&id, RestoreChoice::default())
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

    /// Puts `script` in the place of the project's hook.
    fn write_hook(pull: &Pull, script: &str) {
        let hook = pull.project().join("hooks/post-checkout");
        std::fs::write(hook, format!("#!/bin/sh\n{script}\n")).expect("hook");
    }

    /// Two people, or one on two devices, press Run setup. It runs once, and
    /// so does the project's own.
    #[tokio::test]
    async fn two_requests_at_once_run_one_setup() {
        let pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        let fork = pull
            .manager
            .fork_thread_as(&id, &pull.turn_id, None)
            .await
            .expect("fork")
            .summary
            .thread_id;
        write_hook(&pull, "echo ran >> hook-ran");
        let creator = Arc::clone(pull.manager.inner.worktrees.get().expect("creator"));
        // Both have read that it is held before either may go on.
        let folder = creator.hold_folder(&pull.path).await;
        let requests = async {
            tokio::join!(
                pull.manager.set_up_worktree(&id),
                pull.manager.set_up_worktree(&fork)
            )
        };
        let release = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(folder);
        };
        let ((first, second), ()) = tokio::join!(requests, release);
        first.expect("the first runs it");
        let told = second.expect_err("the second is told").to_string();
        assert!(told.contains("already running"), "{told}");

        // One that read it as held, and gets its turn after the setup.
        let handle = pull.manager.inner.handle(&fork).await.expect("thread");
        let late = pull
            .manager
            .inner
            .run_held_setup(&creator, &handle, &pull.path);
        late.await.expect("it is done");
        let hooks = std::fs::read_to_string(pull.path.join("hook-ran")).expect("ran");
        assert_eq!(hooks, "ran\n");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            *pull.setups.0.lock().unwrap(),
            std::slice::from_ref(&pull.path)
        );
        assert!(!pull.foreign(&id).await && !pull.foreign(&fork).await);
        pull.manager.shutdown().await;
    }

    /// The device that asked went away while the hook ran.
    #[tokio::test]
    async fn a_setup_nobody_waits_for_is_recorded() {
        let pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        write_hook(
            &pull,
            "echo ran >> hook-ran\nwhile [ ! -e go ]; do sleep 0.05; done",
        );
        let begun = pull.path.join("hook-ran");
        tokio::select! {
            _ = pull.manager.set_up_worktree(&id) => panic!("the hook waits"),
            () = async {
                while !begun.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }
        assert!(pull.manager.setup_held(&id).await);
        pull.manager
            .set_up_worktree(&id)
            .await
            .expect_err("it still runs");
        std::fs::write(pull.path.join("go"), "").expect("go");
        for _ in 0..200 {
            if !pull.manager.setup_held(&id).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!pull.manager.setup_held(&id).await);
        assert_eq!(std::fs::read_to_string(&begun).expect("ran"), "ran\n");
        pull.manager.shutdown().await;
    }

    /// A message in a thread of the same folder waits for the setup that runs,
    /// and does not hold the code back again afterwards.
    #[tokio::test]
    async fn a_message_during_the_setup_does_not_hold_the_code_again() {
        let mut pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        let fork = pull
            .manager
            .fork_thread_as(&id, &pull.turn_id, None)
            .await
            .expect("fork")
            .summary
            .thread_id;
        pull.events = pull.manager.subscribe();
        write_hook(
            &pull,
            "touch hook-ran\nwhile [ ! -e go ]; do sleep 0.05; done",
        );
        let setup = tokio::spawn({
            let (manager, id) = (pull.manager.clone(), id.clone());
            async move { manager.set_up_worktree(&id).await }
        });
        let (begun, go) = (pull.path.join("hook-ran"), pull.path.join("go"));
        while !begun.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let release = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            std::fs::write(&go, "").expect("go");
        };
        let (status, ()) = tokio::join!(pull.send(&fork), release);
        assert_eq!(status, TurnStatus::Completed);
        setup.await.expect("task").expect("set up");
        assert!(!pull.sessions.last_is_held());
        assert!(!crate::worktrees::git::is_held(&pull.path));
        for thread in [&id, &fork] {
            assert!(!pull.foreign(thread).await);
            assert!(!pull.manager.setup_held(thread).await);
        }
        pull.manager.shutdown().await;
    }

    /// Another worktree that takes the place of the fork's while its hook runs is
    /// not taken for it: the fork's stays held, and nothing more is done there.
    #[tokio::test]
    async fn a_setup_does_nothing_in_what_took_the_place() {
        use crate::worktrees::git as worktree_git;
        let pull = Pull::start(true, true).await;
        let away = pull.dir.path().join("away");
        write_hook(
            &pull,
            &format!(
                "unset $(git rev-parse --local-env-vars)\ncd '{repo}' || exit 1\n\
                 [ -e .git/swapped ] && exit 0\n: > .git/swapped\n\
                 git worktree move --force '{path}' '{away}' && git worktree add -q -b theirs '{path}'",
                repo = pull.project().display(),
                path = pull.path.display(),
                away = away.display(),
            ),
        );
        // Its submodule was never checked out, or git would not move it.
        let error = pull.manager.set_up_worktree(&pull.thread_id).await;
        let error = error.expect_err("another one is there").to_string();
        assert!(error.contains("took the place"), "{error}");
        assert!(worktree_git::is_held(&away));
        assert!(!worktree_git::is_held(&pull.path));
        assert!(!away.join("library/code.txt").exists());
        assert!(pull.setups.0.lock().unwrap().is_empty());
        assert!(pull.foreign(&pull.thread_id).await);
        pull.manager.shutdown().await;
    }

    /// However git's mark and the records came apart, Run setup is offered
    /// and ends it.
    #[tokio::test]
    async fn a_mark_that_the_records_do_not_know_of_has_a_way_out() {
        use crate::worktrees::git as worktree_git;
        let mut pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        pull.manager.set_up_worktree(&id).await.expect("set up");
        assert!(!pull.manager.setup_held(&id).await);
        let admin = worktree_git::registration_of(&pull.path).expect("registration");
        worktree_git::hold(&admin).expect("mark");
        assert!(!pull.foreign(&id).await);
        assert!(pull.manager.setup_held(&id).await);
        pull.manager.set_up_worktree(&id).await.expect("set up");
        assert!(!worktree_git::is_held(&pull.path));
        assert!(!pull.manager.setup_held(&id).await);

        // The other way round, the next session marks it again.
        let handle = pull.manager.inner.handle(&id).await.expect("thread");
        if let Some(checkout) = handle.lock().await.meta.checkout.as_mut() {
            checkout.foreign = Some(true);
        }
        pull.clear();
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert!(worktree_git::is_held(&pull.path) && pull.sessions.last_is_held());
        assert!(pull.manager.setup_held(&id).await);
        pull.manager.shutdown().await;
    }

    /// A session that is about to start, and finds the folder taken by a setup,
    /// does not keep an update of its harness waiting meanwhile.
    #[tokio::test]
    async fn a_start_that_waits_for_the_folder_gives_its_permit_back() {
        let mut pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        let fork = pull.manager.fork_thread_as(&id, &pull.turn_id, None).await;
        let fork = fork.expect("fork").summary.thread_id;
        let kind = pull.manager.thread_meta(&id).await.expect("meta").harness;
        let gate = crate::harness_versions::UpdateGate::new();
        pull.manager.set_update_gate(gate.clone());
        let creator = Arc::clone(pull.manager.inner.worktrees.get().expect("creator"));
        let path = pull.path.clone();
        let sessions = pull.sessions.count();
        pull.events = pull.manager.subscribe();

        // The start is past its first look at the folder, and waits here.
        let updating = gate.close(kind);
        let meanwhile = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let folder = creator.hold_folder(&path).await;
            drop(updating);
            tokio::time::sleep(Duration::from_millis(300)).await;
            let kept = gate.launching(kind);
            drop(folder);
            kept
        };
        let (status, kept) = tokio::join!(pull.send(&fork), meanwhile);
        assert!(!kept, "an update may go first");
        assert_eq!(status, TurnStatus::Completed);
        assert_eq!(pull.sessions.count(), sessions + 1);
        assert!(pull.sessions.last_is_held());
        pull.manager.shutdown().await;
    }

    /// A setting of the person's that a fork's checkout goes without is named
    /// to them, once.
    #[tokio::test]
    async fn a_person_is_told_which_setting_is_left_out() {
        let mut pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        git(&pull.project(), &["config", "gpg.program", "./hooks/sign"]);
        for told in [1, 0] {
            // The worktree comes back, with a new session.
            pull.clear();
            let mut events = pull.manager.subscribe();
            assert_eq!(pull.send(&id).await, TurnStatus::Completed);
            assert!(pull.sessions.last_is_held());
            let mut rows = 0;
            while let Ok(event) = events.try_recv() {
                if let Event::Error { message, .. } = event.event {
                    assert!(message.contains("gpg.program"), "{message}");
                    rows += 1;
                }
            }
            assert_eq!(rows, told);
        }
        pull.manager.shutdown().await;
    }

    /// Whether there are Git LFS files to fetch could not be read. The setup
    /// is still offered, and the next one does it all.
    #[tokio::test]
    async fn a_setup_that_could_not_look_is_offered_again() {
        let pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        git(&pull.project(), &["config", "filter.lfs.smudge", "cat"]);
        // The first run breaks the index, the second one mends it.
        write_hook(
            &pull,
            r#"index=$(git rev-parse --git-path index)
if [ -e kept ]; then mv kept "$index"; else mv "$index" kept; echo junk > "$index"; fi"#,
        );
        pull.manager
            .set_up_worktree(&id)
            .await
            .expect_err("the listing failed");
        assert!(pull.manager.setup_held(&id).await);
        assert!(crate::worktrees::git::is_held(&pull.path));
        assert!(pull.setups.0.lock().unwrap().is_empty());

        pull.manager.set_up_worktree(&id).await.expect("set up");
        assert!(!pull.manager.setup_held(&id).await);
        assert!(!crate::worktrees::git::is_held(&pull.path));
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
            // The project's own commit has no submodule.
            assert_eq!(pull.ran_in(&path), (!foreign, false, !foreign), "{what:?}");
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
        let (there, setups, _) = manager("studio", &pull.dir.path().join("studio")).await;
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
            .accept_move(
                "move:laptop:move",
                project,
                snapshot,
                conversation,
                Default::default(),
            )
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
        there
            .restore_worktree(&id, RestoreChoice::default())
            .await
            .expect("restore");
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

    /// Nothing the checkout names runs in any git of rein's, right after the
    /// start, once the worktree came back, or without the thread's record,
    /// until the person chose Run setup. In a checkout of the repository's own
    /// all of it runs, except for what is rein's own bookkeeping.
    #[tokio::test]
    async fn no_git_of_reins_runs_a_hook_or_filter_of_a_fork() {
        let own = Pull::start(false, false).await;
        assert_eq!(own.use_git(), (vec![], OWN.map(str::to_owned).to_vec()));
        own.manager.shutdown().await;

        let pull = Pull::start(true, false).await;
        assert_eq!(pull.git_ran(), [""; 0], "the start and the first turn");
        assert_eq!(pull.use_git(), (vec![], vec![]));
        pull.clear();
        pull.manager
            .restore_worktree(&pull.thread_id, RestoreChoice::default())
            .await
            .expect("restore");
        assert_eq!(pull.git_ran(), [""; 0], "the restore");
        let handle = pull.manager.inner.handle(&pull.thread_id).await.unwrap();
        let record = handle.lock().await.meta.checkout.take();
        assert_eq!(pull.use_git(), (vec![], vec![]));
        handle.lock().await.meta.checkout = record;

        pull.manager
            .set_up_worktree(&pull.thread_id)
            .await
            .expect("set up");
        assert_eq!(pull.use_git().1, OWN);
        pull.manager.shutdown().await;
    }

    /// Every way a session starts on a fork's code tells the harness, and none
    /// does on the repository's own.
    #[tokio::test]
    async fn every_session_on_a_forks_code_is_told() {
        for fork in [false, true] {
            let mut pull = Pull::start(fork, false).await;
            let id = pull.thread_id.clone();
            assert_eq!(pull.sessions.last_is_held(), fork, "the first");

            // The folder went, so the next message needs another session.
            pull.clear();
            assert_eq!(pull.send(&id).await, TurnStatus::Completed);
            assert_eq!(pull.sessions.count(), 2);
            assert_eq!(pull.sessions.last_is_held(), fork, "a resumed one");
            let harness = pull.manager.thread_meta(&id).await.unwrap().harness;
            pull.manager.restart_sessions(&[harness]).await;
            assert_eq!(pull.send(&id).await, TurnStatus::Completed);
            assert_eq!(pull.sessions.count(), 3);
            assert_eq!(pull.sessions.last_is_held(), fork, "a restarted one");

            for title in [None, Some("Side".to_owned())] {
                let made = pull
                    .manager
                    .fork_thread_as(&id, &pull.turn_id, title.clone());
                let made = made.await.expect("fork").summary.thread_id;
                pull.events = pull.manager.subscribe();
                assert_eq!(pull.send(&made).await, TurnStatus::Completed);
                assert_eq!(pull.sessions.last_is_held(), fork, "a fork {title:?}");
            }

            let host = HostId::new("host_test");
            let there = |folder: &Path| new_thread(host.clone(), folder, "start");
            let elsewhere = tempfile::tempdir().expect("elsewhere");
            let mut subagent = there(elsewhere.path());
            subagent.parent_thread_id = Some(id.clone());
            subagent.subagent_id = Some(SubagentId::new("sa_help"));
            let mut worktree = there(&pull.path);
            worktree.worktree = Some(WorktreeRequest::Named("mine".into()));
            for (what, request) in [
                ("a subagent", subagent),
                ("a new worktree from it", worktree),
                ("a thread in its folder", there(&pull.path)),
                ("a thread below it", there(&pull.path.join("hooks"))),
            ] {
                let before = pull.sessions.count();
                pull.manager.create_thread(request).await.expect("thread");
                let status = next_turn_status(&mut pull.events).await;
                assert_eq!(status, TurnStatus::Completed, "{what}");
                assert_eq!(pull.sessions.count(), before + 1, "{what}");
                assert_eq!(pull.sessions.last_is_held(), fork, "{what}");
            }
            let project = there(&pull.project());
            pull.manager.create_thread(project).await.expect("thread");
            next_turn_status(&mut pull.events).await;
            assert!(!pull.sessions.last_is_held(), "the project itself");
            pull.manager.shutdown().await;
        }
    }

    /// Run setup lifts it for whoever works in the folder, and a session from
    /// before is replaced by one that has the project's configuration.
    #[tokio::test]
    async fn running_the_setup_replaces_a_live_session() {
        let mut pull = Pull::start(true, false).await;
        let id = pull.thread_id.clone();
        let below = new_thread(HostId::new("host_test"), &pull.path.join("hooks"), "start");
        let below = pull.manager.create_thread(below).await.expect("thread");
        next_turn_status(&mut pull.events).await;
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.sessions.count(), 2, "a live session goes on");

        pull.manager.set_up_worktree(&id).await.expect("set up");
        for (thread, count) in [(&id, 3), (&below.thread_id, 4)] {
            assert_eq!(pull.send(thread).await, TurnStatus::Completed);
            assert_eq!(pull.sessions.count(), count);
            assert!(!pull.sessions.last_is_held());
            assert_eq!(pull.send(thread).await, TurnStatus::Completed);
            assert_eq!(pull.sessions.count(), count, "and that one stays");
        }
        pull.manager.shutdown().await;
    }

    /// A session that was started with the project's configuration does not go
    /// on once the code there is known to be a stranger's.
    #[tokio::test]
    async fn a_session_from_before_is_replaced_by_one_that_is_held() {
        let mut pull = Pull::start(false, false).await;
        let id = pull.thread_id.clone();
        assert!(!pull.sessions.last_is_held());
        let admin = crate::worktrees::git::registration_of(&pull.path).expect("registered");
        crate::worktrees::git::hold(&admin).expect("hold");
        assert_eq!(pull.send(&id).await, TurnStatus::Completed);
        assert_eq!(pull.sessions.count(), 2);
        assert!(pull.sessions.last_is_held());
        pull.manager.shutdown().await;
    }
}
