use super::*;
use rein_protocol::{HarnessKind, SubagentIsolation, SubagentLandingState, SubagentNested};
use serde_json::json;

const TOKEN: &str = "ghp_0123456789abcdefghijABCDEFGHIJ012345";

/// A finished child as this computer's own record has it.
pub(crate) fn child(id: &str, text: &str) -> SubagentView {
    let at = Utc::now();
    SubagentView {
        subagent_id: SubagentId::new(id),
        parent_thread_id: ThreadId::new("th_old"),
        child_thread_id: Some(ThreadId::new("th_child")),
        task: format!("task of {id}"),
        harness: HarnessKind::Codex,
        host: HostId::new("host_laptop"),
        model: "gpt-5".into(),
        isolation: SubagentIsolation::Worktree,
        workspace_path: "/home/someone/.rein/subagents/x/worktree".into(),
        branch: Some("rein/sa-1".into()),
        depth: 1,
        state: SubagentState::Completed,
        agent_state: AgentState::Done,
        progress: Default::default(),
        budget: Default::default(),
        context: Default::default(),
        credential: SubagentCredential {
            label: "CLIProxyAPI: work".into(),
            shared_with_parent: true,
        },
        created_at: at,
        started_at: Some(at),
        finished_at: Some(at),
        result: Some(SubagentResult {
            text: text.into(),
            landing: Some(SubagentLanding {
                state: SubagentLandingState::LeftBehind,
                commit: Some("a".repeat(40)),
                remote_ref: None,
                computer: "Laptop".into(),
            }),
            ..SubagentResult::default()
        }),
        remote: None,
        nested: None,
        launch: SubagentLaunch {
            request_id: Some("req".into()),
            mode: Some(rein_protocol::RuntimeMode::FullAccess),
            ..Default::default()
        },
    }
}

pub(crate) fn native(id: &str, status: NativeSubagentStatus) -> NativeSubagent {
    NativeSubagent {
        task_id: id.into(),
        tool_call_id: Some("call".into()),
        title: "Explore".into(),
        prompt: Some("look".into()),
        agent_type: None,
        model: None,
        status,
        background: true,
        depth: 1,
        parent_task_id: None,
        started_at: Utc::now(),
        finished_at: None,
        activity: Some("reading".into()),
        tool_uses: 2,
        tokens: 10,
        summary: Some("found it".into()),
        harness: None,
        session_id: Some("session".into()),
    }
}

fn home() -> SubagentRemote {
    SubagentRemote {
        machine_id: Some("machine_laptop".into()),
        machine_name: "Laptop".into(),
        reachable: true,
        last_seen: None,
        native_subagents: Vec::new(),
        subagents: Vec::new(),
    }
}

pub(crate) fn collect(children: Vec<SubagentView>, natives: Vec<NativeSubagent>) -> Work {
    Work::collect(children, natives, 0, &home(), &Redactor::new())
}

#[test]
fn thread_move_work_drops_local_facts_and_secrets() {
    let mut view = child("sa_1", &format!("done with {TOKEN}"));
    view.task = format!("use {TOKEN}");
    let work = collect(
        vec![view],
        vec![native("agent_1", NativeSubagentStatus::Running)],
    );
    let sent = serde_json::to_string(&work).unwrap();
    for hidden in [
        TOKEN,
        "/home/someone",
        "CLIProxyAPI",
        "full_access",
        "\"req\"",
        "\"session\"",
        "reading",
    ] {
        assert!(!sent.contains(hidden), "{hidden} travelled: {sent}");
    }
    let view = &work.children[0];
    assert_eq!(view.state, SubagentState::Completed);
    assert_eq!(view.remote.as_ref().unwrap().machine_name, "Laptop");
    assert!(!view.remote.as_ref().unwrap().reachable);
    assert_eq!(work.natives[0].status, NativeSubagentStatus::Stopped);
}

