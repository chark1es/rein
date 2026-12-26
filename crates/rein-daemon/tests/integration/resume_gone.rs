//! A thread whose saved native conversation is gone continues on a fresh
//! session with its history, on every provider (ADR-200).
//!
//! Each case runs an ordinary thread (not imported, not forked) through a
//! first turn, restarts the daemon so the next turn must resume the stored
//! session, and then has the harness report that conversation gone in the
//! way its real adapter does.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rein_daemon::harnesses::StaticHarnessCatalog;
use rein_daemon::journal::{Journal, SqliteJournal, ThreadMeta, WireEvent};
use rein_daemon::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use rein_harness::FakeHarness;
use rein_protocol::{
    Event, HarnessKind, HostId, Item, MessageRole, RuntimeMode, ThreadId, TurnId, TurnStatus,
};
use tokio::sync::broadcast;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The header every history handoff opens with.
const HANDOFF_HEADER: &str = "Earlier conversation history";

async fn open_manager(journal: Arc<dyn Journal>, fake: FakeHarness) -> Arc<ThreadManager> {
    let catalog = Arc::new(StaticHarnessCatalog::with(Arc::new(fake)));
    Arc::new(
        ThreadManager::open(
            journal,
            catalog,
            HostId::new("host_resume_gone"),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("manager"),
    )
}

fn thread_request(workspace: &Path, kind: HarnessKind, prompt: &str) -> NewThread {
    NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host: HostId::new("host_resume_gone"),
        harness: kind,
        agent_id: None,
        workspace_path: workspace.display().to_string(),
        model: "fake-model".into(),
        prompt: prompt.into(),
        attachments: Vec::new(),
        runtime_mode: RuntimeMode::FullAccess,
        reasoning_effort: None,
        fast: false,
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: None,
    }
}

/// What one turn left on the wire: its status, its reply, and every error
/// row published while it ran.
struct Settled {
    status: TurnStatus,
    reply: String,
    rows: Vec<String>,
}

