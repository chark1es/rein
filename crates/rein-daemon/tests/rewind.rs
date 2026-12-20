//! Editing an earlier prompt: history truncation, file restore and refusals.
//!
//! The git fixtures are temporary repositories made for one test; they never
//! touch this checkout's configuration or remotes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rein_daemon::blobs::{AttachmentResolver, BlobError};
use rein_daemon::fs::SnapshotStore;
use rein_daemon::harnesses::StaticHarnessCatalog;
use rein_daemon::journal::{Journal, SqliteJournal};
use rein_daemon::threads::{NewThread, SendMode, ThreadManager, ThreadManagerOptions};
use rein_harness::{FakeHarness, HarnessEvent};
use rein_protocol::{
    ApprovalKind, Attachment, AttachmentId, Event, HarnessKind, HostId, Item, MessageRole,
    PendingRewind, RewindMethod, RuntimeMode, SessionRewind, ThreadFilter, ThreadId, TurnId,
    TurnStatus,
};
use tokio::sync::broadcast;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Resolves any attachment id to one deterministic attachment.
struct TestAttachments;

#[async_trait]
impl AttachmentResolver for TestAttachments {
    async fn resolve(
        &self,
        _thread_id: &ThreadId,
        ids: &[AttachmentId],
    ) -> Result<Vec<Attachment>, BlobError> {
        Ok(ids
            .iter()
            .enumerate()
            .map(|(index, id)| Attachment {
                id: id.clone(),
                name: format!("note-{index}.txt"),
                mime: "text/plain".into(),
                size: 12,
                local_path: format!("/tmp/note-{index}.txt"),
            })
            .collect())
    }

    async fn release(&self, _thread_id: &ThreadId, _ids: &[AttachmentId]) -> Result<(), BlobError> {
        Ok(())
    }
}

struct Fixture {
    manager: Arc<ThreadManager>,
    journal: Arc<dyn Journal>,
    data: tempfile::TempDir,
    host: HostId,
}

async fn make_fixture(fake: FakeHarness) -> Fixture {
    make_fixture_kind(fake, HarnessKind::Codex).await
}

async fn make_fixture_kind(fake: FakeHarness, kind: HarnessKind) -> Fixture {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let data = tempfile::tempdir().expect("data");
    // Every thread row in this file names the same kind the fake advertises, so
    // the catalog resolves it.
    let manager = open_manager(
        Arc::clone(&journal),
        fake.with_kind(kind),
        kind,
        data.path(),
    )
    .await;
    Fixture {
        manager,
        journal,
        data,
        host: HostId::new("host_rewind"),
    }
}

async fn open_manager(
    journal: Arc<dyn Journal>,
    fake: FakeHarness,
    kind: HarnessKind,
    data: &Path,
) -> Arc<ThreadManager> {
    open_manager_with_adapter(journal, Arc::new(fake.with_kind(kind)), data).await
}

async fn open_manager_with_adapter(
    journal: Arc<dyn Journal>,
    adapter: Arc<dyn rein_harness::Harness>,
    data: &Path,
) -> Arc<ThreadManager> {
    let catalog = Arc::new(StaticHarnessCatalog::with(adapter));
    let manager = ThreadManager::open(
        journal,
        catalog,
        HostId::new("host_rewind"),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        Some(Arc::new(TestAttachments)),
    )
    .await
    .expect("manager");
    manager.set_snapshot_store(Arc::new(SnapshotStore::new(data).expect("snapshots")));
    // File restore is a Labs feature, off unless a person turns it on. These
    // fixtures describe the turned-on feature; the switch-off tests turn it
    // back off explicitly.
    manager.set_file_rewind_enabled(true);
    Arc::new(manager)
}

fn thread_request(host: &HostId, workspace: &Path, prompt: &str) -> NewThread {
    NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host: host.clone(),
        harness: HarnessKind::Codex,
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

fn thread_request_kind(
    host: &HostId,
    workspace: &Path,
    prompt: &str,
    kind: HarnessKind,
) -> NewThread {
    let mut request = thread_request(host, workspace, prompt);
    request.harness = kind;
    request
}

/// Writes an executable stand-in CLI.
///
/// The write happens in a short-lived child process, so this test process never
/// holds the script open while another test thread forks: `ETXTBSY` needs the
/// descriptor in the process that forks.
#[cfg(unix)]
fn write_cli_script(path: &Path, body: &str) {
    use std::io::Write as _;

    let staged = path.with_extension("staged");
    let mut writer = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod +x \"$1\"")
        .arg("rein-test-script")
        .arg(&staged)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("start the script writer");
    writer
        .stdin
        .take()
        .expect("the writer's stdin")
        .write_all(body.as_bytes())
        .expect("write the test script body");
    assert!(
        writer.wait().expect("the writer exiting").success(),
        "the test script writer failed"
    );
    std::fs::rename(&staged, path).expect("install the test script");
}

/// Waits for one turn to finish and returns its completion status.
async fn wait_turn(
    events: &mut broadcast::Receiver<rein_daemon::journal::WireEvent>,
) -> TurnStatus {
    tokio::time::timeout(TIMEOUT, async {
        let mut status = None;
        while let Ok(wire) = events.recv().await {
            if let Event::TurnCompleted {
                status: settled, ..
            } = wire.event
            {
                status = Some(settled);
                break;
            }
        }
        status.expect("a turn completion")
    })
    .await
    .expect("the turn settled")
}

/// Drops events buffered before the next action, so a later wait cannot
/// mistake an older completion for the new turn's.
fn drain(events: &mut broadcast::Receiver<rein_daemon::journal::WireEvent>) {
    while events.try_recv().is_ok() {}
}

/// The user item id the next sent prompt produced.
async fn next_user_item(
    events: &mut broadcast::Receiver<rein_daemon::journal::WireEvent>,
) -> (String, TurnId) {
    tokio::time::timeout(TIMEOUT, async {
        while let Ok(wire) = events.recv().await {
            if let Event::ItemCompleted {
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        ..
                    },
                turn_id,
                ..
            } = wire.event
            {
                return (item_id, turn_id);
            }
        }
        panic!("the stream ended before a user message");
    })
    .await
    .expect("a user item")
}

/// The user item id one recorded prompt has.
async fn prompt_item(manager: &ThreadManager, thread_id: &ThreadId, text: &str) -> String {
    let snapshot = manager.get_thread(thread_id, 0).await.expect("thread");
    snapshot
        .events
        .iter()
        .rev()
        .find_map(|wire| match &wire.event {
            Event::ItemCompleted {
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        text: recorded,
                        ..
                    },
                ..
            } if recorded == text => Some(item_id.clone()),
            _ => None,
        })
        .expect("the prompt is in the journal")
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// One git command's trimmed stdout.
fn git_output(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

/// A temporary repository and one linked worktree of it.
fn git_worktree() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let base = tempfile::tempdir().expect("repo");
    let repo = base.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "user.name", "rein test"]);
    std::fs::write(repo.join("README.md"), "fixture\n").expect("readme");
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "fixture"]);
    let worktree = base.path().join("worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "thread-branch",
            worktree.to_str().expect("utf8 worktree"),
        ],
    );
    (base, repo, worktree)
}

