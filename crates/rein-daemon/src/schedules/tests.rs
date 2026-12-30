//! Runner, persistence and validation tests for scheduled tasks.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_harness::FakeHarness;
use rein_protocol::{
    AgentState, HarnessKind, HostId, IntervalUnit, RuntimeMode, ScheduleDestination, ScheduleDraft,
    ScheduleRunOutcome, ScheduleSpec, ScheduleTaskId, ThreadId, ThreadTab, WebhookFilter,
    WebhookFilterOp,
};

use super::*;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::SqliteJournal;
use crate::threads::ThreadManagerOptions;

/// A clock only the test moves.
#[derive(Debug)]
struct ManualClock {
    wall: Mutex<DateTime<Utc>>,
    mono: Mutex<Duration>,
    base: Instant,
}

impl ManualClock {
    fn at(at: DateTime<Utc>) -> Self {
        Self {
            wall: Mutex::new(at),
            mono: Mutex::new(Duration::ZERO),
            base: Instant::now(),
        }
    }

    fn advance(&self, by: chrono::Duration) {
        *self.wall.lock().unwrap() += by;
        if let Ok(by) = by.to_std() {
            *self.mono.lock().unwrap() += by;
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.wall.lock().unwrap()
    }

    fn monotonic(&self) -> Instant {
        self.base + *self.mono.lock().unwrap()
    }
}

struct Fixture {
    _workspace: tempfile::TempDir,
    manager: Arc<ThreadManager>,
    service: ScheduleService,
    clock: Arc<ManualClock>,
    journal: Arc<dyn Journal>,
    workspace_path: PathBuf,
}

async fn fixture(harness: FakeHarness, clock: Arc<ManualClock>) -> Fixture {
    fixture_with_journal(harness, clock, None).await
}

async fn fixture_with_journal(
    harness: FakeHarness,
    clock: Arc<ManualClock>,
    journal: Option<Arc<dyn Journal>>,
) -> Fixture {
    fixture_with_harnesses(vec![harness], clock, journal).await
}

async fn fixture_with_harnesses(
    harnesses: Vec<FakeHarness>,
    clock: Arc<ManualClock>,
    journal: Option<Arc<dyn Journal>>,
) -> Fixture {
    let workspace = tempfile::tempdir().expect("workspace");
    let workspace_path = workspace.path().to_path_buf();
    let journal = match journal {
        Some(journal) => journal,
        None => Arc::new(SqliteJournal::in_memory().await.expect("journal")),
    };
    let host = HostId::new("host_schedule_test");
    let mut catalog = StaticHarnessCatalog::new();
    for harness in harnesses {
        catalog.register(Arc::new(harness));
    }
    let manager = Arc::new(
        ThreadManager::open(
            Arc::clone(&journal),
            Arc::new(catalog),
            host.clone(),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                clock: Some(clock.clone()),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("manager"),
    );
    let service = ScheduleService::open(
        Arc::clone(&journal),
        Arc::clone(&manager),
        host,
        clock.clone(),
    )
    .await
    .expect("schedule service");
    Fixture {
        _workspace: workspace,
        manager,
        service,
        clock,
        journal,
        workspace_path,
    }
}

fn draft(
    workspace: &std::path::Path,
    schedule: ScheduleSpec,
    destination: ScheduleDestination,
) -> ScheduleDraft {
    ScheduleDraft {
        name: "Nightly review".into(),
        host: HostId::new("host_schedule_test"),
        workspace_path: workspace.display().to_string(),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        model: "fake-model".into(),
        reasoning_effort: None,
        fast: None,
        runtime_mode: RuntimeMode::ApprovalRequired,
        prompt: "Review the diff and report.".into(),
        schedule,
        webhook_filters: None,
        timezone: "Europe/Berlin".into(),
        destination,
        enabled: true,
    }
}

fn every_minute() -> ScheduleSpec {
    ScheduleSpec::Every {
        count: 1,
        unit: IntervalUnit::Minutes,
    }
}

async fn wait_idle(manager: &ThreadManager, thread_id: &ThreadId) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.thread_is_busy(thread_id).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .is_ok()
}

async fn wait_runs(
    service: &ScheduleService,
    task: &ScheduleTaskId,
    count: usize,
) -> Vec<ScheduleRun> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let runs = service.runs(task).await.expect("runs");
            if runs.len() >= count {
                return runs;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("run history did not reach the expected length")
}

/// The two-phase delivery a server performs, for tests.
async fn deliver(
    service: &ScheduleService,
    secret: &str,
    request: WebhookRequest,
) -> WebhookOutcome {
    match service.begin_webhook(secret).await {
        WebhookStart::Start(admission) => service.deliver_webhook(*admission, request).await,
        WebhookStart::NotFound => WebhookOutcome::NotFound,
        WebhookStart::RateLimited => WebhookOutcome::RateLimited,
        WebhookStart::Rejected(message) => WebhookOutcome::Rejected(message),
    }
}

#[tokio::test]
async fn a_new_thread_task_starts_a_new_thread_each_run() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let first = runs[0].thread_id.clone().expect("first thread");
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert!(wait_idle(&fixture.manager, &first).await);
    let live = fixture.service.task(&task.task_id).await.expect("task");
    assert_eq!(
        live.last_run.as_ref().map(|run| run.run_id),
        Some(runs[0].run_id),
        "the live last run carries the id the journal assigned"
    );

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    let second = runs[0].thread_id.clone().expect("second thread");
    assert_ne!(
        first, second,
        "a new thread each run must not reuse the old one"
    );

    let task = fixture.service.task(&task.task_id).await.expect("task");
    assert!(task.thread_id.is_none(), "new-thread tasks own no thread");
    assert!(task.next_run_at.is_some());
}

#[tokio::test]
async fn a_continuing_task_keeps_one_thread_and_its_session() {
    let (harness, sessions) = FakeHarness::new().with_session_count();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    sessions.wait_for(1).await;

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(runs[0].thread_id.as_ref(), Some(&thread_id));
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    assert_eq!(sessions.get(), 1, "continuing keeps the live session");

    let task = fixture.service.task(&task.task_id).await.expect("task");
    assert_eq!(task.thread_id.as_ref(), Some(&thread_id));
}

#[tokio::test]
async fn a_fresh_session_task_keeps_the_thread_but_starts_a_new_session() {
    let (harness, sessions) = FakeHarness::new().with_session_count();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::FreshSession,
        ))
        .await
        .expect("create");

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    sessions.wait_for(1).await;

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(runs[0].thread_id.as_ref(), Some(&thread_id));
    tokio::time::timeout(Duration::from_secs(5), sessions.wait_for(2))
        .await
        .expect("a fresh session should start");
}

/// t3code #49490: a fresh session ends the live one, so a run waits while the
/// thread is still waiting on work that session runs.
#[tokio::test]
async fn a_fresh_session_run_never_ends_the_last_runs_background_work() {
    let (harness, sessions) = FakeHarness::new().with_session_count();
    let (harness, injector) = harness.with_event_injector();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::FreshSession,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);

    let report = |tasks: Vec<rein_harness::NativeBackgroundTask>| {
        injector.emit(rein_harness::HarnessEvent::BackgroundWork {
            tasks,
            wakeup_at: None,
            crons: Vec::new(),
        });
    };
    let until_waited_work = async |wanted: bool| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while fixture.manager.runs_waited_work(&thread_id).await != wanted {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the background work never changed");
    };
    report(vec![rein_harness::NativeBackgroundTask {
        task_id: "agent_1".into(),
        kind: rein_protocol::WaitTaskKind::Agent,
        label: Some("review the diff".into()),
    }]);
    until_waited_work(true).await;
    assert!(
        !fixture.manager.thread_is_busy(&thread_id).await,
        "its turn ended; only the background work goes on"
    );

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Skipped);
    assert_eq!(runs[0].thread_id.as_ref(), Some(&thread_id));
    let refused = fixture
        .manager
        .send_message_fresh(&thread_id, "again".into(), None)
        .await
        .expect_err("refused at the thread too");
    assert!(refused.to_string().contains("background work"), "{refused}");
    assert_eq!(sessions.get(), 1, "the session and its work go on");

    report(Vec::new());
    until_waited_work(false).await;
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 3).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    tokio::time::timeout(Duration::from_secs(5), sessions.wait_for(2))
        .await
        .expect("a fresh session should start");
}

fn move_to_studio() -> rein_protocol::ComputerMove {
    rein_protocol::ComputerMove {
        id: "move_1".into(),
        computer: HostId::new("studio"),
        name: "Studio".into(),
        project_id: "project".into(),
        phase: rein_protocol::MovePhase::Pending,
    }
}

/// t3code #50959: a task whose thread moved to another computer says so once
/// and is paused, instead of failing at every slot. A move that fails leaves
/// the task as it was.
#[tokio::test]
async fn a_task_whose_thread_departed_is_paused_with_one_failure() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    fixture
        .manager
        .set_thread_moves_enabled(true)
        .await
        .expect("moves on");

    // On its way: the slot fails, but the thread may still come back.
    fixture
        .manager
        .begin_move(&thread_id, move_to_studio())
        .await
        .expect("begin");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Failed);
    let live = fixture.service.task(&task.task_id).await.expect("task");
    assert!(live.enabled && live.next_run_at.is_some(), "{live:?}");

    fixture
        .manager
        .set_departure(&thread_id, "move_1", Some(Ok(ThreadId::new("th_there"))))
        .await
        .expect("departed");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 3).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Failed);
    assert_eq!(runs[0].thread_id.as_ref(), Some(&thread_id));
    assert_eq!(runs[0].detail.as_deref(), Some(THREAD_DEPARTED));
    let live = fixture.service.task(&task.task_id).await.expect("task");
    assert!(!live.enabled && live.next_run_at.is_none(), "{live:?}");
    assert!(
        !fixture.service.kept_threads().await.contains(&thread_id),
        "its checkout is no longer held here"
    );

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        3,
        "no second attempt"
    );

    // Pointed at new threads, it runs here again.
    let mut edit = live.draft();
    edit.destination = ScheduleDestination::NewThread;
    edit.enabled = true;
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("update");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 4).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
}

/// t3code #30253: a task runs at the effort it names, and one that names none
/// leaves its thread's own alone.
#[tokio::test]
async fn a_task_runs_at_the_effort_it_names() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let mut named = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::ContinueThread,
    );
    named.reasoning_effort = Some(" high ".into());
    named.fast = Some(false);
    let task = fixture.service.create(named).await.expect("create");
    let stored = fixture
        .journal
        .schedule(&task.task_id)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(stored.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(stored.fast, Some(false));

    let run = async || {
        let run = fixture.service.run_now(&task.task_id).await.expect("run");
        let thread_id = run.thread_id.expect("thread");
        assert!(wait_idle(&fixture.manager, &thread_id).await);
        thread_id
    };
    let effort_of = async |thread_id: &ThreadId| {
        fixture
            .manager
            .thread_meta(thread_id)
            .await
            .expect("meta")
            .reasoning_effort
    };
    let thread_id = run().await;
    assert_eq!(effort_of(&thread_id).await.as_deref(), Some("high"));

    // The person lowers it on the thread; the task still runs at its own.
    fixture
        .manager
        .set_thread_reasoning_effort(&thread_id, Some("low".into()))
        .await
        .expect("low");
    run().await;
    assert_eq!(effort_of(&thread_id).await.as_deref(), Some("high"));

    // A client from before the fields edits the name only.
    let mut edit = task.draft();
    edit.name = "Renamed".into();
    edit.reasoning_effort = None;
    edit.fast = None;
    let kept = fixture
        .service
        .update(&task.task_id, edit.clone())
        .await
        .expect("update");
    assert_eq!(kept.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(kept.fast, Some(false));

    // Cleared by name: the thread's own level stands from now on.
    edit.reasoning_effort = Some(String::new());
    let cleared = fixture
        .service
        .update(&task.task_id, edit.clone())
        .await
        .expect("update");
    assert_eq!(cleared.reasoning_effort, None);
    fixture
        .manager
        .set_thread_reasoning_effort(&thread_id, Some("low".into()))
        .await
        .expect("low");
    run().await;
    assert_eq!(effort_of(&thread_id).await.as_deref(), Some("low"));

    // A level belongs to its model: another one does not inherit it.
    edit.reasoning_effort = Some("high".into());
    fixture
        .service
        .update(&task.task_id, edit.clone())
        .await
        .expect("update");
    edit.reasoning_effort = None;
    edit.model = "another-model".into();
    let moved = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("update");
    assert_eq!(moved.reasoning_effort, None);
    assert_eq!(moved.fast, None);
}

#[tokio::test]
async fn a_busy_previous_run_skips_the_slot_and_records_it() {
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(fixture.manager.thread_is_busy(&thread_id).await);

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Skipped);
    assert_eq!(runs[0].thread_id.as_ref(), Some(&thread_id));
    assert!(
        runs[0]
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("still working"))
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "a skipped slot starts nothing"
    );
    gate.release();
}

#[tokio::test]
async fn a_missed_slot_after_downtime_runs_once_and_survives_a_restart() {
    let dir = tempfile::tempdir().expect("dir");
    let db = dir.path().join("journal.db");
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let first = fixture_with_journal(
        FakeHarness::new(),
        clock.clone(),
        Some(Arc::new(
            SqliteJournal::connect(&db).await.expect("journal"),
        )),
    )
    .await;
    let task = first
        .service
        .create(draft(
            &first.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let next = task.next_run_at.expect("next run");
    // The daemon is down for ten slots.
    clock.advance(chrono::Duration::seconds(10 * 60 + 1));
    drop(first);

    let second = fixture_with_journal(
        FakeHarness::new(),
        clock.clone(),
        Some(Arc::new(
            SqliteJournal::connect(&db).await.expect("journal"),
        )),
    )
    .await;
    let restored = second
        .service
        .task(&task.task_id)
        .await
        .expect("task survived the restart");
    assert_eq!(restored.name, "Nightly review");
    assert_eq!(restored.next_run_at, Some(next));

    second.service.run_due_settled().await;
    let runs = wait_runs(&second.service, &task.task_id, 1).await;
    assert_eq!(runs.len(), 1, "ten missed slots collapse into one run");
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    let after = second.service.task(&task.task_id).await.expect("task");
    assert!(after.next_run_at.is_some_and(|at| at > clock.now()));
    second.service.run_due_settled().await;
    assert_eq!(
        second
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );
}

#[tokio::test]
async fn run_now_records_a_manual_run_and_refuses_webhook_tasks() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture.service.fail_next_upsert();
    let error = fixture.service.run_now(&task.task_id).await.unwrap_err();
    assert!(matches!(
        error,
        ScheduleServiceError::Internal(message) if message.contains("could not save this launch")
    ));
    let run = fixture
        .service
        .run_now(&task.task_id)
        .await
        .expect("manual run");
    assert_eq!(run.outcome, ScheduleRunOutcome::Started);

    let webhook = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("webhook task");
    let error = fixture
        .service
        .run_now(&webhook.task_id)
        .await
        .expect_err("webhook tasks only run on a call");
    assert!(error.to_string().contains("webhook"));
}

#[tokio::test]
async fn a_webhook_delivery_starts_a_run_and_rotation_kills_the_old_path() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("webhook task");
    let old_path = task.webhook_path.clone().expect("webhook path");
    let old_secret = old_path
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();

    let mut headers = std::collections::BTreeMap::new();
    headers.insert("x-event".to_owned(), "push".to_owned());
    let request = WebhookRequest {
        method: "POST".into(),
        path: old_path.clone(),
        query: Default::default(),
        headers,
        body: r#"{"ref":"main"}"#.into(),
        secret: Some(old_secret.clone()),
    };
    assert_eq!(
        deliver(&fixture.service, &old_secret, request).await,
        WebhookOutcome::Accepted
    );
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);

    let (rotated, rotated_path) = fixture
        .service
        .rotate_webhook(&task.task_id)
        .await
        .expect("rotate");
    assert_ne!(rotated_path, Some(old_path));
    assert_eq!(rotated.webhook_path, rotated_path);
    let request = WebhookRequest {
        method: "POST".into(),
        path: "".into(),
        query: Default::default(),
        headers: Default::default(),
        body: String::new(),
        secret: Some(old_secret.clone()),
    };
    assert_eq!(
        deliver(&fixture.service, &old_secret, request).await,
        WebhookOutcome::NotFound
    );
}

#[tokio::test]
async fn a_disabled_task_does_not_run_and_its_thread_stays_kept_while_enabled() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(fixture.service.kept_threads().await.contains(&thread_id));

    fixture
        .service
        .set_enabled(&task.task_id, false)
        .await
        .expect("disable");
    assert!(fixture.service.kept_threads().await.is_empty());
    let paused = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        paused.next_run_at.is_none(),
        "a paused task has no next run"
    );
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );
}

#[tokio::test]
async fn saving_rejects_bad_fields_before_they_reach_the_runner() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;

    let mut bad = draft(
        &fixture.workspace_path,
        ScheduleSpec::Once {
            date: "2020-01-01".into(),
            time: "09:00".into(),
        },
        ScheduleDestination::NewThread,
    );
    bad.prompt = "Do it".into();
    let error = fixture.service.create(bad).await.expect_err("past once");
    assert!(error.to_string().contains("past"));

    let mut bad = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::NewThread,
    );
    bad.timezone = "Mars/Olympus_Mons".into();
    let error = fixture.service.create(bad).await.expect_err("zone");
    assert!(error.to_string().contains("time zone"));

    let mut bad = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::NewThread,
    );
    bad.host = HostId::new("host_other");
    assert!(fixture.service.create(bad).await.is_err());

    let mut bad = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::NewThread,
    );
    bad.prompt = "   ".into();
    assert!(fixture.service.create(bad).await.is_err());
}

#[tokio::test]
async fn history_is_trimmed_to_the_bound() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Cron {
                expression: "0 9 * * *".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    for _ in 0..(HISTORY_LIMIT + 5) {
        let mut run = ScheduleRun {
            run_id: 0,
            task_id: task.task_id.clone(),
            scheduled_for: None,
            started_at: Utc::now(),
            thread_id: None,
            outcome: ScheduleRunOutcome::Started,
            detail: None,
        };
        fixture
            .journal
            .append_schedule_run(&mut run, HISTORY_LIMIT)
            .await
            .expect("append");
    }
    let runs = fixture.service.runs(&task.task_id).await.expect("runs");
    assert_eq!(runs.len(), HISTORY_LIMIT);
}

