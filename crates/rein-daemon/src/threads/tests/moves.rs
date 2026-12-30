use super::*;
use rein_protocol::{ComputerMove, MoveFailure, MovePhase};

fn attempt(id: &str) -> ComputerMove {
    ComputerMove {
        id: id.into(),
        computer: HostId::new("studio"),
        name: "Studio".into(),
        project_id: "project".into(),
        phase: MovePhase::Pending,
    }
}

#[tokio::test]
async fn thread_move_waits_can_be_cancelled_and_yields_to_a_message() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("laptop");
    let (harness, injector) =
        FakeHarness::with_session_scripts(vec![running_script()]).with_event_injector();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(host, workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    wait_for_running_turn(&mut events).await;
    assert!(manager.begin_move(&id, attempt("a")).await.is_err());
    manager.set_thread_moves_enabled(true).await.unwrap();
    assert_eq!(
        manager
            .begin_move(&id, attempt("a"))
            .await
            .unwrap()
            .computer_move
            .unwrap()
            .phase,
        MovePhase::Pending
    );
    assert!(manager.cancel_move(&id, "other").await.is_err());
    assert!(
        manager
            .cancel_move(&id, "a")
            .await
            .unwrap()
            .computer_move
            .is_none()
    );
    manager.begin_move(&id, attempt("b")).await.unwrap();
    manager
        .send_message(&id, "stay".into(), vec![])
        .await
        .unwrap();
    assert!(!manager.await_departure(&id, "b").await.unwrap());
    assert!(
        manager
            .thread_summary(&id)
            .await
            .unwrap()
            .computer_move
            .is_none()
    );
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    wait_for_running_turn(&mut events).await;
    manager.begin_move(&id, attempt("c")).await.unwrap();
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    assert!(
        tokio::time::timeout(Duration::from_secs(10), manager.await_departure(&id, "c"))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(
        manager
            .send_message(&id, "blocked".into(), vec![])
            .await
            .is_err()
    );
    manager
        .set_departure(&id, "c", Some(Err(MoveFailure::Dirty)))
        .await
        .unwrap();
    manager
        .send_message(&id, "here".into(), vec![])
        .await
        .unwrap();
    manager.shutdown().await;
}

#[tokio::test]
async fn thread_move_restart_releases_preparation_but_never_an_uncertain_or_departed_source() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("laptop");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.unwrap());
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), journal.clone()).await;
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    next_turn_status(&mut events).await;
    manager.set_thread_moves_enabled(true).await.unwrap();
    manager.begin_move(&id, attempt("a")).await.unwrap();
    manager.shutdown().await;
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), journal.clone()).await;
    assert_eq!(
        manager
            .thread_summary(&id)
            .await
            .unwrap()
            .computer_move
            .unwrap()
            .phase,
        MovePhase::Failed {
            reason: MoveFailure::Interrupted
        }
    );
    manager.set_thread_moves_enabled(true).await.unwrap();
    manager.begin_move(&id, attempt("b")).await.unwrap();
    manager.set_departure(&id, "b", None).await.unwrap();
    manager.shutdown().await;
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), journal.clone()).await;
    assert_eq!(manager.recovering_moves().await.len(), 1);
    assert!(
        manager
            .send_message(&id, "blocked".into(), vec![])
            .await
            .is_err()
    );
    manager
        .set_departure(&id, "b", Some(Ok(ThreadId::new("there"))))
        .await
        .unwrap();
    manager.shutdown().await;
    let manager = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    assert!(
        manager
            .send_message(&id, "blocked".into(), vec![])
            .await
            .is_err()
    );
    assert!(manager.cancel_move(&id, "b").await.is_err());
    assert!(matches!(
        manager.rewind_thread(&id, "first", false).await,
        Err(ManagerError::Conflict(_))
    ));
    assert!(manager.rename_thread(&id, "changed").await.is_err());
    manager.shutdown().await;
}