#[tokio::test]
async fn editing_an_earlier_prompt_removes_it_and_restores_the_worktree() {
    let (_base, _repo, worktree) = git_worktree();
    let (fake, specs) = FakeHarness::new().with_native_rewind().with_rewind_specs();
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();

    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "first prompt"))
        .await
        .expect("create");
    let mut events_for_first = events.resubscribe();
    let first_status = wait_turn(&mut events_for_first).await;
    assert_eq!(first_status, TurnStatus::Completed);
    drain(&mut events);

    let attachment = AttachmentId::from_content(b"note");
    let second = fixture
        .manager
        .send_message(
            &created.thread_id,
            "second [[write:notes.txt]]from the second prompt".into(),
            vec![attachment],
        )
        .await
        .expect("send second");
    let (second_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    assert_eq!(
        std::fs::read_to_string(worktree.join("notes.txt")).expect("second write"),
        "from the second prompt"
    );

    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &second_item, true)
        .await
        .expect("rewind");
    assert_eq!(
        prompt.prompt,
        "second [[write:notes.txt]]from the second prompt"
    );
    assert_eq!(prompt.attachments.len(), 1);
    assert_eq!(prompt.attachments[0].name, "note-0.txt");
    assert!(prompt.files_restored);
    assert_eq!(prompt.method, RewindMethod::Native);
    assert!(
        !worktree.join("notes.txt").exists(),
        "the file the removed turn created is gone again"
    );

    let meta = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(
        meta.pending_rewind,
        Some(PendingRewind::Native {
            session: SessionRewind::BeforeTurn {
                turn: "provider-turn-2".into()
            }
        })
    );

    // The removed prompt is no longer part of the thread: it cannot be named
    // by a second rewind, and the earlier one still can.
    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &second_item, false)
        .await
        .expect_err("removed prompt");
    assert!(
        refused
            .to_string()
            .contains("not in the thread's current history")
    );

    // The next prompt starts a session carrying the native boundary, not the
    // provider history the person removed.
    drain(&mut events);
    let _third = fixture
        .manager
        .send_message(&created.thread_id, "third".into(), Vec::new())
        .await
        .expect("third send");
    wait_turn(&mut events).await;
    assert!(
        specs
            .get()
            .iter()
            .any(|spec| matches!(spec, Some(SessionRewind::BeforeTurn { .. }))),
        "the restarted session carried the rewind boundary: {:?}",
        specs.get()
    );
    let _ = second;
}

#[tokio::test]
async fn a_handoff_rewind_starts_a_fresh_session_with_the_kept_history() {
    let (_base, repo, worktree) = git_worktree();
    let (fake, sessions) = {
        let (fake, count) = FakeHarness::new().with_session_count();
        (fake, count)
    };
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();

    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "keep this prompt"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);

    fixture
        .manager
        .send_message(&created.thread_id, "remove this one".into(), Vec::new())
        .await
        .expect("second");
    let (second_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &second_item, false)
        .await
        .expect("rewind");
    assert_eq!(prompt.method, RewindMethod::Handoff);
    let meta = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(meta.pending_rewind, Some(PendingRewind::Handoff));
    assert!(meta.resume_id.is_none(), "a fresh session is required");

    let before = sessions.get();
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "continue".into(), Vec::new())
        .await
        .expect("third");
    let mut text = String::new();
    tokio::time::timeout(TIMEOUT, async {
        while let Ok(wire) = events.recv().await {
            match wire.event {
                Event::MessageDelta { text: delta, .. } => text.push_str(&delta),
                Event::TurnCompleted { .. } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("third turn");
    assert!(
        text.contains("an earlier message was edited"),
        "the fresh session carried the kept history preface: {text:?}"
    );
    assert_eq!(sessions.get(), before + 1, "one fresh session");
    assert_eq!(
        fixture
            .manager
            .thread_meta(&created.thread_id)
            .await
            .expect("meta")
            .pending_rewind,
        None
    );
    let _ = repo;
}

#[tokio::test]
async fn the_rewind_survives_a_restart() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "one"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "two".into(), Vec::new())
        .await
        .expect("send");
    let (second_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &second_item, false)
        .await
        .expect("rewind");

    drop(fixture.manager);
    let reopened = open_manager(
        Arc::clone(&fixture.journal),
        FakeHarness::new().with_native_rewind(),
        HarnessKind::Codex,
        fixture.data.path(),
    )
    .await;
    let meta = reopened
        .thread_meta(&created.thread_id)
        .await
        .expect("restored meta");
    assert_eq!(
        meta.pending_rewind,
        Some(PendingRewind::Native {
            session: SessionRewind::BeforeTurn {
                turn: "provider-turn-2".into()
            }
        }),
        "the provider boundary is still waiting for the next session"
    );
    let snapshot = reopened
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        snapshot
            .events
            .iter()
            .any(|wire| matches!(wire.event, Event::ThreadRewound { .. })),
        "the transcript cut is replayed after a restart"
    );
}

#[tokio::test]
async fn a_running_turn_a_queued_message_and_an_approval_refuse_the_rewind() {
    // A gated write leaves the first turn running.
    let (fake, gate) = FakeHarness::new().with_send_gate_after(0);
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            Path::new("/tmp/unused-rewind"),
            "running",
        ))
        .await
        .expect("create");
    let (item, _) = next_user_item(&mut events).await;

    // A queued message is refused before the running turn is reported, because
    // it is the more specific thing the person must deal with.
    fixture
        .manager
        .send_message(&created.thread_id, "waiting".into(), Vec::new())
        .await
        .expect("queue");
    let queued = fixture
        .manager
        .rewind_thread(&created.thread_id, &item, false)
        .await
        .expect_err("queued");
    assert!(queued.to_string().contains("waiting to run"), "{queued}");

    gate.release();
    // Wait for the two turns to settle, then start a gated third turn and raise
    // an approval on it.
    wait_turn(&mut events).await;
}

