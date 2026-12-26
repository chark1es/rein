//! Agent steps that ask for a result, go on in a thread that exists, wait for
//! what their thread waits for, or run on another computer.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_harness::FakeHarness;
use rein_protocol::{
    HarnessKind, HostId, RuntimeMode, SubagentId, SubagentState, ThreadId, WorkflowRunId,
    WorkflowRunStatus, WorkflowSettings, WorkflowStepStatus,
};

use super::super::remote::{Computers, LinkError, RemoteRun, RemoteStart};
use super::super::work::AgentWork;
use super::super::{ManagerAgentHost, WorkflowService};
use super::{Harness, Managed, project, status, wait_for};
use crate::threads::workflow_turns::WakeKind;
use crate::threads::{SystemClock, ThreadManager};

const RESULT: &str = r#"
[steps.result]
type = "object"
required = ["verdict"]
[steps.result.properties.verdict]
enum = ["ship", "hold"]
"#;

/// One step with a result, then a stop that repeats what it said.
fn verdict(project: &str, extra: &str) -> String {
    format!(
        "version = 1\n[[steps]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nproject = \"{project}\"\nprompt = \"Judge it.\"\n{extra}\n{RESULT}\n[[steps]]\nkind = \"stop\"\nreason = \"{{{{steps.a.payload.verdict}}}}\"\n"
    )
}

fn answers(h: &Harness, replies: &[&str]) {
    let mut queued = h.agents.replies.lock().unwrap();
    queued.extend(replies.iter().map(|reply| (*reply).to_owned()));
}

#[tokio::test]
async fn an_answer_that_does_not_fit_is_corrected_and_later_steps_read_the_result() {
    let h = Harness::new().await;
    h.write("w", &verdict(&project(&h), "")).await;
    answers(
        &h,
        &[
            "I would ship it.",
            "```json\n{\"verdict\": \"maybe\"}\n```",
            "Right:\n```json\n{\"verdict\": \"ship\"}\n```",
        ],
    );
    let run = h.start("w", &[]).await;
    let detail = h
        .until(&run, "the stop", status(WorkflowRunStatus::Stopped))
        .await;
    assert_eq!(
        detail.steps[0].output.as_deref(),
        Some(r#"{"verdict":"ship"}"#)
    );
    assert_eq!(detail.summary.detail.as_deref(), Some("ship"));
    let prompts = h.agents.prompts.lock().unwrap();
    assert!(prompts[0].1.starts_with("Judge it."));
    assert!(prompts[0].1.contains("JSON Schema"));
    assert_eq!(prompts.len(), 1, "corrections stay in the step's thread");
    let messages = h.agents.messages.lock().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].1.contains("no JSON object"));
    assert!(messages[1].1.contains("`verdict` must be one of"));
}