#[tokio::test]
async fn thread_move_freezes_group_and_pin_during_and_after_departure() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("laptop");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(host, workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    next_turn_status(&mut events).await;
    manager.set_thread_moves_enabled(true).await.unwrap();
    manager.set_thread_groups_enabled(true).await.unwrap();
    let group = rein_protocol::ThreadGroup {
        id: "work".into(),
        name: "Work".into(),
        named_at: Utc::now(),
    };
    manager.set_thread_group(&id, Some(group)).await.unwrap();
    manager.pin_thread(&id, None).await.unwrap();
    manager.begin_move(&id, attempt("freeze")).await.unwrap();
    for departed in [false, true] {
        if departed {
            manager
                .set_departure(&id, "freeze", Some(Ok(ThreadId::new("there"))))
                .await
                .unwrap();
        }
        assert!(matches!(
            manager.set_thread_group(&id, None).await,
            Err(ManagerError::Conflict(_))
        ));
        assert!(matches!(
            manager.unpin_thread(&id).await,
            Err(ManagerError::Conflict(_))
        ));
        assert!(matches!(
            manager.pin_thread(&id, None).await,
            Err(ManagerError::Conflict(_))
        ));
        assert!(matches!(
            manager
                .arrange_thread(
                    &id,
                    ThreadArrangement::IntoActive {
                        order_key: None,
                        restore: false,
                        restore_unsettled_at: None
                    },
                    vec![]
                )
                .await,
            Err(ManagerError::Conflict(_))
        ));
        assert_eq!(manager.ungroup_threads("work", None).await.unwrap(), 0);
        let row = manager.pin_group_member(&id, "work", false).await.unwrap();
        assert!(row.pinned);
        assert_eq!(row.group.unwrap().id, "work");
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn thread_move_forks_and_side_chats_inherit_the_project() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("studio");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "start"))
        .await
        .unwrap();
    next_turn_status(&mut events).await;
    manager
        .inner
        .handle(&created.thread_id)
        .await
        .unwrap()
        .lock()
        .await
        .meta
        .moves
        .project = Some("/original".into());
    for title in [None, Some("Aside".into())] {
        let fork = manager
            .fork_thread_as(&created.thread_id, &created.turn_id, title)
            .await
            .unwrap();
        assert_eq!(fork.summary.project_path.as_deref(), Some("/original"));
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn thread_move_exports_conversation_but_keeps_command_history_local() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("laptop");
    let harness = FakeHarness::with_events(vec![
        HarnessEvent::ToolCall {
            tool_call: rein_protocol::ToolCall {
                tool_call_id: "cmd".into(),
                name: "Bash".into(),
                status: ToolCallStatus::Completed,
                summary: "cargo test".into(),
                input: None,
                output: Some("local command output".into()),
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                stats: None,
                is_command: Some(true),
                mcp_app: None,
            },
        },
        HarnessEvent::TextDelta {
            text: "Done.".into(),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ]);
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(host, workspace.path(), "Run the tests"))
        .await
        .unwrap()
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager.set_thread_moves_enabled(true).await.unwrap();
    manager.begin_move(&id, attempt("move")).await.unwrap();
    let (_, conversation) = manager.export_move(&id).await.unwrap();
    let local = manager.readable_history(&id).await.unwrap();
    assert_eq!(local.len(), 3);
    assert!(local[1].text.contains("local command output"));
    let exported = serde_json::to_value(conversation).unwrap();
    assert_eq!(exported["person_started"], true);
    // Retain the restriction on the destination without copying any
    // machine-local start id. Old peers cannot attest to origin either.
    manager
        .inner
        .handle(&id)
        .await
        .unwrap()
        .lock()
        .await
        .meta
        .start_id = Some(format!("{AGENT_LAUNCH_PREFIX}workflow:step"));
    let (_, automated) = manager.export_move(&id).await.unwrap();
    let mut wire = serde_json::to_value(automated).unwrap();
    assert_eq!(wire["person_started"], false);
    wire.as_object_mut().unwrap().remove("person_started");
    let legacy: super::super::moves::Conversation = serde_json::from_value(wire).unwrap();
    assert_eq!(
        serde_json::to_value(legacy).unwrap()["person_started"],
        false
    );
    let messages = exported["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["text"], "Run the tests");
    assert_eq!(messages[1]["text"], "Done.");
    manager.shutdown().await;
}

#[tokio::test]
async fn thread_move_unconfirmed_harness_never_claims_the_thread() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("laptop");
    let source = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = source.subscribe();
    let id = source
        .create_thread(new_thread(host, workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    next_turn_status(&mut events).await;
    source.set_thread_moves_enabled(true).await.unwrap();
    let slow = FakeHarness::new();
    slow.account_limits().time_out_detect(true);
    for (adapter, reason) in [
        (FakeHarness::undetected(), MoveFailure::HarnessMissing),
        (slow, MoveFailure::HarnessTimeout),
    ] {
        let dest = open_test_manager(adapter, HostId::new("studio")).await;
        dest.set_thread_moves_enabled(true).await.unwrap();
        source.begin_move(&id, attempt("failed")).await.unwrap();
        let (_, conversation) = source.export_move(&id).await.unwrap();
        let snapshot = Default::default();
        let result = dest
            .accept_move(
                "move:laptop:failed",
                "/project",
                snapshot,
                conversation,
                Default::default(),
            )
            .await;
        assert_eq!(result, Err(reason));
        assert!(
            dest.move_receipt("move:laptop:failed")
                .await
                .unwrap()
                .is_none()
        );
        source
            .set_departure(&id, "failed", Some(result))
            .await
            .unwrap();
        dest.shutdown().await;
    }
    source
        .send_message(&id, "stay".into(), vec![])
        .await
        .unwrap();
    source.shutdown().await;
}

#[tokio::test]
async fn thread_move_work_commits_with_the_thread_and_is_read_back_from_it() {
    use crate::threads::moves::carried::tests::{child, collect, native};
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("studio");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.unwrap());
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), journal.clone()).await;
    let mut events = manager.subscribe();
    let plain = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    next_turn_status(&mut events).await;
    // The row a move writes: this thread's settings under a new id.
    let mut meta = manager.thread_meta(&plain).await.unwrap();
    let moved = ThreadId::new_uuid_v7();
    meta.thread_id = moved.clone();
    meta.resume_id = None;
    meta.moves.project = Some("/project".into());
    let work = collect(
        vec![child("sa_1", "the report")],
        vec![native(
            "agent_1",
            rein_protocol::NativeSubagentStatus::Completed,
        )],
    );
    assert!(
        manager
            .commit_history(
                meta,
                Vec::new(),
                Utc::now(),
                "move:laptop:1".into(),
                String::new(),
                false,
                work,
            )
            .await
            .unwrap()
    );
    manager.shutdown().await;
    let manager = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    let carried = manager.carried_subagents(&moved).await.unwrap().unwrap();
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].parent_thread_id, moved);
    assert_eq!(carried[0].result.as_ref().unwrap().text, "the report");
    assert_eq!(manager.native_subagents(&moved).await.unwrap().len(), 1);
    // A thread that never moved here, and one that does not exist.
    assert!(manager.carried_subagents(&plain).await.unwrap().is_none());
    let missing = ThreadId::new("th_missing");
    assert!(manager.carried_subagents(&missing).await.unwrap().is_none());
    manager.shutdown().await;
}