#[test]
fn thread_move_work_leaves_out_running_children_and_keeps_nested_ones() {
    let mut running = child("sa_run", "");
    running.state = SubagentState::Running;
    let mut parent = child("sa_1", "done");
    parent.nested = Some(SubagentNested {
        native_subagents: vec![native("agent_1", NativeSubagentStatus::Completed)],
        subagents: vec![child("sa_2", "nested report")],
    });
    let work = collect(vec![running, parent], vec![]);
    assert_eq!((work.children.len(), work.omitted), (1, 1));
    let remote = work.children[0].remote.as_ref().unwrap();
    assert_eq!(remote.native_subagents.len(), 1);
    assert_eq!(remote.subagents.len(), 1);
    // It ran on the same computer as the child it is nested in.
    assert!(remote.subagents[0].remote.is_none());
    assert!(work.note("Laptop").unwrap().contains("nested report"));
}

#[test]
fn thread_move_work_stays_within_its_budget() {
    // Characters JSON escapes, so the encoded size counts, not the text's.
    let text = "\"\\é".repeat(40_000);
    let children = (0..MAX_CHILDREN + 6)
        .map(|n| child(&format!("sa_{n}"), &text))
        .collect();
    let mut work = collect(children, vec![]);
    assert_eq!((work.children.len(), work.omitted), (MAX_CHILDREN, 6));
    work.fit(MAX_WORK_BYTES);
    assert!(serde_json::to_vec(&work).unwrap().len() <= MAX_WORK_BYTES);
    assert!(!work.is_empty());
    let report = &work.children[0].result.as_ref().unwrap().text;
    assert!(report.ends_with(SHORTENED));
    assert!(work.note("Laptop").unwrap().len() <= MAX_NOTE);
    // The newest are kept.
    work.fit(8 * 1024);
    assert!(work.children[0].task.ends_with("sa_0"));
    work.fit(0);
    assert!(work.is_empty());
    assert_eq!(work.note("Laptop"), None);
}

#[test]
fn thread_move_work_from_a_peer_is_checked_again() {
    let redactor = Redactor::new();
    let mut raw = serde_json::to_value(collect(vec![child("sa_1", "ok")], vec![])).unwrap();
    raw["children"][0]["task"] = json!(format!("keep {TOKEN}"));
    raw["children"][0]["result"]["landing"]["state"] = json!("a_future_state");
    raw["children"][0]["result"]["landing"]["commit"] = json!("--not-a-commit");
    // A record from a newer rein, and one that claims to be running.
    raw["children"]
        .as_array_mut()
        .unwrap()
        .push(json!({"new": 1}));
    let mut running = serde_json::to_value(child("sa_2", "")).unwrap();
    running["state"] = json!("running");
    raw["children"].as_array_mut().unwrap().push(running);
    let work = Work::receive(raw, &redactor);
    assert_eq!((work.children.len(), work.omitted), (1, 2));
    assert!(!work.children[0].task.contains(TOKEN));
    let landing = work.children[0].result.as_ref().unwrap().landing.as_ref();
    assert_eq!(landing.unwrap().state, SubagentLandingState::Unknown);
    assert_eq!(landing.unwrap().commit, None);
    for junk in [
        json!(null),
        json!("text"),
        json!([1]),
        json!({"children": 3}),
    ] {
        assert!(Work::receive(junk, &redactor).is_empty());
    }
}

#[test]
fn thread_move_work_gets_ids_of_the_new_thread() {
    let thread = ThreadId::new("th_new_1");
    let work = collect(
        vec![child("sa_1", "newest"), child("sa_2", "oldest")],
        vec![native("agent_1", NativeSubagentStatus::Completed)],
    );
    let events = work.into_events(&thread, &TurnId::new("turn_1"));
    let views: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::SubagentFinished { subagent, .. } => Some(subagent),
            _ => None,
        })
        .collect();
    assert_eq!(views[0].result.as_ref().unwrap().text, "oldest");
    assert_ne!(views[0].subagent_id, views[1].subagent_id);
    for view in views {
        assert_eq!(view.parent_thread_id, thread);
        assert_eq!(thread_of(&view.subagent_id), Some(thread.clone()));
        assert!(crate::subagents::worktree::canonical_id(view.subagent_id.as_str()).is_err());
    }
    assert!(matches!(
        events.last(),
        Some(Event::NativeSubagentUpdated { .. })
    ));
    assert_eq!(thread_of(&SubagentId::new_uuid_v7()), None);
}
