//! ADR-112 on a real manager: Regenerate title (and its race with a rename),
//! moving a thread, side chats and the provider history a row shows.

use super::*;

async fn finished_thread(
    manager: &ThreadManager,
    host: &HostId,
    workspace: &std::path::Path,
    prompt: &str,
) -> CreatedThread {
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace, prompt))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    created
}

#[tokio::test]
async fn regenerate_writes_a_new_title_from_the_first_prompt() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "Fix the login form").await;
    manager.set_text_generation(Arc::new(TestTitles::fixed("Login form fix")));

    let summary = manager
        .regenerate_thread_title(&created.thread_id)
        .await
        .expect("regenerate");
    assert_eq!(summary.title, "Login form fix");
    assert!(
        !summary.title_generating,
        "the shimmer ends with the answer"
    );
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert_eq!(meta.title_source, TitleSource::Generated);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_rename_while_the_title_regenerates_wins() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = Arc::new(open_test_manager(FakeHarness::new(), host.clone()).await);
    let created = finished_thread(&manager, &host, workspace.path(), "Fallback title").await;
    let (backend, started, release) = TestTitles::gated("Generated title");
    manager.set_text_generation(Arc::new(backend));

    let regenerating = {
        let manager = Arc::clone(&manager);
        let thread_id = created.thread_id.clone();
        tokio::spawn(async move { manager.regenerate_thread_title(&thread_id).await })
    };
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("the title model was asked");
    let during = manager
        .thread_summary(&created.thread_id)
        .await
        .expect("summary");
    assert!(during.title_generating, "every client sees the shimmer");
    let second = manager
        .regenerate_thread_title(&created.thread_id)
        .await
        .expect_err("one regeneration at a time");
    assert!(matches!(second, ManagerError::Conflict(_)), "{second:?}");

    manager
        .rename_thread(&created.thread_id, "My own name")
        .await
        .expect("rename");
    release.notify_one();
    let summary = regenerating
        .await
        .expect("join")
        .expect("the regeneration finishes");
    assert_eq!(
        summary.title, "My own name",
        "the rename made meanwhile wins"
    );
    assert!(!summary.title_generating);
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert_eq!(meta.title_source, TitleSource::Renamed);
    manager.shutdown().await;
}

