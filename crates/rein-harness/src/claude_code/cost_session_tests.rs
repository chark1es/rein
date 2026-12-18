//! The cost total a Claude session's process leaves is where the next process
//! that resumes the session counts from (t3code #44311).

use std::collections::BTreeMap;
use std::path::Path;

use futures::StreamExt;
use rein_protocol::RuntimeMode;

use super::*;

pub(super) fn spec(workspace: &Path, resume_id: Option<&str>) -> SessionSpec {
    SessionSpec {
        session_instructions: None,
        prompt_suggestions: None,
        effort_named: false,
        workspace: workspace.to_path_buf(),
        model: "claude-sonnet-5-5".into(),
        runtime_mode: RuntimeMode::FullAccess,
        reasoning_effort: None,
        fast: false,
        resume_id: resume_id.map(str::to_owned),
        native_fork: false,
        native_fork_turn: None,
        mcp_endpoint: None,
        env_overrides: BTreeMap::new(),
        attachments: Vec::new(),
        agent_id: None,
        rewind: None,
    }
}

/// A CLI of `version` that reports `session` and one result per running
/// total, then exits.
#[cfg(unix)]
fn cli(
    directory: &Path,
    name: &str,
    version: &str,
    session: &str,
    totals: &[f64],
) -> HarnessInstall {
    let path = directory.join(name);
    let mut body = format!(
        "#!/bin/sh\nprintf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{session}\",\"model\":\"m\",\"claude_code_version\":\"{version}\"}}'\n"
    );
    for total in totals {
        body.push_str(&format!(
            "printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":10,\"num_turns\":1,\"session_id\":\"{session}\",\"total_cost_usd\":{total},\"usage\":{{\"input_tokens\":3,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":100,\"output_tokens\":20}}}}'\n"
        ));
    }
    body.push_str("exit 0\n");
    crate::test_scripts::write_script(&path, &body);
    HarnessInstall {
        path,
        version: version.into(),
    }
}

/// Runs one process to its end and returns the cost of each turn it
/// completed.
#[cfg(unix)]
async fn turn_costs(harness: &ClaudeCodeHarness, spec: SessionSpec) -> Vec<u64> {
    let mut session = harness.start_session(spec).await.expect("start");
    let mut events = session.events();
    let mut costs = Vec::new();
    let collect = async {
        while let Some(event) = events.next().await {
            if let HarnessEvent::TurnCompleted { usage, .. } = event {
                costs.push(usage.cost_micros);
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), collect)
        .await
        .expect("the stream ends once the CLI exits");
    drop(events);
    session.shutdown().await.expect("shutdown");
    costs
}

/// A harness whose processes share one anchor store, each run by its own
/// fake CLI.
#[cfg(unix)]
fn harness_for(install: HarnessInstall, anchors: &cost::CostAnchors) -> ClaudeCodeHarness {
    ClaudeCodeHarness {
        install: Some(install),
        cost_anchors: anchors.clone(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_thread_costs_what_the_cli_spent_across_turns_and_resumes() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let anchors = cost::CostAnchors::default();

    // Two turns in one process: the sum is the last running total.
    let first = cli(
        workspace.path(),
        "first",
        "2.1.352",
        "sess-a",
        &[0.0069405249999999995, 0.007485454999999999],
    );
    let costs = turn_costs(&harness_for(first, &anchors), spec(workspace.path(), None)).await;
    assert_eq!(costs, vec![6_941, 544]);
    assert_eq!(costs.iter().sum::<u64>(), 7_485);

    // The idle session's process ended; the next turn resumes it, and Claude
    // Code restored the session's total (recorded on 2.1.352).
    let resumed = cli(
        workspace.path(),
        "resumed",
        "2.1.352",
        "sess-a",
        &[0.018338155000000002],
    );
    let costs = turn_costs(
        &harness_for(resumed, &anchors),
        spec(workspace.path(), Some("sess-a")),
    )
    .await;
    assert_eq!(costs, vec![10_853], "only the resumed turn's own spend");
}

#[cfg(unix)]
#[tokio::test]
async fn a_resume_rein_has_no_anchor_for_leaves_the_turn_to_the_price_table() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let anchors = cost::CostAnchors::default();
    // The daemon restarted: the session's earlier turns are in the total.
    let resumed = cli(
        workspace.path(),
        "resumed",
        "2.1.352",
        "sess-b",
        &[0.9, 0.95],
    );
    let costs = turn_costs(
        &harness_for(resumed, &anchors),
        spec(workspace.path(), Some("sess-b")),
    )
    .await;
    assert_eq!(costs, vec![0, 50_000]);
}

#[cfg(unix)]
#[tokio::test]
async fn an_older_cli_restarts_its_total_on_resume() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let anchors = cost::CostAnchors::default();
    anchors.set("sess-c", 500_000);
    let resumed = cli(workspace.path(), "old", "2.1.111", "sess-c", &[0.02]);
    let costs = turn_costs(
        &harness_for(resumed, &anchors),
        spec(workspace.path(), Some("sess-c")),
    )
    .await;
    assert_eq!(costs, vec![20_000]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_fork_does_not_borrow_its_sources_anchor() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let anchors = cost::CostAnchors::default();
    anchors.set("sess-d", 10_000);
    let forked = cli(workspace.path(), "fork", "2.1.352", "sess-e", &[0.05, 0.06]);
    let mut fork = spec(workspace.path(), Some("sess-d"));
    fork.native_fork = true;
    let costs = turn_costs(&harness_for(forked, &anchors), fork).await;
    assert_eq!(costs, vec![0, 10_000]);
    // The fork's own total is kept under its own session.
    assert_eq!(anchors.get("sess-e"), Some(60_000));
    assert_eq!(anchors.get("sess-d"), Some(10_000));
}