#[tokio::test]
async fn deleting_a_task_while_its_run_is_working_does_not_resurrect_it() {
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);

    fixture
        .service
        .delete(&task.task_id)
        .await
        .expect("delete while the run works");
    gate.release();
    assert!(fixture.service.task(&task.task_id).await.is_none());
    assert!(fixture.service.list().await.is_empty());
}

#[tokio::test]
async fn a_spent_once_task_still_saves_an_edit() {
    let clock = Arc::new(ManualClock::at(
        "2026-11-01T00:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Once {
                date: "2026-12-01".into(),
                time: "09:00".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::days(32));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    let spent = fixture.service.task(&task.task_id).await.expect("task");
    assert!(spent.next_run_at.is_none());

    let mut edit = draft(
        &fixture.workspace_path,
        ScheduleSpec::Once {
            date: "2026-12-01".into(),
            time: "09:00".into(),
        },
        ScheduleDestination::NewThread,
    );
    edit.name = "Renamed once".into();
    let saved = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("rename a spent once task");
    assert_eq!(saved.name, "Renamed once");
    assert!(saved.next_run_at.is_none());
}

#[tokio::test]
async fn a_rotated_path_and_an_edit_survive_a_run_that_was_already_starting() {
    let (harness, gate) = FakeHarness::new().with_start_gate();
    let (harness, sessions) = harness.with_session_count();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let old_path = task.webhook_path.clone().expect("path");
    let secret = old_path
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();
    let request = WebhookRequest {
        method: "POST".into(),
        path: old_path,
        query: Default::default(),
        headers: Default::default(),
        body: "{}".into(),
        secret: Some(secret.clone()),
    };

    // The delivery is accepted, then blocks inside the harness start, which is
    // exactly the window a rotation or an edit can race.
    assert_eq!(
        deliver(&fixture.service, &secret, request).await,
        WebhookOutcome::Accepted
    );
    sessions.wait_for(1).await;

    let (_, new_path) = fixture
        .service
        .rotate_webhook(&task.task_id)
        .await
        .expect("rotate during the run");
    let mut edit = task.draft();
    edit.name = "Renamed while running".into();
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("edit during the run");

    gate.release();
    wait_runs(&fixture.service, &task.task_id, 1).await;
    let stored = fixture.service.task(&task.task_id).await.expect("task");
    assert_eq!(
        stored.webhook_path, new_path,
        "the run's snapshot must not restore the rotated path"
    );
    assert_eq!(
        stored.name, "Renamed while running",
        "the run's snapshot must not undo an edit"
    );
}

#[tokio::test]
async fn two_simultaneous_webhook_deliveries_start_one_run() {
    let (harness, gate) = FakeHarness::new().with_start_gate();
    let (harness, sessions) = harness.with_session_count();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let path = task.webhook_path.clone().expect("path");
    let secret = path
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();
    let request = || WebhookRequest {
        method: "POST".into(),
        path: path.clone(),
        query: Default::default(),
        headers: Default::default(),
        body: "{}".into(),
        secret: Some(secret.clone()),
    };

    assert_eq!(
        deliver(&fixture.service, &secret, request()).await,
        WebhookOutcome::Accepted
    );
    // No thread or started run exists yet, so only the in-flight reservation
    // can refuse the second delivery.
    let before = fixture.service.task(&task.task_id).await.expect("task");
    assert!(before.last_run.is_none());
    assert!(before.thread_id.is_none());
    assert_eq!(
        deliver(&fixture.service, &secret, request()).await,
        WebhookOutcome::Skipped,
        "the second delivery is skipped while the first is starting"
    );

    gate.release();
    sessions.wait_for(1).await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(
        runs.iter()
            .filter(|run| run.outcome == ScheduleRunOutcome::Started)
            .count(),
        1,
        "only one delivery starts a run"
    );
    let skipped = runs
        .iter()
        .find(|run| run.outcome == ScheduleRunOutcome::Skipped)
        .expect("the skipped delivery is recorded");
    assert!(
        skipped
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("already starting"))
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1
    );
}

fn filter(path: &str, op: WebhookFilterOp, value: &str) -> WebhookFilter {
    WebhookFilter {
        path: path.into(),
        op,
        value: value.into(),
    }
}

/// A webhook task that runs only for `opened`, and its secret.
async fn opened_only(fixture: &Fixture) -> (ScheduleTask, String) {
    let mut draft = draft(
        &fixture.workspace_path,
        ScheduleSpec::Webhook,
        ScheduleDestination::NewThread,
    );
    draft.webhook_filters = Some(vec![filter(
        "body.action",
        WebhookFilterOp::Equals,
        "opened",
    )]);
    let task = fixture.service.create(draft).await.expect("create");
    let secret = task
        .webhook_path
        .as_deref()
        .and_then(|path| path.strip_prefix(WEBHOOK_PREFIX))
        .expect("path")
        .to_owned();
    (task, secret)
}

/// A delivery whose body says `action`.
fn event(secret: &str, action: &str) -> WebhookRequest {
    WebhookRequest {
        method: "POST".into(),
        path: format!("{WEBHOOK_PREFIX}{secret}"),
        query: Default::default(),
        headers: Default::default(),
        body: format!(r#"{{"action":"{action}"}}"#),
        secret: Some(secret.to_owned()),
    }
}

#[tokio::test]
async fn a_disconnected_sender_does_not_strand_a_webhook_launch() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let (task, secret) = opened_only(&f).await;
    // Hold the in-memory journal's only connection. Admission can take
    // its place but cannot yet write the launch.
    let connection = f.journal.sql_pool().unwrap().acquire().await.unwrap();
    let service = f.service.clone();
    let sender = tokio::spawn(async move {
        let request = axum::http::Request::post(format!("{WEBHOOK_PREFIX}{secret}"))
            .body(axum::body::Body::from(r#"{"action":"opened"}"#))
            .unwrap();
        crate::server::serve_webhook_request(&service, secret, request).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lock(&f.service.inner.in_flight).contains(&task.task_id) {
            tokio::task::yield_now().await;
        }
        sender.abort();
        assert!(sender.await.unwrap_err().is_cancelled());
        drop(connection);
        while lock(&f.service.inner.in_flight).contains(&task.task_id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the launch should finish and release its place after disconnect");
    let runs = f.service.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
}

#[tokio::test]
async fn an_agent_that_goes_away_does_not_strand_the_run_it_asked_for() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = draft(
        &f.workspace_path,
        every_minute(),
        ScheduleDestination::NewThread,
    );
    let task = f.service.create(task).await.expect("create");
    // As for the webhook above: the place is taken, the launch cannot be saved yet.
    let connection = f.journal.sql_pool().unwrap().acquire().await.unwrap();
    let (service, task_id) = (f.service.clone(), task.task_id.clone());
    let caller = tokio::spawn(async move { service.run_now_to_its_end(task_id).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lock(&f.service.inner.in_flight).contains(&task.task_id) {
            tokio::task::yield_now().await;
        }
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        drop(connection);
        while lock(&f.service.inner.in_flight).contains(&task.task_id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the run should finish and release its place without its caller");
    let runs = f.service.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
}

#[tokio::test]
async fn an_unsaved_webhook_launch_is_retryable() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let (task, secret) = opened_only(&f).await;
    f.service.fail_next_upsert();
    assert_eq!(
        deliver(&f.service, &secret, event(&secret, "opened")).await,
        WebhookOutcome::Unavailable
    );
    assert!(f.service.runs(&task.task_id).await.unwrap().is_empty());
    assert_eq!(
        deliver(&f.service, &secret, event(&secret, "opened")).await,
        WebhookOutcome::Accepted
    );
    wait_runs(&f.service, &task.task_id, 1).await;
}

#[tokio::test]
async fn an_interrupted_launch_announces_its_hold_and_records_a_skipped_webhook() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let (task, secret) = opened_only(&f).await;
    let mut changes = f.service.subscribe();
    let (_, reservation) = f
        .service
        .admit(&task.task_id, Trigger::Webhook, None)
        .await
        .unwrap();
    drop(reservation);
    f.service.run_due_settled().await;
    let ScheduleEvent::Upserted { task: shown } = changes.try_recv().unwrap() else {
        panic!("expected the hold");
    };
    assert_eq!(
        shown.last_run.as_ref().unwrap().detail.as_deref(),
        Some(HELD_INTERRUPTED)
    );
    assert!(f.service.runs(&task.task_id).await.unwrap().is_empty());
    assert_eq!(
        deliver(&f.service, &secret, event(&secret, "opened")).await,
        WebhookOutcome::Held
    );
    let history = f.service.runs(&task.task_id).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].outcome, ScheduleRunOutcome::Skipped);
}

#[tokio::test]
async fn a_delivery_that_does_not_match_starts_nothing_and_blocks_nothing() {
    let (harness, gate) = FakeHarness::new().with_start_gate();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let (task, secret) = opened_only(&fixture).await;

    // Both are being read at once, the one that does not match first.
    let WebhookStart::Start(labeled) = fixture.service.begin_webhook(&secret).await else {
        panic!("the first delivery is read");
    };
    let WebhookStart::Start(opened) = fixture.service.begin_webhook(&secret).await else {
        panic!("so is the second");
    };
    assert_eq!(
        fixture
            .service
            .deliver_webhook(*opened, event(&secret, "opened"))
            .await,
        WebhookOutcome::Accepted
    );
    // While the run is starting, too.
    assert_eq!(
        fixture
            .service
            .deliver_webhook(*labeled, event(&secret, "labeled"))
            .await,
        WebhookOutcome::Filtered
    );
    gate.release();

    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs.len(), 1, "the ignored one leaves no entry: {runs:?}");
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    let seen = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .webhook_filtered
        .expect("counted");
    assert_eq!((seen.count, seen.path.as_str()), (1, "body.action"));
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn deliveries_that_do_not_match_leave_the_run_limit_alone() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let (task, secret) = opened_only(&fixture).await;
    for _ in 0..=WEBHOOK_RATE_LIMIT_PER_MINUTE {
        assert_eq!(
            deliver(&fixture.service, &secret, event(&secret, "labeled")).await,
            WebhookOutcome::Filtered
        );
    }
    assert_eq!(
        deliver(&fixture.service, &secret, event(&secret, "opened")).await,
        WebhookOutcome::Accepted
    );
    wait_runs(&fixture.service, &task.task_id, 1).await;

    // Reading them has its own bound.
    for _ in 0..WEBHOOK_READS_PER_MINUTE {
        deliver(&fixture.service, &secret, event(&secret, "labeled")).await;
    }
    assert_eq!(
        deliver(&fixture.service, &secret, event(&secret, "opened")).await,
        WebhookOutcome::RateLimited
    );
    fixture.service.delete(&task.task_id).await.expect("delete");
    assert!(fixture.service.inner.deliveries.lock().await.is_empty());
}

#[tokio::test]
async fn an_edit_or_a_new_url_while_the_body_is_read_decides() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let (task, secret) = opened_only(&fixture).await;
    let reading = async || match fixture.service.begin_webhook(&secret).await {
        WebhookStart::Start(admission) => *admission,
        _ => panic!("the delivery is read"),
    };

    let admission = reading().await;
    let mut edit = task.draft();
    edit.webhook_filters = Some(vec![filter(
        "body.action",
        WebhookFilterOp::Equals,
        "closed",
    )]);
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("update");
    assert_eq!(
        fixture
            .service
            .deliver_webhook(admission, event(&secret, "opened"))
            .await,
        WebhookOutcome::Filtered
    );

    let admission = reading().await;
    fixture
        .service
        .rotate_webhook(&task.task_id)
        .await
        .expect("rotate");
    assert_eq!(
        fixture
            .service
            .deliver_webhook(admission, event(&secret, "closed"))
            .await,
        WebhookOutcome::NotFound
    );
    assert!(
        lock(&fixture.service.inner.in_flight).is_empty(),
        "neither keeps the task reserved"
    );
    assert!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .is_empty()
    );
}

/// The run slots a task's deliveries hold now.
async fn run_slots(fixture: &Fixture, task: &ScheduleTask) -> usize {
    let deliveries = fixture.service.inner.deliveries.lock().await;
    deliveries
        .get(task.task_id.as_str())
        .map_or(0, |at| at.len())
}

/// The filters as they are when a delivery is decided choose, whichever way
/// the edit went, and one they ignore spends nothing.
#[tokio::test]
async fn an_edit_while_the_body_is_read_decides_before_anything_is_counted() {
    let (harness, gate) = FakeHarness::new().with_start_gate();
    let (harness, sessions) = harness.with_session_count();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let (task, secret) = opened_only(&fixture).await;
    let reading = async || match fixture.service.begin_webhook(&secret).await {
        WebhookStart::Start(admission) => *admission,
        _ => panic!("the delivery is read"),
    };
    let only = async |actions: &[&str]| {
        let mut edit = task.draft();
        edit.webhook_filters = Some(
            actions
                .iter()
                .map(|action| filter("body.action", WebhookFilterOp::Equals, action))
                .collect(),
        );
        fixture
            .service
            .update(&task.task_id, edit)
            .await
            .expect("update");
    };
    let deliver = async |admission, action| {
        fixture
            .service
            .deliver_webhook(admission, event(&secret, action))
            .await
    };

    // It matched when it came in, and does not any more.
    let admission = reading().await;
    only(&["closed"]).await;
    assert_eq!(deliver(admission, "opened").await, WebhookOutcome::Filtered);
    assert_eq!(run_slots(&fixture, &task).await, 0);

    // There was no filter when it came in, so its slot was taken then.
    only(&[]).await;
    let admission = reading().await;
    assert_eq!(run_slots(&fixture, &task).await, 1);
    only(&["closed"]).await;
    assert_eq!(deliver(admission, "opened").await, WebhookOutcome::Filtered);
    assert_eq!(run_slots(&fixture, &task).await, 0, "it is given back");

    // The other way round: the edit makes it the event the task waits for.
    only(&["opened"]).await;
    let admission = reading().await;
    only(&["closed"]).await;
    assert_eq!(deliver(admission, "closed").await, WebhookOutcome::Accepted);
    assert_eq!(run_slots(&fixture, &task).await, 1);

    // Wait for the prompt append, with the harness still behind its
    // start gate. An edit before the append would cancel the admission.
    sessions.wait_for(1).await;
    // While that run is starting, an ignored one is no skip either.
    only(&["opened"]).await;
    let admission = reading().await;
    only(&["closed"]).await;
    assert_eq!(deliver(admission, "opened").await, WebhookOutcome::Filtered);
    assert_eq!(run_slots(&fixture, &task).await, 1);

    gate.release();
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
}

#[tokio::test]
async fn filters_are_stored_kept_by_an_older_client_and_cleared_by_name() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let (task, secret) = opened_only(&fixture).await;
    let stored = async || {
        fixture
            .journal
            .schedule(&task.task_id)
            .await
            .expect("read")
            .expect("row")
            .webhook_filters
    };
    assert_eq!(stored().await, task.webhook_filters);
    deliver(&fixture.service, &secret, event(&secret, "labeled")).await;

    // A client from before filters edits the name only.
    let mut edit = task.draft();
    edit.name = "Renamed".into();
    edit.webhook_filters = None;
    let kept = fixture
        .service
        .update(&task.task_id, edit.clone())
        .await
        .expect("update");
    assert_eq!(kept.webhook_filters, task.webhook_filters);
    assert!(kept.webhook_filtered.is_some(), "the same filters count on");

    // One that cannot be tested is refused, and changes nothing.
    for bad in [
        filter("action", WebhookFilterOp::Exists, ""),
        filter("body..action", WebhookFilterOp::Exists, ""),
        filter("body.action", WebhookFilterOp::Equals, " "),
        filter("headers.Authorization", WebhookFilterOp::Exists, ""),
    ] {
        edit.webhook_filters = Some(vec![bad.clone()]);
        let refused = fixture.service.update(&task.task_id, edit.clone()).await;
        assert!(
            matches!(refused, Err(ScheduleServiceError::Invalid(_))),
            "{bad:?}"
        );
    }
    let many = filter("body.action", WebhookFilterOp::Exists, "");
    edit.webhook_filters = Some(vec![many; rein_protocol::MAX_WEBHOOK_FILTERS + 1]);
    assert!(
        fixture
            .service
            .update(&task.task_id, edit.clone())
            .await
            .is_err()
    );
    assert_eq!(stored().await, task.webhook_filters);

    edit.webhook_filters = Some(Vec::new());
    let cleared = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("update");
    assert_eq!(cleared.webhook_filters, Some(Vec::new()));
    assert_eq!(cleared.webhook_filtered, None);
    assert_eq!(stored().await, Some(Vec::new()));
}

#[tokio::test]
async fn a_slot_picked_before_a_pause_is_not_dispatched() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    let slot = task.next_run_at.expect("due slot");

    fixture
        .service
        .set_enabled(&task.task_id, false)
        .await
        .expect("pause");
    // This is the runner admitting a slot it collected before the pause.
    assert!(matches!(
        fixture
            .service
            .admit(&task.task_id, Trigger::Scheduled, Some(slot))
            .await,
        Err(AdmissionError::Disabled)
    ));
    fixture.service.run_due_settled().await;
    assert!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .is_empty()
    );
}

/// The permission mode the fake session last ran with: its start, or the last
/// live switch after it.
fn effective_mode(settings: &rein_harness::SessionSettings) -> Option<RuntimeMode> {
    settings
        .get()
        .into_iter()
        .filter_map(|change| match change {
            rein_harness::SettingChange::Started { runtime_mode, .. } => Some(runtime_mode),
            rein_harness::SettingChange::Mode(mode) => Some(mode),
            _ => None,
        })
        .next_back()
}

