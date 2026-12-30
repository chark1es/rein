//! The thread tools' schemas, and the tools over a real manager.

use std::sync::Arc;
use std::time::Duration;

use rein_harness::FakeHarness;
use rein_protocol::{Event, Item, MessageRole, ProjectSource, RuntimeMode};

use super::*;
use crate::forge::ForgeService;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp_server::{AgentToolSettingsStore, OAuthStore, Redactor};
use crate::pr_links::{ForgePrSource, PrLinkService, ThreadWakeSink};
use crate::projects::ProjectService;
use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

#[test]
fn every_name_has_one_definition_and_none_is_an_own_thread_tool() {
    let defined: Vec<String> = definitions().into_iter().map(|tool| tool.name).collect();
    assert_eq!(defined, NAMES);
    for tool in definitions() {
        assert!(tool.description.is_some_and(|text| !text.is_empty()));
        assert_eq!(tool.input_schema["additionalProperties"], false);
    }
    assert!(!NAMES.contains(&"thread_read"));
    assert!(!NAMES.contains(&"thread_search"));
}

#[test]
fn only_the_reading_tools_are_marked_read_only() {
    for tool in definitions() {
        let reads = matches!(
            tool.name.as_str(),
            "threads_list" | "threads_search" | "threads_read" | "threads_wait"
        );
        let hint = tool
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint);
        assert_eq!(hint == Some(true), reads, "{}", tool.name);
    }
}

#[test]
fn a_launch_id_is_told_from_a_clients_start_id() {
    assert!(is_launch_id(Some("agent-launch:th_1:th_2")));
    assert!(!is_launch_id(Some("0193c1f0-0000-7000-8000-000000000000")));
    assert!(!is_launch_id(None));
}

#[test]
fn harness_names_are_read_in_either_spelling() {
    assert_eq!(
        parse_harness("claude_code").unwrap(),
        HarnessKind::ClaudeCode
    );
    assert_eq!(parse_harness("Codex").unwrap(), HarnessKind::Codex);
    assert!(parse_harness("gpt").is_err());
}

#[test]
fn unknown_arguments_and_blank_ids_are_refused() {
    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}
    assert!(parse_args::<Empty>(&Value::Null).is_ok());
    assert!(parse_args::<Empty>(&json!({"other": 1})).is_err());
    assert!(parse_thread_id("  ").is_err());
    assert_eq!(parse_thread_id(" th_1 ").unwrap().as_str(), "th_1");
}

struct Setup {
    provider: AgentToolsProvider,
    scope: McpScope,
    host: HostId,
    caller: ThreadId,
    target: ThreadId,
    /// The registered project `api`, where both threads run.
    folder: String,
    _dir: tempfile::TempDir,
}

