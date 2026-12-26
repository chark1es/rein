//! The checkout tools over a real manager, journal, git repository and import
//! service, with a fake harness. Which session may call the tools is the
//! parent module's to test.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rein_harness::{FakeHarness, HarnessEvent, SentPrompts, SessionStarts};
use rein_protocol::{Event, HarnessKind, HostId, RuntimeMode, TurnStatus, Usage};

use super::*;
use crate::forge::ForgeService;
use crate::harnesses::{HarnessCatalog, StaticHarnessCatalog};
use crate::import::ImportService;
use crate::journal::{Journal, SqliteJournal, WireEvent};
use crate::mcp_server::{AgentToolSettingsStore, OAuthStore, Redactor};
use crate::pr_links::{ForgePrSource, PrLinkService, ThreadWakeSink};
use crate::projects::ProjectService;
use crate::subagents::SubagentManager;
use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use crate::worktrees::create::WorktreeCreator;
use crate::worktrees::git;
use crate::worktrees::settings::WorktreeSettingsStore;

#[test]
fn every_name_has_one_definition_and_only_reads_are_marked_read_only() {
    let defined: Vec<String> = definitions().into_iter().map(|tool| tool.name).collect();
    assert_eq!(defined, NAMES);
    for tool in definitions() {
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let changes = matches!(
            tool.name.as_str(),
            "thread_move_to_worktree" | "thread_handoff" | "conversation_import"
        );
        let hints = tool.annotations.expect("annotations");
        assert_eq!(hints.read_only_hint, Some(!changes), "{}", tool.name);
        assert_eq!(
            hints.destructive_hint == Some(true),
            changes,
            "{}",
            tool.name
        );
    }
}

#[test]
fn a_thread_has_one_move_at_a_time() {
    let state = CheckoutState::default();
    let id = ThreadId::new("th_1");
    state.claim(&id, MoveState::Waiting).unwrap();
    assert!(state.claim(&id, MoveState::Moving).is_err());
    state.set(&id, MoveState::NotMoved("busy".into()));
    state.claim(&id, MoveState::Moving).unwrap();
    // Finished moves are forgotten first; one under way never is.
    for index in 0..MAX_REMEMBERED {
        state.set(
            &ThreadId::new(format!("old_{index}")),
            MoveState::NotMoved(String::new()),
        );
    }
    state
        .claim(&ThreadId::new("th_2"), MoveState::Waiting)
        .unwrap();
    assert_eq!(state.lock().len(), 2);
    assert_eq!(state.get(&id), Some(MoveState::Moving));
}

struct Setup {
    provider: AgentToolsProvider,
    scope: McpScope,
    host: HostId,
    caller: ThreadId,
    /// The project's main checkout.
    repo: PathBuf,
    home: PathBuf,
    /// Everything the manager published since before the caller started.
    events: tokio::sync::Mutex<tokio::sync::broadcast::Receiver<WireEvent>>,
    _dir: tempfile::TempDir,
}