#[tokio::test]
async fn regenerate_is_refused_while_the_title_model_is_off() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "Keep this").await;
    let (backend, calls) = TestTitles::off();
    manager.set_text_generation(Arc::new(backend));

    let refusal = manager
        .regenerate_thread_title(&created.thread_id)
        .await
        .expect_err("Off writes nothing");
    assert!(
        matches!(refusal, ManagerError::Refused { .. }),
        "{refusal:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    let summary = manager
        .thread_summary(&created.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.title, "Keep this");
    assert!(!summary.title_generating);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_failed_regeneration_keeps_the_title_and_says_why() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "Keep this").await;
    manager.set_text_generation(Arc::new(TestTitles::failed(TextGenerationError::Timeout)));

    let refusal = manager
        .regenerate_thread_title(&created.thread_id)
        .await
        .expect_err("a timeout is reported");
    assert!(refusal.to_string().contains("timed out"), "{refusal}");
    let summary = manager
        .thread_summary(&created.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.title, "Keep this");
    assert!(
        !summary.title_generating,
        "a failure clears the shimmer too"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_title_model_that_panics_clears_the_shimmer() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "Keep this").await;
    manager.set_text_generation(Arc::new(TestTitles::panicking()));

    let refusal = manager
        .regenerate_thread_title(&created.thread_id)
        .await
        .expect_err("a panic is reported as a failure");
    assert!(
        matches!(refusal, ManagerError::Refused { .. }),
        "{refusal:?}"
    );
    let summary = manager
        .thread_summary(&created.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.title, "Keep this");
    assert!(
        !summary.title_generating,
        "the shimmer cannot outlive a panicking model"
    );
    let again = manager
        .regenerate_thread_title(&created.thread_id)
        .await
        .expect_err("the backend panics again");
    assert!(
        !matches!(again, ManagerError::Conflict(_)),
        "a later regeneration is not refused as already running: {again:?}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_move_is_refused_while_a_turn_runs() {
    let workspace = tempfile::tempdir().expect("workspace");
    let target = tempfile::tempdir().expect("target");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "first"))
        .await
        .expect("create");

    // The first turn is running as soon as the thread exists.
    let refusal = manager
        .move_thread_to_project(&created.thread_id, &target.path().display().to_string())
        .await
        .expect_err("a running turn refuses a move");
    assert!(
        matches!(refusal, ManagerError::Refused { .. }),
        "{refusal:?}"
    );
    assert!(refusal.to_string().contains("turn is running"), "{refusal}");
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert_eq!(meta.workspace_path, workspace.path().display().to_string());
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_move_runs_the_next_turn_in_the_project_with_a_handoff() {
    let workspace = tempfile::tempdir().expect("workspace");
    let target = tempfile::tempdir().expect("target");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;
    let target_path = target.path().display().to_string();
    // A fork of a worktree thread is grouped under the checkout it came from.
    let old_project = "/code/old-project".to_owned();
    mark_grouped_under(&manager, &created.thread_id, &old_project).await;
    let before = manager
        .thread_summary(&created.thread_id)
        .await
        .expect("summary");
    assert_eq!(before.project_path.as_deref(), Some(old_project.as_str()));

    let summary = manager
        .move_thread_to_project(&created.thread_id, &target_path)
        .await
        .expect("move");
    assert_eq!(summary.workspace_path, target_path);
    assert_eq!(
        summary.project_path, None,
        "the moved thread belongs to its new project, not the one it came from"
    );
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert!(
        meta.imported
            .as_ref()
            .is_some_and(|imported| imported.project_path.is_none())
    );
    assert!(
        meta.forked_from
            .as_ref()
            .is_some_and(|forked| forked.project_path.is_none())
    );
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert_eq!(meta.workspace_path, target_path);
    assert!(
        meta.handoff_pending,
        "the next session hears the conversation"
    );
    assert!(
        meta.resume_id.is_none(),
        "the old folder's session is not resumed"
    );
    assert!(meta.worktree_identity.is_none());

    let wire = manager
        .inner
        .journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("journal");
    assert!(
        wire.iter().any(|entry| matches!(
            &entry.event,
            Event::ThreadMoved { to, .. } if *to == target_path
        )),
        "the transcript gets a divider"
    );

    let again = manager
        .move_thread_to_project(&created.thread_id, &target_path)
        .await
        .expect_err("already there");
    assert!(
        matches!(again, ManagerError::InvalidRequest(_)),
        "{again:?}"
    );
    manager.shutdown().await;
}

/// Gives a thread the saved grouping an import and a fork carry, naming
/// `project` as the checkout it belongs to.
async fn mark_grouped_under(manager: &ThreadManager, thread_id: &ThreadId, project: &str) {
    let handle = manager.inner.handle(thread_id).await.expect("handle");
    let mut record = handle.lock().await;
    record.meta.imported = Some(crate::journal::ImportedOrigin {
        source: rein_protocol::ImportSource::ClaudeCode,
        source_path: "/saved/session.jsonl".into(),
        session_id: None,
        project_path: Some(project.to_owned()),
        native_resume: false,
    });
    record.meta.forked_from = Some(crate::journal::ForkOrigin {
        thread_id: ThreadId::new("thr_source"),
        turn_id: TurnId::new("turn_source"),
        project_path: Some(project.to_owned()),
        native_fork: false,
        provider_turn_id: None,
    });
}

/// Waits for the side chat's own turn (not a copied one) to settle.
async fn side_turn_settles(
    events: &mut broadcast::Receiver<WireEvent>,
    side: &ThreadId,
    copied: &TurnId,
) {
    loop {
        let wire = next_event(events).await;
        if let Event::TurnCompleted { turn_id, .. } = &wire.event
            && &wire.thread_id == side
            && turn_id != copied
        {
            return;
        }
    }
}