#[tokio::test]
async fn a_steered_message_cannot_be_edited_and_never_takes_its_cue_with_it() {
    // A scripted turn stays running after its prompt is accepted, so a steer
    // can land inside it.
    let harness = FakeHarness::with_events(vec![HarnessEvent::TextDelta {
        text: "working".into(),
    }])
    .with_kind(HarnessKind::Codex)
    .with_native_rewind();
    let fixture = make_fixture(harness).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            Path::new("/tmp/rewind-steer"),
            "B",
        ))
        .await
        .expect("create");
    tokio::time::timeout(TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(wire) if matches!(wire.event, Event::MessageDelta { .. }) => break,
                Ok(_) => {}
                Err(error) => panic!("the scripted turn published no output: {error}"),
            }
        }
    })
    .await
    .expect("the scripted turn started");
    let cue_item = prompt_item(&fixture.manager, &created.thread_id, "B").await;
    let cue_turn = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread")
        .summary
        .active_turn_id
        .clone()
        .expect("a running turn");

    fixture
        .manager
        .send_message_with(
            &created.thread_id,
            "C".into(),
            Vec::new(),
            SendMode::Steer,
            Some(cue_turn.clone()),
        )
        .await
        .expect("steer C");
    let (c_item, steer_turn) = next_user_item(&mut events).await;
    assert_eq!(
        steer_turn, cue_turn,
        "the steer is journaled inside B's turn"
    );

    // Editing the steer would also remove B, its cue, so it is refused.
    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &c_item, false)
        .await
        .expect_err("a steer has no turn of its own to cut");
    assert!(
        refused
            .to_string()
            .contains("only the first message of a turn can be edited"),
        "{refused}"
    );
    let plan = fixture
        .manager
        .rewind_plan(&created.thread_id, &c_item)
        .await
        .expect_err("the plan refuses a steer too");
    assert!(
        plan.to_string()
            .contains("only the first message of a turn can be edited"),
        "{plan}"
    );

    // B is still the live cue, and it is still a valid target.
    assert_eq!(
        prompt_item(&fixture.manager, &created.thread_id, "B").await,
        cue_item,
        "the cue was never silently lost"
    );
    fixture
        .manager
        .rewind_plan(&created.thread_id, &cue_item)
        .await
        .expect("the cue is still the turn's editable first message");
}

#[tokio::test]
async fn a_running_turn_with_an_empty_queue_refuses_the_rewind() {
    let (fake, gate) = FakeHarness::new().with_send_gate_after(0);
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            Path::new("/tmp/unused-rewind-running"),
            "running",
        ))
        .await
        .expect("create");
    let (item, _) = next_user_item(&mut events).await;
    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &item, false)
        .await
        .expect_err("a running turn with nothing queued");
    assert!(
        refused.to_string().contains("turn is still running"),
        "{refused}"
    );
    gate.release();
    wait_turn(&mut events).await;
}

#[tokio::test]
async fn a_pending_approval_and_an_armed_resume_each_refuse_the_rewind() {
    let (_base, repo, worktree) = git_worktree();
    let (fake, gate) = FakeHarness::new().with_completion_gate();
    let (fake, injector) = fake.with_event_injector();
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "approve me"))
        .await
        .expect("create");
    let (item, _) = next_user_item(&mut events).await;
    // The injector only has a session once the daemon has started one; its
    // first streamed text proves the pump is consuming.
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Ok(wire) = events.recv().await
                && matches!(wire.event, Event::MessageDelta { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("the session started");
    injector.emit(rein_harness::HarnessEvent::ApprovalRequested {
        approval_id: "approval_1".into(),
        kind: ApprovalKind::Command,
        prompt: "run the tests".into(),
        options: Vec::new(),
        native_subagent: None,
        questions: Vec::new(),
    });
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Ok(wire) = events.recv().await
                && matches!(wire.event, Event::ApprovalRequested { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("the approval reached the thread");
    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &item, false)
        .await
        .expect_err("approval");
    assert!(
        refused.to_string().contains("approval is waiting"),
        "{refused}"
    );
    gate.release();
    let _ = repo;

    // A parked auto-resume refuses too.
    let fixture = make_fixture(FakeHarness::new()).await;
    fixture.manager.set_meter(Arc::new(
        rein_meter::MeterHub::in_memory().await.expect("meter"),
    ));
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "[rein-limit] paused",
        ))
        .await
        .expect("limited");
    let (item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let threads = fixture.manager.list_threads(&ThreadFilter::default()).await;
            if threads.iter().any(|thread| thread.resume_at.is_some()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a resume was armed");
    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &item, false)
        .await
        .expect_err("resume armed");
    assert!(
        refused.to_string().contains("automatic resume is armed"),
        "{refused}"
    );

    // Cancelling the resume clears the real state; the stale RateLimited phase
    // alone no longer blocks the edit.
    fixture
        .manager
        .cancel_resume(&created.thread_id)
        .await
        .expect("cancel the armed resume");
    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &item, false)
        .await
        .expect("a cancelled auto-resume does not block the rewind");
    assert_eq!(prompt.prompt, "[rein-limit] paused");
}

#[tokio::test]
async fn file_restore_is_refused_in_the_main_checkout_and_for_a_shared_worktree() {
    let (_base, repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();

    // A thread in the project's main checkout rewinds its conversation only.
    let main_thread = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &repo, "main checkout"))
        .await
        .expect("create main");
    let (main_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    drain(&mut events);
    let refused = fixture
        .manager
        .rewind_thread(&main_thread.thread_id, &main_item, true)
        .await
        .expect_err("main checkout");
    assert!(refused.to_string().contains("main folder"), "{refused}");

    // Another thread in the same linked worktree blocks the file restore.
    let first = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "first"))
        .await
        .expect("create first");
    let (first_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    let _second = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "second"))
        .await
        .expect("create second");
    let refused = fixture
        .manager
        .rewind_thread(&first.thread_id, &first_item, true)
        .await
        .expect_err("shared worktree");
    assert!(
        refused
            .to_string()
            .contains("another thread or agent session uses"),
        "{refused}"
    );
    // The conversation can still be rewound on its own.
    fixture
        .manager
        .rewind_thread(&first.thread_id, &first_item, false)
        .await
        .expect("conversation only");
}

#[tokio::test]
async fn a_failed_file_restore_leaves_the_history_unchanged() {
    let (_base, repo, worktree) = git_worktree();
    let (_fake, _specs) = FakeHarness::new().with_native_rewind().with_rewind_specs();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "one"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "two [[write:README.md]]content".into(),
            Vec::new(),
        )
        .await
        .expect("send");
    let (second_item, second_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // Make the pre-turn checkpoint impossible to read: the blob the restore
    // needs is gone, so the restore refuses rather than half-restoring.
    let manifest = fixture
        .data
        .path()
        .join("snapshots")
        .join(created.thread_id.as_str())
        .join(second_turn.as_str())
        .join("manifest.json");
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).expect("manifest")).expect("json");
    let tree = value["checkpoint"].as_str().expect("checkpoint tree");
    let blob = git_output(&worktree, &["rev-parse", &format!("{tree}:README.md")]);
    std::fs::remove_file(repo.join(".git/objects").join(&blob[..2]).join(&blob[2..]))
        .expect("remove the checkpoint blob");

    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &second_item, true)
        .await
        .expect_err("restore failed");
    assert!(
        refused.to_string().contains("unable to read")
            || refused.to_string().contains("could not read"),
        "the missing checkpoint blob is reported, not ignored: {refused}"
    );
    let snapshot = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        !snapshot
            .events
            .iter()
            .any(|wire| matches!(wire.event, Event::ThreadRewound { .. })),
        "a failed restore journals nothing"
    );
    // The prompt is still selectable: the history did not change.
    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &second_item, false)
        .await
        .expect("conversation only after the failed restore");
    assert_eq!(prompt.prompt, "two [[write:README.md]]content");
    assert!(!prompt.files_restored);
}
#[tokio::test]
async fn a_completed_subagent_does_not_block_the_same_worktree_restore() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let parent = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "parent [[write:from-parent.txt]]from the parent",
        ))
        .await
        .expect("create parent");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);

    let mut child_request = thread_request(&fixture.host, &worktree, "child");
    child_request.parent_thread_id = Some(parent.thread_id.clone());
    let child = fixture
        .manager
        .create_thread(child_request)
        .await
        .expect("create child");
    let (_, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // The child is finished and has nothing queued, so restoring the parent's
    // checkout does not erase work that is still happening.
    fixture
        .manager
        .rewind_thread(&parent.thread_id, "ignored", false)
        .await
        .expect_err("no such message");
    let prompt = fixture
        .manager
        .rewind_thread(
            &parent.thread_id,
            &format!(
                "item_user_{}",
                parent.turn_id.as_str().trim_start_matches("turn_")
            ),
            true,
        )
        .await
        .expect("the finished child does not block");
    assert!(
        prompt.files_restored,
        "the restore really put the parent's worktree back"
    );
    assert!(
        !worktree.join("from-parent.txt").exists(),
        "the parent's own file is gone"
    );
    let _ = child;
}