#[tokio::test]
async fn a_continuing_run_never_lifts_a_permission_downgrade() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, settings) = FakeHarness::new().with_session_settings();
    let fixture = fixture(harness, clock).await;
    let mut first = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::ContinueThread,
    );
    first.runtime_mode = RuntimeMode::FullAccess;
    let task = fixture.service.create(first).await.expect("create");

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);

    // The person lowers the thread to Approval Required after the task was
    // saved with Full Access.
    fixture
        .manager
        .set_thread_runtime_mode(&thread_id, RuntimeMode::ApprovalRequired)
        .await
        .expect("downgrade");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    wait_runs(&fixture.service, &task.task_id, 2).await;
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    assert_eq!(
        fixture
            .manager
            .thread_meta(&thread_id)
            .await
            .expect("meta")
            .runtime_mode,
        RuntimeMode::ApprovalRequired,
        "a scheduled run must not put the thread back in Full Access"
    );
    assert_ne!(
        effective_mode(&settings),
        Some(RuntimeMode::FullAccess),
        "the run itself did not run with Full Access: {:?}",
        settings.get()
    );
}

#[tokio::test]
async fn a_continuing_run_is_capped_by_a_stricter_saved_mode() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, settings) = FakeHarness::new().with_session_settings();
    let fixture = fixture(harness, clock).await;
    let mut first = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::ContinueThread,
    );
    first.runtime_mode = RuntimeMode::FullAccess;
    let task = fixture.service.create(first).await.expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);

    // The task is narrowed to Approval Required: its next run is capped
    // there, while the thread keeps the mode the person gave it.
    let mut edit = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .draft();
    edit.runtime_mode = RuntimeMode::ApprovalRequired;
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("update");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    wait_runs(&fixture.service, &task.task_id, 2).await;
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    assert_eq!(
        effective_mode(&settings),
        Some(RuntimeMode::ApprovalRequired),
        "the run is capped by the task's saved mode: {:?}",
        settings.get()
    );
    assert_eq!(
        fixture
            .manager
            .thread_meta(&thread_id)
            .await
            .expect("meta")
            .runtime_mode,
        RuntimeMode::FullAccess,
        "the thread's own setting is the person's"
    );
}

/// A once task that continues `thread_id`: a wake-up (ADR-078).
async fn wakeup_for(fixture: &Fixture, thread_id: &ThreadId, minutes: i64) -> ScheduleTask {
    let at = fixture.clock.now() + chrono::Duration::minutes(minutes);
    let mut wake = draft(
        &fixture.workspace_path,
        ScheduleSpec::Once {
            date: at.format("%Y-%m-%d").to_string(),
            time: at.format("%H:%M").to_string(),
        },
        ScheduleDestination::ContinueThread,
    );
    wake.timezone = "UTC".into();
    fixture
        .service
        .create_for_thread(wake, thread_id.clone())
        .await
        .expect("wake-up")
}

async fn a_finished_thread(fixture: &Fixture) -> ThreadId {
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.service.run_now(&task.task_id).await.expect("run");
    let thread_id = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .thread_id
        .expect("thread");
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    fixture.service.delete(&task.task_id).await.expect("delete");
    thread_id
}

#[tokio::test]
async fn a_wakeup_scheduled_in_a_turn_is_in_that_turns_completion() {
    // The tick is hourly here, so only the commit can name the wake-up.
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, completion) = FakeHarness::new().with_completion_gate();
    let fixture = fixture(harness, clock).await;
    fixture.manager.set_wakeup_source(Arc::new(ScheduleService {
        inner: Arc::clone(&fixture.service.inner),
    }) as Arc<dyn crate::threads::WakeupSource>);
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let mut events = fixture.manager.subscribe();
    fixture.service.run_now(&task.task_id).await.expect("run");
    let thread_id = wait_runs(&fixture.service, &task.task_id, 1).await[0]
        .thread_id
        .clone()
        .expect("thread");

    // The agent schedules a wake-up while its turn runs, and the turn ends.
    let wake = wakeup_for(&fixture, &thread_id, 30).await;
    completion.release();

    let completed = tokio::time::timeout(Duration::from_secs(5), async {
        let mut seen_completion = false;
        loop {
            let wire = events.recv().await.expect("event");
            if wire.thread_id != thread_id {
                continue;
            }
            match wire.event {
                rein_protocol::Event::TurnCompleted { .. } => seen_completion = true,
                rein_protocol::Event::ThreadUpserted(summary) if seen_completion => {
                    return summary;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the completion's summary");
    assert!(completed.active_turn_id.is_none());
    assert!(
        completed.lifecycle.working,
        "the turn ended into a wait, so the thread is not done"
    );
    assert!(
        completed.waits.iter().any(|wait| matches!(
            wait,
            rein_protocol::ThreadWait::Wakeup { scheduled_task_id: Some(id), .. } if id == &wake.task_id
        )),
        "{:?}",
        completed.waits
    );
    assert!(
        crate::alerts::is_waiting(&completed),
        "the phone alert reads the same summary and holds its finish"
    );
}

#[tokio::test]
async fn run_now_on_a_continuing_task_queues_behind_the_running_turn() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, completion) = FakeHarness::new().with_completion_gate();
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Daily {
                time: "09:00".into(),
            },
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture
        .service
        .run_now(&task.task_id)
        .await
        .expect("first run");
    let thread_id = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .thread_id
        .expect("thread");
    assert!(fixture.manager.turn_in_flight(&thread_id).await);
    let next_run = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .next_run_at;

    // Asked for from inside the thread's own turn (an agent's
    // run_scheduled_task_now), the run queues instead of being refused.
    let run = fixture
        .service
        .run_now(&task.task_id)
        .await
        .expect("a run into a busy continuing thread queues");
    assert_eq!(run.outcome, ScheduleRunOutcome::Started);
    assert_eq!(
        fixture.manager.thread_queue_len(&thread_id).await,
        Some(1),
        "its prompt waits behind the running turn"
    );
    assert_eq!(
        fixture
            .service
            .task(&task.task_id)
            .await
            .expect("task")
            .next_run_at,
        next_run,
        "the schedule is unchanged"
    );
    completion.release();
}

/// A task that continues `thread_id` every minute, on `model`.
async fn minutely_into(fixture: &Fixture, thread_id: &ThreadId, model: &str) -> ScheduleTask {
    let mut draft = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::ContinueThread,
    );
    draft.model = model.into();
    fixture
        .service
        .create_for_thread(draft, thread_id.clone())
        .await
        .expect("create")
}

/// Lets the task's next slot come due and answers its newest run.
async fn next_slot(fixture: &Fixture, task: &ScheduleTaskId) -> ScheduleRun {
    let before = fixture.service.runs(task).await.expect("runs").len();
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    wait_runs(&fixture.service, task, before + 1)
        .await
        .remove(0)
}

#[tokio::test]
async fn a_slot_behind_the_persons_turn_waits_once() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let (harness, sent) = harness.with_sent_prompts();
    let fixture = fixture(harness, clock).await;
    let thread_id = a_finished_thread(&fixture).await;
    let task = minutely_into(&fixture, &thread_id, "fake-model").await;
    fixture
        .manager
        .send_message(&thread_id, "a question of mine".into(), Vec::new())
        .await
        .expect("the person's message");
    let before = sent.get().len();

    let first = next_slot(&fixture, &task.task_id).await;
    assert_eq!(first.outcome, ScheduleRunOutcome::Started, "{first:?}");
    assert_eq!(first.thread_id.as_ref(), Some(&thread_id));
    assert_eq!(first.detail.as_deref(), Some(RUN_WAITS));
    assert_eq!(fixture.manager.thread_queue_len(&thread_id).await, Some(1));

    // One run waits; the slots after it have nothing to add.
    let second = next_slot(&fixture, &task.task_id).await;
    assert_eq!(second.outcome, ScheduleRunOutcome::Skipped, "{second:?}");
    assert!(
        second
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("still waits")),
        "{second:?}"
    );
    // Nor does one asked for by hand, which takes the waiting one's place.
    let by_hand = fixture.service.run_now(&task.task_id).await.expect("run");
    assert_eq!(by_hand.outcome, ScheduleRunOutcome::Started);
    assert_eq!(fixture.manager.thread_queue_len(&thread_id).await, Some(1));

    gate.release();
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    assert_eq!(fixture.manager.thread_queue_len(&thread_id).await, Some(0));
    let ran = sent.get()[before..]
        .iter()
        .filter(|prompt| prompt.contains("Review the diff"))
        .count();
    assert_eq!(ran, 1, "the waiting run ran once: {:?}", sent.get());
}

#[tokio::test]
async fn a_slot_during_the_tasks_own_first_run_is_skipped() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    let first = next_slot(&fixture, &task.task_id).await;
    let thread_id = first.thread_id.expect("thread");
    assert_eq!(first.detail, None, "it started at once");

    let second = next_slot(&fixture, &task.task_id).await;
    assert_eq!(second.outcome, ScheduleRunOutcome::Skipped);
    assert_eq!(second.detail.as_deref(), Some(STILL_WORKING));
    assert_eq!(fixture.manager.thread_queue_len(&thread_id).await, Some(0));
    gate.release();
}

/// Switching a live session acts on the turn it runs, so the task's model must
/// not reach the thread before the task's own turn does.
#[tokio::test]
async fn a_waiting_run_brings_its_model_only_when_it_starts() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let (harness, settings) = harness.with_session_settings();
    let fixture = fixture(harness, clock).await;
    let thread_id = a_finished_thread(&fixture).await;
    let task = minutely_into(&fixture, &thread_id, "task-model").await;
    fixture
        .manager
        .send_message(&thread_id, "a question of mine".into(), Vec::new())
        .await
        .expect("the person's message");
    let before = settings.get();

    let run = next_slot(&fixture, &task.task_id).await;
    assert_eq!(run.outcome, ScheduleRunOutcome::Started);
    let model = async || {
        fixture
            .manager
            .thread_meta(&thread_id)
            .await
            .expect("meta")
            .model
    };
    assert_eq!(model().await, "fake-model");
    assert_eq!(settings.get(), before, "the running session is untouched");

    gate.release();
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    assert_eq!(model().await, "task-model");
    assert!(
        settings.get().iter().any(|change| matches!(
            change,
            rein_harness::SettingChange::Started { model, .. } if model == "task-model"
        )),
        "the run got a session on its own model: {:?}",
        settings.get()
    );
}

#[tokio::test]
async fn a_new_thread_schedule_defers_while_its_previous_run_is_unreadable() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let first = fixture(FakeHarness::new(), clock.clone()).await;
    let task = first
        .service
        .create(draft(
            &first.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    clock.advance(chrono::Duration::seconds(61));
    first.service.run_due_settled().await;
    let runs = wait_runs(&first.service, &task.task_id, 1).await;
    let previous = runs[0].thread_id.as_ref().unwrap();
    assert!(wait_idle(&first.manager, previous).await);
    first.manager.shutdown().await;
    sqlx::query("UPDATE daemon_threads SET claimed_json='{' WHERE thread_id=?")
        .bind(previous.as_str())
        .execute(first.journal.sql_pool().unwrap())
        .await
        .unwrap();
    let second = fixture_with_journal(
        FakeHarness::new(),
        clock.clone(),
        Some(first.journal.clone()),
    )
    .await;
    let saved = second.service.task(&task.task_id).await.unwrap();
    assert!(saved.thread_id.is_none());
    clock.advance(chrono::Duration::seconds(61));
    second.service.run_due_settled().await;
    assert_eq!(
        second
            .service
            .task(&task.task_id)
            .await
            .unwrap()
            .next_run_at,
        saved.next_run_at
    );
    assert!(second.service.run_now(&task.task_id).await.is_err());
    assert_eq!(
        second.service.held_by_thread().await.get(previous),
        Some(&1)
    );
}

#[tokio::test]
async fn an_unreadable_target_keeps_its_wakeup_slot() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let first = fixture(FakeHarness::new(), clock.clone()).await;
    let id = a_finished_thread(&first).await;
    let wake = wakeup_for(&first, &id, 10).await;
    first.manager.shutdown().await;
    sqlx::query("UPDATE daemon_threads SET queued_json='{' WHERE thread_id=?")
        .bind(id.as_str())
        .execute(first.journal.sql_pool().unwrap())
        .await
        .unwrap();
    let second = fixture_with_journal(
        FakeHarness::new(),
        clock.clone(),
        Some(first.journal.clone()),
    )
    .await;
    clock.advance(chrono::Duration::minutes(15));
    second.service.run_due_settled().await;
    assert!(second.service.run_now(&wake.task_id).await.is_err());
    assert!(second.service.next_due().await.is_none());
    let held = second.service.list().await.remove(0).last_run.unwrap();
    assert!(held.detail.unwrap().contains("repair"));
    assert!(second.service.runs(&wake.task_id).await.unwrap().is_empty());
    let tasks = second.service.inner.tasks.lock().await;
    let saved = &tasks[&wake.task_id];
    assert_eq!(saved.next_run_at, wake.next_run_at);
    assert!(!saved.once_consumed);
}

#[tokio::test]
async fn running_a_wakeup_by_hand_spends_its_slot() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let thread_id = a_finished_thread(&fixture).await;
    let wake = wakeup_for(&fixture, &thread_id, 10).await;
    assert_eq!(fixture.service.wakeups_for(&thread_id).len(), 1);

    fixture
        .service
        .run_now(&wake.task_id)
        .await
        .expect("run now");
    assert!(
        fixture.service.wakeups_for(&thread_id).is_empty(),
        "the wake-up already woke the thread"
    );
    assert!(wait_idle(&fixture.manager, &thread_id).await);
    fixture.clock.advance(chrono::Duration::minutes(15));
    fixture.service.run_due_settled().await;
    let runs = fixture.service.runs(&wake.task_id).await.expect("runs");
    assert_eq!(
        runs.len(),
        1,
        "its clock slot does not run it again: {runs:?}"
    );
}

#[tokio::test]
async fn a_spent_wakeup_left_armed_by_a_crash_stops_holding_its_thread() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let thread_id = a_finished_thread(&fixture).await;
    let wake = wakeup_for(&fixture, &thread_id, 2).await;

    // A crash between admission and the run's write: the slot is spent but
    // the task still names its next run.
    let spent = {
        let mut tasks = fixture.service.inner.tasks.lock().await;
        let task = tasks.get_mut(&wake.task_id).expect("task");
        task.once_consumed_slot = task.schedule.once_slot(&task.timezone);
        task.once_consumed = true;
        task.clone()
    };
    fixture
        .journal
        .upsert_schedule(&spent)
        .await
        .expect("store");

    // After a restart the snapshot never lists it.
    let reopened = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("reopen");
    assert!(reopened.wakeups_for(&thread_id).is_empty());

    // Without a restart, its due slot is refused as stale and the refusal
    // takes it out of the snapshot.
    assert_eq!(fixture.service.wakeups_for(&thread_id).len(), 1);
    fixture.clock.advance(chrono::Duration::minutes(3));
    fixture.service.run_due_settled().await;
    assert!(
        fixture.service.wakeups_for(&thread_id).is_empty(),
        "a spent slot does not keep its thread waiting on a time in the past"
    );
    assert!(
        fixture
            .service
            .runs(&wake.task_id)
            .await
            .expect("runs")
            .is_empty(),
        "and it never runs"
    );
}

#[tokio::test]
async fn deleting_or_pausing_a_wakeup_takes_it_out_of_the_snapshot() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let thread_id = a_finished_thread(&fixture).await;
    let first = wakeup_for(&fixture, &thread_id, 10).await;
    let second = wakeup_for(&fixture, &thread_id, 20).await;
    assert_eq!(fixture.service.wakeups_for(&thread_id).len(), 2);
    fixture
        .service
        .set_enabled(&first.task_id, false)
        .await
        .expect("pause");
    fixture
        .service
        .delete(&second.task_id)
        .await
        .expect("delete");
    assert!(fixture.service.wakeups_for(&thread_id).is_empty());
}

#[tokio::test]
async fn changing_the_harness_starts_a_new_destination_thread() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture_with_harnesses(
        vec![
            FakeHarness::new(),
            FakeHarness::new().with_kind(HarnessKind::Codex),
        ],
        clock,
        None,
    )
    .await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let first_thread = runs[0].thread_id.clone().expect("thread");
    assert!(wait_idle(&fixture.manager, &first_thread).await);

    let mut edit = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .draft();
    edit.harness = HarnessKind::Codex;
    edit.model = "fake-model".into();
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("change the harness");
    assert!(
        fixture
            .service
            .task(&task.task_id)
            .await
            .expect("task")
            .thread_id
            .is_none(),
        "a harness change drops the old destination thread"
    );

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    let second_thread = runs[0].thread_id.clone().expect("thread");
    assert_ne!(first_thread, second_thread);
}

#[tokio::test]
async fn a_completed_once_task_is_never_run_again_in_the_repeated_hour() {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Once {
                date: "2026-10-25".into(),
                time: "02:30".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    assert_eq!(
        task.next_run_at,
        Some(
            "2026-10-25T00:30:00Z"
                .parse::<DateTime<Utc>>()
                .expect("slot")
        )
    );

    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    let spent = fixture.service.task(&task.task_id).await.expect("task");
    assert!(spent.once_consumed);
    assert_eq!(
        spent.once_consumed_slot.as_deref(),
        Some("2026-10-25T02:30@Europe/Berlin")
    );
    assert!(spent.next_run_at.is_none());

    // The second 02:30 (CET) is 01:30 UTC. It must not match again.
    fixture.clock.advance(chrono::Duration::hours(1));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );

    // An edit keeps the slot spent, and re-enabling does not re-arm it.
    let mut edit = spent.draft();
    edit.name = "Renamed once".into();
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("edit");
    assert!(
        fixture
            .service
            .task(&task.task_id)
            .await
            .expect("task")
            .once_consumed
    );
    fixture
        .service
        .set_enabled(&task.task_id, false)
        .await
        .expect("pause");
    assert!(
        fixture
            .service
            .set_enabled(&task.task_id, true)
            .await
            .is_err(),
        "a spent once task cannot be re-armed"
    );
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );
}