async fn wait_for_turn(events: &mut broadcast::Receiver<WireEvent>, turn: &TurnId) -> Settled {
    tokio::time::timeout(TIMEOUT, async {
        let mut reply = String::new();
        let mut rows = Vec::new();
        loop {
            let event = events.recv().await.expect("thread event");
            match event.event {
                Event::ItemCompleted {
                    item:
                        Item::Message {
                            role: MessageRole::Assistant,
                            text,
                            ..
                        },
                    ..
                } => reply.push_str(&text),
                Event::Error { message, .. } => rows.push(message),
                Event::TurnCompleted {
                    turn_id, status, ..
                } if &turn_id == turn => {
                    return Settled {
                        status,
                        reply,
                        rows,
                    };
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the turn settled")
}

async fn stored_meta(journal: &Arc<dyn Journal>, thread: &ThreadId) -> ThreadMeta {
    journal
        .list_threads()
        .await
        .expect("stored threads")
        .into_iter()
        .find(|meta| &meta.thread_id == thread)
        .expect("stored thread")
}

/// Runs a first turn on an ordinary thread, then restarts the daemon with
/// `after`. Returns the restarted manager and the thread.
async fn thread_with_a_stored_session(
    journal: &Arc<dyn Journal>,
    workspace: &Path,
    kind: HarnessKind,
    after: FakeHarness,
) -> (Arc<ThreadManager>, ThreadId) {
    let first = open_manager(Arc::clone(journal), FakeHarness::new().with_kind(kind)).await;
    let mut events = first.subscribe();
    let created = first
        .create_thread(thread_request(workspace, kind, "plan the migration"))
        .await
        .expect("create");
    let settled = wait_for_turn(&mut events, &created.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Completed);
    let meta = stored_meta(journal, &created.thread_id).await;
    assert!(
        meta.resume_id.is_some(),
        "the first turn stored its session"
    );
    assert!(meta.imported.is_none() && meta.forked_from.is_none());
    first.shutdown().await;
    let restarted = open_manager(Arc::clone(journal), after.with_kind(kind)).await;
    (restarted, created.thread_id)
}

/// Asserts that the turn continued on a fresh session with the history and
/// said so, and that the next turn runs natively on that session again.
async fn assert_continued_with_the_history(
    journal: &Arc<dyn Journal>,
    manager: &Arc<ThreadManager>,
    thread: &ThreadId,
    starts: &rein_harness::SessionStarts,
) {
    let mut events = manager.subscribe();
    let turn = manager
        .send_message(thread, "now write the tests".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &turn.turn_id).await;
    assert_eq!(
        settled.status,
        TurnStatus::Completed,
        "the turn continued instead of failing: {:?}",
        settled.rows
    );
    assert!(
        settled.reply.contains(HANDOFF_HEADER) && settled.reply.contains("plan the migration"),
        "the fresh session carried the thread's history: {}",
        settled.reply
    );
    assert!(
        settled.reply.ends_with("now write the tests"),
        "the person's request is still the request: {}",
        settled.reply
    );
    assert!(
        settled
            .rows
            .iter()
            .any(|row| row.contains("no longer had this thread's saved conversation")),
        "the person is told: {:?}",
        settled.rows
    );
    let seen = starts.get();
    assert_eq!(seen.len(), 2, "one resume, one fresh start: {seen:?}");
    assert!(seen[0].resume_id.is_some(), "the first start resumed");
    assert_eq!(seen[1].resume_id, None, "the retry started fresh");
    let meta = stored_meta(journal, thread).await;
    assert!(!meta.handoff_pending, "the handoff was delivered once");

    // The fresh session holds the history now: the next turn is native.
    let next = manager
        .send_message(thread, "and the docs".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &next.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Completed);
    assert!(
        !settled.reply.contains(HANDOFF_HEADER),
        "no second handoff: {}",
        settled.reply
    );
}

/// Codex, ACP agents and OpenCode refuse a gone conversation at start.
#[tokio::test]
async fn a_conversation_gone_at_start_continues_with_the_history() {
    for kind in [
        HarnessKind::Codex,
        HarnessKind::Antigravity,
        HarnessKind::Opencode,
    ] {
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let workspace = tempfile::tempdir().expect("workspace");
        let (fake, starts) = FakeHarness::new()
            .with_resume_gone("no rollout found for thread id")
            .with_session_starts();
        let (manager, thread) =
            thread_with_a_stored_session(&journal, workspace.path(), kind, fake).await;
        assert_continued_with_the_history(&journal, &manager, &thread, &starts).await;
        manager.shutdown().await;
    }
}

/// Claude Code answers a dead `--resume` after the spawn, on stderr.
#[tokio::test]
async fn a_conversation_gone_after_the_spawn_continues_with_the_history() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let workspace = tempfile::tempdir().expect("workspace");
    let (fake, starts) = FakeHarness::new()
        .with_resume_gone_after_start("No conversation found with session ID: dead")
        .with_session_starts();
    let (manager, thread) =
        thread_with_a_stored_session(&journal, workspace.path(), HarnessKind::ClaudeCode, fake)
            .await;
    assert_continued_with_the_history(&journal, &manager, &thread, &starts).await;
    manager.shutdown().await;
}

/// Claude Code can also report its session first and answer the prompt with
/// an error result naming the gone conversation.
#[tokio::test]
async fn a_conversation_gone_in_the_result_continues_with_the_history() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let workspace = tempfile::tempdir().expect("workspace");
    let (fake, starts) = FakeHarness::new()
        .with_resume_gone_result("No conversation found with session ID: dead")
        .with_session_starts();
    let (manager, thread) =
        thread_with_a_stored_session(&journal, workspace.path(), HarnessKind::ClaudeCode, fake)
            .await;
    assert_continued_with_the_history(&journal, &manager, &thread, &starts).await;
    manager.shutdown().await;
}

/// A startup death without that evidence is still an ordinary failure: the
/// stored session is kept for the next try.
#[tokio::test]
async fn a_death_without_evidence_keeps_the_stored_session() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let workspace = tempfile::tempdir().expect("workspace");
    let (manager, thread) = thread_with_a_stored_session(
        &journal,
        workspace.path(),
        HarnessKind::ClaudeCode,
        FakeHarness::new().with_resume_death("claude exited with exit status: 1"),
    )
    .await;
    let stored = stored_meta(&journal, &thread).await.resume_id;
    let mut events = manager.subscribe();
    let turn = manager
        .send_message(&thread, "now write the tests".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &turn.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Failed);
    assert!(!settled.reply.contains(HANDOFF_HEADER));
    assert_eq!(stored_meta(&journal, &thread).await.resume_id, stored);
    manager.shutdown().await;
}

/// Codex refused the thread's saved encrypted history: that turn fails as
/// reported, and the next one starts fresh with the history instead of
/// prompting the same refused conversation again.
#[tokio::test]
async fn a_rejected_saved_history_starts_the_next_turn_fresh() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let workspace = tempfile::tempdir().expect("workspace");
    let (fake, starts) = FakeHarness::new()
        .with_history_rejection("invalid_encrypted_content")
        .with_session_starts();
    let (manager, thread) =
        thread_with_a_stored_session(&journal, workspace.path(), HarnessKind::Codex, fake).await;
    let mut events = manager.subscribe();
    let refused = manager
        .send_message(&thread, "now write the tests".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &refused.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Failed);
    let meta = stored_meta(&journal, &thread).await;
    assert_eq!(meta.resume_id, None, "the refused id is dropped durably");
    assert!(meta.handoff_pending, "the next turn owes the history");

    let next = manager
        .send_message(&thread, "try again".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &next.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Completed, "{:?}", settled.rows);
    assert!(
        settled.reply.contains(HANDOFF_HEADER) && settled.reply.contains("plan the migration"),
        "the fresh session carried the history: {}",
        settled.reply
    );
    let seen = starts.get();
    assert_eq!(seen.len(), 2, "the refused session was retired: {seen:?}");
    assert!(seen[0].resume_id.is_some());
    assert_eq!(seen[1].resume_id, None, "the next turn started fresh");
    manager.shutdown().await;
}

/// A refused saved history retires its session however the turn ends: a
/// turn the person stopped ends interrupted, and the next one still starts
/// fresh with the history instead of prompting the refused conversation.
#[tokio::test]
async fn a_rejected_history_is_retired_when_its_turn_ends_interrupted() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let workspace = tempfile::tempdir().expect("workspace");
    let (fake, starts) = FakeHarness::new()
        .with_history_rejection_ending("invalid_encrypted_content", TurnStatus::Interrupted)
        .with_session_starts();
    let (manager, thread) =
        thread_with_a_stored_session(&journal, workspace.path(), HarnessKind::Codex, fake).await;
    let mut events = manager.subscribe();
    let refused = manager
        .send_message(&thread, "now write the tests".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &refused.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Interrupted);
    let meta = stored_meta(&journal, &thread).await;
    assert_eq!(meta.resume_id, None, "the refused id is dropped durably");

    let next = manager
        .send_message(&thread, "try again".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &next.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Completed, "{:?}", settled.rows);
    assert!(
        settled.reply.contains(HANDOFF_HEADER),
        "the fresh session carried the history: {}",
        settled.reply
    );
    let seen = starts.get();
    assert_eq!(seen.len(), 2, "the refused session was retired: {seen:?}");
    assert_eq!(seen[1].resume_id, None, "the next turn started fresh");
    manager.shutdown().await;
}