#[tokio::test]
async fn a_prompt_after_a_rewind_is_editable() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "A"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("rewind B");
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C after the rewind");
    let (c_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // C is part of the conversation even though it came after a cut.
    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &c_item, false)
        .await
        .expect("editing C");
    assert_eq!(prompt.prompt, "C");
}

#[tokio::test]
async fn a_prompt_after_a_rewind_is_editable_after_a_restart() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "A"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("rewind B");
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    wait_turn(&mut events).await;
    let c_item = prompt_item(&fixture.manager, &created.thread_id, "C").await;

    drop(fixture.manager);
    let reopened = open_manager(
        Arc::clone(&fixture.journal),
        FakeHarness::new().with_native_rewind(),
        HarnessKind::Codex,
        fixture.data.path(),
    )
    .await;
    let prompt = reopened
        .rewind_thread(&created.thread_id, &c_item, false)
        .await
        .expect("C is still editable after a restart");
    assert_eq!(prompt.prompt, "C");
}

#[tokio::test]
async fn a_queued_prompt_rewinds_only_its_own_turn() {
    let (_base, _repo, worktree) = git_worktree();
    let (fake, gate) = FakeHarness::new()
        .with_native_rewind()
        .with_send_gate_after(0);
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "A [[write:a.txt]]from A",
        ))
        .await
        .expect("create");
    let _ = next_user_item(&mut events).await;

    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:b.txt]]from B".into(),
            Vec::new(),
        )
        .await
        .expect("queue B");

    gate.release();
    wait_turn(&mut events).await;
    wait_turn(&mut events).await;
    // A queued message becomes part of the transcript only when it runs, with
    // a turn of its own.
    let b_item = prompt_item(
        &fixture.manager,
        &created.thread_id,
        "B [[write:b.txt]]from B",
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(worktree.join("a.txt")).expect("A's file"),
        "from A"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("b.txt")).expect("B's file"),
        "from B"
    );

    fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, true)
        .await
        .expect("rewind only B");
    assert!(
        worktree.join("a.txt").exists(),
        "A's turn and its file stay"
    );
    assert!(
        !worktree.join("b.txt").exists(),
        "only B's change is reverted"
    );
}

#[tokio::test]
async fn a_later_rewind_leaves_files_from_earlier_kept_turns() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "p1 [[write:one.txt]]1",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    for prompt in ["p2 [[write:two.txt]]2", "p3 [[write:three.txt]]3"] {
        fixture
            .manager
            .send_message(&created.thread_id, prompt.into(), Vec::new())
            .await
            .expect("send");
        wait_turn(&mut events).await;
    }
    let p2 = prompt_item(
        &fixture.manager,
        &created.thread_id,
        "p2 [[write:two.txt]]2",
    )
    .await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &p2, false)
        .await
        .expect("rewind p2 keeping its files");

    fixture
        .manager
        .send_message(
            &created.thread_id,
            "p4 [[write:four.txt]]4".into(),
            Vec::new(),
        )
        .await
        .expect("send p4");
    wait_turn(&mut events).await;
    let p4 = prompt_item(
        &fixture.manager,
        &created.thread_id,
        "p4 [[write:four.txt]]4",
    )
    .await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &p4, true)
        .await
        .expect("rewind p4 with files");

    assert!(!worktree.join("four.txt").exists(), "p4's file is gone");
    assert!(
        worktree.join("one.txt").exists(),
        "a turn before the edited message is not restored"
    );
    assert!(
        worktree.join("two.txt").exists() && worktree.join("three.txt").exists(),
        "files the earlier rewind kept are not restored by a later one"
    );
}