#[tokio::test]
async fn a_failed_recording_retries_only_that_write_and_keeps_the_real_slot() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let first_slot = task.next_run_at.expect("first slot");
    let real_next = first_slot + chrono::Duration::minutes(1);
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.fail_next_commit();
    fixture.service.run_due_settled().await;

    let after_failure = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        after_failure.next_run_at == Some(real_next),
        "the real next slot is kept, not replaced by a retry backoff"
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "the run started exactly one thread"
    );
    assert!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .is_empty(),
        "the run is not in the history yet"
    );

    // One second later the retry is not due, so nothing is re-admitted.
    fixture.clock.advance(chrono::Duration::seconds(1));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "the slot must not start a second thread while its write is pending"
    );

    // Once the retry deadline passes, only the pending write is repeated.
    fixture.clock.advance(chrono::Duration::seconds(31));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(runs[0].scheduled_for, Some(first_slot));
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "the retry starts no second thread"
    );
    let stored = fixture.service.task(&task.task_id).await.expect("task");
    assert_eq!(
        stored.next_run_at,
        Some(real_next),
        "the retried write keeps the real next slot"
    );
    // The live last run is the one the journal assigned an id to.
    assert_eq!(
        stored.last_run.as_ref().map(|run| run.run_id),
        Some(runs[0].run_id)
    );
}

#[tokio::test]
async fn a_pending_write_is_never_a_due_slot_for_the_runner() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");

    // The slot fails to record, then its retry fails too.
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.fail_next_commit();
    fixture.service.run_due_settled().await;
    fixture.service.fail_next_commit();
    fixture.clock.advance(chrono::Duration::seconds(31));
    fixture.service.run_due_settled().await;

    let real_next = fixture
        .service
        .task(&task.task_id)
        .await
        .expect("task")
        .next_run_at
        .expect("the real next slot is kept");
    // Move past that real slot while the write is still pending.
    fixture.clock.advance(chrono::Duration::seconds(30));
    let now = fixture.clock.now();
    assert!(
        real_next <= now,
        "the test needs the real slot to be due behind the pending write"
    );
    let pending_due = lock(&fixture.service.inner.pending)
        .get(&task.task_id)
        .expect("pending write")
        .due_at;
    assert!(pending_due > now, "the retry deadline is still ahead");

    let next = fixture
        .service
        .next_due()
        .await
        .expect("a pending deadline");
    assert!(
        next > now,
        "a slot that admission refuses must not read as due now: {next} <= {now}"
    );
    assert_eq!(next, pending_due);

    // The runner admits nothing for the pending slot, and still wakes on the
    // retry deadline rather than spinning on the past slot.
    fixture.service.run_due_settled().await;
    let after = fixture
        .service
        .next_due()
        .await
        .expect("the pending deadline");
    assert!(
        after > fixture.clock.now(),
        "run_due must not leave a past instant to busy-loop on"
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "the pending slot starts no second thread"
    );
}

#[tokio::test]
async fn a_failed_webhook_or_manual_recording_never_writes_a_clock_slot() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let webhook = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("webhook task");
    let path = webhook.webhook_path.clone().expect("path");
    let secret = path
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();
    let request = WebhookRequest {
        method: "POST".into(),
        path,
        query: Default::default(),
        headers: Default::default(),
        body: "{}".into(),
        secret: Some(secret.clone()),
    };
    fixture.service.fail_next_commit();
    assert_eq!(
        deliver(&fixture.service, &secret, request).await,
        WebhookOutcome::Accepted
    );
    // The delivery answers before its run is recorded; wait for the failure to
    // become a pending write.
    wait_pending(&fixture.service, &webhook.task_id).await;
    let after = fixture.service.task(&webhook.task_id).await.expect("task");
    assert!(
        after.next_run_at.is_none(),
        "a failed webhook recording must not arm a clock slot"
    );
    fixture.clock.advance(chrono::Duration::seconds(31));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &webhook.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert!(
        fixture
            .service
            .task(&webhook.task_id)
            .await
            .expect("task")
            .next_run_at
            .is_none()
    );

    let clock_task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("clock task");
    let slot = clock_task.next_run_at.expect("slot");
    fixture.service.fail_next_commit();
    let error = fixture
        .service
        .run_now(&clock_task.task_id)
        .await
        .expect_err("the run could not be recorded");
    assert!(error.to_string().contains("could not be saved"));
    let after = fixture
        .service
        .task(&clock_task.task_id)
        .await
        .expect("task");
    assert_eq!(
        after.next_run_at,
        Some(slot),
        "a failed manual recording keeps the task's clock slot"
    );
    assert!(after.last_run.is_none());
    wait_pending(&fixture.service, &clock_task.task_id).await;
    fixture.clock.advance(chrono::Duration::seconds(31));
    fixture.service.run_due_settled().await;
    wait_runs(&fixture.service, &clock_task.task_id, 1).await;
    assert_eq!(
        fixture
            .service
            .task(&clock_task.task_id)
            .await
            .expect("task")
            .next_run_at,
        Some(slot)
    );
}

/// Waits until a run's journal write is waiting for its retry.
async fn wait_pending(service: &ScheduleService, task: &ScheduleTaskId) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lock(&service.inner.pending).contains_key(task) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the run should be pending a retry");
}

#[tokio::test]
async fn a_bad_stored_zone_disarms_the_task_instead_of_starting_more_threads() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    // Model a row written by an older or corrupted daemon.
    fixture
        .service
        .inner
        .tasks
        .lock()
        .await
        .get_mut(&task.task_id)
        .expect("task")
        .timezone = "Mars/Olympus_Mons".into();

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let after = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        after.next_run_at.is_none(),
        "a schedule with no computable next run is disarmed"
    );
    let last = after.last_run.expect("the refusal is recorded");
    assert_eq!(last.outcome, ScheduleRunOutcome::Failed);
    assert!(
        last.detail
            .as_deref()
            .is_some_and(|detail| detail.contains("time zone")),
        "the reason is visible: {:?}",
        last.detail
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        0,
        "no thread is started for a run that could never be recorded"
    );

    // Several retry windows later the disarmed task still runs nothing: a
    // backoff used to leave the slot armed, so every backoff started a thread.
    for _ in 0..4 {
        fixture.clock.advance(chrono::Duration::minutes(5));
        fixture.service.run_due_settled().await;
    }
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        0
    );
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1,
        "one visible refusal, not one per backoff"
    );
}

#[tokio::test]
async fn a_disarmed_task_is_paused_and_stops_keeping_its_thread() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(
        fixture.service.kept_threads().await.contains(&thread_id),
        "an enabled task keeps its thread's checkout"
    );

    // Model a row written by an older or corrupted daemon: the schedule can no
    // longer name a slot.
    fixture
        .service
        .inner
        .tasks
        .lock()
        .await
        .get_mut(&task.task_id)
        .expect("task")
        .timezone = "Mars/Olympus_Mons".into();
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;

    let disarmed = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        !disarmed.enabled,
        "a task that will never run again is paused, so the toggle offers Resume"
    );
    assert!(disarmed.next_run_at.is_none());
    assert_eq!(
        disarmed.last_run.expect("the refusal is recorded").outcome,
        ScheduleRunOutcome::Failed
    );
    assert!(
        fixture.service.kept_threads().await.is_empty(),
        "a disarmed task no longer protects its checkout"
    );

    // The pause is stored with the failure: a restart must not offer to pause a
    // task that already runs nothing.
    let restarted = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("restart");
    let reopened = restarted.task(&task.task_id).await.expect("task");
    assert!(!reopened.enabled, "the disarm is durable");
    assert!(reopened.next_run_at.is_none());
    let failure = reopened
        .last_run
        .expect("the failure that explains the pause survives the restart");
    assert_eq!(failure.outcome, ScheduleRunOutcome::Failed);
    assert!(
        failure
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no next run")),
        "the reopened task still says why it cannot run: {:?}",
        failure.detail
    );
    fixture.clock.advance(chrono::Duration::days(1));
    restarted.run_due_settled().await;
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "a disarmed task starts nothing after a restart"
    );
}

/// A task whose stored zone cannot name a slot, due now.
async fn a_task_that_cannot_name_its_next_slot(fixture: &Fixture) -> ScheduleTask {
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    // Model a row written by an older or corrupted daemon.
    fixture
        .service
        .inner
        .tasks
        .lock()
        .await
        .get_mut(&task.task_id)
        .expect("task")
        .timezone = "Mars/Olympus_Mons".into();
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.task(&task.task_id).await.expect("task")
}

#[tokio::test]
async fn a_disarm_whose_write_fails_lands_its_pause_with_the_failure() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = a_task_that_cannot_name_its_next_slot(&fixture).await;

    fixture.service.fail_next_commit();
    fixture.service.run_due_settled().await;
    wait_pending(&fixture.service, &task.task_id).await;
    let waiting = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        waiting.enabled,
        "the pause is not shown before the failure that explains it is saved"
    );
    assert_eq!(
        waiting.next_run_at, task.next_run_at,
        "the task keeps its slot while its write waits"
    );
    assert!(waiting.last_run.is_none());

    // The retry writes the pause and the Failed run together.
    fixture.clock.advance(chrono::Duration::seconds(31));
    fixture.service.run_due_settled().await;
    let disarmed = fixture.service.task(&task.task_id).await.expect("task");
    assert!(!disarmed.enabled, "the retried write pauses the task");
    assert!(disarmed.next_run_at.is_none());
    let failure = disarmed
        .last_run
        .expect("the pause arrives with its failure");
    assert_eq!(failure.outcome, ScheduleRunOutcome::Failed);
    assert!(
        failure
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no next run")),
        "the reason is visible: {:?}",
        failure.detail
    );
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1,
        "one refusal, not one per retry"
    );
    fixture.clock.advance(chrono::Duration::days(1));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1,
        "a paused task starts nothing more"
    );
}

#[tokio::test]
async fn a_pause_that_cannot_be_saved_is_never_stored_without_its_failure() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = a_task_that_cannot_name_its_next_slot(&fixture).await;

    fixture.service.fail_next_commit();
    fixture.service.run_due_settled().await;
    wait_pending(&fixture.service, &task.task_id).await;

    // The person corrects the zone while the failed write waits, and the
    // editor saves the state it was given.
    let waiting = fixture.service.task(&task.task_id).await.expect("task");
    let mut edit = waiting.draft();
    edit.timezone = "Europe/Berlin".into();
    fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("edit");

    // A restart before the retry loses the pending failure. What was saved is
    // the edit, so it stands, and no pause is left behind without its reason.
    let reopened = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("reopen");
    let live = reopened.task(&task.task_id).await.expect("task");
    match (live.enabled, live.last_run.as_ref()) {
        // The person's edit stands: they fixed the schedule, and nothing paused
        // the task behind their back.
        (true, None) => assert!(
            live.next_run_at.is_some(),
            "the corrected schedule has its next run"
        ),
        // Or the pause is stored together with the failure that explains it.
        (false, Some(failure)) => {
            assert_eq!(failure.outcome, ScheduleRunOutcome::Failed);
            assert!(
                failure
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("no next run")),
                "a pause never outlives its reason: {:?}",
                failure.detail
            );
            assert!(live.next_run_at.is_none());
        }
        other => panic!("a pause must never be stored without the failure behind it: {other:?}"),
    }
}

#[tokio::test]
async fn a_pending_disarm_keeps_the_edit_the_person_saved() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = a_task_that_cannot_name_its_next_slot(&fixture).await;

    fixture.service.fail_next_commit();
    fixture.service.run_due_settled().await;
    wait_pending(&fixture.service, &task.task_id).await;

    let waiting = fixture.service.task(&task.task_id).await.expect("task");
    let mut edit = waiting.draft();
    edit.timezone = "Europe/Berlin".into();
    let edited = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("edit");
    assert!(edited.enabled);
    assert!(edited.next_run_at.is_some());

    // The retry records the failure but does not pause a task the person has
    // already moved to another slot.
    fixture.clock.advance(chrono::Duration::seconds(31));
    fixture.service.run_due_settled().await;
    let live = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        live.enabled,
        "an edit that fixed the schedule wins over the staged pause"
    );
    assert!(live.next_run_at.is_some());
    assert_eq!(
        live.last_run
            .expect("the failure is still recorded")
            .outcome,
        ScheduleRunOutcome::Failed
    );
}

#[tokio::test]
async fn a_staged_pause_rechecks_the_settings_the_person_fixed() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = a_task_that_cannot_name_its_next_slot(&fixture).await;
    let slot = task
        .next_run_at
        .expect("the broken task is still armed for a slot");

    fixture.service.fail_next_commit();
    fixture.service.run_due_settled().await;
    wait_pending(&fixture.service, &task.task_id).await;

    // The person fixes the zone while the failed write waits, and the clock is
    // just before the slot the failed run was for: the corrected settings name
    // that very same slot again.
    fixture.clock.advance(chrono::Duration::seconds(-2));
    let waiting = fixture.service.task(&task.task_id).await.expect("task");
    let mut edit = waiting.draft();
    edit.timezone = "Europe/Berlin".into();
    let edited = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("edit");
    assert!(edited.enabled);
    assert_eq!(
        edited.next_run_at,
        Some(slot),
        "the corrected settings name the slot the failed run was for"
    );

    // The retry still records the original failure, but the stale pause loses
    // to the fixed settings and the slot runs once.
    fixture.clock.advance(chrono::Duration::seconds(32));
    fixture.service.run_due_settled().await;
    let live = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        live.enabled,
        "a fixed task is not paused by the retry of its old failure"
    );
    let runs = fixture.service.runs(&task.task_id).await.expect("runs");
    assert_eq!(
        runs.last().map(|run| run.outcome),
        Some(ScheduleRunOutcome::Failed),
        "the original failure is still recorded: {runs:?}"
    );
    let started: Vec<&ScheduleRun> = runs
        .iter()
        .filter(|run| run.outcome == ScheduleRunOutcome::Started)
        .collect();
    assert_eq!(
        started.len(),
        1,
        "the corrected task runs that slot once: {runs:?}"
    );
    assert_eq!(started[0].scheduled_for, Some(slot));
    assert!(
        live.next_run_at.is_some_and(|at| at > slot),
        "the task moves on to a later slot"
    );
}

#[tokio::test]
async fn the_first_disarm_attempt_rechecks_the_settings_the_person_fixed() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = a_task_that_cannot_name_its_next_slot(&fixture).await;
    let slot = task
        .next_run_at
        .expect("the broken task is still armed for a slot");

    // The runner admits the slot and finds the stored zone cannot name the slot
    // after it, but its bookkeeping has not run yet.
    let reason = match fixture
        .service
        .admit(&task.task_id, Trigger::Scheduled, Some(slot))
        .await
    {
        Err(AdmissionError::Uncomputable(reason)) => reason,
        Err(other) => panic!("a zone the schedule cannot read must be uncomputable: {other:?}"),
        Ok(_) => panic!("a zone the schedule cannot read must be uncomputable, not admitted"),
    };

    // The person fixes the zone just before the slot the refusal was for, so the
    // corrected settings name that very same slot again.
    fixture.clock.advance(chrono::Duration::seconds(-2));
    let waiting = fixture.service.task(&task.task_id).await.expect("task");
    let mut edit = waiting.draft();
    edit.timezone = "Europe/Berlin".into();
    let edited = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("edit");
    assert!(edited.enabled);
    assert_eq!(
        edited.next_run_at,
        Some(slot),
        "the corrected settings name the slot the refusal was for"
    );

    // The bookkeeping of the first attempt runs now. It must make its decision
    // from the settings the person saved, not the ones the refusal came from.
    fixture
        .service
        .record_uncomputable(&task.task_id, slot, reason)
        .await;
    let live = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        live.enabled,
        "the first disarm attempt must not pause a task the person just fixed"
    );
    assert_eq!(
        live.next_run_at,
        Some(slot),
        "the corrected task keeps the slot the refusal was for"
    );
    assert_eq!(
        live.last_run.as_ref().map(|run| run.outcome),
        Some(ScheduleRunOutcome::Failed),
        "the failure is still recorded"
    );

    // The corrected task runs that slot once.
    fixture.clock.advance(chrono::Duration::seconds(32));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    let started: Vec<&ScheduleRun> = runs
        .iter()
        .filter(|run| run.outcome == ScheduleRunOutcome::Started)
        .collect();
    assert_eq!(
        started.len(),
        1,
        "the corrected task runs that slot exactly once: {runs:?}"
    );
    assert_eq!(started[0].scheduled_for, Some(slot));
    assert_eq!(
        runs.last().map(|run| run.outcome),
        Some(ScheduleRunOutcome::Failed),
        "the original failure stays in the history: {runs:?}"
    );
    let after = fixture.service.task(&task.task_id).await.expect("task");
    assert!(after.enabled);
    assert!(
        after.next_run_at.is_some_and(|at| at > slot),
        "the task moves on to a later slot"
    );
}

#[tokio::test]
async fn a_row_disarmed_before_the_pause_existed_opens_paused() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    let live = fixture.service.task(&task.task_id).await.expect("task");

    // A row disarmed by the daemon before the pause existed: the schedule could
    // not name a slot, so `next_run_at` was cleared, but `enabled` stayed on.
    let mut legacy = live.clone();
    legacy.enabled = true;
    legacy.next_run_at = None;
    fixture
        .journal
        .upsert_schedule(&legacy)
        .await
        .expect("write the legacy row");
    let mut refusal = ScheduleRun {
        run_id: 0,
        task_id: task.task_id.clone(),
        scheduled_for: live.next_run_at,
        started_at: fixture.clock.now(),
        thread_id: None,
        outcome: ScheduleRunOutcome::Failed,
        detail: Some(
            "Its schedule has no next run: the task has an invalid time zone. Fix the schedule to run it again."
                .into(),
        ),
    };
    fixture
        .journal
        .append_schedule_run(&mut refusal, HISTORY_LIMIT)
        .await
        .expect("write the refusal");

    // A webhook task has no clock slot by design, and a spent Once task already
    // shows as spent: neither is a disarm.
    let webhook = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("webhook task");
    let once = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Once {
                date: "2030-01-01".into(),
                time: "09:00".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("once task");
    let mut spent = fixture.service.task(&once.task_id).await.expect("once");
    spent.next_run_at = None;
    spent.once_consumed = true;
    spent.once_consumed_slot = spent.schedule.once_slot(&spent.timezone);
    fixture
        .journal
        .upsert_schedule(&spent)
        .await
        .expect("write the spent once row");

    let reopened = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("reopen");
    let opened = reopened.task(&task.task_id).await.expect("task");
    assert!(
        !opened.enabled,
        "a task disarmed on upgrade opens paused, so the toggle offers Resume"
    );
    assert!(opened.next_run_at.is_none());
    assert!(
        !reopened.kept_threads().await.contains(&thread_id),
        "a disarmed task releases its checkout"
    );
    let stored = fixture
        .journal
        .schedule(&task.task_id)
        .await
        .expect("journal row")
        .expect("task row");
    assert!(
        !stored.enabled,
        "the normalized pause is saved, not recomputed on every open"
    );
    assert!(
        reopened
            .task(&webhook.task_id)
            .await
            .expect("webhook")
            .enabled,
        "a webhook task is enabled without a clock slot"
    );
    let reopened_once = reopened.task(&once.task_id).await.expect("once");
    assert!(reopened_once.enabled, "a spent Once task keeps its state");
    assert!(reopened_once.once_consumed);
    assert!(reopened_once.next_run_at.is_none());
}