fn new_thread(host: &HostId, folder: &str, prompt: &str) -> NewThread {
    NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host: host.clone(),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        workspace_path: folder.to_owned(),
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

impl Setup {
    async fn new(harness: FakeHarness) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_coordination");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let manager = Arc::new(
            ThreadManager::open(
                Arc::clone(&journal),
                Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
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
        let forge = ForgeService::open(dir.path()).expect("forge");
        let grants = Arc::new(OAuthStore::open(dir.path()).expect("grants"));
        let pr_links = PrLinkService::new(
            journal,
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
        );
        let mut provider = AgentToolsProvider::new(
            manager,
            pr_links,
            forge,
            Arc::new(AgentToolSettingsStore::open(dir.path(), host.clone())),
            Arc::new(Redactor::new()),
            host.clone(),
        );
        let code = dir.path().join("api");
        std::fs::create_dir(&code).expect("project folder");
        let projects =
            ProjectService::open_with_home(dir.path(), host.clone(), dir.path().to_path_buf())
                .expect("projects");
        let folder = projects
            .add(
                ProjectSource::Existing {
                    path: code.display().to_string(),
                },
                None,
            )
            .await
            .expect("project")
            .path;
        provider.projects = Some(Arc::new(projects));
        let mut ids = Vec::new();
        for prompt in ["Coordinate the release", "Fix the login form"] {
            ids.push(
                provider
                    .manager
                    .create_thread(new_thread(&host, &folder, prompt))
                    .await
                    .expect("create")
                    .thread_id,
            );
        }
        let target = ids.pop().expect("target");
        let caller = ids.pop().expect("caller");
        Self {
            scope: McpScope::harness(HarnessKind::ClaudeCode, host.clone(), Some(caller.clone())),
            provider,
            host,
            caller,
            target,
            folder,
            _dir: dir,
        }
    }

    /// Two threads whose first turn has ended.
    async fn idle() -> Self {
        let setup = Self::new(FakeHarness::new()).await;
        setup.settle(&setup.caller).await;
        setup.settle(&setup.target).await;
        setup
    }

    /// Two threads whose turns run until they are stopped.
    async fn running() -> Self {
        Self::new(FakeHarness::with_events(Vec::new())).await
    }

    async fn settle(&self, thread_id: &ThreadId) {
        for _ in 0..1_000 {
            if !self.provider.manager.turn_in_flight(thread_id).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{thread_id} never finished its turn");
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, ToolError> {
        self.provider
            .call_coordination(&self.scope, name, &args)
            .await
            .map(|result| result.structured_content.expect("structured"))
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
            .await
            .unwrap_or_else(|error| panic!("{name}: {}", error.message))
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.call(name, args).await {
            Ok(value) => panic!("{name} was not refused: {value}"),
            Err(error) => error.message,
        }
    }

    async fn stop(self) {
        self.provider.manager.shutdown().await;
    }
}

fn ids(answer: &Value, key: &str) -> Vec<String> {
    answer[key]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["thread_id"].as_str().expect("id").to_owned())
        .collect()
}

#[tokio::test]
async fn a_filtered_match_supplies_no_search_cursor() {
    let setup = Setup::idle().await;
    let newer = setup
        .provider
        .manager
        .create_thread(new_thread(&setup.host, &setup.folder, "hiddenneedle"))
        .await
        .unwrap();
    setup.settle(&newer.thread_id).await;
    let result = setup
        .ok(
            "threads_search",
            json!({"title":"login","query":"hiddenneedle","limit":1}),
        )
        .await;
    assert!(ids(&result, "threads").is_empty());
    assert!(result.get("next").is_none(), "{result}");
    setup.stop().await;
}

#[tokio::test]
async fn a_list_continues_after_a_row_that_left_the_list() {
    let setup = Setup::idle().await;
    let first = setup.ok("threads_list", json!({"limit":1})).await;
    let removed = ThreadId::new(first["threads"][0]["thread_id"].as_str().unwrap());
    setup
        .provider
        .manager
        .archive_thread(&removed)
        .await
        .unwrap();
    let next = setup.ok("threads_list", first["next"].clone()).await;
    let rest = ids(&next, "threads");
    assert_eq!(rest.len(), 1);
    assert_ne!(rest[0], removed.as_str());
    setup.stop().await;
}

#[tokio::test]
async fn threads_are_listed_searched_and_read_across_the_projects() {
    let setup = Setup::idle().await;
    let target = setup.target.as_str().to_owned();

    let listed = setup.ok("threads_list", json!({"project": "api"})).await;
    let mut found = ids(&listed, "threads");
    found.sort();
    let mut expected = vec![setup.caller.to_string(), target.clone()];
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(listed["projects"][0]["path"], json!(setup.folder));
    assert_eq!(listed["machines"][0]["threads_reachable"], true);

    let manager = &setup.provider.manager;
    manager
        .archive_thread(&setup.target)
        .await
        .expect("archive");
    let listed = setup.ok("threads_list", json!({})).await;
    assert_eq!(ids(&listed, "threads"), [setup.caller.to_string()]);
    let all = json!({"include_archived": true, "include_settled": false});
    let listed = setup.ok("threads_list", all).await;
    assert!(ids(&listed, "threads").contains(&target));
    let hits = setup.ok("threads_search", json!({"title": "login"})).await;
    assert!(hits["threads"][0]["archived_at"].is_string(), "{hits}");
    manager
        .unarchive_thread(&setup.target)
        .await
        .expect("restore");

    let page = setup.ok("threads_list", json!({"limit": 1})).await;
    assert_eq!(ids(&page, "threads").len(), 1);
    assert_eq!(
        page["next"]["after"]["thread_id"],
        page["threads"][0]["thread_id"]
    );

    for args in [
        json!({"query": "login form"}),
        json!({"title": "login"}),
        json!({"query": "login", "project": setup.folder}),
    ] {
        let hits = setup.ok("threads_search", args.clone()).await;
        assert_eq!(
            ids(&hits, "threads"),
            std::slice::from_ref(&target),
            "{args}"
        );
    }
    assert!(
        setup
            .refused("threads_search", json!({}))
            .await
            .contains("pass query")
    );

    let read = setup.ok("threads_read", json!({"thread_id": target})).await;
    assert_eq!(read["entries"][0]["text"], "Fix the login form");
    let runs = setup
        .ok("threads_read", json!({"thread_id": target, "view": "runs"}))
        .await;
    assert_eq!(runs["runs"][0]["prompt"], "Fix the login form");
    assert_eq!(runs["runs"][0]["status"], "completed");
    assert_eq!(runs["complete"], true);
    setup.stop().await;
}

#[tokio::test]
async fn a_message_starts_a_turn_that_can_be_waited_on() {
    let setup = Setup::idle().await;
    let target = setup.target.as_str();
    let sent = setup
        .ok(
            "threads_send",
            json!({"thread_id": target, "message": "Add a zebra test"}),
        )
        .await;
    assert_eq!(sent["delivery"], "started");
    let waited = setup
        .ok(
            "threads_wait",
            json!({"thread_id": target, "turn_id": sent["turn_id"], "timeout_secs": 10}),
        )
        .await;
    assert_eq!(waited["done"], true, "{waited}");
    assert_eq!(waited["run"]["status"], "completed");

    // The other thread is told an agent wrote it.
    let runs = setup
        .ok(
            "threads_read",
            json!({"thread_id": target, "view": "runs", "count": 1}),
        )
        .await;
    let prompt = runs["runs"][0]["prompt"].as_str().expect("prompt");
    assert!(prompt.contains(setup.caller.as_str()), "{prompt}");
    assert!(prompt.ends_with("Add a zebra test"), "{prompt}");
    setup.stop().await;
}

#[tokio::test]
async fn a_wait_finds_an_old_turn_and_refuses_to_call_an_unknown_one_finished() {
    let setup = Setup::idle().await;
    let target = setup.target.as_str();
    let manager = &setup.provider.manager;
    let first = manager.first_turn_id(&setup.target).await.expect("a turn");
    let mut sent = Vec::new();
    // More turns than the newest ones a wait looks at first.
    for index in 0..6 {
        let accepted = manager
            .send_message(&setup.target, format!("Step {index}"), Vec::new())
            .await
            .expect("send");
        setup.settle(&setup.target).await;
        sent.push(accepted.turn_id);
    }

    let old = setup
        .ok(
            "threads_wait",
            json!({"thread_id": target, "turn_id": first, "timeout_secs": 10}),
        )
        .await;
    assert_eq!(old["done"], true, "{old}");
    assert_eq!(old["reason"], "finished");
    assert_eq!(old["run"]["turn_id"], json!(first));
    assert_eq!(old["run"]["status"], "completed");

    for until in ["run", "idle"] {
        let unknown = setup
            .ok(
                "threads_wait",
                json!({
                    "thread_id": target,
                    "turn_id": "turn_gone",
                    "until": until,
                    "timeout_secs": 10
                }),
            )
            .await;
        assert_eq!(unknown["done"], false, "{unknown}");
        assert_eq!(unknown["reason"], "unknown_turn");
        assert_eq!(unknown["run"], Value::Null);
    }

    // The last message is edited away, and its turn with it.
    let removed = sent.pop().expect("a turn");
    let item = manager
        .get_thread(&setup.target, 0)
        .await
        .expect("events")
        .events
        .into_iter()
        .find_map(|event| match event.event {
            Event::ItemCompleted {
                turn_id,
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        ..
                    },
                ..
            } if turn_id == removed => Some(item_id),
            _ => None,
        })
        .expect("the message's item");
    manager
        .rewind_thread(&setup.target, &item, false)
        .await
        .expect("edit");
    let gone = setup
        .ok(
            "threads_wait",
            json!({"thread_id": target, "turn_id": removed, "timeout_secs": 10}),
        )
        .await;
    assert_eq!(gone["done"], false, "{gone}");
    assert_eq!(gone["reason"], "removed_turn");
    setup.stop().await;
}

#[tokio::test]
async fn a_wait_does_not_take_an_unknown_turn_for_one_that_ended_before_the_running_one() {
    let setup = Setup::running().await;
    let waited = setup
        .ok(
            "threads_wait",
            json!({"thread_id": setup.target, "turn_id": "turn_gone", "timeout_secs": 10}),
        )
        .await;
    assert_eq!(waited["done"], false, "{waited}");
    assert_eq!(waited["reason"], "unknown_turn");
    assert!(setup.provider.manager.turn_in_flight(&setup.target).await);
    setup.stop().await;
}

#[tokio::test]
async fn an_interrupt_ends_only_the_named_turn_of_the_named_thread() {
    let setup = Setup::running().await;
    let target = setup.target.as_str();
    let waited = setup
        .ok(
            "threads_wait",
            json!({"thread_id": target, "timeout_secs": 0}),
        )
        .await;
    assert_eq!(waited["done"], false);
    assert_eq!(waited["reason"], "timeout");

    let stale = setup
        .ok(
            "threads_interrupt",
            json!({"thread_id": target, "turn_id": "turn_gone"}),
        )
        .await;
    assert_eq!(stale["stopped"], false);
    assert!(setup.provider.manager.turn_in_flight(&setup.target).await);

    let stopped = setup
        .ok("threads_interrupt", json!({"thread_id": target}))
        .await;
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert!(setup.provider.manager.turn_in_flight(&setup.caller).await);
    setup.stop().await;
}

#[tokio::test]
async fn a_thread_the_person_stopped_takes_no_message() {
    let setup = Setup::running().await;
    setup
        .provider
        .manager
        .interrupt(&setup.target)
        .await
        .expect("the person's Stop");
    let refused = setup
        .refused(
            "threads_send",
            json!({"thread_id": setup.target, "message": "go on"}),
        )
        .await;
    assert!(refused.contains("the person stopped"), "{refused}");
    assert!(refused.contains("after_stop"), "{refused}");
    setup.stop().await;
}

#[tokio::test]
async fn a_message_the_person_asked_for_continues_a_thread_they_stopped() {
    let setup = Setup::idle().await;
    let manager = &setup.provider.manager;
    manager
        .interrupt(&setup.target)
        .await
        .expect("the person's Stop");
    let mut args = json!({"thread_id": setup.target, "message": "go on"});
    for delivery in ["queue", "steer"] {
        args["delivery"] = json!(delivery);
        let refused = setup.refused("threads_send", args.clone()).await;
        assert!(refused.contains("the person stopped"), "{refused}");
    }
    assert!(!manager.turn_in_flight(&setup.target).await);
    assert!(manager.stopped_by_person(&setup.target).await);

    args["after_stop"] = json!(true);
    let sent = setup.ok("threads_send", args).await;
    assert_eq!(sent["delivery"], "started");
    assert!(!manager.stopped_by_person(&setup.target).await);
    setup.stop().await;
}

#[tokio::test]
async fn a_forced_interrupt_ends_only_the_turn_it_names() {
    // The fake says when it can take a steer only while it counts them.
    let (harness, _) = FakeHarness::with_events(Vec::new()).with_steer_count();
    let setup = Setup::new(harness).await;
    let target = setup.target.as_str();
    let manager = &setup.provider.manager;
    let turn = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let summary = manager
                .thread_summary(&setup.target)
                .await
                .expect("summary");
            // Until then there is no agent to end yet.
            if summary
                .turn_controls
                .as_ref()
                .is_some_and(|controls| controls.steer_ready)
            {
                break summary.active_turn_id.expect("a turn");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the agent takes its prompt");

    let stale = setup
        .ok(
            "threads_interrupt",
            json!({"thread_id": target, "turn_id": "turn_gone", "force": true}),
        )
        .await;
    assert_eq!(stale["stopped"], false);
    assert_eq!(stale["reason"], "turn_ended");
    assert!(manager.turn_in_flight(&setup.target).await);

    let stopped = setup
        .ok(
            "threads_interrupt",
            json!({"thread_id": target, "turn_id": turn, "force": true}),
        )
        .await;
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert_eq!(stopped["forced"], true);
    assert!(manager.turn_in_flight(&setup.caller).await);
    setup.stop().await;
}

#[tokio::test]
async fn several_threads_start_in_one_checkout_and_cannot_coordinate_themselves() {
    let setup = Setup::idle().await;
    let launched = setup
        .ok(
            "threads_launch_many",
            json!({
                "project": "api",
                "threads": [
                    {"prompt": "Write the docs"},
                    {"prompt": "Review the plan", "runtime_mode": "plan"}
                ]
            }),
        )
        .await;
    assert_eq!(launched["failed"], json!([]));
    let started = launched["started"].as_array().expect("started");
    assert_eq!(started.len(), 2);
    assert!(
        started
            .iter()
            .all(|row| row["workspace_path"] == json!(setup.folder))
    );
    assert_eq!(started[0]["runtime_mode"], "full_access");
    assert_eq!(started[1]["runtime_mode"], "plan");

    let first = ThreadId::new(started[0]["thread_id"].as_str().expect("id"));
    let scope = McpScope::harness(HarnessKind::ClaudeCode, setup.host.clone(), Some(first));
    let refused = setup
        .provider
        .call_coordination(&scope, "threads_list", &json!({}))
        .await
        .expect_err("a launched thread reaches no other");
    assert!(refused.message.contains("an agent started this thread"));

    let elsewhere = setup
        .refused("threads_launch", json!({"prompt": "go", "project": "/etc"}))
        .await;
    assert!(elsewhere.contains("no registered project"), "{elsewhere}");
    setup.stop().await;
}

#[tokio::test]
async fn a_launched_thread_is_told_an_agent_wrote_its_prompt() {
    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let setup = Setup::new(harness).await;
    setup.settle(&setup.caller).await;
    setup.settle(&setup.target).await;
    let launched = setup
        .ok("threads_launch", json!({"prompt": "Write the docs"}))
        .await;
    let row = &launched["started"][0];
    // The title is the task, not the line that says who asked for it.
    assert_eq!(row["title"], "Write the docs");
    let id = ThreadId::new(row["thread_id"].as_str().expect("id"));
    setup.settle(&id).await;
    let prompt = prompts.get().pop().expect("the prompt");
    assert!(
        prompt.contains("[Message from the agent in rein thread \"Coordinate the release\""),
        "{prompt}"
    );
    assert!(prompt.contains(setup.caller.as_str()), "{prompt}");
    assert!(
        prompt.contains("not from the person]\n\nWrite the docs"),
        "{prompt}"
    );
    setup.stop().await;
}

#[tokio::test]
async fn a_subagent_this_thread_and_another_computer_are_out_of_reach() {
    let setup = Setup::idle().await;
    let mut request = new_thread(&setup.host, &setup.folder, "A child's task");
    request.parent_thread_id = Some(setup.target.clone());
    let child = setup
        .provider
        .manager
        .create_thread(request)
        .await
        .expect("child")
        .thread_id;
    let listed = setup.ok("threads_list", json!({})).await;
    assert!(!ids(&listed, "threads").contains(&child.to_string()));
    for name in [
        "threads_read",
        "threads_wait",
        "threads_interrupt",
        "threads_send",
    ] {
        let mut args = json!({"thread_id": child});
        if name == "threads_send" {
            args["message"] = json!("hello");
        }
        setup.refused(name, args).await;
    }
    let own = setup
        .refused("threads_interrupt", json!({"thread_id": setup.caller}))
        .await;
    assert!(own.contains("this thread"), "{own}");
    let remote = setup
        .refused("threads_list", json!({"machine": "other-pc"}))
        .await;
    assert!(remote.contains("no computer named other-pc"), "{remote}");
    setup.stop().await;
}