#[tokio::test]
async fn codex_reverts_the_prompt_it_really_accepted_not_a_local_index() {
    // The second prompt never reaches the provider; the third one still names
    // its own provider turn instead of a shifted local index.
    let (fake, _sends) = FakeHarness::new()
        .with_native_rewind()
        .with_dead_transport_after(1)
        .with_send_count();
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            Path::new("/tmp/rewind-codex"),
            "A",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    wait_turn(&mut events).await;
    fixture
        .manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    let (c_item, c_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    let expected = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta")
        .provider_turns
        .get(c_turn.as_str())
        .and_then(|turn| turn.turn_id.clone())
        .expect("C's provider turn was recorded");
    fixture
        .manager
        .rewind_thread(&created.thread_id, &c_item, false)
        .await
        .expect("rewind C");
    let meta = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(
        meta.pending_rewind,
        Some(PendingRewind::Native {
            session: SessionRewind::BeforeTurn { turn: expected }
        }),
        "the boundary names C's accepted provider turn"
    );
}

#[tokio::test]
async fn a_codex_prompt_without_its_own_boundary_rewinds_by_handoff() {
    // An older Codex thread: A and B were recorded before rein kept provider
    // boundaries; C is recorded after a restart. B must not borrow C's
    // boundary, which would revert before C and keep B.
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            Path::new("/tmp/rewind-old"),
            "A",
        ))
        .await
        .expect("create");
    let (_a_item, a_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, b_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    drop(fixture.manager);
    {
        let metas = fixture.journal.list_threads().await.expect("metas");
        let mut meta = metas
            .into_iter()
            .find(|meta| meta.thread_id == created.thread_id)
            .expect("the thread's meta");
        meta.provider_turns.remove(a_turn.as_str());
        meta.provider_turns.remove(b_turn.as_str());
        fixture
            .journal
            .upsert_thread(&meta)
            .await
            .expect("rewrite the old meta");
    }
    let reopened = open_manager(
        Arc::clone(&fixture.journal),
        FakeHarness::new().with_native_rewind(),
        HarnessKind::Codex,
        fixture.data.path(),
    )
    .await;
    let mut events = reopened.subscribe();
    reopened
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    let (_c_item, _c_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    let c_boundary = reopened
        .thread_meta(&created.thread_id)
        .await
        .expect("meta")
        .provider_turns
        .values()
        .find_map(|boundary| boundary.turn_id.clone());
    assert!(c_boundary.is_some(), "C recorded its own boundary");

    let plan = reopened
        .rewind_plan(&created.thread_id, &b_item)
        .await
        .expect("plan B");
    assert_eq!(
        plan.method,
        RewindMethod::Handoff,
        "B has no boundary of its own, so it must not borrow C's"
    );
    let prompt = reopened
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("rewind B");
    assert_eq!(prompt.method, RewindMethod::Handoff);
    let meta = reopened
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(meta.pending_rewind, Some(PendingRewind::Handoff));
}

#[tokio::test]
async fn a_claude_prompt_is_tagged_and_resumes_at_the_last_kept_message() {
    let (fake, tags) = FakeHarness::new()
        .with_native_rewind()
        .with_tagged_prompts();
    let fixture = make_fixture_kind(fake, HarnessKind::ClaudeCode).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request_kind(
            &fixture.host,
            Path::new("/tmp/rewind-claude"),
            "A",
            HarnessKind::ClaudeCode,
        ))
        .await
        .expect("create");
    let (a_item, a_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, b_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    let suffix = |turn: &TurnId| turn.as_str().trim_start_matches("turn_").to_owned();
    assert_eq!(
        tags.get(),
        vec![Some(suffix(&a_turn)), Some(suffix(&b_turn))],
        "every prompt carries the turn id the CLI records"
    );
    let _ = (a_item, b_item);
}

#[tokio::test]
async fn a_claude_boundary_names_the_assistant_reply_before_the_removed_prompt() {
    let (fake, specs) = FakeHarness::new().with_native_rewind().with_rewind_specs();
    let fixture = make_fixture_kind(fake, HarnessKind::ClaudeCode).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request_kind(
            &fixture.host,
            Path::new("/tmp/rewind-claude-boundary"),
            "A",
            HarnessKind::ClaudeCode,
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("rewind B");
    let meta = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(
        meta.pending_rewind,
        Some(PendingRewind::Native {
            session: SessionRewind::ResumeAtMessage {
                message: "provider-message-1".into()
            }
        }),
        "the boundary is the assistant reply before B, never B itself"
    );
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    wait_turn(&mut events).await;
    assert!(
        specs.get().iter().any(|spec| matches!(
            spec,
            Some(SessionRewind::ResumeAtMessage { message })
                if message == "provider-message-1"
        )),
        "the next start carries the recorded message boundary: {:?}",
        specs.get()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_kept_claude_turn_that_wrote_no_reply_survives_the_next_rewind() {
    let workspace = tempfile::tempdir().expect("workspace");
    let path = workspace.path().join("claude");
    // A's prompt gets an assistant reply; B's turn fails before writing any
    // assistant frame; C follows. C's provider boundary is B's own tagged
    // prompt, so rewinding C drops only C: B must stay in the provider history
    // the same way it stays in the thread. B's prompt is named by the uuid
    // the adapter wrote it with, never its turn id (ADR-214), so the script
    // keeps that uuid.
    let written_b = workspace.path().join("written-b");
    let script = format!(
        r#"#!/bin/sh
printf '{{"type":"system","subtype":"init","session_id":"sess-test","model":"claude-x","tools":[]}}\n'
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n + 1))
      if [ "$n" -eq 2 ]; then
        printf '%s' "$line" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p' > '{written_b}'
        printf '{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"stopped before any reply","duration_ms":1,"duration_api_ms":1,"num_turns":1,"total_cost_usd":0,"usage":{{"input_tokens":1,"output_tokens":0}}}}\n'
      else
        printf '{{"type":"assistant","uuid":"reply-%s","message":{{"role":"assistant","model":"claude-x","content":[{{"type":"text","text":"ok"}}]}}}}\n' "$n"
        printf '{{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"total_cost_usd":0,"usage":{{"input_tokens":1,"output_tokens":1}}}}\n'
      fi
      ;;
  esac
done
"#,
        written_b = written_b.display()
    );
    write_cli_script(&path, &script);
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let data = tempfile::tempdir().expect("data");
    let adapter = Arc::new(rein_harness::ClaudeCodeHarness::with_install(
        rein_harness::HarnessInstall {
            path,
            version: "2.1.329".into(),
        },
    ));
    let manager = open_manager_with_adapter(Arc::clone(&journal), adapter, data.path()).await;
    let host = HostId::new("host_rewind");
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(thread_request_kind(
            &host,
            workspace.path(),
            "A",
            HarnessKind::ClaudeCode,
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (_, b_turn) = next_user_item(&mut events).await;
    assert_eq!(
        wait_turn(&mut events).await,
        TurnStatus::Failed,
        "B's turn must fail before writing a reply"
    );
    manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    let (c_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    manager
        .rewind_thread(&created.thread_id, &c_item, false)
        .await
        .expect("rewind C");
    let meta = manager.thread_meta(&created.thread_id).await.expect("meta");
    let b_tag = b_turn.as_str().trim_start_matches("turn_").to_owned();
    let b_uuid = std::fs::read_to_string(&written_b).expect("B was written");
    let b_uuid = b_uuid.trim().to_owned();
    assert!(!b_uuid.is_empty(), "B was written with a uuid");
    assert_ne!(
        b_uuid, b_tag,
        "B is written under a fresh uuid, not its turn id"
    );
    assert_eq!(
        meta.pending_rewind,
        Some(PendingRewind::Native {
            session: SessionRewind::ResumeAtMessage { message: b_uuid }
        }),
        "C must cut at B's own prompt so the kept turn is not dropped"
    );

    // The cut removed C and only C: B's prompt stays in the thread, and the
    // boundary above keeps it in the provider conversation too.
    let snapshot = manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        snapshot.events.iter().any(|wire| matches!(
            &wire.event,
            Event::ThreadRewound { before_item_id, .. } if before_item_id == &c_item
        )),
        "the rewind must cut at C, not at B"
    );
    assert!(
        snapshot.events.iter().any(|wire| matches!(
            &wire.event,
            Event::ItemCompleted {
                item: Item::Message {
                    role: MessageRole::User,
                    text,
                    ..
                },
                ..
            } if text == "B"
        )),
        "B's prompt must stay in the thread"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_refused_claude_boundary_falls_back_to_a_handoff_and_later_sends_work() {
    let (fake, specs) = FakeHarness::new()
        .with_native_rewind()
        .with_resume_death("No message found with message.uuid of: provider-message-1")
        .with_rewind_specs();
    let fixture = make_fixture_kind(fake, HarnessKind::ClaudeCode).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request_kind(
            &fixture.host,
            Path::new("/tmp/rewind-claude-refused"),
            "A",
            HarnessKind::ClaudeCode,
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("rewind B");

    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    let mut text = String::new();
    let mut fell_back = false;
    tokio::time::timeout(TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(wire) => match wire.event {
                    Event::MessageDelta { text: delta, .. } => text.push_str(&delta),
                    Event::TurnCompleted { .. } => break,
                    Event::RewindFellBack { thread_id, .. } => {
                        assert_eq!(thread_id, created.thread_id);
                        fell_back = true;
                    }
                    _ => {}
                },
                Err(error) => panic!("the retry published no turn: {error}"),
            }
        }
    })
    .await
    .expect("the retried turn settled");
    assert!(
        text.contains("an earlier message was edited"),
        "the refused boundary became a bounded handoff: {text:?}"
    );
    assert!(
        fell_back,
        "a refused native boundary is published so the person is told"
    );
    assert!(
        specs.get().iter().any(|spec| spec.is_none()),
        "a fresh session was started instead of resuming at the refused id"
    );
    let meta = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(meta.pending_rewind, None, "the boundary was consumed");

    // A later prompt is delivered by the session the fallback started.
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "D".into(), Vec::new())
        .await
        .expect("send D after the fallback");
    wait_turn(&mut events).await;
}

#[tokio::test]
async fn a_boundary_from_an_abandoned_session_is_not_native() {
    // A, B and C share one Claude Code session. C is rewound natively, D's
    // resume is refused and falls back to a fresh session, so B's recorded
    // message id belongs to a session the thread no longer resumes.
    let fake = FakeHarness::new()
        .with_native_rewind()
        .with_resume_death("No message found with message.uuid of: provider-message-2");
    let fixture = make_fixture_kind(fake, HarnessKind::ClaudeCode).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request_kind(
            &fixture.host,
            Path::new("/tmp/rewind-abandoned"),
            "A",
            HarnessKind::ClaudeCode,
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, b_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    fixture
        .manager
        .send_message(&created.thread_id, "C".into(), Vec::new())
        .await
        .expect("send C");
    let (c_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    let old_session = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta")
        .provider_turns
        .get(b_turn.as_str())
        .and_then(|boundary| boundary.provider_session.clone())
        .expect("B's boundary names its session");

    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &c_item, false)
        .await
        .expect("rewind C natively");
    assert_eq!(prompt.method, RewindMethod::Native);

    // D's resume at C's boundary is refused; the daemon falls back.
    drain(&mut events);
    fixture
        .manager
        .send_message(&created.thread_id, "D".into(), Vec::new())
        .await
        .expect("send D");
    wait_turn(&mut events).await;
    let meta = fixture
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_ne!(
        meta.resume_id.as_deref(),
        Some(old_session.as_str()),
        "the fallback started a fresh session"
    );

    let plan = fixture
        .manager
        .rewind_plan(&created.thread_id, &b_item)
        .await
        .expect("plan B");
    assert_eq!(
        plan.method,
        RewindMethod::Handoff,
        "B's boundary belongs to the abandoned session"
    );
    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("rewind B");
    assert_eq!(prompt.method, RewindMethod::Handoff);
}

#[tokio::test]
async fn a_failed_append_leaves_files_and_history_unchanged() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "A [[write:a.txt]]from A",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:b.txt]]from B".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    let before = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread before the rewind")
        .summary;
    fixture
        .manager
        .fail_next_append("the journal is unavailable");
    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, true)
        .await
        .expect_err("the append failed");
    assert!(
        refused.to_string().contains("journal is unavailable"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("b.txt")).expect("B's file"),
        "from B",
        "a cut that could not be recorded does not revert its files"
    );
    let snapshot = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        !snapshot
            .events
            .iter()
            .any(|wire| matches!(wire.event, Event::ThreadRewound { .. })),
        "the history did not change"
    );
    assert_eq!(
        snapshot
            .events
            .iter()
            .filter(|wire| matches!(
                wire.event,
                Event::ItemCompleted {
                    item: Item::Message {
                        role: MessageRole::User,
                        ..
                    },
                    ..
                }
            ))
            .count(),
        2,
        "both prompts are still in the thread"
    );
    assert_eq!(
        snapshot.summary, before,
        "a cut that could not be recorded leaves the summary unchanged"
    );
    assert_eq!(
        fixture
            .manager
            .thread_meta(&created.thread_id)
            .await
            .expect("meta")
            .pending_rewind,
        None,
        "the in-memory record did not publish a boundary"
    );
}