#[tokio::test]
async fn a_legacy_disarm_with_a_later_manual_run_opens_paused() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    let live = fixture.service.task(&task.task_id).await.expect("task");

    // A row disarmed by the daemon before the pause existed: the schedule could
    // not name a slot, so `next_run_at` was cleared, but `enabled` stayed on.
    let mut legacy = live.clone();
    legacy.enabled = true;
    legacy.next_run_at = None;
    fixture
        .journal
        .upsert_schedule(&legacy)
        .await
        .expect("write the legacy row");
    let mut refusal = ScheduleRun {
        run_id: 0,
        task_id: task.task_id.clone(),
        scheduled_for: live.next_run_at,
        started_at: fixture.clock.now(),
        thread_id: None,
        outcome: ScheduleRunOutcome::Failed,
        detail: Some(
            "Its schedule has no next run: the task has an invalid time zone. Fix the schedule to run it again."
                .into(),
        ),
    };
    fixture
        .journal
        .append_schedule_run(&mut refusal, HISTORY_LIMIT)
        .await
        .expect("write the refusal");
    // Before upgrading, the person pressed Run now. That manual run is the
    // newest history entry, but it never armed a clock slot.
    let mut manual = ScheduleRun {
        run_id: 0,
        task_id: task.task_id.clone(),
        scheduled_for: None,
        started_at: fixture.clock.now(),
        thread_id: None,
        outcome: ScheduleRunOutcome::Started,
        detail: None,
    };
    fixture
        .journal
        .append_schedule_run(&mut manual, HISTORY_LIMIT)
        .await
        .expect("write the manual run");

    let reopened = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("reopen");
    let opened = reopened.task(&task.task_id).await.expect("task");
    assert!(
        !opened.enabled,
        "a later manual run does not hide the disarm, so the task opens paused"
    );
    assert!(opened.next_run_at.is_none());
    assert_eq!(
        opened.last_run.as_ref().map(|run| run.outcome),
        Some(ScheduleRunOutcome::Started),
        "the manual run is still the newest history entry"
    );
    let stored = fixture
        .journal
        .schedule(&task.task_id)
        .await
        .expect("journal row")
        .expect("task row");
    assert!(!stored.enabled, "the normalized pause is saved");
    assert_eq!(stored.name, legacy.name, "only the pause changes");
    assert_eq!(stored.schedule, legacy.schedule, "only the pause changes");
    assert_eq!(stored.timezone, legacy.timezone, "only the pause changes");
}

#[tokio::test]
async fn an_unreadable_slot_without_a_disarm_failure_is_left_as_stored() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let journal = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let fixture = fixture_with_journal(
        FakeHarness::new(),
        clock,
        Some(journal.clone() as Arc<dyn Journal>),
    )
    .await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");

    // A row whose timestamp no longer decodes: it opens with no readable next
    // run, but its last recorded run is not the disarm failure.
    journal
        .set_raw_next_run_at(&task.task_id, Some("not-a-timestamp"))
        .await
        .expect("write the unreadable slot");

    let reopened = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("reopen");
    let opened = reopened.task(&task.task_id).await.expect("task");
    assert!(
        opened.enabled,
        "a row that never failed to disarm keeps its enabled state"
    );
    assert!(
        opened.next_run_at.is_none(),
        "the stored slot cannot be decoded"
    );
    assert_eq!(
        journal
            .raw_next_run_at(&task.task_id)
            .await
            .expect("raw slot")
            .as_deref(),
        Some("not-a-timestamp"),
        "an upgrade never erases a timestamp it could not read"
    );
}

#[tokio::test]
async fn a_legacy_once_marker_is_migrated_and_keeps_the_slot_spent() {
    for legacy_slot in [None, Some("2026-10-25T02:30".to_owned())] {
        let clock = Arc::new(ManualClock::at(
            "2026-10-24T12:00:00Z"
                .parse::<DateTime<Utc>>()
                .expect("clock"),
        ));
        let fixture = fixture(FakeHarness::new(), clock).await;
        let task = fixture
            .service
            .create(draft(
                &fixture.workspace_path,
                ScheduleSpec::Once {
                    date: "2026-10-25".into(),
                    time: "02:30".into(),
                },
                ScheduleDestination::NewThread,
            ))
            .await
            .expect("create");
        let slot = task.next_run_at.expect("the once slot is armed");

        // A row written before the zone joined the slot identity: it is spent,
        // and its marker is either missing (only the old flag) or names just
        // the local date and time. The armed slot is still stored.
        let mut legacy = task.clone();
        legacy.once_consumed = true;
        legacy.once_consumed_slot = legacy_slot.clone();
        legacy.next_run_at = Some(slot);
        fixture
            .journal
            .upsert_schedule(&legacy)
            .await
            .expect("write the legacy row");

        let reopened = ScheduleService::open(
            Arc::clone(&fixture.journal),
            Arc::clone(&fixture.manager),
            HostId::new("host_schedule_test"),
            fixture.clock.clone(),
        )
        .await
        .expect("reopen");
        let migrated = reopened.task(&task.task_id).await.expect("task");
        assert_eq!(
            migrated.once_consumed_slot.as_deref(),
            Some("2026-10-25T02:30@Europe/Berlin"),
            "the marker gains the zone that names its instant"
        );
        assert!(migrated.once_consumed);
        assert!(
            migrated.next_run_at.is_none(),
            "a spent slot is not left armed"
        );

        // The slot never runs, even while the daemon keeps running: cross the
        // original 02:30 slot itself, not just a few minutes after the clock
        // started.
        let cross = slot - fixture.clock.now() + chrono::Duration::minutes(1);
        fixture.clock.advance(cross);
        assert!(
            fixture.clock.now() > slot,
            "the clock is past the slot the legacy row still named"
        );
        reopened.run_due_settled().await;
        assert_eq!(
            reopened.runs(&task.task_id).await.expect("runs").len(),
            0,
            "a spent once slot starts no run"
        );
        assert_eq!(
            fixture
                .manager
                .list_threads(&Default::default())
                .await
                .len(),
            0
        );

        // Renaming the task names the same instant, so it stays spent.
        let mut edit = migrated.draft();
        edit.name = "Renamed once".into();
        let renamed = reopened.update(&task.task_id, edit).await.expect("rename");
        assert!(renamed.once_consumed);
        assert!(renamed.next_run_at.is_none());
        assert_eq!(
            renamed.once_consumed_slot.as_deref(),
            Some("2026-10-25T02:30@Europe/Berlin")
        );
        fixture.clock.advance(chrono::Duration::days(1));
        reopened.run_due_settled().await;
        assert_eq!(
            reopened.runs(&task.task_id).await.expect("runs").len(),
            0,
            "a renamed task keeps its spent slot spent"
        );
    }
}