/// A pull or a new branch moves files or `HEAD` under whoever works in the
/// checkout. A thread's own turn does not stop its own new branch.
#[tokio::test]
async fn the_git_button_leaves_a_checkout_alone_while_a_turn_runs_in_it() {
    let workspace = tempfile::tempdir().unwrap();
    crate::worktrees::git::run(workspace.path(), ["init", "-b", "main"]).unwrap();
    let host = HostId::new("laptop");
    let harness = FakeHarness::with_session_scripts(vec![running_script()]);
    let manager = Arc::new(open_test_manager(harness, host.clone()).await);
    let naming = || crate::git_actions::RepoNaming {
        hosts: rein_forge::ForgeHosts::empty(),
        fork_prs: false,
        branch_prefix: "rein/".into(),
    };
    let mut events = manager.subscribe();
    let first = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    wait_for_running_turn(&mut events).await;
    assert!(manager.running_workspaces(Some(&first)).await.is_empty());

    let error = crate::git_actions::pull(&manager, &first, None, naming())
        .await
        .expect_err("a turn is running in the checkout");
    assert!(error.to_string().contains("an agent is working"), "{error}");
    let status = crate::git_actions::create_branch(&manager, &first, "mine".into(), None, naming())
        .await
        .expect("the thread's own branch");
    assert_eq!(status.branch.as_deref(), Some("mine"));

    // Another thread works in a subfolder of the same checkout.
    let sub = workspace.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let second = manager
        .create_thread(new_thread(host, &sub, "start"))
        .await
        .unwrap()
        .thread_id;
    wait_for_running_turn(&mut events).await;
    for thread in [&first, &second] {
        let error =
            crate::git_actions::create_branch(&manager, thread, "other".into(), None, naming())
                .await
                .expect_err("the other thread's turn is running");
        assert!(error.to_string().contains("an agent is working"), "{error}");
    }
    manager.shutdown().await;
}