impl Setup {
    async fn new(harness: FakeHarness) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = git::norm(dir.path());
        let repo = root.join("api");
        let home = root.join("home");
        std::fs::create_dir_all(&repo).expect("repo");
        std::fs::create_dir_all(&home).expect("home");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "wt@rein.invalid"],
            &["config", "user.name", "rein test"],
        ] {
            git::run(&repo, args).expect("git");
        }
        std::fs::write(repo.join("README.md"), "hello\n").expect("readme");
        git::run(&repo, ["add", "."]).expect("add");
        git::run(&repo, ["commit", "-q", "-m", "init"]).expect("commit");

        let host = HostId::new("host_checkout");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let catalog: Arc<dyn HarnessCatalog> =
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness)));
        let manager = Arc::new(
            ThreadManager::open(
                Arc::clone(&journal),
                Arc::clone(&catalog),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        manager.set_worktree_creator(Arc::new(WorktreeCreator::new(
            root.join("data"),
            Arc::new(WorktreeSettingsStore::in_memory()),
        )));
        let forge = ForgeService::open(dir.path()).expect("forge");
        let grants = Arc::new(OAuthStore::open(dir.path()).expect("grants"));
        let pr_links = PrLinkService::new(
            Arc::clone(&journal),
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
        );
        let subagents = Arc::new(
            SubagentManager::in_memory(
                Arc::clone(&manager),
                catalog,
                root.join("data"),
                Default::default(),
            )
            .await
            .expect("subagents"),
        );
        let projects = Arc::new(
            ProjectService::open_with_home(dir.path(), host.clone(), home.clone())
                .expect("projects"),
        );
        let import = Arc::new(ImportService::with_homes(
            journal,
            Arc::clone(&projects),
            Arc::clone(&manager),
            host.clone(),
            home.clone(),
            home.join(".claude"),
            home.join(".codex"),
        ));
        let mut provider = AgentToolsProvider::new(
            Arc::clone(&manager),
            pr_links,
            forge,
            Arc::new(AgentToolSettingsStore::open(dir.path(), host.clone())),
            Arc::new(Redactor::new()),
            host.clone(),
        );
        provider.projects = Some(projects);
        provider.subagents = Some(subagents);
        provider.import = Some(import);
        let events = tokio::sync::Mutex::new(manager.subscribe());
        provider
            .settings
            .set_capability(
                rein_protocol::mcp::AgentCapability::ThreadCoordination,
                true,
            )
            .expect("enable thread coordination");
        let caller = start(&manager, &host, &repo, "Coordinate the release").await;
        Self {
            scope: McpScope::harness(HarnessKind::ClaudeCode, host.clone(), Some(caller.clone())),
            provider,
            host,
            caller,
            repo,
            home,
            events,
            _dir: dir,
        }
    }

    fn manager(&self) -> &ThreadManager {
        &self.provider.manager
    }

    /// Another thread in the main checkout.
    async fn thread(&self, prompt: &str) -> ThreadId {
        start(&self.provider.manager, &self.host, &self.repo, prompt).await
    }

    /// Another thread in the main checkout whose first turn is over.
    async fn idle_thread(&self, prompt: &str) -> ThreadId {
        let id = self.thread(prompt).await;
        self.idle(&id).await;
        id
    }

    async fn idle(&self, thread_id: &ThreadId) {
        eventually("the turn to end", || async {
            !self.manager().turn_in_flight(thread_id).await
        })
        .await;
    }

    /// Waits until the caller's agent answers, so its prompt is delivered.
    async fn working(&self) {
        let mut events = self.events.lock().await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = events.recv().await.expect("event");
                if event.thread_id == self.caller
                    && matches!(event.event, Event::MessageDelta { .. })
                {
                    return;
                }
            }
        })
        .await
        .expect("the caller's turn runs");
    }

    async fn folder(&self, thread_id: &ThreadId) -> PathBuf {
        let meta = self.manager().thread_meta(thread_id).await.expect("meta");
        PathBuf::from(meta.workspace_path)
    }

    async fn call(&self, name: &str, args: Value) -> Result<CallToolResult, ToolError> {
        self.provider.call_checkout(&self.scope, name, &args).await
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        match self.call(name, args).await {
            Ok(result) if !result.is_error => result.structured_content.expect("structured"),
            Ok(result) => panic!("{name}: {result:?}"),
            Err(error) => panic!("{name}: {}", error.message),
        }
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.call(name, args).await {
            Ok(result) => panic!("{name} was not refused: {result:?}"),
            Err(error) => error.message,
        }
    }

    fn worktrees(&self) -> usize {
        git::list_worktrees(&self.repo).expect("worktrees").len()
    }

    async fn stop(self) {
        self.manager().shutdown().await;
    }
}

async fn start(manager: &ThreadManager, host: &HostId, folder: &Path, prompt: &str) -> ThreadId {
    manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: host.clone(),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: folder.display().to_string(),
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
        })
        .await
        .expect("create")
        .thread_id
}