#[tokio::test]
async fn a_thread_pinned_to_working_but_idle_is_not_busy() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let workspace = tempfile::tempdir().expect("workspace");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    // A thread row with no turn is the one state that reads as `Idle`: a
    // conversation that exists but has never worked.
    let idle_thread = ThreadId::new_uuid_v7();
    journal
        .upsert_thread(&idle_thread_meta(&idle_thread, workspace.path()))
        .await
        .expect("seed an idle thread");
    let fixture = fixture_with_journal(FakeHarness::new(), clock, Some(journal)).await;
    let task = fixture
        .service
        .create(draft(
            workspace.path(),
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture
        .service
        .inner
        .tasks
        .lock()
        .await
        .get_mut(&task.task_id)
        .expect("task")
        .thread_id = Some(idle_thread.clone());
    fixture
        .manager
        .set_thread_tab(&idle_thread, ThreadTab::Working, true)
        .await
        .expect("pin");
    let summary = fixture
        .manager
        .list_threads(&Default::default())
        .await
        .into_iter()
        .find(|thread| thread.thread_id == idle_thread)
        .expect("the pinned thread is listed");
    assert_eq!(summary.agent_state, AgentState::Idle, "the thread is idle");
    // A pin is a section of its own now (ADR-056); the legacy tab of an idle
    // thread is Done.
    assert_eq!(summary.tab, ThreadTab::Done);
    assert_eq!(
        summary.lifecycle.section,
        Some(rein_protocol::ThreadSection::Pinned)
    );
    assert!(summary.pinned, "the thread is pinned");
    assert!(
        !fixture.manager.thread_is_busy(&idle_thread).await,
        "a pinned but idle thread has nothing to overlap"
    );

    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(
        runs[0].outcome,
        ScheduleRunOutcome::Started,
        "a pinned but idle thread does not make the run skip"
    );
    assert_eq!(runs[0].thread_id.as_ref(), Some(&idle_thread));
}

/// A thread row with no turn, which the manager restores as an idle thread.
fn idle_thread_meta(
    thread_id: &ThreadId,
    workspace: &std::path::Path,
) -> crate::journal::ThreadMeta {
    crate::journal::ThreadMeta {
        thread_id: thread_id.clone(),
        parent_thread_id: None,
        subagent_id: None,
        host: HostId::new("host_schedule_test"),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        title: "Idle thread".into(),
        title_source: crate::journal::TitleSource::Prompt,
        workspace_path: workspace.display().to_string(),
        model: "fake-model".into(),
        reported_model: None,
        effort_named: Some(false),
        runtime_mode: RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        advertised_models: Vec::new(),
        model_fast: Default::default(),
        worktree: None,
        created_at: Utc::now(),
        usage: Default::default(),
        context: None,
        resume_id: None,
        agent_fingerprint: None,
        parked: None,
        pending_rewind: None,
        worktree_identity: None,
        checkout: None,
        on_pull_request: false,
        provider_turns: Default::default(),
        queued: Vec::new(),
        claimed: Vec::new(),
        imported: None,
        forked_from: None,
        handoff_pending: false,
        switch_generation: 0,
        chat: false,
        start_id: None,
        previous_harnesses: Vec::new(),
        side_chat_of: None,
        restart: Default::default(),
        group: None,
        goal: None,
        goal_controls: Vec::new(),
        instructions: Default::default(),
        moves: Default::default(),
    }
}

#[tokio::test]
async fn a_recorded_run_survives_a_restart() {
    let dir = tempfile::tempdir().expect("dir");
    let db = dir.path().join("journal.db");
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let first = fixture_with_journal(
        FakeHarness::new(),
        clock.clone(),
        Some(Arc::new(
            SqliteJournal::connect(&db).await.expect("journal"),
        )),
    )
    .await;
    let task = first
        .service
        .create(draft(
            &first.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    clock.advance(chrono::Duration::seconds(61));
    first.service.run_due_settled().await;
    let runs = wait_runs(&first.service, &task.task_id, 1).await;
    let run_id = runs[0].run_id;
    drop(first);

    let second = fixture_with_journal(
        FakeHarness::new(),
        clock,
        Some(Arc::new(
            SqliteJournal::connect(&db).await.expect("journal"),
        )),
    )
    .await;
    let restored = second
        .service
        .task(&task.task_id)
        .await
        .expect("task survived");
    assert_eq!(
        restored.last_run.as_ref().map(|run| run.run_id),
        Some(run_id)
    );
    let runs = second
        .service
        .runs(&task.task_id)
        .await
        .expect("runs survived");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, run_id);
}

#[tokio::test]
async fn a_task_body_and_event_never_carry_the_webhook_path() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let secret = task
        .webhook_path
        .as_deref()
        .expect("path")
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();

    let json = serde_json::to_string(&task).expect("serialise task");
    assert!(!json.contains(&secret), "a task body leaked the path");
    assert!(!json.contains("webhook_path\""));
    assert!(json.contains("\"webhook_path_set\":true"));

    let event = ScheduleEvent::Upserted {
        task: Box::new(task.clone()),
    };
    let json = serde_json::to_string(&event).expect("serialise event");
    assert!(!json.contains(&secret), "a change event leaked the path");

    // The admin request still reveals it.
    assert_eq!(
        fixture
            .service
            .webhook_url(&task.task_id)
            .await
            .expect("url"),
        task.webhook_path
    );
}

#[tokio::test]
async fn a_wrong_webhook_path_is_refused_before_the_body_is_read() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let reads = Arc::new(AtomicUsize::new(0));
    let body = |reads: Arc<AtomicUsize>| {
        axum::body::Body::from_stream(futures::stream::once(async move {
            reads.fetch_add(1, Ordering::SeqCst);
            Err::<axum::body::Bytes, std::io::Error>(std::io::Error::other(
                "the body must not be read",
            ))
        }))
    };

    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/webhooks/not-the-secret")
        .body(body(Arc::clone(&reads)))
        .expect("request");
    let response = crate::server::serve_webhook_request(
        &fixture.service,
        "not-the-secret".to_owned(),
        request,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        0,
        "a wrong path must not cost a body read"
    );

    // The real path reads the body, so the assertion above is not vacuous.
    let secret = task
        .webhook_path
        .as_deref()
        .expect("path")
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("{WEBHOOK_PREFIX}{secret}"))
        .body(body(Arc::clone(&reads)))
        .expect("request");
    let response = crate::server::serve_webhook_request(&fixture.service, secret, request).await;
    assert_eq!(response.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_disabled_future_once_task_saves_without_a_next_run() {
    let clock = Arc::new(ManualClock::at(
        "2026-11-01T00:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let mut draft = draft(
        &fixture.workspace_path,
        ScheduleSpec::Once {
            date: "2026-12-01".into(),
            time: "09:00".into(),
        },
        ScheduleDestination::NewThread,
    );
    draft.enabled = false;
    let task = fixture
        .service
        .create(draft)
        .await
        .expect("save paused once");
    assert!(task.next_run_at.is_none());
    let enabled = fixture
        .service
        .set_enabled(&task.task_id, true)
        .await
        .expect("resume");
    assert!(enabled.next_run_at.is_some());
}

#[tokio::test]
async fn a_harness_change_during_a_run_is_not_undone_by_the_run() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture_with_harnesses(
        vec![
            FakeHarness::new(),
            FakeHarness::new().with_kind(HarnessKind::Codex),
        ],
        clock,
        None,
    )
    .await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    let slot = task.next_run_at.expect("slot");
    // Admit first, then hold the task's write lock so the run's bookkeeping
    // waits while the harness change lands: the window a person can edit in.
    let (snapshot, reservation) = fixture
        .service
        .admit(&task.task_id, Trigger::Scheduled, Some(slot))
        .await
        .expect("admit");
    let write = fixture.service.write_lock(&task.task_id).await;
    let running = {
        let service = fixture.service.clone();
        let prompt = snapshot.prompt.clone();
        tokio::spawn(async move {
            service
                .execute(reservation, snapshot, Trigger::Scheduled, prompt)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture
            .manager
            .list_threads(&Default::default())
            .await
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the run should have started its thread");

    let mut edited = fixture.service.task(&task.task_id).await.expect("task");
    edited.harness = HarnessKind::Codex;
    edited.thread_id = None;
    fixture
        .service
        .inner
        .tasks
        .lock()
        .await
        .insert(edited.task_id.clone(), edited.clone());
    fixture
        .journal
        .upsert_schedule(&edited)
        .await
        .expect("save the edit");
    drop(write);
    let run = running
        .await
        .expect("the run task ends")
        .expect("the run is recorded");
    assert_eq!(run.outcome, ScheduleRunOutcome::Started);
    let first_thread = run.thread_id.clone().expect("first thread");
    assert!(wait_idle(&fixture.manager, &first_thread).await);

    let stored = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        stored.thread_id.is_none(),
        "the run must not reattach the thread it started on the old harness"
    );
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    let second_thread = runs[0].thread_id.clone().expect("second thread");
    assert_ne!(first_thread, second_thread);
    assert!(wait_idle(&fixture.manager, &second_thread).await);
    assert_eq!(
        fixture
            .manager
            .thread_meta(&second_thread)
            .await
            .expect("meta")
            .harness,
        HarnessKind::Codex,
        "the next run uses the harness the task now has"
    );
}

#[tokio::test]
async fn a_paused_once_task_cannot_run_the_same_slot_twice() {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Once {
                date: "2026-10-25".into(),
                time: "02:30".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    // Berlin's fall-back day: 02:30 happens at 00:30 UTC first, then 01:30 UTC.
    let first_slot = "2026-10-25T00:30:00Z"
        .parse::<DateTime<Utc>>()
        .expect("slot");
    assert_eq!(task.next_run_at, Some(first_slot));
    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));

    // Admit the slot, then hold its write lock so the run is still starting
    // when the pause lands: the window the bug lived in.
    assert!(!fixture.service.starting_run());
    let (snapshot, reservation) = fixture
        .service
        .admit(&task.task_id, Trigger::Scheduled, Some(first_slot))
        .await
        .expect("admit");
    assert!(fixture.service.starting_run());
    // The slot is consumed as part of its own identity when it is admitted,
    // before a harness is asked to start and before the pause can land.
    assert_eq!(
        fixture
            .service
            .task(&task.task_id)
            .await
            .expect("task")
            .once_consumed_slot
            .as_deref(),
        Some("2026-10-25T02:30@Europe/Berlin")
    );
    assert_eq!(
        fixture
            .journal
            .schedule(&task.task_id)
            .await
            .expect("journal row")
            .expect("task row")
            .once_consumed_slot
            .as_deref(),
        Some("2026-10-25T02:30@Europe/Berlin"),
        "the spent slot survives a restart from the moment of admission"
    );
    let write = fixture.service.write_lock(&task.task_id).await;
    let running = {
        let service = fixture.service.clone();
        let prompt = snapshot.prompt.clone();
        tokio::spawn(async move {
            service
                .execute(reservation, snapshot, Trigger::Scheduled, prompt)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture
            .manager
            .list_threads(&Default::default())
            .await
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the run should have started its thread");
    let mut paused = fixture.service.task(&task.task_id).await.expect("task");
    paused.enabled = false;
    paused.next_run_at = None;
    paused.updated_at = fixture.clock.now();
    fixture
        .service
        .inner
        .tasks
        .lock()
        .await
        .insert(paused.task_id.clone(), paused.clone());
    fixture
        .journal
        .upsert_schedule(&paused)
        .await
        .expect("save the pause");
    drop(write);
    let run = running
        .await
        .expect("the run task ends")
        .expect("the run is recorded");
    assert_eq!(run.outcome, ScheduleRunOutcome::Started);
    assert_eq!(run.scheduled_for, Some(first_slot));

    let resumed = fixture.service.set_enabled(&task.task_id, true).await;
    assert!(
        resumed.is_err(),
        "a spent once slot cannot be armed again by a pause and resume"
    );

    // The second 02:30 (CET) is 01:30 UTC. One slot, one thread.
    fixture.clock.advance(chrono::Duration::hours(1));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn a_refused_prompt_append_returns_the_first_due_time_even_for_run_now() {
    for manual in [false, true] {
        let f = fixture(
            FakeHarness::new(),
            Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
        )
        .await;
        let task = if manual {
            let id = a_finished_thread(&f).await;
            wakeup_for(&f, &id, 10).await
        } else {
            let task = f
                .service
                .create(draft(
                    &f.workspace_path,
                    once_at_half_past_two(),
                    ScheduleDestination::NewThread,
                ))
                .await
                .unwrap();
            f.clock.advance(chrono::Duration::minutes(12 * 60 + 31));
            task
        };
        let pool = f.journal.sql_pool().unwrap();
        sqlx::query("CREATE TRIGGER refuse_prompt BEFORE UPDATE OF launch_state ON daemon_schedules
            WHEN NEW.launch_state='accepted' BEGIN SELECT RAISE(ABORT, 'prompt append failed'); END")
            .execute(pool).await.unwrap();
        if manual {
            assert!(f.service.run_now(&task.task_id).await.is_err());
        } else {
            f.service.run_due_settled().await;
        }
        sqlx::query("DROP TRIGGER refuse_prompt")
            .execute(pool)
            .await
            .unwrap();
        let saved = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
        assert!(!saved.once_consumed);
        assert_eq!(saved.next_run_at, task.next_run_at);
        assert_eq!(
            f.service.next_due().await,
            Some(
                task.next_run_at
                    .unwrap()
                    .max(f.clock.now() + backoff_for(1))
            )
        );
        f.service.run_due_settled().await;
        let runs = f.service.runs(&task.task_id).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, ScheduleRunOutcome::Failed);
        if !manual {
            let mut edit = saved.draft();
            edit.model = "fixed-model".into();
            let updated = f.service.update(&task.task_id, edit).await.unwrap();
            assert_eq!(updated.next_run_at, task.next_run_at);
            assert_eq!(f.service.next_due().await, task.next_run_at);
        }
        f.clock.advance(chrono::Duration::minutes(11));
        f.service.run_due_settled().await;
        let runs = f.service.runs(&task.task_id).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
        assert_eq!(runs[0].scheduled_for, task.next_run_at);
    }
}

#[tokio::test]
async fn a_paused_wakeup_recovers_its_slot_when_the_failure_is_saved() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let id = a_finished_thread(&f).await;
    let task = wakeup_for(&f, &id, 10).await;
    f.manager.fail_next_append("prompt refused");
    f.service.fail_next_commit();
    assert!(f.service.run_now(&task.task_id).await.is_err());
    f.service.set_enabled(&task.task_id, false).await.unwrap();
    f.clock.advance(backoff_for(1));
    f.service.run_due_settled().await;
    let paused = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
    assert!(!paused.once_consumed);
    assert!(paused.next_run_at.is_none());
    f.clock.advance(chrono::Duration::minutes(20));
    let restarted = reopen_dispatch(&f).await;
    let resumed = restarted.set_enabled(&task.task_id, true).await.unwrap();
    assert_eq!(resumed.next_run_at, task.next_run_at);
}

#[tokio::test]
async fn a_manual_run_binding_the_first_thread_spends_the_returned_once_slot() {
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let f = fixture(
        harness,
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .unwrap();
    f.clock.advance(task.next_run_at.unwrap() - f.clock.now());
    f.manager.fail_next_append("prompt refused");
    f.service.run_due_settled().await;
    let deadline = f.clock.now() + backoff_for(1);
    assert_eq!(f.service.next_due().await, Some(deadline));

    f.clock.advance(chrono::Duration::seconds(5));
    let manual = f.service.run_now(&task.task_id).await.unwrap();
    let thread = manual.thread_id.unwrap();
    let saved = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
    assert_eq!(saved.thread_id.as_ref(), Some(&thread));
    assert!(saved.once_consumed);
    assert_eq!(
        saved.once_consumed_slot,
        task.schedule.once_slot(&task.timezone)
    );
    assert!(saved.next_run_at.is_none());
    assert!(saved.once_retry.is_none());
    assert!(saved.once_retry_at.is_none());
    assert!(!lock(&f.service.inner.admission_retry).contains_key(&task.task_id));

    let restarted = reopen_dispatch(&f).await;
    f.clock.advance(deadline - f.clock.now());
    for service in [&f.service, &restarted] {
        assert!(service.next_due().await.is_none());
        service.run_due_settled().await;
        assert_eq!(f.manager.thread_queue_len(&thread).await, Some(0));
        let runs = service.runs(&task.task_id).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
        assert!(runs[0].scheduled_for.is_none());
        assert_eq!(runs[1].outcome, ScheduleRunOutcome::Failed);
    }
    gate.release();
}

#[tokio::test]
async fn a_returned_slot_is_not_due_while_a_manual_run_is_starting() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .unwrap();
    f.clock.advance(task.next_run_at.unwrap() - f.clock.now());
    f.manager.fail_next_append("prompt refused");
    f.service.run_due_settled().await;
    let gate = f.service.stall_starts(HarnessKind::ClaudeCode);
    let (service, id) = (f.service.clone(), task.task_id.clone());
    let manual = tokio::spawn(async move { service.run_now(&id).await });
    while !lock(&f.service.inner.in_flight).contains(&task.task_id) {
        tokio::task::yield_now().await;
    }
    // Past the retry's deadline the runner would else come back at once, again and again.
    f.clock.advance(backoff_for(2));
    assert_eq!(f.service.next_due().await, None);
    gate.add_permits(1);
    manual.await.unwrap().unwrap();
    f.service.run_due_settled().await;
    assert_eq!(f.service.runs(&task.task_id).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_manual_retry_is_spent_before_history_even_after_an_edit() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(task.next_run_at.unwrap() - f.clock.now());
    f.manager.fail_next_append("clock prompt refused");
    f.service.run_due_settled().await;
    f.service.fail_next_commit();
    assert!(f.service.run_now(&task.task_id).await.is_err());
    for edit in [false, true] {
        if edit {
            let mut draft = task.draft();
            draft.name = "renamed".into();
            f.service.update(&task.task_id, draft).await.unwrap();
        }
        // A downgrade reads only this row, without recovering receipts.
        let row = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
        assert!(row.once_consumed);
        assert_eq!(
            row.once_consumed_slot,
            task.schedule.once_slot(&task.timezone)
        );
        assert!(row.next_run_at.is_none());
        assert!(row.once_retry.is_none());
        assert!(row.once_retry_at.is_none());
    }
    let restarted = reopen_dispatch(&f).await;
    f.clock.advance(backoff_for(1));
    restarted.run_due_settled().await;
    let runs = restarted.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert!(runs[0].scheduled_for.is_none());
    assert_eq!(restarted.task(&task.task_id).await.unwrap().name, "renamed");
}

#[tokio::test]
async fn a_failed_manual_wakeup_keeps_the_original_retry_deadline() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let thread = a_finished_thread(&f).await;
    let task = wakeup_for(&f, &thread, 10).await;
    f.clock.advance(task.next_run_at.unwrap() - f.clock.now());
    f.manager.fail_next_append("clock prompt refused");
    f.service.run_due_settled().await;
    let deadline = f.clock.now() + backoff_for(1);
    f.clock.advance(chrono::Duration::seconds(5));
    f.manager.fail_next_append("manual prompt refused");
    assert!(f.service.run_now(&task.task_id).await.is_err());
    let saved = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
    assert_eq!(saved.next_run_at, task.next_run_at);
    assert_eq!(saved.once_retry, task.next_run_at.map(|due| (due, 1)));
    assert_eq!(saved.once_retry_at, Some(deadline));
    assert_eq!(f.service.next_due().await, Some(deadline));
    f.service.run_due_settled().await;
    assert_eq!(f.service.runs(&task.task_id).await.unwrap().len(), 2);

    f.clock.advance(deadline - f.clock.now());
    f.service.run_due_settled().await;
    let runs = f.service.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(runs[0].scheduled_for, task.next_run_at);
    assert_eq!(runs[1].outcome, ScheduleRunOutcome::Failed);
    assert!(runs[1].scheduled_for.is_none());
}

#[tokio::test]
async fn a_restart_keeps_the_remaining_once_delay_and_the_next_backoff() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let thread = a_finished_thread(&f).await;
    let task = wakeup_for(&f, &thread, 10).await;
    f.clock.advance(chrono::Duration::minutes(11));
    f.manager.fail_next_append("cannot accept this prompt");
    f.service.run_due_settled().await;
    let deadline = f.clock.now() + backoff_for(1);
    f.clock.advance(chrono::Duration::seconds(5));
    let restarted = reopen_dispatch(&f).await;
    assert_eq!(restarted.next_due().await, Some(deadline));
    restarted.run_due_settled().await;
    assert_eq!(restarted.runs(&task.task_id).await.unwrap().len(), 1);
    f.clock.advance(deadline - f.clock.now());
    f.manager
        .fail_next_append("still cannot accept this prompt");
    restarted.run_due_settled().await;
    assert_eq!(restarted.next_due().await, Some(deadline + backoff_for(2)));
    assert_eq!(restarted.runs(&task.task_id).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_repeatedly_failed_once_prompt_pauses_before_the_hourly_retry() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let thread = a_finished_thread(&f).await;
    let task = wakeup_for(&f, &thread, 10).await;
    f.clock.advance(chrono::Duration::minutes(11));
    for attempt in 1..=8 {
        f.manager.fail_next_append("cannot accept this prompt");
        f.service.run_due_settled().await;
        let saved = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
        assert_eq!(saved.enabled, attempt < 8);
        assert!(!saved.once_consumed);
        f.clock.advance(backoff_for(attempt));
    }
    assert!(f.service.next_due().await.is_none());
    assert!(f.service.wakeups_for(&thread).is_empty());
    let restarted = reopen_dispatch(&f).await;
    restarted.run_due_settled().await;
    assert_eq!(restarted.runs(&task.task_id).await.unwrap().len(), 8);
    let resumed = restarted.set_enabled(&task.task_id, true).await.unwrap();
    assert_eq!(resumed.next_run_at, task.next_run_at);
    assert_eq!(resumed.once_retry, task.next_run_at.map(|due| (due, 0)));
}

#[tokio::test]
async fn retrying_history_after_an_edit_refunds_without_delaying_the_new_prompt() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let thread = a_finished_thread(&f).await;
    let task = wakeup_for(&f, &thread, 10).await;
    f.manager.fail_next_append("prompt refused");
    f.service.fail_next_commit();
    assert!(f.service.run_now(&task.task_id).await.is_err());
    let mut edit = task.draft();
    edit.prompt = "corrected before history".into();
    f.service.update(&task.task_id, edit).await.unwrap();
    f.clock.advance(backoff_for(1));
    f.service.flush_pending(f.clock.now()).await;
    let saved = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
    assert_eq!(saved.next_run_at, task.next_run_at);
    assert!(!saved.once_consumed);
    assert!(!lock(&f.service.inner.admission_retry).contains_key(&task.task_id));
    assert!(!lock(&f.service.inner.retries).contains_key(&task.task_id));
}

#[tokio::test]
async fn a_saved_revision_drops_the_old_admission_delay_and_failure_count() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::minutes(1));
    for attempt in 1..=4 {
        f.service.fail_next_upsert();
        f.service.run_due_settled().await;
        assert_eq!(
            f.service.next_due().await,
            Some(f.clock.now() + backoff_for(attempt))
        );
        if attempt < 4 {
            f.clock.advance(backoff_for(attempt));
        }
    }
    let mut edited = task.draft();
    edited.name = "updated".into();
    let updated = f.service.update(&task.task_id, edited).await.unwrap();
    assert_eq!(f.service.next_due().await, updated.next_run_at);
    f.clock.advance(chrono::Duration::minutes(1));
    f.service.fail_next_upsert();
    f.service.run_due_settled().await;
    assert_eq!(
        f.service.next_due().await,
        Some(f.clock.now() + backoff_for(1))
    );
}

#[tokio::test]
async fn a_once_slot_whose_marker_cannot_be_written_runs_only_after_it_is_durable() {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Once {
                date: "2026-10-25".into(),
                time: "02:30".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));

    // The spent marker cannot be written, so the run is refused before a
    // thread starts.
    fixture.service.fail_next_upsert();
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        0,
        "a run is refused until its slot marker is durable"
    );
    assert!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .is_empty()
    );
    let blocked = fixture.service.task(&task.task_id).await.expect("task");
    assert!(
        !blocked.once_consumed,
        "the in-memory marker was rolled back"
    );
    assert!(
        fixture
            .service
            .next_due()
            .await
            .is_some_and(|at| at > fixture.clock.now()),
        "the refused slot is retried on a backoff instead of spinning"
    );

    assert_eq!(
        blocked.next_run_at, task.next_run_at,
        "a backoff cannot rename a slot"
    );

    // A restart forgets the refused admission; the slot is still unspent, so it
    // runs once after the retry deadline. When that run's own write fails, only
    // the write is retried: the slot is already spent, so the retry cannot
    // start a second thread.
    let restarted = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("restart");
    fixture.clock.advance(chrono::Duration::seconds(31));
    restarted.fail_next_commit();
    restarted.run_due_settled().await;
    assert!(
        restarted
            .runs(&task.task_id)
            .await
            .expect("runs")
            .is_empty(),
        "the run waits for its own retry"
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "the started thread is the only one"
    );
    fixture.clock.advance(chrono::Duration::seconds(31));
    restarted.run_due_settled().await;
    let runs = wait_runs(&restarted, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1
    );

    fixture.clock.advance(chrono::Duration::days(90));
    restarted.run_due_settled().await;
    assert_eq!(
        restarted.runs(&task.task_id).await.expect("runs").len(),
        1,
        "the slot runs at most once"
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn a_used_once_slot_rearms_when_its_zone_names_another_instant() {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Once {
                date: "2026-10-25".into(),
                time: "02:30".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));
    fixture.service.run_due_settled().await;
    let first = wait_runs(&fixture.service, &task.task_id, 1).await;
    // The first run's turn must end before the next slot, or that slot is
    // skipped as "still working" (this test is about the slot, not the skip).
    let first_thread = first[0].thread_id.clone().expect("first run's thread");
    assert!(wait_idle(&fixture.manager, &first_thread).await);
    let spent = fixture.service.task(&task.task_id).await.expect("task");
    assert_eq!(
        spent.once_consumed_slot.as_deref(),
        Some("2026-10-25T02:30@Europe/Berlin")
    );

    // Renaming the task names the same instant, so the slot stays spent.
    let mut edit = spent.draft();
    edit.name = "Renamed once".into();
    let renamed = fixture
        .service
        .update(&task.task_id, edit)
        .await
        .expect("rename");
    assert!(renamed.once_consumed);
    assert!(renamed.next_run_at.is_none());

    // The same wall clock in another zone is another instant, so it is a new
    // slot and it runs once.
    let mut moved = renamed.draft();
    moved.timezone = "UTC".into();
    let armed = fixture
        .service
        .update(&task.task_id, moved)
        .await
        .expect("move the zone");
    assert!(!armed.once_consumed);
    assert_eq!(
        armed.next_run_at,
        Some(
            "2026-10-25T02:30:00Z"
                .parse::<DateTime<Utc>>()
                .expect("slot")
        )
    );
    fixture.clock.advance(chrono::Duration::hours(2));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 2).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(runs[1].outcome, ScheduleRunOutcome::Started);
    assert_eq!(
        fixture
            .service
            .task(&task.task_id)
            .await
            .expect("task")
            .once_consumed_slot
            .as_deref(),
        Some("2026-10-25T02:30@UTC")
    );
}

#[tokio::test]
async fn a_late_skip_does_not_erase_the_busy_thread() {
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(harness, clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let path = task.webhook_path.clone().expect("path");
    let secret = path
        .strip_prefix(WEBHOOK_PREFIX)
        .expect("prefix")
        .to_owned();
    let request = || WebhookRequest {
        method: "POST".into(),
        path: path.clone(),
        query: Default::default(),
        headers: Default::default(),
        body: "{}".into(),
        secret: Some(secret.clone()),
    };
    assert_eq!(
        deliver(&fixture.service, &secret, request()).await,
        WebhookOutcome::Accepted
    );
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    let thread_id = runs[0].thread_id.clone().expect("thread");
    assert!(fixture.manager.thread_is_busy(&thread_id).await);

    // A skip recorded after the started run committed, from a task read taken
    // before it: its own history entry carries no thread id.
    let snapshot = fixture.service.task(&task.task_id).await.expect("task");
    let late_skip = ScheduleRun {
        run_id: 0,
        task_id: task.task_id.clone(),
        scheduled_for: None,
        started_at: fixture.clock.now(),
        thread_id: None,
        outcome: ScheduleRunOutcome::Skipped,
        detail: Some("Another delivery for this task was already starting.".into()),
    };
    fixture
        .service
        .record(
            &task.task_id,
            &snapshot,
            late_skip,
            Trigger::Webhook,
            fixture.clock.now(),
            AfterRun::Advance,
            None,
        )
        .await
        .expect("record the late skip");

    assert_eq!(
        deliver(&fixture.service, &secret, request()).await,
        WebhookOutcome::Skipped,
        "the busy thread is still the reference after a late skip"
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1,
        "no second thread starts while the first is working"
    );
    gate.release();
}

#[tokio::test]
async fn run_now_works_on_a_paused_task() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let mut paused = draft(
        &fixture.workspace_path,
        every_minute(),
        ScheduleDestination::NewThread,
    );
    paused.enabled = false;
    let task = fixture.service.create(paused).await.expect("create paused");
    assert!(task.next_run_at.is_none());

    let run = fixture
        .service
        .run_now(&task.task_id)
        .await
        .expect("manual runs are allowed while paused");
    assert_eq!(run.outcome, ScheduleRunOutcome::Started);
    let stored = fixture.service.task(&task.task_id).await.expect("task");
    assert!(!stored.enabled, "the manual run leaves the task paused");
    assert!(stored.next_run_at.is_none());
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );
}