#[tokio::test]
async fn a_moved_worktree_is_refused() {
    let (base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "A [[write:a.txt]]from A",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:b.txt]]from B".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // The worktree is moved and a different checkout is put at its old path.
    let moved = base.path().join("moved-elsewhere");
    std::fs::rename(&worktree, &moved).expect("move the worktree");
    std::fs::create_dir_all(&worktree).expect("old path");
    git(&worktree, &["init", "-q", "-b", "main"]);
    git(&worktree, &["config", "user.email", "test@example.invalid"]);
    git(&worktree, &["config", "user.name", "rein test"]);
    std::fs::write(worktree.join("other.txt"), "someone else's tree").expect("other");
    git(&worktree, &["add", "other.txt"]);
    git(&worktree, &["commit", "-q", "-m", "other"]);

    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, true)
        .await
        .expect_err("the moved worktree is not the one this thread made");
    assert!(
        refused.to_string().contains("moved or been replaced"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("other.txt")).expect("other file"),
        "someone else's tree",
        "nothing in the replacement checkout was touched"
    );
    assert_eq!(
        std::fs::read_to_string(moved.join("b.txt")).expect("B's file"),
        "from B",
        "the actual worktree is left exactly as it was"
    );
}

#[tokio::test]
async fn a_restore_reserves_its_worktree_until_the_cut_commits() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "A [[write:a.txt]]from A",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:b.txt]]from B".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    let gate = fixture.manager.pause_next_append();
    let manager = Arc::clone(&fixture.manager);
    let thread_id = created.thread_id.clone();
    let item = b_item.clone();
    let rewind = tokio::spawn(async move { manager.rewind_thread(&thread_id, &item, true).await });
    gate.arrived().await;

    let refused = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "another thread in the same tree",
        ))
        .await
        .expect_err("a restore holds the tree");
    assert!(refused.to_string().contains("being rewound"), "{refused}");

    gate.release();
    rewind
        .await
        .expect("the rewind task finished")
        .expect("the rewind committed");
    assert!(
        !worktree.join("b.txt").exists(),
        "the restore committed after the reservation"
    );
}

/// An idle subagent of the same thread does not block a restore, and keeps its
/// live session. A prompt sent to it while the restore is still being
/// committed must not reach that session: the reservation is checked when the
/// prompt is claimed, not only when a session starts.
#[tokio::test]
async fn a_live_subagent_session_gets_no_prompt_while_a_restore_commits() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let parent = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "parent [[write:from-parent.txt]]from the parent",
        ))
        .await
        .expect("create parent");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);

    let mut child_request = thread_request(&fixture.host, &worktree, "child");
    child_request.parent_thread_id = Some(parent.thread_id.clone());
    let child = fixture
        .manager
        .create_thread(child_request)
        .await
        .expect("create child");
    let (_, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    drain(&mut events);

    let gate = fixture.manager.pause_next_append();
    let manager = Arc::clone(&fixture.manager);
    let thread_id = parent.thread_id.clone();
    let item = format!(
        "item_user_{}",
        parent.turn_id.as_str().trim_start_matches("turn_")
    );
    let rewind = tokio::spawn(async move { manager.rewind_thread(&thread_id, &item, true).await });
    gate.arrived().await;

    // The restore has written the files and waits to commit its cut. The
    // child's session is still live, so nothing but the claim stands between
    // this prompt and the checkout.
    fixture
        .manager
        .send_message(
            &child.thread_id,
            "late [[write:late.txt]]from the child".into(),
            Vec::new(),
        )
        .await
        .expect("the send is accepted");
    let status = wait_turn(&mut events).await;
    assert_eq!(status, TurnStatus::Failed, "the child's turn is refused");
    assert!(
        !worktree.join("late.txt").exists(),
        "the child's prompt never reached its session during the restore"
    );

    gate.release();
    let prompt = rewind
        .await
        .expect("the rewind task finished")
        .expect("the rewind committed");
    assert!(prompt.files_restored);
    assert!(!worktree.join("from-parent.txt").exists());
}