#[tokio::test]
async fn corrections_run_out_and_the_last_answer_stays_readable() {
    let h = Harness::new().await;
    h.write("w", &verdict(&project(&h), "corrections = 1"))
        .await;
    answers(&h, &["one", "two", "three"]);
    let run = h.start("w", &[]).await;
    let detail = h
        .until(&run, "the failure", status(WorkflowRunStatus::Failed))
        .await;
    assert_eq!(detail.steps[0].output.as_deref(), Some("two"));
    let error = detail.steps[0].error.as_deref().unwrap_or_default();
    assert!(error.contains("does not fit `result`"), "{error}");
    assert_eq!(h.agents.messages.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_correction_saved_before_a_restart_is_asked_for_once() {
    let h = Harness::new().await;
    h.write("w", &verdict(&project(&h), "")).await;
    h.agents.hold.store(true, Ordering::Relaxed);
    answers(&h, &["not yet", r#"{"verdict":"hold"}"#]);
    let run = h.start("w", &[]).await;
    h.until(&run, "the thread", |detail| {
        detail.steps[0].thread_id.is_some()
    })
    .await;
    // The first answer is refused; the turn that corrects it is held.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while h.agents.messages.lock().unwrap().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "no correction");
        h.agents.release.notify_waiters();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = h
        .service
        .store_for_tests()
        .step(&run, 0)
        .await
        .unwrap()
        .expect("a checkpoint");
    assert_eq!(AgentWork::of(&saved).expect("work").round, 1);

    h.agents.hold.store(false, Ordering::Relaxed);
    let restarted = h.service.restarted_for_tests(h.dir.path()).await;
    restarted.start();
    let detail = wait_for(
        &restarted,
        &run,
        "the stop",
        status(WorkflowRunStatus::Stopped),
    )
    .await;
    assert_eq!(detail.summary.detail.as_deref(), Some("hold"));
    assert_eq!(h.agents.prompts.lock().unwrap().len(), 1);
    assert_eq!(h.agents.messages.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_step_goes_on_in_an_earlier_steps_thread() {
    let h = Harness::new().await;
    let source = |condition: &str| {
        format!(
            "version = 1\ntitle = \"Release\"\n[[steps]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nproject = \"{}\"\nprompt = \"one\"\n{condition}\n[[steps]]\nid = \"b\"\nkind = \"agent\"\nthread = \"{{{{steps.a.thread}}}}\"\nprompt = \"two\"\n",
            project(&h)
        )
    };
    h.write("w", &source("")).await;
    let run = h.start("w", &[]).await;
    let detail = h
        .until(&run, "the end", status(WorkflowRunStatus::Succeeded))
        .await;
    assert_eq!(detail.steps[0].thread_id, detail.steps[1].thread_id);
    assert_eq!(detail.steps[1].output.as_deref(), Some("reply: two"));
    {
        let messages = h.agents.messages.lock().unwrap();
        assert_eq!(messages.len(), 1);
        assert!(
            messages[0]
                .1
                .starts_with("[Message from the rein workflow \"Release\", step b"),
            "{}",
            messages[0].1
        );
    }

    h.write("w", &source("if = { value = \"a\", equals = \"b\" }"))
        .await;
    let run = h.start("w", &[]).await;
    let detail = h
        .until(&run, "the failure", status(WorkflowRunStatus::Failed))
        .await;
    let error = detail.steps[1].error.as_deref().unwrap_or_default();
    assert!(error.contains("did not run"), "{error}");
}

impl Managed {
    /// Adds a definition whose one agent step has `keys`.
    async fn define(&self, name: &str, keys: &str) {
        std::fs::write(
            self._dir
                .path()
                .join(super::super::DIR)
                .join(format!("{name}.toml")),
            format!(
                "version = 1\n[[steps]]\nid = \"a\"\nkind = \"agent\"\nprompt = \"go\"\n{keys}\n"
            ),
        )
        .expect("write definition");
        self.service.rescan_for_tests().await;
    }

    fn project(&self) -> String {
        let work = self._dir.path().join("work");
        work.display().to_string().replace('\\', "/")
    }

    async fn run(&self, name: &str) -> WorkflowRunId {
        self.service
            .start_run(name, Default::default())
            .await
            .expect("start")
            .run_id
    }

    /// The thread of a finished `gate` run.
    async fn finished_thread(&self) -> ThreadId {
        let run = self.start().await;
        wait_for(
            &self.service,
            &run,
            "the first run",
            status(WorkflowRunStatus::Succeeded),
        )
        .await
        .steps[0]
            .thread_id
            .clone()
            .expect("a thread")
    }
}

fn codex() -> FakeHarness {
    FakeHarness::new().with_kind(HarnessKind::Codex)
}

#[tokio::test]
async fn a_step_continues_a_thread_that_exists_with_its_own_turn() {
    let managed = Managed::new(codex(), None).await;
    let thread = managed.finished_thread().await;
    managed
        .define("next", &format!("thread = \"{thread}\""))
        .await;
    let run = managed.run("next").await;
    let detail = wait_for(
        &managed.service,
        &run,
        "the second run",
        status(WorkflowRunStatus::Succeeded),
    )
    .await;
    assert_eq!(detail.steps[0].thread_id.as_ref(), Some(&thread));
    let turns = managed
        .manager
        .get_thread(&thread, 0)
        .await
        .expect("thread")
        .events
        .into_iter()
        .filter(|event| matches!(event.event, rein_protocol::Event::TurnStarted { .. }))
        .count();
    assert_eq!(turns, 2);
}

#[tokio::test]
async fn a_thread_the_person_put_away_or_that_is_not_there_is_not_continued() {
    let managed = Managed::new(codex(), None).await;
    let thread = managed.finished_thread().await;
    managed
        .manager
        .archive_thread(&thread)
        .await
        .expect("archive");
    for (name, id, expected) in [
        ("archived", thread.as_str(), "archived"),
        ("unknown", "th_none", "cannot be continued"),
    ] {
        managed.define(name, &format!("thread = \"{id}\"")).await;
        let run = managed.run(name).await;
        let detail = wait_for(
            &managed.service,
            &run,
            "the failure",
            status(WorkflowRunStatus::Failed),
        )
        .await;
        let error = detail.steps[0].error.clone().unwrap_or_default();
        assert!(error.contains(expected), "{name}: {error}");
        assert_eq!(detail.steps[0].thread_id, None);
    }
}

/// The step's message waits behind the person's running turn: a cancel takes
/// it back and leaves that turn alone.
#[tokio::test]
async fn cancelling_a_step_that_waits_in_the_queue_leaves_the_running_turn_alone() {
    let (harness, gate) = codex().with_completion_gate();
    let managed = Managed::new(harness, None).await;
    let first = managed.start().await;
    let thread = managed.running_thread(&first).await;
    managed
        .define("next", &format!("thread = \"{thread}\""))
        .await;
    let run = managed.run("next").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while managed.manager.thread_queue_len(&thread).await != Some(1) {
        assert!(tokio::time::Instant::now() < deadline, "nothing was queued");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    managed.service.cancel(&run).await.expect("cancel");
    while managed.manager.thread_queue_len(&thread).await != Some(0) {
        assert!(tokio::time::Instant::now() < deadline, "still queued");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(managed.manager.thread_is_busy(&thread).await);
    gate.release();
    wait_for(
        &managed.service,
        &first,
        "the first run",
        status(WorkflowRunStatus::Succeeded),
    )
    .await;
}

async fn wait_on(manager: &ThreadManager, thread: &ThreadId, waiting: bool) {
    manager
        .mark_background_wait(
            thread,
            &["deploy".to_owned()],
            waiting,
            Some("the deploy".into()),
            None,
        )
        .await
        .expect("marked");
}

/// A run whose step waits for background work, with its thread already
/// waiting for some and its first turn over.
async fn waiting_step(quiet: &str) -> (Managed, WorkflowRunId, ThreadId) {
    let (harness, gate) = codex().with_completion_gate();
    let managed = Managed::new(harness, None).await;
    managed
        .define(
            "wait",
            &format!(
                "harness = \"codex\"\nproject = \"{}\"\nwait_for = [\"background\"]\nquiet = \"{quiet}\"",
                managed.project()
            ),
        )
        .await;
    let run = managed.run("wait").await;
    let thread = managed.running_thread(&run).await;
    wait_on(&managed.manager, &thread, true).await;
    gate.release();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while managed.manager.turn_in_flight(&thread).await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the turn never ended"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (managed, run, thread)
}

async fn step_status(managed: &Managed, run: &WorkflowRunId) -> WorkflowStepStatus {
    managed.service.run(run).await.expect("run").steps[0].status
}

#[tokio::test]
async fn a_step_waits_for_its_threads_background_work() {
    let (managed, run, thread) = waiting_step("1s").await;
    // Longer than `quiet`, but nothing has come back yet.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        step_status(&managed, &run).await,
        WorkflowStepStatus::Running
    );
    wait_on(&managed.manager, &thread, false).await;
    wait_for(
        &managed.service,
        &run,
        "the run",
        status(WorkflowRunStatus::Succeeded),
    )
    .await;
}

#[tokio::test]
async fn after_the_first_wake_the_quiet_period_ends_the_step() {
    let (managed, run, thread) = waiting_step("1s").await;
    managed
        .manager
        .send_wake(
            &thread,
            WakeKind::Background,
            "It is done.".into(),
            None,
            None,
        )
        .await
        .expect("wake");
    // The thread still waits for something else, and the step is over.
    let detail = wait_for(
        &managed.service,
        &run,
        "the run",
        status(WorkflowRunStatus::Succeeded),
    )
    .await;
    assert_eq!(detail.steps[0].thread_id, Some(thread.clone()));
    assert!(!managed.manager.workflow_waits(&thread).await.is_empty());
}

#[tokio::test]
async fn cancelling_a_waiting_step_ends_what_its_thread_waits_for() {
    let (managed, run, thread) = waiting_step("10m").await;
    managed.service.cancel(&run).await.expect("cancel");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !managed.manager.workflow_waits(&thread).await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "it still waits");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Another computer that keeps what it was asked to do.
#[derive(Default)]
struct Studio {
    runs: Mutex<HashMap<String, RemoteRun>>,
    starts: Mutex<Vec<(String, RemoteStart)>>,
    follow_ups: Mutex<Vec<String>>,
    stops: Mutex<u32>,
    away: AtomicBool,
    /// Reject the next lookup, then allow the stop to be confirmed.
    refuse_lookup: AtomicBool,
    /// Takes a stop without ending the work.
    busy: AtomicBool,
    /// The id of every start that was tried, whether or not it arrived.
    tried: Mutex<Vec<String>>,
    /// The next starts whose answer is lost: `true` for one that arrived.
    lost: Mutex<VecDeque<bool>>,
    /// Starts neither arrive nor get an answer.
    silent: AtomicBool,
}

impl Studio {
    fn reach(&self) -> Result<(), LinkError> {
        if self.away.load(Ordering::SeqCst) {
            Err(LinkError::NotSent("it is offline".into()))
        } else {
            Ok(())
        }
    }

    fn end(&self, id: &str, state: SubagentState, text: &str) {
        let mut runs = self.runs.lock().unwrap();
        let run = runs.get_mut(id).expect("a run");
        run.state = state;
        run.text = text.into();
        run.finished_at = Some(Utc::now());
    }

    fn only(&self) -> Option<String> {
        self.runs.lock().unwrap().keys().next().cloned()
    }
}

fn working() -> RemoteRun {
    RemoteRun {
        state: SubagentState::Running,
        finished_at: None::<DateTime<Utc>>,
        text: String::new(),
        error: None,
    }
}

#[async_trait]
impl Computers for Studio {
    fn resolve(&self, computer: &str) -> Result<Option<HostId>, String> {
        Ok((computer != "here").then(|| HostId::new("host_studio")))
    }

    fn name(&self, _host: &HostId) -> Option<String> {
        Some("Studio".into())
    }

    async fn start(
        &self,
        _host: &HostId,
        id: &SubagentId,
        start: RemoteStart,
    ) -> Result<(), LinkError> {
        self.tried.lock().unwrap().push(id.as_str().to_owned());
        if self.silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        self.reach()?;
        let lost = self.lost.lock().unwrap().pop_front();
        if lost == Some(false) {
            return Err(LinkError::Lost("the link closed".into()));
        }
        self.starts
            .lock()
            .unwrap()
            .push((id.as_str().to_owned(), start));
        let mut runs = self.runs.lock().unwrap();
        runs.entry(id.as_str().to_owned()).or_insert_with(working);
        match lost {
            Some(_) => Err(LinkError::Lost("the link closed".into())),
            None => Ok(()),
        }
    }

    async fn state(&self, _host: &HostId, id: &SubagentId) -> Result<RemoteRun, LinkError> {
        self.reach()?;
        if self.refuse_lookup.swap(false, Ordering::SeqCst) {
            return Err(LinkError::Refused("unreadable status".into()));
        }
        let runs = self.runs.lock().unwrap();
        runs.get(id.as_str())
            .cloned()
            .ok_or_else(|| LinkError::Gone("no such subagent".into()))
    }

    async fn follow_up(
        &self,
        _host: &HostId,
        id: &SubagentId,
        message: String,
        _mode: RuntimeMode,
    ) -> Result<(), LinkError> {
        self.reach()?;
        self.follow_ups.lock().unwrap().push(message);
        let mut runs = self.runs.lock().unwrap();
        runs.insert(id.as_str().to_owned(), working());
        Ok(())
    }

    async fn stop(&self, _host: &HostId, id: &SubagentId) -> Result<(), LinkError> {
        self.reach()?;
        if !self.runs.lock().unwrap().contains_key(id.as_str()) {
            return Err(LinkError::Gone("no such subagent".into()));
        }
        *self.stops.lock().unwrap() += 1;
        if !self.busy.load(Ordering::SeqCst) {
            self.end(id.as_str(), SubagentState::Cancelled, "");
        }
        Ok(())
    }

    fn hold(&self, _host: &HostId) {}

    fn release(&self, _host: &HostId, _id: &SubagentId) {}
}

struct Linked {
    studio: Arc<Studio>,
    manager: Arc<ThreadManager>,
    service: WorkflowService,
    dir: tempfile::TempDir,
}

impl Linked {
    async fn new() -> Self {
        let journal = crate::journal::SqliteJournal::in_memory()
            .await
            .expect("journal");
        let manager = Managed::manager(codex(), Arc::new(journal)).await;
        let studio = Arc::new(Studio::default());
        let dir = tempfile::tempdir().expect("dir");
        let service = WorkflowService::for_tests(
            dir.path(),
            Arc::new(Self::host(&manager, &studio)),
            Arc::new(SystemClock),
        )
        .await;
        service
            .set_settings(WorkflowSettings { enabled: true })
            .await
            .expect("turn on");
        std::fs::write(
            dir.path().join(super::super::DIR).join("w.toml"),
            verdict("app", "machine = \"Studio\"\nmode = \"auto_accept_edits\""),
        )
        .expect("write definition");
        service.rescan_for_tests().await;
        Self {
            studio,
            manager,
            service,
            dir,
        }
    }

    fn host(manager: &Arc<ThreadManager>, studio: &Arc<Studio>) -> ManagerAgentHost {
        ManagerAgentHost::new(Arc::clone(manager), Managed::host())
            .with_links(Arc::clone(studio) as Arc<dyn Computers>)
    }

    async fn run(&self) -> WorkflowRunId {
        self.service
            .start_run("w", Default::default())
            .await
            .expect("start")
            .run_id
    }

    /// The daemon here, restarted: whatever it was doing is cut short.
    async fn restarted(&self) -> WorkflowService {
        let service = self
            .service
            .restarted_with_agents_for_tests(
                self.dir.path(),
                Arc::new(Self::host(&self.manager, &self.studio)),
            )
            .await;
        service.start();
        service
    }

    /// Waits until `count` starts were tried, and returns their ids.
    async fn tried(&self, count: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let tried = self.studio.tried.lock().unwrap().clone();
            if tried.len() >= count {
                return tried;
            }
            assert!(tokio::time::Instant::now() < deadline, "never tried");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A run whose step works on the other computer, and its id there.
    async fn started(&self) -> (WorkflowRunId, String) {
        let run = self.run().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(id) = self.studio.only() {
                return (run, id);
            }
            assert!(tokio::time::Instant::now() < deadline, "it never started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn a_step_runs_and_is_corrected_on_a_linked_computer() {
    let linked = Linked::new().await;
    let (run, id) = linked.started().await;
    {
        let starts = linked.studio.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].1.project, "app");
        assert_eq!(starts[0].1.mode, RuntimeMode::AutoAcceptEdits);
    }
    linked.studio.end(&id, SubagentState::Completed, "ship it");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while linked.studio.follow_ups.lock().unwrap().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "no correction");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    linked
        .studio
        .end(&id, SubagentState::Completed, r#"{"verdict":"ship"}"#);
    let detail = wait_for(
        &linked.service,
        &run,
        "the stop",
        status(WorkflowRunStatus::Stopped),
    )
    .await;
    assert_eq!(detail.summary.detail.as_deref(), Some("ship"));
    // The thread is not one of this computer's, so nothing offers to open it.
    assert_eq!(detail.steps[0].thread_id, None);
    assert_eq!(linked.studio.follow_ups.lock().unwrap().len(), 1);
    linked.manager.shutdown().await;
}

#[tokio::test]
async fn a_restart_and_a_lost_connection_never_start_a_remote_step_twice() {
    let linked = Linked::new().await;
    let (run, id) = linked.started().await;
    linked.studio.away.store(true, Ordering::SeqCst);
    let restarted = linked
        .service
        .restarted_with_agents_for_tests(
            linked.dir.path(),
            Arc::new(Linked::host(&linked.manager, &linked.studio)),
        )
        .await;
    restarted.start();
    tokio::time::sleep(Duration::from_millis(500)).await;
    linked.studio.away.store(false, Ordering::SeqCst);
    linked
        .studio
        .end(&id, SubagentState::Completed, r#"{"verdict":"hold"}"#);
    let detail = wait_for(
        &restarted,
        &run,
        "the stop",
        status(WorkflowRunStatus::Stopped),
    )
    .await;
    assert_eq!(detail.summary.detail.as_deref(), Some("hold"));
    assert_eq!(linked.studio.starts.lock().unwrap().len(), 1);
    linked.manager.shutdown().await;
}

#[tokio::test]
async fn a_cancelled_remote_step_keeps_its_slot_until_it_has_stopped_there() {
    let linked = Linked::new().await;
    let (run, id) = linked.started().await;
    linked.studio.busy.store(true, Ordering::SeqCst);
    linked.service.cancel(&run).await.expect("cancel");
    let second = linked
        .service
        .start_run("w", Default::default())
        .await
        .expect("start")
        .run_id;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while *linked.studio.stops.lock().unwrap() == 0 {
        assert!(tokio::time::Instant::now() < deadline, "never stopped");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        linked.service.run(&second).await.unwrap().summary.status,
        WorkflowRunStatus::Queued
    );
    linked.studio.end(&id, SubagentState::Cancelled, "");
    wait_for(
        &linked.service,
        &second,
        "the next run",
        status(WorkflowRunStatus::Running),
    )
    .await;
    linked.manager.shutdown().await;
}

#[tokio::test]
async fn a_refused_status_stops_the_remote_step_before_failing_it() {
    for lost_answer in [false, true] {
        let linked = Linked::new().await;
        if lost_answer {
            linked.studio.lost.lock().unwrap().push_back(true);
        }
        linked.studio.refuse_lookup.store(true, Ordering::SeqCst);
        let run = linked.run().await;
        let detail = wait_for(
            &linked.service,
            &run,
            "the failed status check",
            status(WorkflowRunStatus::Failed),
        )
        .await;
        let error = detail.steps[0].error.as_deref().unwrap_or_default();
        assert!(error.contains("unreadable status"), "{error}");
        assert_eq!(*linked.studio.stops.lock().unwrap(), 1);
        assert_eq!(linked.studio.starts.lock().unwrap().len(), 1);
        let id = linked.studio.only().unwrap();
        assert_eq!(
            linked.studio.runs.lock().unwrap()[&id].state,
            SubagentState::Cancelled
        );
        linked.manager.shutdown().await;
    }
}

#[tokio::test]
async fn a_step_for_an_offline_computer_fails_after_its_tries() {
    let linked = Linked::new().await;
    linked.studio.away.store(true, Ordering::SeqCst);
    let run = linked.run().await;
    let detail = wait_for(
        &linked.service,
        &run,
        "the failure",
        status(WorkflowRunStatus::Failed),
    )
    .await;
    let error = detail.steps[0].error.clone().unwrap_or_default();
    assert!(error.contains("it is offline"), "{error}");
    let tried = linked.tried(3).await;
    assert_eq!(tried.len(), 3);
    assert!(tried.iter().all(|id| *id == tried[0]), "{tried:?}");
    linked.manager.shutdown().await;
}

/// Nothing was sent, so nothing can run there: the slot is free at once.
#[tokio::test]
async fn a_step_cancelled_before_it_was_sent_holds_no_slot() {
    let linked = Linked::new().await;
    linked.studio.away.store(true, Ordering::SeqCst);
    let run = linked.run().await;
    linked.tried(1).await;
    linked.service.cancel(&run).await.expect("cancel");
    let second = linked.run().await;
    wait_for(&linked.service, &second, "the next run", |detail| {
        detail.summary.status != WorkflowRunStatus::Queued
    })
    .await;
    linked.manager.shutdown().await;
}

#[tokio::test]
async fn a_start_whose_answer_was_lost_is_sent_again_only_when_it_never_arrived() {
    for arrived in [true, false] {
        let linked = Linked::new().await;
        linked.studio.lost.lock().unwrap().push_back(arrived);
        let (run, id) = linked.started().await;
        linked
            .studio
            .end(&id, SubagentState::Completed, r#"{"verdict":"ship"}"#);
        wait_for(
            &linked.service,
            &run,
            "the stop",
            status(WorkflowRunStatus::Stopped),
        )
        .await;
        let tried = linked.studio.tried.lock().unwrap().clone();
        assert_eq!(tried.len(), if arrived { 1 } else { 2 }, "{tried:?}");
        assert!(tried.iter().all(|tried| *tried == id), "{tried:?}");
        assert_eq!(linked.studio.starts.lock().unwrap().len(), 1);
        linked.manager.shutdown().await;
    }
}

/// The daemon stops after the step's id is saved and before its start gets
/// through. Whether it did is unknown while the other computer is away, so the
/// step waits; once that computer says it has nothing, the same id is sent.
#[tokio::test]
async fn a_restart_before_the_start_arrived_starts_the_saved_step() {
    let linked = Linked::new().await;
    linked.studio.silent.store(true, Ordering::SeqCst);
    let run = linked.run().await;
    let saved = linked.tried(1).await.remove(0);
    linked.studio.away.store(true, Ordering::SeqCst);
    linked.studio.silent.store(false, Ordering::SeqCst);
    let restarted = linked.restarted().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        restarted.run(&run).await.expect("run").summary.status,
        WorkflowRunStatus::Running
    );
    assert_eq!(linked.studio.tried.lock().unwrap().len(), 1);

    linked.studio.away.store(false, Ordering::SeqCst);
    assert_eq!(linked.tried(2).await, [saved.clone(), saved.clone()]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while linked.studio.only().is_none() {
        assert!(tokio::time::Instant::now() < deadline, "it never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    linked
        .studio
        .end(&saved, SubagentState::Completed, r#"{"verdict":"ship"}"#);
    wait_for(
        &restarted,
        &run,
        "the stop",
        status(WorkflowRunStatus::Stopped),
    )
    .await;
    assert_eq!(linked.studio.starts.lock().unwrap().len(), 1);
    linked.manager.shutdown().await;
}

/// A start that may have arrived keeps the slot of its cancelled run until the
/// other computer says it has nothing.
#[tokio::test]
async fn a_cancelled_step_whose_start_is_unanswered_keeps_its_slot() {
    let linked = Linked::new().await;
    linked.studio.lost.lock().unwrap().push_back(false);
    let run = linked.run().await;
    let first = linked.tried(1).await.remove(0);
    linked.studio.away.store(true, Ordering::SeqCst);
    linked.service.cancel(&run).await.expect("cancel");
    let second = linked.run().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        linked.service.run(&second).await.unwrap().summary.status,
        WorkflowRunStatus::Queued
    );
    linked.studio.away.store(false, Ordering::SeqCst);
    let tried = linked.tried(2).await;
    assert_ne!(tried[1], first, "the cancelled step was started after all");
    linked.manager.shutdown().await;
}