#[tokio::test]
async fn side_chats_move_with_their_thread_and_a_busy_one_refuses() {
    let workspace = tempfile::tempdir().expect("workspace");
    let target = tempfile::tempdir().expect("target");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;
    let target_path = target.path().display().to_string();
    let mut events = manager.subscribe();
    let side = manager
        .start_side_chat(&created.thread_id, Some(&created.turn_id), "why?")
        .await
        .expect("side chat");

    // The side chat's question is still being answered.
    let refusal = manager
        .move_thread_to_project(&created.thread_id, &target_path)
        .await
        .expect_err("a busy side chat refuses the move");
    assert!(refusal.to_string().contains("side chat"), "{refusal}");
    let parent = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert_eq!(
        parent.workspace_path,
        workspace.path().display().to_string(),
        "nothing moved alone"
    );

    side_turn_settles(&mut events, &side.thread_id, &created.turn_id).await;
    manager
        .move_thread_to_project(&created.thread_id, &target_path)
        .await
        .expect("move");
    let moved = manager
        .thread_meta(&side.thread_id)
        .await
        .expect("side meta");
    assert_eq!(moved.workspace_path, target_path, "the side chat moved too");
    assert!(
        moved.handoff_pending,
        "its next turn hears its conversation"
    );
    let wire = manager
        .inner
        .journal
        .read_wire_since(&side.thread_id, 0)
        .await
        .expect("journal");
    assert!(
        wire.iter().any(
            |entry| matches!(&entry.event, Event::ThreadMoved { to, .. } if *to == target_path)
        ),
        "the side chat's transcript gets the divider too"
    );

    let direct = manager
        .move_thread_to_project(&side.thread_id, &workspace.path().display().to_string())
        .await
        .expect_err("a side chat only moves with its thread");
    assert!(matches!(direct, ManagerError::Refused { .. }), "{direct:?}");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_side_chat_started_while_a_move_reads_the_family_never_stays_behind() {
    let workspace = tempfile::tempdir().expect("workspace");
    let target = tempfile::tempdir().expect("target");
    let host = HostId::new("host_extras");
    let manager = Arc::new(open_test_manager(FakeHarness::new(), host.clone()).await);
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;
    let target_path = target.path().display().to_string();

    // Hold the move after it read the family (no side chats yet) and before
    // it closed the gates.
    let pause = Arc::new(ForkPublishPause::default());
    *manager
        .inner
        .move_family_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
    let moving = {
        let manager = Arc::clone(&manager);
        let thread_id = created.thread_id.clone();
        let target_path = target_path.clone();
        tokio::spawn(async move {
            manager
                .move_thread_to_project(&thread_id, &target_path)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), pause.appended.notified())
        .await
        .expect("the move read the family");

    let side = manager
        .start_side_chat(&created.thread_id, Some(&created.turn_id), "why?")
        .await
        .expect("side chat");
    pause.resume.notify_one();
    let moved = tokio::time::timeout(Duration::from_secs(10), moving)
        .await
        .expect("the move finished")
        .expect("the move task");

    let parent = manager.thread_meta(&created.thread_id).await.expect("meta");
    let side_meta = manager
        .thread_meta(&side.thread_id)
        .await
        .expect("side meta");
    match moved {
        // The side chat was still answering: the move saw it and refused.
        Err(error) => {
            assert!(error.to_string().contains("side chat"), "{error}");
            assert_eq!(
                parent.workspace_path,
                workspace.path().display().to_string()
            );
        }
        Ok(_) => assert_eq!(parent.workspace_path, target_path),
    }
    assert_eq!(
        side_meta.workspace_path, parent.workspace_path,
        "the side chat is where its thread is"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn only_a_chat_becomes_a_project() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;
    let refusal = manager
        .turn_chat_into_project(&created.thread_id)
        .await
        .expect_err("a project thread is not a chat");
    assert!(
        matches!(refusal, ManagerError::InvalidRequest(_)),
        "{refusal:?}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_chat_turned_into_a_project_is_grouped_under_its_own_folder() {
    let managed = tempfile::tempdir().expect("managed folder");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    // The chat's own folder is made under this, never under the real home.
    let root = managed.path().to_path_buf();
    manager.set_managed_root(Arc::new(move || root.clone()));
    let mut events = manager.subscribe();
    let mut request = new_thread(host.clone(), std::path::Path::new(""), "first");
    request.chat = true;
    let created = manager.create_thread(request).await.expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    mark_grouped_under(&manager, &created.thread_id, "/code/old-project").await;

    let summary = manager
        .turn_chat_into_project(&created.thread_id)
        .await
        .expect("turn into a project");
    assert!(!summary.chat);
    assert_eq!(
        summary.project_path, None,
        "the chat's folder is the project now"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_side_chat_is_nested_under_its_thread_and_asks_its_question() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;

    let side = manager
        .start_side_chat(
            &created.thread_id,
            Some(&created.turn_id),
            "  why is CI red?  ",
        )
        .await
        .expect("side chat");
    assert_eq!(side.summary.side_chat_of.as_ref(), Some(&created.thread_id));
    assert_eq!(side.summary.title, "why is CI red?");
    assert!(side.summary.parent_thread_id.is_none(), "not a subagent");

    let listed = manager.list_threads(&ThreadFilter::default()).await;
    assert!(
        listed
            .iter()
            .all(|thread| thread.thread_id != side.thread_id),
        "a side chat is never a top-level thread"
    );
    assert!(
        listed
            .iter()
            .any(|thread| thread.thread_id == created.thread_id)
    );
    let with_side_chats = manager
        .list_threads(&ThreadFilter {
            include_side_chats: true,
            ..ThreadFilter::default()
        })
        .await;
    assert!(
        with_side_chats
            .iter()
            .any(|thread| thread.thread_id == side.thread_id),
        "a client's list keeps side chats, so a reload still finds them"
    );
    let with_children = manager
        .list_threads(&ThreadFilter {
            include_children: true,
            ..ThreadFilter::default()
        })
        .await;
    assert!(
        with_children
            .iter()
            .any(|thread| thread.thread_id == side.thread_id)
    );

    let wire = manager
        .inner
        .journal
        .read_wire_since(&side.thread_id, 0)
        .await
        .expect("journal");
    let texts: Vec<String> = wire
        .into_iter()
        .filter_map(|entry| match entry.event {
            Event::ItemCompleted {
                item: Item::Message { text, .. },
                ..
            } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts.first().map(String::as_str),
        Some("first"),
        "it sees the thread"
    );
    assert!(
        texts.iter().any(|text| text == "why is CI red?"),
        "{texts:?}"
    );

    let nested = manager
        .start_side_chat(&side.thread_id, Some(&created.turn_id), "deeper?")
        .await
        .expect_err("no side chats of side chats");
    assert!(matches!(nested, ManagerError::Refused { .. }), "{nested:?}");
    let empty = manager
        .start_side_chat(&created.thread_id, Some(&created.turn_id), "   ")
        .await
        .expect_err("a question is needed");
    assert!(
        matches!(empty, ManagerError::InvalidRequest(_)),
        "{empty:?}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_side_chat_without_a_turn_starts_from_the_latest_finished_one() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "first"))
        .await
        .expect("create");

    // The first turn is still running: nothing has finished to ask about.
    let early = manager
        .start_side_chat(&created.thread_id, None, "too soon?")
        .await
        .expect_err("no finished turn yet");
    assert!(matches!(early, ManagerError::Refused { .. }), "{early:?}");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    // A client that never loaded the transcript names no turn.
    let side = manager
        .start_side_chat(&created.thread_id, None, "what changed?")
        .await
        .expect("the daemon picks the turn");
    assert_eq!(
        side.summary
            .forked_from
            .as_ref()
            .map(|origin| origin.turn_id.clone()),
        Some(created.turn_id.clone()),
        "it starts from the latest finished turn"
    );
    assert_eq!(side.summary.side_chat_of.as_ref(), Some(&created.thread_id));
    manager.shutdown().await;
}

fn upserts(events: &mut broadcast::Receiver<WireEvent>, thread_id: &ThreadId) -> usize {
    let mut count = 0;
    while let Ok(wire) = events.try_recv() {
        if &wire.thread_id == thread_id && matches!(wire.event, Event::ThreadUpserted(_)) {
            count += 1;
        }
    }
    count
}

fn brief(
    number: u32,
    state: Option<rein_protocol::ForgePrState>,
) -> rein_protocol::ThreadPullRequestBrief {
    rein_protocol::ThreadPullRequestBrief {
        number,
        repo: "rein/api".into(),
        state,
        checks: state.map(|_| rein_protocol::ForgeChecksState::Passing),
        web_url: state.map(|_| format!("https://github.com/rein/api/pull/{number}")),
    }
}

#[tokio::test]
async fn a_pull_request_chip_republishes_only_when_it_changes() {
    use rein_protocol::ForgePrState;
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;
    let id = &created.thread_id;
    // The row is published once more as the first turn ends.
    wait_for_idle(&manager, id).await;
    let mut events = manager.subscribe();
    let shown = |summary: ThreadSummary| summary.pull_request.map(|brief| *brief);

    manager
        .set_thread_pull_request(id, Some(brief(7, Some(ForgePrState::Open))))
        .await;
    assert_eq!(upserts(&mut events, id), 1, "a new link publishes the row");
    assert_eq!(
        shown(manager.thread_summary(id).await.expect("summary")),
        Some(brief(7, Some(ForgePrState::Open)))
    );

    manager
        .set_thread_pull_request(id, Some(brief(7, Some(ForgePrState::Open))))
        .await;
    assert_eq!(
        upserts(&mut events, id),
        0,
        "the same read publishes nothing"
    );

    // A brief with no read (a re-link, an unlink of another PR) keeps what
    // the earlier read of the same PR said, and so changes nothing.
    manager
        .set_thread_pull_request(id, Some(brief(7, None)))
        .await;
    assert_eq!(upserts(&mut events, id), 0);
    assert_eq!(
        shown(manager.thread_summary(id).await.expect("summary")),
        Some(brief(7, Some(ForgePrState::Open))),
        "the earlier state is kept"
    );

    manager
        .set_thread_pull_request(id, Some(brief(7, Some(ForgePrState::Merged))))
        .await;
    assert_eq!(upserts(&mut events, id), 1, "a changed state republishes");

    // A read-less brief of another PR does not borrow #7's state.
    manager
        .set_thread_pull_request(id, Some(brief(8, None)))
        .await;
    assert_eq!(upserts(&mut events, id), 1);
    assert_eq!(
        shown(manager.thread_summary(id).await.expect("summary")),
        Some(brief(8, None))
    );

    manager.set_thread_pull_request(id, None).await;
    assert_eq!(upserts(&mut events, id), 1);
    assert_eq!(
        shown(manager.thread_summary(id).await.expect("summary")),
        None
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_switch_remembers_the_earlier_provider() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let journal = Arc::new(
        SqliteJournal::connect(&workspace.path().join("journal.sqlite"))
            .await
            .expect("journal"),
    );
    let codex = FakeHarness::new().with_kind(HarnessKind::Codex);
    let manager = ThreadManager::open(
        journal,
        Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new())).and(Arc::new(codex))),
        host.clone(),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        None,
    )
    .await
    .expect("manager");
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;
    assert!(created.summary.previous_harnesses.is_empty());

    let switched = manager
        .switch_thread_harness(&created.thread_id, switch_request(HarnessKind::Codex))
        .await
        .expect("switch");
    assert_eq!(switched.summary.harness, HarnessKind::Codex);
    assert_eq!(
        switched.summary.previous_harnesses,
        vec![HarnessKind::ClaudeCode]
    );
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    assert_eq!(
        meta.previous_harnesses,
        vec![HarnessKind::ClaudeCode],
        "kept durably"
    );
    manager.shutdown().await;
}

/// A side chat whose question never reached it (the send after the fork
/// failed) is asked again in place: a retry never leaves a second, empty
/// side chat beside it.
#[tokio::test]
async fn a_retried_side_question_reuses_the_side_chat_it_never_reached() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;

    // The state a failed first send leaves: the fork, with no question in it.
    let half_made = manager
        .fork_thread_as(
            &created.thread_id,
            &created.turn_id,
            Some(crate::threads::extras::side_chat_title("why is CI red?")),
        )
        .await
        .expect("fork");

    let mut events = manager.subscribe();
    let side = manager
        .start_side_chat_once(
            &created.thread_id,
            Some(&created.turn_id),
            "why is CI red?",
            Some(("side-1".into(), [7; 32])),
        )
        .await
        .expect("side chat");
    assert_eq!(
        side.thread_id, half_made.thread_id,
        "the retry asked in the side chat it had already made"
    );
    side_turn_settles(&mut events, &side.thread_id, &created.turn_id).await;
    let saved = manager
        .inner
        .journal
        .list_threads()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.thread_id == side.thread_id)
        .unwrap();
    assert_eq!(saved.start_id.as_deref(), Some("side-1"));
    assert_eq!(saved.restart.side_question, Some([7; 32]));
    let authority = saved
        .restart
        .authority
        .expect("the question has its own turn authority");
    assert_ne!(authority.0, created.turn_id);
    assert_eq!(authority.1, None);
    let listed = manager
        .list_threads(&ThreadFilter {
            include_side_chats: true,
            ..ThreadFilter::default()
        })
        .await;
    let side_chats: Vec<_> = listed
        .iter()
        .filter(|summary| summary.side_chat_of.as_ref() == Some(&created.thread_id))
        .collect();
    assert_eq!(side_chats.len(), 1, "one side chat, not two");

    // Once answered it is a side chat like any other: the same question
    // asked again starts a new one.
    let again = manager
        .start_side_chat(&created.thread_id, Some(&created.turn_id), "why is CI red?")
        .await
        .expect("second side chat");
    assert_ne!(again.thread_id, side.thread_id);
    manager.shutdown().await;
}

/// Two identical side questions that race: the first has chosen its side
/// chat and let the parent's gate go, but has not sent yet. The second must
/// not take that side chat as "unasked" and send the question into it again.
#[tokio::test]
async fn two_identical_side_questions_at_once_never_ask_one_side_chat_twice() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_extras");
    let manager = Arc::new(open_test_manager(FakeHarness::new(), host.clone()).await);
    let created = finished_thread(&manager, &host, workspace.path(), "first").await;

    let pause = Arc::new(ForkPublishPause::default());
    *manager
        .inner
        .side_chat_send_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
    let first = {
        let manager = Arc::clone(&manager);
        let thread_id = created.thread_id.clone();
        let turn_id = created.turn_id.clone();
        tokio::spawn(async move {
            manager
                .start_side_chat(&thread_id, Some(&turn_id), "why is CI red?")
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), pause.appended.notified())
        .await
        .expect("the first ask chose its side chat");

    let mut events = manager.subscribe();
    let second = manager
        .start_side_chat(&created.thread_id, Some(&created.turn_id), "why is CI red?")
        .await
        .expect("second side chat");
    pause.resume.notify_one();
    let first = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("the first ask finished")
        .expect("the first ask's task")
        .expect("first side chat");
    assert_ne!(
        first.thread_id, second.thread_id,
        "the second ask sent its question into the first ask's side chat"
    );

    // Each side chat got its question once: one turn of its own each.
    let mut waiting: HashSet<ThreadId> =
        HashSet::from([first.thread_id.clone(), second.thread_id.clone()]);
    while !waiting.is_empty() {
        let wire = next_event(&mut events).await;
        if let Event::TurnCompleted { turn_id, .. } = &wire.event
            && turn_id != &created.turn_id
        {
            waiting.remove(&wire.thread_id);
        }
    }
    for side in [&first.thread_id, &second.thread_id] {
        let turns = manager
            .inner
            .journal
            .read_journaled_turns(side)
            .await
            .expect("journal");
        let own = turns
            .iter()
            .filter(|turn| turn.turn_id != created.turn_id)
            .count();
        assert_eq!(own, 1, "{side} was asked {own} times");
    }
    manager.shutdown().await;
}