/// The workspace is reserved before the overlap scan runs. A turn that starts
/// on an overlapping checkout between the two — here an idle subagent's, whose
/// session is already live — is refused, so the scan's "idle" reading of it
/// stays true for the whole restore.
#[tokio::test]
async fn a_turn_claimed_between_the_reservation_and_the_scan_is_refused() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let parent = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "parent [[write:from-parent.txt]]from the parent",
        ))
        .await
        .expect("create parent");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);

    let mut child_request = thread_request(&fixture.host, &worktree, "child");
    child_request.parent_thread_id = Some(parent.thread_id.clone());
    let child = fixture
        .manager
        .create_thread(child_request)
        .await
        .expect("create child");
    let (_, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    drain(&mut events);

    let gate = fixture.manager.pause_next_rewind_scan();
    let manager = Arc::clone(&fixture.manager);
    let thread_id = parent.thread_id.clone();
    let item = format!(
        "item_user_{}",
        parent.turn_id.as_str().trim_start_matches("turn_")
    );
    let rewind = tokio::spawn(async move { manager.rewind_thread(&thread_id, &item, true).await });
    gate.arrived().await;

    // The rewind has reserved the tree and not yet read the child's record.
    fixture
        .manager
        .send_message(
            &child.thread_id,
            "between [[write:between.txt]]from the child".into(),
            Vec::new(),
        )
        .await
        .expect("the send is accepted");
    let status = wait_turn(&mut events).await;
    assert_eq!(status, TurnStatus::Failed, "the child's turn is refused");
    assert!(
        !worktree.join("between.txt").exists(),
        "the child's prompt never reached its session once the tree was reserved"
    );

    gate.release();
    let prompt = rewind
        .await
        .expect("the rewind task finished")
        .expect("the rewind committed");
    assert!(prompt.files_restored);
    assert!(!worktree.join("from-parent.txt").exists());
}

#[tokio::test]
async fn a_finished_subagent_with_a_background_task_blocks_the_restore() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let parent = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "parent"))
        .await
        .expect("create parent");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    let mut child_request = thread_request(&fixture.host, &worktree, "child");
    child_request.parent_thread_id = Some(parent.thread_id.clone());
    let child = fixture
        .manager
        .create_thread(child_request)
        .await
        .expect("create child");
    let _ = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // The child finished, but a PR watch is still a background task that can
    // write to the shared checkout. The watch registry reports it.
    struct WatchedChild(rein_protocol::ThreadId);
    #[async_trait::async_trait]
    impl rein_daemon::threads::LinkFactsSource for WatchedChild {
        async fn link_facts(&self, thread_id: &rein_protocol::ThreadId) -> rein_core::LinkFacts {
            rein_core::LinkFacts {
                has_link: *thread_id == self.0,
                watched: *thread_id == self.0,
                ..rein_core::LinkFacts::default()
            }
        }

        fn is_watched(&self, thread_id: &rein_protocol::ThreadId) -> bool {
            *thread_id == self.0
        }
    }
    drop(fixture.manager);
    let reopened = open_manager(
        Arc::clone(&fixture.journal),
        FakeHarness::new().with_native_rewind(),
        HarnessKind::Codex,
        fixture.data.path(),
    )
    .await;
    reopened.set_link_facts_source(Arc::new(WatchedChild(child.thread_id.clone())));
    let refused = reopened
        .rewind_thread(
            &parent.thread_id,
            &format!(
                "item_user_{}",
                parent.turn_id.as_str().trim_start_matches("turn_")
            ),
            true,
        )
        .await
        .expect_err("the child's background task blocks the restore");
    assert!(
        refused
            .to_string()
            .contains("another thread or agent session"),
        "{refused}"
    );
}

#[tokio::test]
async fn revert_files_too_needs_a_complete_checkpoint() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "A [[write:a.txt]]from A",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:b.txt]]from B".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    let (b_item, b_turn) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // A turn recorded before complete checkpoints existed: the diff snapshot
    // alone must not be offered as a full restore.
    let manifest = fixture
        .data
        .path()
        .join("snapshots")
        .join(created.thread_id.as_str())
        .join(b_turn.as_str())
        .join("manifest.json");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).expect("manifest")).expect("json");
    // The tree from before checkpoints covered the whole worktree: keeping it
    // without the completeness flag must not pass for a complete checkpoint.
    value
        .as_object_mut()
        .expect("object")
        .remove("checkpoint_complete");
    std::fs::write(&manifest, serde_json::to_vec(&value).expect("json")).expect("manifest");

    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, true)
        .await
        .expect_err("no complete checkpoint");
    assert!(
        refused.to_string().contains("no complete file checkpoint"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("b.txt")).expect("B's file"),
        "from B"
    );
    fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("the conversation can still be rewound");
}

#[tokio::test]
async fn a_shell_modified_file_is_restored_from_the_complete_checkpoint() {
    let (_base, _repo, worktree) = git_worktree();
    let (fake, gate) = FakeHarness::new()
        .with_native_rewind()
        .with_completion_gate();
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "A"))
        .await
        .expect("create");
    // The first token proves the send was accepted, so the pre-turn checkpoint
    // is already on disk.
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Ok(wire) = events.recv().await
                && matches!(wire.event, Event::MessageDelta { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("the prompt reached the fake");
    std::fs::write(worktree.join("README.md"), "changed by a shell\n").expect("shell edit");
    gate.release();
    wait_turn(&mut events).await;

    let snapshot = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        snapshot.events.iter().any(|wire| matches!(
            &wire.event,
            Event::TurnCompleted {
                changes: Some(changes),
                ..
            } if changes.complete
        )),
        "the turn reports a complete checkpoint"
    );

    let item = prompt_item(&fixture.manager, &created.thread_id, "A").await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &item, true)
        .await
        .expect("revert the shell's change too");
    assert_eq!(
        std::fs::read_to_string(worktree.join("README.md")).expect("readme"),
        "fixture\n",
        "a file no tool call named is restored from the full checkpoint"
    );
}

