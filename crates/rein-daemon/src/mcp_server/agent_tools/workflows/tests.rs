//! The workflow tools over a real workflow service and thread manager.

use std::sync::Arc;
use std::time::Duration;

use rein_mcp::provider::ToolProvider;
use rein_protocol::mcp::AgentCapability;
use rein_protocol::{HarnessKind, ThreadId, WorkflowSettings};

use super::super::environment::tests::Setup;
use super::*;
use crate::threads::SystemClock;
use crate::workflows::ManagerAgentHost;

/// Waits for a signal and then stops, naming what it got.
const DEPLOY: &str = r#"
version = 2
title = "Deploy"
tags = ["app"]
[[payload]]
name = "tag"
required = true
[[steps]]
id = "live"
kind = "signal"
signal = "deploy.finished"
fields = { url = "string", healthy = "boolean", note = "string?" }
[[steps]]
kind = "stop"
reason = "{{payload.tag}} is at {{steps.live.payload.url}}"
"#;

fn question(extra: &str) -> String {
    format!(
        "version = 1\n[[steps]]\nid = \"ok\"\nkind = \"ask\"\ntitle = \"Publish?\"\nchoices = [\"Yes\", \"No\"]\n{extra}[[steps]]\nkind = \"stop\"\nreason = \"ok was {{{{steps.ok.status}}}}\"\n"
    )
}

fn token() -> String {
    format!("ghp_{}", "a".repeat(40))
}

struct Office {
    setup: Setup,
    workflows: Arc<WorkflowService>,
}

impl Office {
    async fn new() -> Self {
        let mut setup = Setup::new(None).await;
        let agents = ManagerAgentHost::new(
            Arc::clone(&setup.provider.manager),
            setup.scope.machine.clone(),
        );
        let workflows = Arc::new(
            WorkflowService::for_tests(setup.dir.path(), Arc::new(agents), Arc::new(SystemClock))
                .await,
        );
        setup.provider.workflows = Some(Arc::clone(&workflows));
        let office = Self { setup, workflows };
        office.labs(true).await;
        office
    }

    async fn labs(&self, enabled: bool) {
        self.workflows
            .set_settings(WorkflowSettings { enabled })
            .await
            .expect("switch");
    }

    async fn write(&self, name: &str, source: &str) {
        std::fs::write(self.workflows.dir().join(format!("{name}.toml")), source)
            .expect("definition");
        self.workflows.rescan_for_tests().await;
    }

    async fn call(&self, name: &str, args: Value) -> Result<CallToolResult, ToolError> {
        self.setup
            .provider
            .call_workflows(&self.setup.scope, name, &args)
            .await
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
            .await
            .unwrap_or_else(|error| panic!("{name}: {}", error.message))
            .structured_content
            .expect("structured")
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.call(name, args).await {
            Ok(result) => panic!("{name} was not refused: {:?}", result.structured_content),
            Err(error) => error.message,
        }
    }

    async fn start(&self, workflow: &str, payload: Value) -> String {
        let started = self
            .ok(
                "workflow_start",
                json!({"workflow": workflow, "payload": payload}),
            )
            .await;
        started["run"]["run_id"].as_str().expect("id").to_owned()
    }