async fn eventually<F, Fut>(what: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..2_000 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn recorded() -> (FakeHarness, SentPrompts, SessionStarts) {
    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let (harness, starts) = harness.with_session_starts();
    (harness, prompts, starts)
}

/// A harness whose turns end only when the test says so.
fn held() -> (FakeHarness, rein_harness::EventInjector, SentPrompts) {
    let script = vec![HarnessEvent::TextDelta {
        text: "working".into(),
    }];
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![script]).with_sent_prompts();
    let (harness, injector) = harness.with_event_injector();
    (harness, injector, prompts)
}

fn completed() -> HarnessEvent {
    HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    }
}

#[tokio::test]
async fn the_checkout_its_worktrees_and_branches_are_read_from_git() {
    let setup = Setup::new(FakeHarness::new()).await;
    setup.idle(&setup.caller).await;
    let caller = setup.caller.to_string();

    let status = setup.ok("checkout_status", json!({})).await;
    assert_eq!(status["branch"], "main");
    assert_eq!(status["is_worktree"], false);
    assert_eq!(status["changed_files"], 0);
    assert_eq!(status["can_move_to_worktree"], true, "{status}");
    std::fs::write(setup.repo.join("new.txt"), "x").unwrap();
    let status = setup.ok("checkout_status", json!({})).await;
    assert_eq!(status["changed_files"], 1);

    let side = setup.repo.parent().unwrap().join("side");
    let shown = side.to_str().unwrap();
    git::run(
        &setup.repo,
        ["worktree", "add", "-q", "-b", "fix/login", shown],
    )
    .unwrap();
    git::run(&setup.repo, ["branch", "later"]).unwrap();
    let listed = setup.ok("checkout_worktrees", json!({})).await;
    assert_eq!(listed["total"], 2);
    let rows = listed["worktrees"].as_array().unwrap();
    assert_eq!(rows[0]["main"], true);
    assert_eq!(rows[0]["current"], true);
    assert_eq!(rows[0]["threads"], json!([caller]));
    assert_eq!(rows[1]["branch"], "fix/login");
    assert_eq!(rows[1]["path"], shown);
    assert_eq!(rows[1]["thread_count"], 0);

    let branches = setup.ok("checkout_branches", json!({"limit": 2})).await;
    assert_eq!(branches["total"], 3);
    assert_eq!(branches["next_offset"], 2);
    let rest = setup.ok("checkout_branches", json!({"offset": 2})).await;
    assert_eq!(rest["branches"].as_array().unwrap().len(), 1);
    assert_eq!(rest["next_offset"], Value::Null);
    let found = setup
        .ok("checkout_branches", json!({"query": "LOGIN"}))
        .await;
    assert_eq!(found["branches"][0]["checked_out_at"], shown);
    assert_eq!(found["branches"][0]["current"], false);

    for name in ["checkout_status", "checkout_worktrees", "checkout_branches"] {
        setup.refused(name, json!({"thread_id": "th_gone"})).await;
        setup.refused(name, json!({"path": "/etc"})).await;
    }
    setup.stop().await;
}