#[tokio::test]
async fn a_daily_task_runs_once_in_the_repeated_fall_back_hour() {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Daily {
                time: "02:30".into(),
            },
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    assert_eq!(
        task.next_run_at,
        Some(
            "2026-10-25T00:30:00Z"
                .parse::<DateTime<Utc>>()
                .expect("slot")
        )
    );
    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));
    fixture.service.run_due_settled().await;
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    let after = fixture.service.task(&task.task_id).await.expect("task");
    assert_eq!(
        after.next_run_at,
        Some(
            "2026-10-26T01:30:00Z"
                .parse::<DateTime<Utc>>()
                .expect("next")
        ),
        "the second 02:30 is not a second run"
    );

    fixture.clock.advance(chrono::Duration::hours(1));
    fixture.service.run_due_settled().await;
    assert_eq!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .expect("runs")
            .len(),
        1
    );
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn deleting_a_task_forgets_its_rate_window_and_lock() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            ScheduleSpec::Webhook,
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    assert!(
        fixture
            .service
            .take_delivery_slot(&task.task_id)
            .await
            .is_some()
    );
    assert_eq!(fixture.service.inner.deliveries.lock().await.len(), 1);

    // The delete takes the task's write lock, which used to stay behind.
    fixture.service.delete(&task.task_id).await.expect("delete");
    assert!(fixture.service.inner.deliveries.lock().await.is_empty());
    assert!(lock(&fixture.service.inner.task_locks).is_empty());
}

#[test]
fn the_runner_never_sleeps_past_a_bounded_slice_while_a_slot_is_armed() {
    // A daily slot 15 hours out: a single 15-hour sleep would still have 15
    // awake hours to run after a suspend, so the slot fires hours late.
    let now = Utc::now();
    let wait = runner_wait(now, Some(now + chrono::Duration::hours(15)));
    assert!(wait <= Duration::from_secs(60), "slept {wait:?}");
    // A slot sooner than the slice is waited for exactly.
    assert_eq!(
        runner_wait(now, Some(now + chrono::Duration::seconds(5))),
        Duration::from_secs(5)
    );
    // A past slot runs at once, and nothing armed keeps the long idle wake.
    assert_eq!(
        runner_wait(now, Some(now - chrono::Duration::seconds(5))),
        Duration::from_millis(1)
    );
    assert_eq!(runner_wait(now, None), IDLE_WAKE);
}

#[tokio::test]
async fn a_slot_that_came_due_during_a_suspend_fires_on_the_next_slice() {
    // The wall clock jumps 10 hours while tokio's monotonic timer barely
    // moves, as across a laptop suspend on Linux or macOS.
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let mut daily = draft(
        &fixture.workspace_path,
        ScheduleSpec::Every {
            count: 10,
            unit: IntervalUnit::Hours,
        },
        ScheduleDestination::NewThread,
    );
    daily.name = "Every ten hours".into();
    let task = fixture.service.create(daily).await.expect("create");
    tokio::time::pause();
    fixture.service.start();
    // Let the runner take its first pass and arm its sleep.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    fixture
        .clock
        .advance(chrono::Duration::hours(10) + chrono::Duration::seconds(1));
    // One slice of awake time later, the slot has fired.
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    let runs = wait_runs(&fixture.service, &task.task_id, 1).await;
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    fixture.service.shutdown().await;
}

#[tokio::test]
async fn a_clock_stepped_back_after_admission_never_rearms_the_slot_that_fired() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    fixture.clock.advance(chrono::Duration::seconds(61));
    let slot = fixture
        .service
        .task(&task.task_id)
        .await
        .and_then(|task| task.next_run_at)
        .expect("armed slot");
    let (admitted, reservation) = fixture
        .service
        .admit(&task.task_id, Trigger::Scheduled, Some(slot))
        .await
        .map_err(|_| "admission refused")
        .expect("admit");
    // The wall clock steps back behind the slot before the run reads it.
    fixture.clock.advance(chrono::Duration::seconds(-30));
    let prompt = admitted.prompt.clone();
    fixture
        .service
        .execute(reservation, admitted, Trigger::Scheduled, prompt)
        .await
        .expect("run");
    let next = fixture
        .service
        .task(&task.task_id)
        .await
        .and_then(|task| task.next_run_at)
        .expect("next slot");
    assert!(
        next > slot,
        "the slot that fired was armed again: {next} <= {slot}"
    );
    // And the runner, on the stepped-back clock, has nothing due.
    fixture.service.run_due_settled().await;
    assert_eq!(fixture.service.runs(&task.task_id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn one_scheduled_run_stuck_starting_never_holds_back_the_others() {
    let free = FakeHarness::new().with_kind(HarnessKind::Codex);
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture_with_harnesses(vec![FakeHarness::new(), free], clock, None).await;
    // Every Claude Code task hangs inside its start, as a stuck checkout hook
    // or a wedged harness would.
    let gate = fixture.service.stall_starts(HarnessKind::ClaudeCode);
    fixture
        .service
        .set_start_place_deadline(Duration::from_millis(50));
    // More stuck tasks than there are places to start in: a start that
    // overstays gives its place up.
    let mut hung = Vec::new();
    for _ in 0..MAX_STARTING_RUNS + 1 {
        hung.push(
            fixture
                .service
                .create(draft(
                    &fixture.workspace_path,
                    every_minute(),
                    ScheduleDestination::NewThread,
                ))
                .await
                .expect("create a stuck task")
                .task_id,
        );
    }
    // Its own folder too, so nothing per folder is shared with the stuck ones.
    let other_workspace = tempfile::tempdir().expect("workspace");
    let mut other = draft(
        other_workspace.path(),
        every_minute(),
        ScheduleDestination::NewThread,
    );
    other.harness = HarnessKind::Codex;
    let other = fixture.service.create(other).await.expect("create").task_id;

    for minute in 1..=3 {
        fixture.clock.advance(chrono::Duration::seconds(61));
        tokio::time::timeout(Duration::from_secs(5), fixture.service.run_due())
            .await
            .expect("the runner waits for a start place at most until a stuck start's deadline");
        let runs = wait_runs(&fixture.service, &other, minute).await;
        assert_eq!(
            runs[0].outcome,
            ScheduleRunOutcome::Started,
            "{:?}",
            runs[0].detail
        );
        // Its thread finishes before its next slot, so that slot is not
        // skipped as overlapping.
        let thread = runs[0].thread_id.clone().expect("thread");
        assert!(wait_idle(&fixture.manager, &thread).await);
        assert!(
            fixture.service.next_due().await > Some(fixture.clock.now()),
            "a slot that is still starting is not due again"
        );
    }
    for task in &hung {
        let runs = fixture.service.runs(task).await.expect("runs");
        assert!(
            runs.is_empty(),
            "the stuck runs are still starting: {runs:?}"
        );
    }

    // Starts go on from here (more permits than any later start needs).
    gate.add_permits(1_000);
    for task in &hung {
        let runs = wait_runs(&fixture.service, task, 1).await;
        assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    }
    // The slots a stuck start missed become at most one late run, as after
    // downtime, never one run per missed slot.
    fixture.service.run_due_settled().await;
    fixture.service.run_due_settled().await;
    for task in &hung {
        let runs = fixture.service.runs(task).await.expect("runs");
        assert!(runs.len() <= 2, "{runs:?}");
    }
}

/// Four clock tasks whose starts hang (holding every start place) and a fifth
/// due task waiting for a place, with the runner waiting on it in the
/// background.
struct PlacesFull {
    fixture: Fixture,
    gate: Arc<Semaphore>,
    stuck: Vec<ScheduleTaskId>,
    fifth: ScheduleTaskId,
    fifth_slot: DateTime<Utc>,
    runner: tokio::task::JoinHandle<()>,
    _fifth_workspace: tempfile::TempDir,
}

async fn every_place_taken_and_a_fifth_waiting(fifth: ScheduleSpec) -> PlacesFull {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let free = FakeHarness::new().with_kind(HarnessKind::Codex);
    let fixture = fixture_with_harnesses(vec![FakeHarness::new(), free], clock, None).await;
    let gate = fixture.service.stall_starts(HarnessKind::ClaudeCode);
    let mut stuck = Vec::new();
    for _ in 0..MAX_STARTING_RUNS {
        stuck.push(
            fixture
                .service
                .create(draft(
                    &fixture.workspace_path,
                    every_minute(),
                    ScheduleDestination::NewThread,
                ))
                .await
                .expect("create a stuck task")
                .task_id,
        );
    }
    let fifth_workspace = tempfile::tempdir().expect("workspace");
    let mut fifth_draft = draft(
        fifth_workspace.path(),
        fifth,
        ScheduleDestination::NewThread,
    );
    fifth_draft.harness = HarnessKind::Codex;
    let fifth = fixture.service.create(fifth_draft).await.expect("create");
    let fifth_slot = fifth.next_run_at.expect("the fifth task is armed");
    // Every slot is due.
    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));
    // The stuck runs go first, so they hold every place when the fifth's
    // turn comes.
    let service = fixture.service.clone();
    let stuck_first = stuck.clone();
    let runner = tokio::spawn(async move {
        // Admit the stuck tasks by their own slots, then the rest.
        for task_id in &stuck_first {
            let slot = service
                .task(task_id)
                .await
                .and_then(|task| task.next_run_at)
                .expect("slot");
            let place = Arc::clone(&service.inner.start_places)
                .acquire_owned()
                .await
                .expect("place");
            let (task, reservation) = service
                .admit(task_id, Trigger::Scheduled, Some(slot))
                .await
                .map_err(|_| "admission refused")
                .expect("admit");
            lock(&service.inner.starting).insert(task_id.clone(), slot);
            let runner = service.clone();
            lock(&service.inner.runs).spawn(async move {
                runner.run_admitted(reservation, task, slot, place).await;
            });
        }
        service.run_due().await;
    });
    let fifth = fifth.task_id;
    // The fifth is still waiting for a place: nothing of it is spent.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!runner.is_finished(), "the runner waits for a start place");
    let waiting = fixture.service.task(&fifth).await.expect("task");
    assert!(
        !waiting.once_consumed,
        "a run waiting for a place spends nothing"
    );
    assert_eq!(waiting.next_run_at, Some(fifth_slot));
    PlacesFull {
        fixture,
        gate,
        stuck,
        fifth,
        fifth_slot,
        runner,
        _fifth_workspace: fifth_workspace,
    }
}

fn once_at_half_past_two() -> ScheduleSpec {
    ScheduleSpec::Once {
        date: "2026-10-25".into(),
        time: "02:30".into(),
    }
}

#[tokio::test]
async fn shutdown_with_a_fifth_run_waiting_for_a_place_keeps_its_once_slot() {
    let full = every_place_taken_and_a_fifth_waiting(once_at_half_past_two()).await;
    let fixture = &full.fixture;
    fixture
        .service
        .set_shutdown_grace(Duration::from_millis(50));
    tokio::time::timeout(Duration::from_secs(5), fixture.service.shutdown())
        .await
        .expect("shutdown is bounded even with starts stuck");
    tokio::time::timeout(Duration::from_secs(5), full.runner)
        .await
        .expect("the waiting runner stops at shutdown")
        .expect("runner");

    let kept = fixture.service.task(&full.fifth).await.expect("task");
    assert!(!kept.once_consumed, "{kept:?}");
    assert!(kept.once_consumed_slot.is_none());
    assert_eq!(kept.next_run_at, Some(full.fifth_slot));
    assert!(fixture.service.runs(&full.fifth).await.unwrap().is_empty());

    // After a restart the slot is still armed, and runs once.
    let restarted = ScheduleService::open(
        Arc::clone(&fixture.journal),
        Arc::clone(&fixture.manager),
        HostId::new("host_schedule_test"),
        fixture.clock.clone(),
    )
    .await
    .expect("restart");
    let reopened = restarted.task(&full.fifth).await.expect("task");
    assert!(!reopened.once_consumed);
    assert_eq!(reopened.next_run_at, Some(full.fifth_slot));
    full.gate.add_permits(1_000);
    restarted.run_due_settled().await;
    let runs = wait_runs(&restarted, &full.fifth, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert!(restarted.task(&full.fifth).await.unwrap().once_consumed);
}

#[tokio::test]
async fn a_task_deleted_while_waiting_for_a_place_starts_no_thread() {
    let full = every_place_taken_and_a_fifth_waiting(every_minute()).await;
    let fixture = &full.fixture;
    fixture.service.delete(&full.fifth).await.expect("delete");
    // The stuck starts finish and hand their places on.
    full.gate.add_permits(1_000);
    tokio::time::timeout(Duration::from_secs(5), full.runner)
        .await
        .expect("the runner goes on once a place frees")
        .expect("runner");
    for task in &full.stuck {
        let runs = wait_runs(&fixture.service, task, 1).await;
        assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    }
    let mut runs = std::mem::take(&mut *lock(&fixture.service.inner.runs));
    while runs.join_next().await.is_some() {}
    assert_eq!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .len(),
        MAX_STARTING_RUNS,
        "only the stuck tasks started threads; the deleted one started none"
    );
}

#[tokio::test]
async fn an_admitted_run_paused_before_it_starts_gives_its_once_slot_back() {
    let clock = Arc::new(ManualClock::at(
        "2026-10-24T12:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("clock"),
    ));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let slot = task.next_run_at.expect("slot");
    fixture
        .clock
        .advance(chrono::Duration::minutes(12 * 60 + 31));
    let place = Arc::clone(&fixture.service.inner.start_places)
        .acquire_owned()
        .await
        .expect("place");
    let (admitted, reservation) = fixture
        .service
        .admit(&task.task_id, Trigger::Scheduled, Some(slot))
        .await
        .map_err(|_| "admission refused")
        .expect("admit");
    assert!(
        fixture
            .service
            .task(&task.task_id)
            .await
            .unwrap()
            .once_consumed,
        "admission spends the once slot"
    );
    // The person pauses the task before its run gets to start.
    fixture
        .service
        .set_enabled(&task.task_id, false)
        .await
        .expect("pause");
    fixture
        .service
        .run_admitted(reservation, admitted, slot, place)
        .await;

    assert!(
        fixture
            .manager
            .list_threads(&Default::default())
            .await
            .is_empty(),
        "a paused task starts nothing"
    );
    assert!(
        fixture
            .service
            .runs(&task.task_id)
            .await
            .unwrap()
            .is_empty()
    );
    let given_back = fixture.service.task(&task.task_id).await.unwrap();
    assert!(!given_back.once_consumed);
    assert!(given_back.once_consumed_slot.is_none());
    let stored = fixture
        .journal
        .list_schedules()
        .await
        .expect("list")
        .into_iter()
        .find(|stored| stored.task_id == task.task_id)
        .expect("stored task");
    assert!(!stored.once_consumed, "the give-back is durable");
    assert_eq!(stored.once_retry, Some((slot, 0)));
    let restarted = reopen_dispatch(&fixture).await;
    let resumed = restarted.set_enabled(&task.task_id, true).await.unwrap();
    assert_eq!(resumed.next_run_at, Some(slot));
    assert!(
        lock(&fixture.service.inner.in_flight).is_empty(),
        "the reservation is released"
    );
}

#[tokio::test]
async fn shutdown_lets_a_run_that_is_starting_record_itself() {
    let clock = Arc::new(ManualClock::at(Utc::now()));
    let fixture = fixture(FakeHarness::new(), clock).await;
    let gate = fixture.service.stall_starts(HarnessKind::ClaudeCode);
    fixture.service.set_shutdown_grace(Duration::from_secs(5));
    let task = fixture
        .service
        .create(draft(
            &fixture.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .expect("create");
    let slot = task.next_run_at.expect("slot");
    fixture.clock.advance(chrono::Duration::seconds(61));
    fixture.service.run_due().await;
    assert_eq!(
        lock(&fixture.service.inner.starting).get(&task.task_id),
        Some(&slot),
        "the run is starting"
    );
    // Let the run get into its start before the stop.
    tokio::time::sleep(Duration::from_millis(20)).await;
    // The daemon stops while the start is still going; the start finishes
    // within the grace.
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.add_permits(1_000);
    });
    fixture.service.shutdown().await;
    release.await.expect("release");

    let runs = fixture.service.runs(&task.task_id).await.expect("runs");
    assert_eq!(runs.len(), 1, "the started run is recorded: {runs:?}");
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(runs[0].scheduled_for, Some(slot));
    let stored = fixture
        .journal
        .list_schedules()
        .await
        .expect("list")
        .into_iter()
        .find(|stored| stored.task_id == task.task_id)
        .expect("stored task");
    assert!(
        stored.next_run_at > Some(slot),
        "a restart does not start the same slot again"
    );
}