    /// Reads the run until it has `status`.
    async fn until(&self, run_id: &str, status: &str) -> Value {
        for _ in 0..1_000 {
            let read = self
                .ok("workflow_run_read", json!({"run_id": run_id}))
                .await;
            if read["run"]["status"] == status {
                return read;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("run {run_id} never became {status}");
    }

    async fn stop(self) {
        self.workflows.shutdown().await;
        self.setup.stop().await;
    }
}

#[test]
fn every_name_has_one_closed_definition_and_only_reads_say_so() {
    let tools = definitions();
    let defined: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(defined, NAMES);
    for tool in &tools {
        assert!(
            tool.description
                .as_ref()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let reads = matches!(
            tool.name.as_str(),
            "workflows_list"
                | "workflow_runs"
                | "workflow_run_read"
                | "workflow_values_list"
                | "workflow_value_read"
        );
        let hints = tool.annotations.clone().unwrap_or_default();
        assert_eq!(hints.read_only_hint == Some(true), reads, "{}", tool.name);
        let ends = matches!(
            tool.name.as_str(),
            "workflow_withdraw" | "workflow_cancel" | "workflow_value_delete"
        );
        assert_eq!(hints.destructive_hint == Some(true), ends, "{}", tool.name);
    }
}

#[test]
fn long_text_is_paged_and_cut_on_characters() {
    let text = "界".repeat(PAGE_CHARS + 3);
    let (first, next) = page(&text, 0);
    assert_eq!(first.chars().count(), PAGE_CHARS);
    assert_eq!(next, Some(PAGE_CHARS));
    assert_eq!(page(&text, PAGE_CHARS), ("界".repeat(3), None));
    assert_eq!(page("abc", 10), (String::new(), None));
    assert_eq!(tail("界面ab", 2), ("ab".to_owned(), false));
    assert_eq!(tail("ab", 2), ("ab".to_owned(), true));
}

#[tokio::test]
async fn the_tools_need_the_opt_in_labs_and_a_full_access_thread() {
    let office = Office::new().await;
    let provider = &office.setup.provider;
    let listed = || async {
        let tools = provider.list_tools(&office.setup.scope).await;
        NAMES
            .iter()
            .filter(|name| tools.iter().any(|tool| tool.name == **name))
            .count()
    };
    assert_eq!(listed().await, 0, "off until the person opts in");
    provider
        .settings
        .set_capability(AgentCapability::WorkflowActions, true)
        .expect("opt in");
    assert_eq!(listed().await, NAMES.len());

    office.labs(false).await;
    assert_eq!(listed().await, 0, "Labs is a second switch");
    for (name, args) in [
        ("workflows_list", json!({})),
        ("workflow_values_list", json!({"workflow": "w"})),
        ("workflow_start", json!({"workflow": "w"})),
        ("workflow_cancel", json!({"run_id": "wfr_1"})),
    ] {
        assert_eq!(office.refused(name, args).await, OFF, "{name}");
    }

    office.labs(true).await;
    let host = office.setup.scope.machine.clone();
    for scope in [
        McpScope::harness(
            HarnessKind::Codex,
            host.clone(),
            Some(office.setup.caller.clone()),
        ),
        McpScope::harness(
            HarnessKind::ClaudeCode,
            host,
            Some(ThreadId::new("thr_other")),
        ),
    ] {
        let error = provider
            .call_workflows(&scope, "workflows_list", &json!({}))
            .await
            .expect_err("another caller");
        assert!(error.message.contains("full-access"), "{}", error.message);
    }
    office.stop().await;
}

#[tokio::test]
async fn a_run_is_started_found_signalled_and_read() {
    let office = Office::new().await;
    office.write("deploy", DEPLOY).await;
    office.write("broken", "version = ").await;

    let listed = office.ok("workflows_list", json!({})).await;
    assert_eq!(listed["total"], 2);
    assert!(listed["workflows"][0]["error"].is_string(), "{listed}");
    assert!(listed["workflows"][1].get("steps").is_none());
    let one = office
        .ok("workflows_list", json!({"workflow": "deploy"}))
        .await;
    assert_eq!(one["workflow"]["payload"][0]["name"], "tag");
    assert_eq!(one["workflow"]["steps"][0]["kind"], "signal");

    let start = json!({
        "workflow": "deploy",
        "payload": {"tag": "v2"},
        "tags": ["nightly"],
        "subject": "app@v2",
        "idempotency_key": "build-7"
    });
    let first = office.ok("workflow_start", start.clone()).await;
    let run_id = first["run"]["run_id"].as_str().expect("id").to_owned();
    assert_eq!(first["run"]["trigger"], "agent");
    assert_eq!(first["run"]["tags"], json!(["app", "nightly"]));
    let again = office.ok("workflow_start", start).await;
    assert_eq!(again["run"]["run_id"], run_id.as_str());

    let waiting = office.until(&run_id, "waiting").await;
    assert_eq!(waiting["run"]["signal"]["name"], "deploy.finished");
    for (filter, found) in [
        (json!({"tags": ["nightly"], "active": true}), 1),
        (json!({"subject": "app@v2"}), 1),
        (json!({"subject": "app@v3"}), 0),
        (json!({"workflow": "broken"}), 0),
    ] {
        let runs = office.ok("workflow_runs", filter.clone()).await;
        assert_eq!(
            runs["runs"].as_array().expect("runs").len(),
            found,
            "{filter}"
        );
    }

    let signal = |payload: Value| json!({"run_id": run_id, "signal": "deploy.finished", "payload": payload, "signal_id": "s1"});
    for bad in [
        json!({"url": "https://example.com"}),
        json!({"url": "https://example.com", "healthy": "yes"}),
        json!({"url": "https://example.com", "healthy": true, "extra": 1}),
    ] {
        office.refused("workflow_signal", signal(bad)).await;
    }
    let sent = signal(json!({
        "url": "https://example.com",
        "healthy": true,
        "note": format!("made with {}", token())
    }));
    office.ok("workflow_signal", sent.clone()).await;
    office.ok("workflow_signal", sent).await;

    let done = office.until(&run_id, "stopped").await;
    assert_eq!(done["run"]["detail"], "v2 is at https://example.com");
    assert!(!done.to_string().contains(&token()), "{done}");
    let step = office
        .ok(
            "workflow_run_read",
            json!({"run_id": run_id, "step_id": "live"}),
        )
        .await;
    let output = step["step"]["output"].as_str().expect("output");
    assert!(output.contains("https://example.com"), "{output}");
    assert!(!output.contains(&token()), "{output}");
    assert!(step["step"]["next_offset"].is_null());

    office
        .refused("workflow_run_read", json!({"run_id": run_id, "offset": 5}))
        .await;
    office
        .refused(
            "workflow_run_read",
            json!({"run_id": run_id, "step_id": "gone"}),
        )
        .await;
    office
        .refused("workflow_run_read", json!({"run_id": "wfr_gone"}))
        .await;
    office.stop().await;
}

#[tokio::test]
async fn a_withdrawn_question_is_never_an_answer() {
    let office = Office::new().await;
    office.write("strict", &question("")).await;
    office
        .write(
            "easy",
            &question("timeout = \"1h\"\non_timeout = \"continue\"\n"),
        )
        .await;

    let strict = office.start("strict", json!({})).await;
    let asked = office.until(&strict, "waiting").await;
    assert_eq!(asked["run"]["question"]["step_id"], "ok");
    let withdraw = json!({"run_id": strict, "step_id": "ok", "reason": "Released by hand"});
    office
        .refused(
            "workflow_withdraw",
            json!({"run_id": strict, "step_id": "other"}),
        )
        .await;
    office
        .refused(
            "workflow_withdraw",
            json!({"run_id": strict, "step_id": "ok", "reason": "two\nlines"}),
        )
        .await;
    office.ok("workflow_withdraw", withdraw.clone()).await;
    let failed = office.until(&strict, "failed").await;
    assert_eq!(
        failed["steps"][0]["error"],
        "The question was withdrawn: Released by hand"
    );
    assert!(failed["steps"][0].get("output").is_none());
    office.refused("workflow_withdraw", withdraw).await;

    // Resuming asks the person again; only their answer moves it past.
    office
        .ok("workflow_resume", json!({"run_id": strict}))
        .await;
    office.until(&strict, "waiting").await;
    office
        .workflows
        .answer(&WorkflowRunId(strict.clone()), "ok", "Yes")
        .await
        .expect("the person answers");
    let done = office.until(&strict, "stopped").await;
    assert_eq!(done["run"]["detail"], "ok was succeeded");
    office
        .refused("workflow_resume", json!({"run_id": strict}))
        .await;

    // A file that carries on without an answer does so here too.
    let easy = office.start("easy", json!({})).await;
    office.until(&easy, "waiting").await;
    office
        .ok(
            "workflow_withdraw",
            json!({"run_id": easy, "step_id": "ok"}),
        )
        .await;
    let done = office.until(&easy, "stopped").await;
    assert_eq!(done["steps"][0]["status"], "skipped");
    assert_eq!(done["run"]["detail"], "ok was skipped");
    office.stop().await;
}

/// A withdrawal frees the run's slot, so the next run starts.
#[tokio::test]
async fn a_withdrawal_and_a_cancel_let_the_next_run_in() {
    let office = Office::new().await;
    office.write("strict", &question("")).await;
    let first = office.start("strict", json!({})).await;
    office.until(&first, "waiting").await;
    let second = office.start("strict", json!({})).await;
    let third = office.start("strict", json!({})).await;
    office.until(&second, "queued").await;
    office
        .ok(
            "workflow_withdraw",
            json!({"run_id": first, "step_id": "ok"}),
        )
        .await;
    office.until(&second, "waiting").await;
    let cancelled = office
        .ok("workflow_cancel", json!({"run_id": second}))
        .await;
    assert_eq!(cancelled["run"]["status"], "cancelled");
    office.until(&third, "waiting").await;
    office
        .refused("workflow_cancel", json!({"run_id": second}))
        .await;
    office
        .refused("workflow_resume", json!({"run_id": second}))
        .await;
    office.stop().await;
}

#[tokio::test]
async fn values_belong_to_one_workflow_and_hold_no_credentials() {
    let office = Office::new().await;
    for name in ["one", "two"] {
        office.write(name, &question("")).await;
    }
    for (key, value) in [("last/a", "1"), ("last/b", "2"), ("other", "3")] {
        office
            .ok(
                "workflow_value_set",
                json!({"workflow": "one", "key": key, "value": value}),
            )
            .await;
    }
    let read = |workflow: &str, key: &str| json!({"workflow": workflow, "key": key});
    let value = office
        .ok("workflow_value_read", read("one", "last/a"))
        .await;
    assert_eq!(value["value"], "1");
    assert_eq!(value["redacted"], false);
    assert_eq!(
        office
            .ok("workflow_value_read", read("two", "last/a"))
            .await["found"],
        false
    );
    assert_eq!(
        office
            .ok("workflow_values_list", json!({"workflow": "two"}))
            .await["total"],
        0
    );

    let page = office
        .ok(
            "workflow_values_list",
            json!({"workflow": "one", "limit": 2}),
        )
        .await;
    assert_eq!(page["total"], 3);
    assert_eq!(page["next_after"], "last/b");
    let rest = office
        .ok(
            "workflow_values_list",
            json!({"workflow": "one", "limit": 2, "after": "last/b"}),
        )
        .await;
    assert_eq!(rest["values"][0]["key"], "other");
    assert!(rest["next_after"].is_null());

    let deleted = office
        .ok("workflow_value_delete", read("one", "last/a"))
        .await;
    assert_eq!(deleted["deleted"], true);
    let deleted = office
        .ok("workflow_value_delete", read("one", "last/a"))
        .await;
    assert_eq!(deleted["deleted"], false);

    for bad in [
        json!({"workflow": "one", "key": "k", "value": token()}),
        json!({"workflow": "one", "key": "a b", "value": "x"}),
        json!({"workflow": "one", "key": "k", "value": "x".repeat(MAX_STORED_VALUE_BYTES + 1)}),
        json!({"workflow": "gone", "key": "k", "value": "x"}),
        json!({"workflow": "one", "key": "k", "value": 3}),
    ] {
        office.refused("workflow_value_set", bad).await;
    }

    // One something else stored is still masked on its way out.
    office
        .workflows
        .store_value("one", "raw", &format!("key {}", token()))
        .await
        .expect("store");
    let raw = office.ok("workflow_value_read", read("one", "raw")).await;
    assert_eq!(raw["redacted"], true);
    assert!(!raw.to_string().contains(&token()), "{raw}");
    let listed = office
        .ok("workflow_values_list", json!({"workflow": "one"}))
        .await;
    assert!(!listed.to_string().contains(&token()), "{listed}");
    office.stop().await;
}

#[tokio::test]
async fn arguments_are_closed_and_bounded() {
    let office = Office::new().await;
    office.write("deploy", DEPLOY).await;
    for (name, args) in [
        ("workflow_start", json!({"workflow": "deploy"})),
        ("workflow_start", json!({"workflow": "gone"})),
        ("workflow_start", json!({"workflow": " "})),
        (
            "workflow_start",
            json!({"workflow": "deploy", "payload": {"tag": "v1", "other": "x"}}),
        ),
        (
            "workflow_start",
            json!({"workflow": "deploy", "payload": {"tag": "v1"}, "tags": ["has space"]}),
        ),
        (
            "workflow_start",
            json!({"workflow": "deploy", "payload": {"tag": "v1"}, "definition": "x"}),
        ),
        ("workflow_runs", json!({"limit": 0})),
        ("workflow_runs", json!({"limit": MAX_RUNS + 1})),
        (
            "workflow_run_read",
            json!({"run_id": "x".repeat(ID_CHARS + 1)}),
        ),
        (
            "workflow_values_list",
            json!({"workflow": "deploy", "limit": 0}),
        ),
        ("workflow_answer", json!({"run_id": "wfr_1"})),
    ] {
        let message = office.refused(name, args.clone()).await;
        assert!(message.chars().count() <= TEXT_CHARS, "{name} {args}");
    }
    let runs = office.ok("workflow_runs", json!({})).await;
    assert_eq!(runs["runs"], json!([]), "nothing refused left a run");
    office.stop().await;
}