#[tokio::test]
async fn an_idle_thread_moves_and_continues_with_its_history() {
    let (harness, prompts, starts) = recorded();
    let setup = Setup::new(harness).await;
    setup.idle(&setup.caller).await;
    let target = setup.idle_thread("Fix the login form").await;
    let sessions = starts.get().len();
    std::fs::write(setup.repo.join("notes.txt"), "draft").unwrap();

    let args = json!({"thread_id": target, "branch": "fix/login", "prompt": "Now add a test"});
    let refused = setup.refused("thread_move_to_worktree", args.clone()).await;
    assert!(refused.contains("uncommitted changes"), "{refused}");
    assert_eq!(setup.worktrees(), 0);
    assert_eq!(setup.folder(&target).await, setup.repo);

    let mut args = args;
    args["changes"] = json!("copy");
    let moved = setup.ok("thread_move_to_worktree", args).await;
    let path = PathBuf::from(moved["path"].as_str().unwrap());
    assert_eq!(moved["branch"], "fix/login");
    assert_eq!(moved["old_checkout_dirty"], true);
    assert_eq!(setup.folder(&target).await, path);
    assert_eq!(
        std::fs::read_to_string(path.join("notes.txt")).unwrap(),
        "draft"
    );
    assert!(setup.repo.join("notes.txt").exists());
    assert_eq!(
        git::run(&setup.repo, ["branch", "--show-current"]).unwrap(),
        "main"
    );

    eventually("the new session", || async {
        starts.get().len() > sessions
    })
    .await;
    setup.idle(&target).await;
    // The harness keeps sessions per folder, so the old one is not resumed.
    assert_eq!(starts.get().last().unwrap().resume_id, None);
    let prompt = prompts.get().pop().unwrap();
    assert!(prompt.contains("Fix the login form"), "{prompt}");
    assert!(prompt.contains("Now add a test"), "{prompt}");
    assert!(prompt.contains("not from the person"), "{prompt}");
    assert!(prompt.contains(path.to_str().unwrap()), "{prompt}");

    let status = setup
        .ok("checkout_status", json!({"thread_id": target}))
        .await;
    assert_eq!(status["is_worktree"], true);
    assert_eq!(status["branch"], "fix/login");
    assert_eq!(status["worktree_move"]["state"], "moved");
    assert_eq!(status["can_move_to_worktree"], false);
    let again = setup
        .refused("thread_move_to_worktree", json!({"thread_id": target}))
        .await;
    assert!(again.contains("already runs in a worktree"), "{again}");
    // The caller never moved.
    assert_eq!(setup.folder(&setup.caller).await, setup.repo);
    setup.stop().await;
}

#[tokio::test]
async fn a_thread_that_is_working_stays_and_no_worktree_is_made() {
    let (harness, _injector, _prompts) = held();
    let setup = Setup::new(harness).await;
    let target = setup.thread("Fix the login form").await;
    let refused = setup
        .refused("thread_move_to_worktree", json!({"thread_id": target}))
        .await;
    assert!(refused.contains("still working"), "{refused}");
    assert_eq!(setup.worktrees(), 0);
    let status = setup
        .ok("checkout_status", json!({"thread_id": target}))
        .await;
    assert_eq!(status["can_move_to_worktree"], false);
    setup.stop().await;
}

#[tokio::test]
async fn a_move_the_journal_refuses_leaves_the_thread_and_no_worktree() {
    let setup = Setup::new(FakeHarness::new()).await;
    setup.idle(&setup.caller).await;
    let target = setup.idle_thread("Fix the login form").await;
    let before = setup.manager().thread_meta(&target).await.unwrap();
    setup.manager().fail_next_append("the disk is full");
    let refused = setup
        .refused("thread_move_to_worktree", json!({"thread_id": target}))
        .await;
    assert!(refused.contains("the disk is full"), "{refused}");
    assert_eq!(setup.manager().thread_meta(&target).await, Some(before));
    eventually("the rollback", || async { setup.worktrees() == 0 }).await;
    // The refusal does not stay in the way of a later try.
    setup
        .ok("thread_move_to_worktree", json!({"thread_id": target}))
        .await;
    assert_ne!(setup.folder(&target).await, setup.repo);
    setup.stop().await;
}

#[tokio::test]
async fn a_thread_moves_itself_only_once_its_turn_is_over() {
    let (harness, injector, prompts) = held();
    let setup = Setup::new(harness).await;
    setup.working().await;

    let args = json!({"branch": "own", "prompt": "Run the tests"});
    let answer = setup.ok("thread_move_to_worktree", args.clone()).await;
    assert_eq!(answer["worktree_move"]["state"], "waiting_for_turn");
    assert_eq!(setup.folder(&setup.caller).await, setup.repo);
    let twice = setup.refused("thread_move_to_worktree", args).await;
    assert!(twice.contains("already moving"), "{twice}");
    // It cannot leave for another computer as well.
    let away = setup
        .refused("thread_handoff", json!({"computer": "Studio"}))
        .await;
    assert!(away.contains("new worktree"), "{away}");

    injector.emit(completed());
    eventually("the continuation", || async { prompts.get().len() == 2 }).await;
    let folder = setup.folder(&setup.caller).await;
    assert_ne!(folder, setup.repo);
    assert_eq!(
        git::run(&folder, ["branch", "--show-current"]).unwrap(),
        "own"
    );
    let prompt = prompts.get().pop().unwrap();
    assert!(prompt.contains("Coordinate the release"), "{prompt}");
    assert!(prompt.contains("Run the tests"), "{prompt}");
    setup.stop().await;
}