async fn reopen_dispatch(f: &Fixture) -> ScheduleService {
    ScheduleService::open(
        f.journal.clone(),
        f.manager.clone(),
        HostId::new("host_schedule_test"),
        f.clock.clone(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_pause_interrupted_before_refund_preserves_the_overdue_once_slot() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::minutes(12 * 60 + 31));
    let (_, reservation) = f
        .service
        .admit(&task.task_id, Trigger::Scheduled, task.next_run_at)
        .await
        .unwrap();
    f.service.set_enabled(&task.task_id, false).await.unwrap();
    drop(reservation);
    let restarted = reopen_dispatch(&f).await;
    let resumed = restarted.set_enabled(&task.task_id, true).await.unwrap();
    assert_eq!(resumed.next_run_at, task.next_run_at);
    assert_eq!(resumed.once_retry, task.next_run_at.map(|due| (due, 0)));
}

#[tokio::test]
async fn an_unaccepted_once_slot_returns_with_the_same_dispatch_key() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::minutes(12 * 60 + 31));
    let (_, reservation) = f
        .service
        .admit(&task.task_id, Trigger::Scheduled, task.next_run_at)
        .await
        .unwrap();
    let key = reservation.launch.clone();
    drop(reservation);
    let restarted = reopen_dispatch(&f).await;
    let (admitted, reservation) = restarted
        .admit(&task.task_id, Trigger::Scheduled, task.next_run_at)
        .await
        .unwrap();
    assert_eq!(reservation.launch, key);
    restarted
        .execute(
            reservation,
            admitted,
            Trigger::Scheduled,
            task.prompt.clone(),
        )
        .await
        .unwrap();
    let again = reopen_dispatch(&f).await;
    again.run_due_settled().await;
    assert_eq!(again.runs(&task.task_id).await.unwrap().len(), 1);
    assert_eq!(f.manager.list_threads(&Default::default()).await.len(), 1);
}

#[tokio::test]
async fn a_first_recurring_receipt_binds_its_thread_after_a_crash_before_history() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::seconds(61));
    f.service.fail_next_commit();
    f.service.run_due_settled().await;
    assert!(f.service.runs(&task.task_id).await.unwrap().is_empty());
    // The previous daemon sees only the task row, before recovery.
    let legacy = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
    assert!(legacy.next_run_at.unwrap() > f.clock.now());
    assert!(legacy.thread_id.is_some());
    let restarted = reopen_dispatch(&f).await;
    let live = restarted.task(&task.task_id).await.unwrap();
    let id = live.thread_id.unwrap();
    assert!(live.next_run_at.unwrap() > f.clock.now());
    restarted.run_due_settled().await;
    assert_eq!(f.manager.list_threads(&Default::default()).await.len(), 1);
    let runs = restarted.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].thread_id.as_ref(), Some(&id));
    assert!(wait_idle(&f.manager, &id).await);
    // The next acceptance goes into an existing idle conversation.
    f.clock.advance(chrono::Duration::seconds(61));
    restarted.fail_next_commit();
    restarted.run_due_settled().await;
    let again = reopen_dispatch(&f).await;
    assert_eq!(again.runs(&task.task_id).await.unwrap().len(), 2);
    assert_eq!(again.task(&task.task_id).await.unwrap().thread_id, Some(id));
}

#[tokio::test]
async fn a_queued_manual_dispatch_is_recorded_but_never_enqueued_twice_on_reopen() {
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let f = fixture(harness, Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .unwrap();
    let id = f
        .service
        .run_now(&task.task_id)
        .await
        .unwrap()
        .thread_id
        .unwrap();
    f.service.fail_next_commit();
    assert!(f.service.run_now(&task.task_id).await.is_err());
    let restarted = reopen_dispatch(&f).await;
    assert_eq!(f.manager.thread_queue_len(&id).await, Some(1));
    let runs = restarted.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].detail.as_deref(), Some(RUN_WAITS));
    assert_eq!(
        restarted.task(&task.task_id).await.unwrap().next_run_at,
        task.next_run_at
    );
    gate.release();
}

#[tokio::test]
async fn an_unwound_launch_is_reconciled_in_place_on_either_side_of_acceptance() {
    for accepted in [false, true] {
        let f = fixture(
            FakeHarness::new(),
            Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
        )
        .await;
        let task = f
            .service
            .create(draft(
                &f.workspace_path,
                once_at_half_past_two(),
                ScheduleDestination::NewThread,
            ))
            .await
            .unwrap();
        f.clock.advance(chrono::Duration::minutes(12 * 60 + 31));
        let (admitted, reservation) = f
            .service
            .admit(&task.task_id, Trigger::Scheduled, task.next_run_at)
            .await
            .unwrap();
        if accepted {
            f.service
                .start_thread(&admitted, admitted.prompt.clone(), &reservation.launch)
                .await
                .unwrap();
        }
        let failure = tokio::spawn(async move {
            let _reservation = reservation;
            panic!("interrupted launch");
        })
        .await
        .unwrap_err();
        assert!(failure.is_panic());
        assert!(!f.service.starting_run());
        assert!(f.service.next_due().await.is_none());
        f.clock.advance(backoff_for(1));
        f.service.run_due_settled().await;
        f.service.run_due_settled().await;
        let history = f.service.runs(&task.task_id).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].outcome, ScheduleRunOutcome::Started);
        assert_eq!(history[0].scheduled_for, task.next_run_at);
        assert_eq!(f.manager.list_threads(&Default::default()).await.len(), 1);
    }
}

#[tokio::test]
async fn an_accepted_launch_with_a_damaged_receipt_cannot_be_repeated() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::seconds(61));
    f.service.fail_next_commit();
    f.service.run_due_settled().await;
    let pool = f.journal.sql_pool().unwrap();
    let receipt: String =
        sqlx::query_scalar("SELECT launch_receipt FROM daemon_schedules WHERE task_id=?")
            .bind(task.task_id.as_str())
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        sqlx::query(
            "UPDATE daemon_schedules SET launch_receipt=NULL WHERE launch_state='accepted'"
        )
        .execute(pool)
        .await
        .unwrap()
        .rows_affected(),
        1
    );
    let restarted = reopen_dispatch(&f).await;
    assert!(restarted.next_due().await.is_none());
    assert!(restarted.run_now(&task.task_id).await.is_err());
    restarted.run_due_settled().await;
    assert_eq!(f.manager.list_threads(&Default::default()).await.len(), 1);
    let shown = restarted.list().await.remove(0).last_run.unwrap();
    assert!(shown.detail.unwrap().contains("receipt"));
    assert!(restarted.runs(&task.task_id).await.unwrap().is_empty());
    sqlx::query("UPDATE daemon_schedules SET launch_receipt=? WHERE task_id=?")
        .bind(receipt)
        .bind(task.task_id.as_str())
        .execute(pool)
        .await
        .unwrap();
    f.clock.advance(backoff_for(1));
    restarted.run_due_settled().await;
    let history = restarted.runs(&task.task_id).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(f.manager.list_threads(&Default::default()).await.len(), 1);
    assert!(restarted.next_due().await.is_some());
}

#[tokio::test]
async fn skips_cannot_evict_the_overlap_guard() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    let mut run = f.service.run_now(&task.task_id).await.unwrap();
    let id = run.thread_id.take().unwrap();
    run.outcome = ScheduleRunOutcome::Skipped;
    for _ in 0..=HISTORY_LIMIT {
        f.journal
            .append_schedule_run(&mut run, HISTORY_LIMIT)
            .await
            .unwrap();
    }
    let restarted = reopen_dispatch(&f).await;
    assert_eq!(restarted.busy_thread(&task).await, Some(id));
}

#[tokio::test]
async fn editing_a_recovered_manual_wakeup_retires_its_launch_and_returns_the_slot() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let thread = a_finished_thread(&f).await;
    let wake = wakeup_for(&f, &thread, 10).await;
    let (_, reservation) = f
        .service
        .admit(&wake.task_id, Trigger::Manual, None)
        .await
        .unwrap();
    drop(reservation);
    let restarted = reopen_dispatch(&f).await;
    let mut edit = wake.draft();
    edit.prompt = "corrected wake-up".into();
    restarted.update(&wake.task_id, edit).await.unwrap();
    restarted.run_due_settled().await;
    let saved = f.journal.schedule(&wake.task_id).await.unwrap().unwrap();
    assert!(!saved.once_consumed);
    assert_eq!(saved.next_run_at, wake.next_run_at);
    assert_eq!(restarted.next_due().await, wake.next_run_at);
    assert!(restarted.runs(&wake.task_id).await.unwrap().is_empty());
    let launch: Option<String> =
        sqlx::query_scalar("SELECT launch FROM daemon_schedules WHERE task_id=?")
            .bind(wake.task_id.as_str())
            .fetch_one(f.journal.sql_pool().unwrap())
            .await
            .unwrap();
    assert!(launch.is_none());
}

#[tokio::test]
async fn a_failed_cancellation_keeps_the_recovered_wakeup_on_hold() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let thread = a_finished_thread(&f).await;
    let wake = wakeup_for(&f, &thread, 10).await;
    let (_, reservation) = f
        .service
        .admit(&wake.task_id, Trigger::Manual, None)
        .await
        .unwrap();
    drop(reservation);
    let restarted = reopen_dispatch(&f).await;
    let mut edit = wake.draft();
    edit.prompt = "new wake-up".into();
    restarted.update(&wake.task_id, edit).await.unwrap();
    let pool = f.journal.sql_pool().unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_cancel BEFORE UPDATE OF launch ON daemon_schedules
         WHEN NEW.launch IS NULL BEGIN SELECT RAISE(ABORT, 'cannot retire'); END",
    )
    .execute(pool)
    .await
    .unwrap();
    restarted.run_due_settled().await;
    assert!(lock(&restarted.inner.held_launches).contains_key(&wake.task_id));
    assert!(restarted.run_now(&wake.task_id).await.is_err());
    sqlx::query("DROP TRIGGER refuse_cancel")
        .execute(pool)
        .await
        .unwrap();
    f.clock.advance(backoff_for(1));
    restarted.run_due_settled().await;
    assert_eq!(restarted.next_due().await, wake.next_run_at);
    assert!(restarted.runs(&wake.task_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_unaccepted_manual_request_survives_without_spending_the_clock_slot() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    let task = f.service.set_enabled(&task.task_id, false).await.unwrap();
    let (_, reservation) = f
        .service
        .admit(&task.task_id, Trigger::Manual, None)
        .await
        .unwrap();
    drop(reservation);
    let restarted = reopen_dispatch(&f).await;
    restarted.run_due_settled().await;
    let runs = restarted.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].scheduled_for, None);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
    assert_eq!(
        restarted.task(&task.task_id).await.unwrap().next_run_at,
        task.next_run_at
    );
}

#[tokio::test]
async fn a_wakeup_for_a_different_provider_is_paused_after_one_failure() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let id = a_finished_thread(&f).await;
    let original = wakeup_for(&f, &id, 10).await;
    let mut draft = original.draft();
    f.service.delete(&original.task_id).await.unwrap();
    draft.harness = HarnessKind::Codex;
    let wake = f
        .service
        .create_for_thread(draft, id.clone())
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::minutes(11));
    f.service.run_due_settled().await;
    let paused = f.journal.schedule(&wake.task_id).await.unwrap().unwrap();
    assert!(!paused.enabled && !paused.once_consumed);
    assert!(f.service.wakeups_for(&id).is_empty());
    f.clock.advance(chrono::Duration::hours(2));
    f.service.run_due_settled().await;
    assert_eq!(f.service.runs(&wake.task_id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_existing_thread_cannot_take_a_task_for_another_provider() {
    for destination in [
        ScheduleDestination::ContinueThread,
        ScheduleDestination::FreshSession,
    ] {
        let (harness, prompts) = FakeHarness::new().with_sent_prompts();
        let f = fixture(harness, Arc::new(ManualClock::at(Utc::now()))).await;
        let id = a_finished_thread(&f).await;
        let mut task = draft(&f.workspace_path, every_minute(), destination);
        task.harness = HarnessKind::Codex;
        let task = f.service.create_for_thread(task, id.clone()).await.unwrap();
        let error = f.service.run_now(&task.task_id).await.unwrap_err();
        assert!(error.to_string().contains("harness or agent"), "{error}");
        let paused = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
        assert!(!paused.enabled);
        assert!(paused.next_run_at.is_none());
        assert_eq!(prompts.get().len(), 1);
        assert_eq!(f.manager.thread_queue_len(&id).await, Some(0));
    }
}

#[tokio::test]
async fn a_cancelled_launch_cannot_change_an_idle_threads_session_or_settings() {
    for destination in [
        ScheduleDestination::ContinueThread,
        ScheduleDestination::FreshSession,
    ] {
        let (harness, settings) = FakeHarness::new()
            .with_resumable_sessions()
            .with_session_settings();
        let f = fixture(harness, Arc::new(ManualClock::at(Utc::now()))).await;
        let id = a_finished_thread(&f).await;
        let before = f.manager.thread_meta(&id).await.unwrap();
        let original = settings.get();
        let mut draft = draft(&f.workspace_path, every_minute(), destination);
        draft.model = "cancelled-model".into();
        draft.reasoning_effort = Some("high".into());
        draft.runtime_mode = RuntimeMode::FullAccess;
        let task = f
            .service
            .create_for_thread(draft, id.clone())
            .await
            .unwrap();
        let (old, reservation) = f
            .service
            .admit(&task.task_id, Trigger::Manual, None)
            .await
            .unwrap();
        f.service.set_enabled(&task.task_id, false).await.unwrap();
        assert!(
            f.service
                .start_thread(&old, old.prompt.clone(), &reservation.launch)
                .await
                .is_err()
        );

        let live = f.manager.thread_meta(&id).await.unwrap();
        let saved = f
            .journal
            .list_threads()
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.thread_id == id)
            .unwrap();
        for row in [live, saved] {
            assert_eq!(row.model, before.model);
            assert_eq!(row.reasoning_effort, before.reasoning_effort);
            assert_eq!(row.runtime_mode, before.runtime_mode);
            assert_eq!(row.fast, before.fast);
            assert_eq!(row.resume_id, before.resume_id);
        }
        f.manager
            .send_message(&id, "mine".into(), Vec::new())
            .await
            .unwrap();
        assert!(wait_idle(&f.manager, &id).await);
        assert_eq!(settings.get(), original, "the next send kept the session");
    }
}

#[tokio::test]
async fn a_pause_after_admission_rejects_the_old_append_inside_the_transaction() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::seconds(61));
    let (old, reservation) = f
        .service
        .admit(&task.task_id, Trigger::Scheduled, task.next_run_at)
        .await
        .unwrap();
    f.service.set_enabled(&task.task_id, false).await.unwrap();
    assert!(
        f.service
            .start_thread(&old, old.prompt.clone(), &reservation.launch)
            .await
            .is_err()
    );
    let restarted = reopen_dispatch(&f).await;
    restarted.run_due_settled().await;
    assert!(f.manager.list_threads(&Default::default()).await.is_empty());
    assert!(!restarted.task(&task.task_id).await.unwrap().enabled);
}

#[tokio::test]
async fn an_edit_compares_what_was_seen_even_if_the_clock_stepped_back() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::seconds(-60));
    let paused = f.service.set_enabled(&task.task_id, false).await.unwrap();
    assert!(paused.updated_at > task.updated_at);
    assert!(matches!(
        f.service
            .update_seen(&task.task_id, task.draft(), Some(task.updated_at))
            .await,
        Err(ScheduleServiceError::Conflict(_))
    ));
    assert!(!f.service.task(&task.task_id).await.unwrap().enabled);
    let edited = f
        .service
        .update_seen(&task.task_id, paused.draft(), Some(paused.updated_at))
        .await
        .unwrap();
    assert!(edited.updated_at > paused.updated_at);
}

#[tokio::test]
async fn a_task_cannot_silently_trim_its_workspace_to_another_folder() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let mut draft = draft(
        &f.workspace_path,
        every_minute(),
        ScheduleDestination::NewThread,
    );
    draft.workspace_path.push(' ');
    assert!(matches!(
        f.service.create(draft).await,
        Err(ScheduleServiceError::Invalid(_))
    ));
    assert!(f.service.list().await.is_empty());
}

#[tokio::test]
async fn a_skip_cannot_attach_another_workspace_to_a_continuing_task() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::ContinueThread,
        ))
        .await
        .unwrap();
    let old = rein_protocol::ThreadId::new("thread_old_checkout");
    let run = f
        .service
        .record_skip(
            &task.task_id,
            task.next_run_at,
            Blocked {
                thread_id: Some(old.clone()),
                reason: ALREADY_STARTING,
            },
            Trigger::Scheduled,
        )
        .await
        .unwrap();
    assert_eq!(run.thread_id, Some(old));
    assert!(
        f.service
            .task(&task.task_id)
            .await
            .unwrap()
            .thread_id
            .is_none()
    );
}

#[tokio::test]
async fn a_started_run_on_the_older_daemon_supersedes_the_stored_thread() {
    let f = fixture(FakeHarness::new(), Arc::new(ManualClock::at(Utc::now()))).await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            every_minute(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.service.run_now(&task.task_id).await.unwrap();
    // Simulate the old writer, which only changes history.
    sqlx::query("UPDATE daemon_schedule_runs SET thread_id='thread_missing_after_downgrade' WHERE outcome='started'")
        .execute(f.journal.sql_pool().unwrap()).await.unwrap();
    let restarted = reopen_dispatch(&f).await;
    assert!(restarted.next_due().await.is_none());
    assert!(restarted.run_now(&task.task_id).await.is_err());
}

#[tokio::test]
async fn a_rename_that_cancels_the_append_gives_back_the_once_slot() {
    let f = fixture(
        FakeHarness::new(),
        Arc::new(ManualClock::at("2026-10-24T12:00:00Z".parse().unwrap())),
    )
    .await;
    let task = f
        .service
        .create(draft(
            &f.workspace_path,
            once_at_half_past_two(),
            ScheduleDestination::NewThread,
        ))
        .await
        .unwrap();
    f.clock.advance(chrono::Duration::minutes(12 * 60 + 31));
    let (old, reservation) = f
        .service
        .admit(&task.task_id, Trigger::Scheduled, task.next_run_at)
        .await
        .unwrap();
    let mut renamed = task.draft();
    renamed.name = "Renamed".into();
    f.service.update(&task.task_id, renamed).await.unwrap();
    let prompt = old.prompt.clone();
    assert!(
        f.service
            .execute(reservation, old, Trigger::Scheduled, prompt)
            .await
            .is_err()
    );
    let saved = f.journal.schedule(&task.task_id).await.unwrap().unwrap();
    assert!(!saved.once_consumed);
    assert_eq!(saved.next_run_at, task.next_run_at);
    assert!(!f.service.starting_run());
    f.service.run_due_settled().await;
    let runs = f.service.runs(&task.task_id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Started);
}