/// "Conversation gone" from a session that already completed a turn is no
/// dead resume: the turn the provider may have run is never sent again, and
/// the stored session is kept.
#[tokio::test]
async fn a_conversation_gone_after_a_completed_turn_is_not_retried() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let workspace = tempfile::tempdir().expect("workspace");
    let (fake, starts) = FakeHarness::new()
        .with_late_resume_gone("No conversation found with session ID: live")
        .with_session_starts();
    let (manager, thread) =
        thread_with_a_stored_session(&journal, workspace.path(), HarnessKind::ClaudeCode, fake)
            .await;
    let mut events = manager.subscribe();
    let answered = manager
        .send_message(&thread, "now write the tests".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &answered.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Completed, "{:?}", settled.rows);
    let stored = stored_meta(&journal, &thread).await.resume_id;
    assert!(stored.is_some());

    let late = manager
        .send_message(&thread, "and the docs".into(), Vec::new())
        .await
        .expect("send");
    let settled = wait_for_turn(&mut events, &late.turn_id).await;
    assert_eq!(settled.status, TurnStatus::Failed, "{:?}", settled.rows);
    assert!(
        !settled.reply.contains(HANDOFF_HEADER),
        "the turn was not sent again with the history: {}",
        settled.reply
    );
    assert!(
        !settled
            .rows
            .iter()
            .any(|row| row.contains("no longer had this thread's saved conversation")),
        "{:?}",
        settled.rows
    );
    assert_eq!(starts.get().len(), 1, "no fresh session took the turn");
    assert_eq!(stored_meta(&journal, &thread).await.resume_id, stored);
    manager.shutdown().await;
}