#[tokio::test]
async fn a_message_or_a_stop_before_the_move_keeps_the_thread_where_it_is() {
    for stop in [false, true] {
        let (harness, injector, _prompts) = held();
        let setup = Setup::new(harness).await;
        setup.working().await;
        setup.ok("thread_move_to_worktree", json!({})).await;
        if stop {
            setup
                .manager()
                .interrupt(&setup.caller)
                .await
                .expect("interrupt");
        } else {
            setup
                .manager()
                .send_message(&setup.caller, "wait".into(), Vec::new())
                .await
                .expect("send");
            injector.emit(completed());
        }
        eventually("the move to be dropped", || async {
            matches!(
                setup.provider.checkouts.get(&setup.caller),
                Some(MoveState::NotMoved(_))
            )
        })
        .await;
        assert_eq!(setup.folder(&setup.caller).await, setup.repo);
        assert_eq!(setup.worktrees(), 0);
        setup.stop().await;
    }
}

#[tokio::test]
async fn a_handoff_follows_the_persons_labs_switch() {
    let (harness, _injector, _prompts) = held();
    let setup = Setup::new(harness).await;
    for (name, args) in [
        ("thread_handoff_targets", json!({})),
        ("thread_handoff", json!({"computer": "Studio"})),
    ] {
        let refused = setup.refused(name, args).await;
        assert!(refused.contains("off on this computer"), "{refused}");
    }
    git::run(
        &setup.repo,
        [
            "remote",
            "add",
            "origin",
            "https://github.com/example/api.git",
        ],
    )
    .unwrap();
    setup
        .manager()
        .set_thread_moves_enabled(true)
        .await
        .unwrap();
    let targets = setup.ok("thread_handoff_targets", json!({})).await;
    assert_eq!(targets["computers"], json!([]));
    let refused = setup
        .refused("thread_handoff", json!({"computer": "Studio"}))
        .await;
    assert!(refused.contains("no other computer"), "{refused}");
    let summary = setup.manager().thread_summary(&setup.caller).await.unwrap();
    assert!(summary.computer_move.is_none());
    setup.stop().await;
}