/// The fetch of a pull takes as long as the network does. What is checked out
/// after it may be another branch, even at the same commit, or a merge someone
/// began; neither is what was asked for.
#[cfg(unix)]
#[tokio::test]
async fn a_pull_never_moves_what_was_checked_out_during_its_fetch() {
    let run = |dir: &Path, args: &[&str]| crate::worktrees::git::run(dir, args).expect("git");
    let naming = || crate::git_actions::RepoNaming {
        hosts: rein_forge::ForgeHosts::empty(),
        fork_prs: false,
        branch_prefix: "rein/".into(),
    };
    for (behind, meanwhile) in [
        (true, "git checkout -q main"),
        // Nothing to pull is an answer about the branch that was asked for.
        (false, "git checkout -q main"),
        (true, "git commit -q --allow-empty -m new"),
        (false, "git rev-parse HEAD > .git/MERGE_HEAD"),
    ] {
        let workspace = worktree_repo();
        let dir = workspace.path();
        let remote = tempfile::tempdir().expect("remote");
        run(remote.path(), &["init", "-q", "--bare"]);
        let url = remote.path().to_str().expect("path");
        run(dir, &["remote", "add", "origin", url]);
        run(dir, &["checkout", "-q", "-b", "feature"]);
        if behind {
            run(dir, &["commit", "-q", "--allow-empty", "-m", "ahead"]);
        }
        run(dir, &["push", "-q", "-u", "origin", "feature"]);
        run(dir, &["reset", "-q", "--hard", "main"]);
        // Runs on the remote's side of the fetch, whatever it finds there.
        let server = remote.path().join("serve.sh");
        std::fs::write(
            &server,
            format!(
                "(cd '{}' && {meanwhile} && git rev-parse HEAD > .git/during-fetch) || exit 1\nexec git upload-pack \"$@\"\n",
                dir.display()
            ),
        )
        .expect("script");
        let serve = format!("sh '{}'", server.display());
        run(dir, &["config", "remote.origin.uploadpack", &serve]);

        let host = HostId::new("laptop");
        let manager = Arc::new(open_test_manager(FakeHarness::new(), host.clone()).await);
        let mut events = manager.subscribe();
        let id = manager
            .create_thread(new_thread(host, dir, "start"))
            .await
            .expect("thread")
            .thread_id;
        next_turn_status(&mut events).await;
        let main = run(dir, &["rev-parse", "main"]);
        let expect = rein_protocol::GitTarget {
            head_commit: None,
            branch: "feature".into(),
            push_remote: None,
            push_url: None,
            fetch_url: None,
            base_repo: None,
        };
        let error = crate::git_actions::pull(&manager, &id, Some(expect), naming())
            .await
            .expect_err(meanwhile);
        assert!(
            matches!(error, crate::git_actions::GitActionError::Conflict(_)),
            "{meanwhile}: {error}"
        );
        let during = std::fs::read_to_string(dir.join(".git/during-fetch")).expect("the fetch ran");
        assert_eq!(
            run(dir, &["rev-parse", "HEAD"]),
            during.trim(),
            "{meanwhile}"
        );
        if meanwhile.contains("MERGE_HEAD") {
            assert!(dir.join(".git/MERGE_HEAD").is_file());
        }
        assert_eq!(run(dir, &["rev-parse", "main"]), main, "{meanwhile}");
        if meanwhile.contains("checkout") {
            assert_eq!(run(dir, &["rev-parse", "feature"]), main, "{meanwhile}");
        }
        manager.shutdown().await;
    }
}

/// One watched thread, whose watch only the daemon's own calls end.
struct WatchedThread(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl LinkFactsSource for WatchedThread {
    async fn link_facts(&self, _thread_id: &ThreadId) -> rein_core::LinkFacts {
        rein_core::LinkFacts::default()
    }

    fn is_watched(&self, _thread_id: &ThreadId) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    async fn stop_watching(&self, _thread_id: &ThreadId) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// t3code #50959: a thread that left takes no more messages, so its pull
/// request watch ends with it. A move that fails keeps the watch.
#[tokio::test]
async fn a_departed_thread_is_no_longer_watched() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("laptop");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let watched = Arc::new(WatchedThread(true.into()));
    manager.set_link_facts_source(Arc::clone(&watched) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(host, workspace.path(), "start"))
        .await
        .unwrap()
        .thread_id;
    next_turn_status(&mut events).await;
    manager.set_thread_moves_enabled(true).await.unwrap();

    manager.begin_move(&id, attempt("a")).await.unwrap();
    manager
        .set_departure(&id, "a", Some(Err(MoveFailure::Dirty)))
        .await
        .unwrap();
    assert!(!manager.departed(&id).await);
    assert!(watched.is_watched(&id));

    manager.begin_move(&id, attempt("b")).await.unwrap();
    assert!(!manager.departed(&id).await, "it can still come back");
    manager
        .set_departure(&id, "b", Some(Ok(ThreadId::new("there"))))
        .await
        .unwrap();
    assert!(manager.departed(&id).await);
    assert!(!watched.is_watched(&id));
    manager.shutdown().await;
}