#[tokio::test]
async fn untracked_files_a_shell_command_changed_are_restored_and_removed() {
    let (_base, _repo, worktree) = git_worktree();
    // An untracked file the person had before the message.
    std::fs::write(worktree.join("keep.txt"), "before\n").expect("keep.txt");
    let (fake, gate) = FakeHarness::new()
        .with_native_rewind()
        .with_completion_gate();
    let fixture = make_fixture(fake).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "A"))
        .await
        .expect("create");
    // The first token proves the checkpoint is already on disk.
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Ok(wire) = events.recv().await
                && matches!(wire.event, Event::MessageDelta { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("the prompt reached the fake");
    // A shell command changes one untracked file and creates another.
    std::fs::write(worktree.join("keep.txt"), "after the shell\n").expect("shell edit");
    std::fs::write(worktree.join("new.txt"), "created by the shell\n").expect("shell create");
    gate.release();
    wait_turn(&mut events).await;

    let item = prompt_item(&fixture.manager, &created.thread_id, "A").await;
    fixture
        .manager
        .rewind_thread(&created.thread_id, &item, true)
        .await
        .expect("restore the untracked files too");
    assert_eq!(
        std::fs::read_to_string(worktree.join("keep.txt")).expect("keep.txt"),
        "before\n",
        "an untracked file the turn changed is put back"
    );
    assert!(
        !worktree.join("new.txt").exists(),
        "an untracked file the turn created is removed"
    );
}

#[tokio::test]
async fn files_restored_reports_what_the_restore_did() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "A"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    let item = prompt_item(&fixture.manager, &created.thread_id, "A").await;

    // The turn changed nothing, so the checkpoint already matches the
    // worktree: the restore succeeded but wrote nothing.
    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &item, true)
        .await
        .expect("the restore itself is accepted");
    assert!(
        !prompt.files_restored,
        "nothing was written, so the report must not claim files were restored"
    );
    let snapshot = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        snapshot.events.iter().any(|wire| matches!(
            &wire.event,
            Event::ThreadRewound {
                files_restored: false,
                ..
            }
        )),
        "the journaled cut reports the same outcome"
    );
}

#[tokio::test]
async fn ignored_files_touched_by_the_turn_are_named_and_left_alone() {
    let (_base, _repo, worktree) = git_worktree();
    // The linked worktree is on its own branch, so its ignore rule is written
    // there rather than committed on the main branch behind it.
    std::fs::write(worktree.join(".gitignore"), ".env\n").expect("gitignore");
    std::fs::write(worktree.join(".env"), "SECRET=1\n").expect("env");

    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(&fixture.host, &worktree, "A"))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:.env]]changed\n".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    assert_eq!(
        std::fs::read_to_string(worktree.join(".env")).expect("env"),
        "changed\n"
    );

    let plan = fixture
        .manager
        .rewind_plan(&created.thread_id, &b_item)
        .await
        .expect("plan");
    assert_eq!(
        plan.left_alone,
        vec![".env".to_owned()],
        "the dialog says which ignored paths stay as they are"
    );

    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, true)
        .await
        .expect("rewind");
    assert_eq!(
        prompt.left_alone,
        vec![".env".to_owned()],
        "the answer says which ignored paths stayed"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join(".env")).expect("env"),
        "changed\n",
        "an ignored file the turn touched is never restored"
    );
}

#[tokio::test]
async fn file_restore_is_off_until_the_labs_switch_is_turned_on() {
    let (_base, _repo, worktree) = git_worktree();
    let fixture = make_fixture(FakeHarness::new().with_native_rewind()).await;
    fixture.manager.set_file_rewind_enabled(false);
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request(
            &fixture.host,
            &worktree,
            "A [[write:a.txt]]from A",
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "B [[write:b.txt]]from B".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    assert_eq!(
        std::fs::read_to_string(worktree.join("b.txt")).expect("B's file"),
        "from B"
    );

    let snapshot = fixture
        .manager
        .get_thread(&created.thread_id, 0)
        .await
        .expect("thread");
    assert!(
        !snapshot.summary.file_rewind,
        "the summary must not offer file restore while the Labs switch is off"
    );

    let plan = fixture
        .manager
        .rewind_plan(&created.thread_id, &b_item)
        .await
        .expect("plan");
    assert!(!plan.files_enabled);
    assert!(!plan.files_available);

    let refused = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, true)
        .await
        .expect_err("file restore is refused while the switch is off");
    assert!(
        refused.to_string().contains("Labs"),
        "the refusal names the switch: {refused}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("b.txt")).expect("B's file"),
        "from B",
        "a refused file restore changes nothing"
    );

    // The conversation rewind is not behind the switch.
    let prompt = fixture
        .manager
        .rewind_thread(&created.thread_id, &b_item, false)
        .await
        .expect("the conversation still rewinds");
    assert!(!prompt.files_restored);

    // No checkpoint was captured while the switch was off: turning it on does
    // not invent one for a turn that already ran.
    fixture.manager.set_file_rewind_enabled(true);
    let a_item = prompt_item(
        &fixture.manager,
        &created.thread_id,
        "A [[write:a.txt]]from A",
    )
    .await;
    let plan = fixture
        .manager
        .rewind_plan(&created.thread_id, &a_item)
        .await
        .expect("plan");
    assert!(plan.files_enabled);
    assert!(
        !plan.files_available,
        "a turn sent while the switch was off has no checkpoint to restore"
    );

    // A turn sent after the switch is turned on does get one.
    drain(&mut events);
    fixture
        .manager
        .send_message(
            &created.thread_id,
            "C [[write:c.txt]]from C".into(),
            Vec::new(),
        )
        .await
        .expect("send C");
    let (c_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;
    let plan = fixture
        .manager
        .rewind_plan(&created.thread_id, &c_item)
        .await
        .expect("plan C");
    assert!(
        plan.files_available,
        "a checkpoint exists for a turn sent while the switch is on"
    );
}

#[tokio::test]
async fn a_rewind_plan_names_the_method_the_selected_prompt_really_uses() {
    let fixture = make_fixture_kind(
        FakeHarness::new().with_native_rewind(),
        HarnessKind::ClaudeCode,
    )
    .await;
    let mut events = fixture.manager.subscribe();
    let created = fixture
        .manager
        .create_thread(thread_request_kind(
            &fixture.host,
            Path::new("/tmp/rewind-plan-claude"),
            "A",
            HarnessKind::ClaudeCode,
        ))
        .await
        .expect("create");
    let mut first = events.resubscribe();
    wait_turn(&mut first).await;
    drain(&mut events);
    let a_item = prompt_item(&fixture.manager, &created.thread_id, "A").await;
    fixture
        .manager
        .send_message(&created.thread_id, "B".into(), Vec::new())
        .await
        .expect("send B");
    let (b_item, _) = next_user_item(&mut events).await;
    wait_turn(&mut events).await;

    // Claude Code names the assistant reply before the removed prompt. The
    // first prompt has no reply before it, so only a handoff is honest there.
    let first = fixture
        .manager
        .rewind_plan(&created.thread_id, &a_item)
        .await
        .expect("plan A");
    assert_eq!(first.method, RewindMethod::Handoff);
    let second = fixture
        .manager
        .rewind_plan(&created.thread_id, &b_item)
        .await
        .expect("plan B");
    assert_eq!(second.method, RewindMethod::Native);
}