/// Saves a Claude Code conversation last written `age` seconds ago.
fn save_conversation(setup: &Setup, session: &str, prompt: &str, age: u64) {
    let folder = setup.home.join(".claude/projects/api");
    std::fs::create_dir_all(&folder).unwrap();
    let cwd = setup.repo.display().to_string();
    let at = "2026-11-20T10:00:00Z";
    let user = json!({
        "type": "user", "cwd": cwd, "sessionId": session, "timestamp": at,
        "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
    });
    let assistant = json!({
        "type": "assistant", "cwd": cwd, "sessionId": session, "timestamp": at,
        "message": {
            "role": "assistant",
            "model": "claude-sonnet-5",
            "content": [{"type": "text", "text": "done"}],
        },
    });
    let path = folder.join(format!("{session}.jsonl"));
    std::fs::write(&path, format!("{user}\n{assistant}\n")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
        .unwrap();
}

/// The key of the only project with saved conversations.
async fn saved_project(setup: &Setup) -> Value {
    let scan = setup.ok("conversation_import_scan", json!({})).await;
    assert_eq!(scan["total"], 1, "{scan}");
    scan["projects"][0]["project_key"].clone()
}

async fn imported_threads(setup: &Setup) -> usize {
    let every = rein_protocol::ThreadFilter::default();
    setup
        .manager()
        .list_threads(&every)
        .await
        .iter()
        .filter(|summary| summary.imported_from.is_some())
        .count()
}

#[tokio::test]
async fn the_named_conversation_alone_is_imported_and_continued() {
    let (harness, prompts, _starts) = recorded();
    let setup = Setup::new(harness).await;
    setup.idle(&setup.caller).await;
    save_conversation(&setup, "older", "Write the parser", 300);
    save_conversation(&setup, "newer", "Tune the cache", 200);
    let key = saved_project(&setup).await;

    let listed = setup
        .ok("conversation_import_scan", json!({"project_key": key}))
        .await;
    let rows = listed["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listed}");
    assert_eq!(rows[0]["session_id"], "newer");
    assert_eq!(rows[1]["session_id"], "older");
    assert_eq!(rows[1]["title"], "Write the parser");
    assert_eq!(rows[1]["source"], "claude_code");
    assert_eq!(rows[1]["imported"], false);
    assert_eq!(listed["next_offset"], Value::Null);
    let part = setup
        .ok(
            "conversation_import_scan",
            json!({"project_key": key, "limit": 1}),
        )
        .await;
    assert_eq!(part["next_offset"], 1);
    assert_eq!(imported_threads(&setup).await, 0, "listing only reads");

    let sent = prompts.get().len();
    let args = json!({"project_key": key, "session_id": "older", "prompt": "Handle quotes too"});
    let done = setup.ok("conversation_import", args).await;
    assert_eq!(done["new"], true);
    assert_eq!(done["session_id"], "older");
    assert_eq!(done["title"], "Write the parser");
    assert_eq!(done["continued"]["queued"], false);
    assert_eq!(imported_threads(&setup).await, 1, "the other one stays");
    eventually("the continuation", || async {
        prompts.get().len() == sent + 1
    })
    .await;
    let prompt = prompts.get().pop().unwrap();
    assert!(prompt.contains("Handle quotes too"), "{prompt}");
    assert!(prompt.contains("not from the person"), "{prompt}");

    // It asks for approvals, and no permission the person gives it later lets
    // it coordinate other threads.
    let id = ThreadId::new(done["thread_id"].as_str().unwrap());
    let meta = setup.manager().thread_meta(&id).await.unwrap();
    assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);
    let start_id = meta.start_id.expect("the mark");
    assert!(
        start_id.starts_with(crate::threads::AGENT_LAUNCH_PREFIX),
        "{start_id}"
    );
    setup.idle(&id).await;

    let listed = setup
        .ok("conversation_import_scan", json!({"project_key": key}))
        .await;
    let row = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == "older")
        .unwrap();
    assert_eq!(row["imported"], true);
    assert_eq!(row["thread_id"], done["thread_id"]);
    setup.stop().await;
}

#[tokio::test]
async fn without_a_session_the_latest_is_imported_once_however_often_it_is_asked() {
    let (harness, prompts, _starts) = recorded();
    let setup = Setup::new(harness).await;
    setup.idle(&setup.caller).await;
    save_conversation(&setup, "older", "Write the parser", 300);
    save_conversation(&setup, "newer", "Tune the cache", 200);
    let key = saved_project(&setup).await;
    let sent = prompts.get().len();

    let first = setup
        .ok("conversation_import", json!({"project_key": key}))
        .await;
    assert_eq!(first["session_id"], "newer");
    assert_eq!(first["new"], true);
    assert!(first.get("continued").is_none());
    let again = setup
        .ok("conversation_import", json!({"project_key": key}))
        .await;
    assert_eq!(again["thread_id"], first["thread_id"]);
    assert_eq!(again["new"], false);
    assert_eq!(imported_threads(&setup).await, 1);
    assert_eq!(prompts.get().len(), sent, "importing alone starts nothing");

    // One imported before can be continued.
    let go = setup
        .ok(
            "conversation_import",
            json!({"project_key": key, "prompt": "Go on"}),
        )
        .await;
    assert_eq!(go["thread_id"], first["thread_id"]);
    assert!(go["continued"]["turn_id"].is_string());
    eventually("the continuation", || async {
        prompts.get().len() == sent + 1
    })
    .await;
    setup.stop().await;
}

#[tokio::test]
async fn a_wrong_import_call_changes_nothing() {
    let (harness, prompts, _starts) = recorded();
    let setup = Setup::new(harness).await;
    setup.idle(&setup.caller).await;
    save_conversation(&setup, "one", "Write the parser", 300);
    let key = saved_project(&setup).await;
    let sent = prompts.get().len();
    for args in [
        json!({"project_key": "other", "prompt": "Go on"}),
        json!({"project_key": " "}),
        json!({"project_key": key, "session_id": "gone", "prompt": "Go on"}),
        // Blank is a mistake, not a request for the latest.
        json!({"project_key": key, "session_id": " ", "prompt": "Go on"}),
        json!({"project_key": key, "session_id": "one", "prompt": " "}),
        json!({"project_key": key, "path": "/etc"}),
    ] {
        setup.refused("conversation_import", args).await;
    }
    for args in [
        json!({"project_key": "other"}),
        json!({"limit": 5}),
        json!({"project_key": key, "limit": 0}),
        json!({"project_key": key, "limit": import::MAX_SESSIONS + 1}),
    ] {
        setup.refused("conversation_import_scan", args).await;
    }
    assert_eq!(imported_threads(&setup).await, 0);
    assert_eq!(prompts.get().len(), sent);
    setup.stop().await;
}

#[tokio::test]
async fn a_stopped_thread_is_found_but_not_continued() {
    let (harness, _injector, prompts) = held();
    let setup = Setup::new(harness).await;
    save_conversation(&setup, "one", "Write the parser", 300);
    let key = saved_project(&setup).await;
    let args = json!({"project_key": key, "session_id": "one", "prompt": "Go on"});
    let done = setup.ok("conversation_import", args.clone()).await;
    let id = ThreadId::new(done["thread_id"].as_str().unwrap());
    eventually("the turn", || async {
        prompts.get().iter().any(|prompt| prompt.contains("Go on"))
    })
    .await;
    setup.manager().interrupt(&id).await.expect("stop");
    setup.idle(&id).await;
    let sent = prompts.get().len();

    // The answer is an error that still names the thread.
    let missed = setup.call("conversation_import", args).await.unwrap();
    assert!(missed.is_error);
    let missed = missed.structured_content.unwrap();
    assert_eq!(missed["thread_id"], done["thread_id"]);
    assert_eq!(missed["new"], false);
    let reason = missed["continue_error"].as_str().unwrap();
    assert!(reason.contains("stopped"), "{reason}");
    assert_eq!(prompts.get().len(), sent);
    setup.stop().await;
}

#[tokio::test]
async fn an_imported_thread_does_not_import_or_message_itself() {
    let (harness, prompts, _starts) = recorded();
    let mut setup = Setup::new(harness).await;
    setup.idle(&setup.caller).await;
    save_conversation(&setup, "older", "Write the parser", 300);
    save_conversation(&setup, "newer", "Tune the cache", 200);
    let key = saved_project(&setup).await;
    let own = setup
        .ok("conversation_import", json!({"project_key": key}))
        .await;
    setup.caller = ThreadId::new(own["thread_id"].as_str().unwrap());
    setup.scope = McpScope::harness(
        HarnessKind::ClaudeCode,
        setup.host.clone(),
        Some(setup.caller.clone()),
    );
    let sent = prompts.get().len();

    let missed = setup
        .call(
            "conversation_import",
            json!({"project_key": key, "session_id": "newer", "prompt": "Go on"}),
        )
        .await
        .unwrap();
    assert!(missed.is_error);
    let missed = missed.structured_content.unwrap();
    assert_eq!(missed["continue_error"], "that conversation is this thread");
    assert_eq!(prompts.get().len(), sent);
    let latest = setup
        .ok("conversation_import", json!({"project_key": key}))
        .await;
    assert_eq!(latest["session_id"], "older");
    setup.stop().await;
}
