use super::*;
use rein_protocol::{HarnessKind, HostId, SubagentCredential, SubagentState};

fn run(dir: &Path, args: &[&str]) -> String {
    let identity = ["-c", "user.name=Test", "-c", "user.email=t@example.invalid"];
    git::run_with_timeout(dir, identity.iter().chain(args), GIT_LIMIT).unwrap()
}

fn view(id: &str, branch: Option<&str>, workspace: &Path) -> SubagentView {
    SubagentView {
        subagent_id: SubagentId::new(id),
        parent_thread_id: ThreadId::new("th_parent"),
        child_thread_id: Some(ThreadId::new("th_child")),
        task: id.into(),
        harness: HarnessKind::ClaudeCode,
        host: HostId::new("host_laptop"),
        model: "default".into(),
        isolation: match branch {
            Some(_) => SubagentIsolation::Worktree,
            None => SubagentIsolation::Shared,
        },
        workspace_path: workspace.display().to_string(),
        branch: branch.map(str::to_owned),
        depth: 1,
        state: SubagentState::Completed,
        agent_state: rein_protocol::AgentState::Done,
        progress: Default::default(),
        budget: Default::default(),
        context: Default::default(),
        credential: SubagentCredential {
            label: String::new(),
            shared_with_parent: false,
        },
        created_at: chrono::Utc::now(),
        started_at: None,
        finished_at: Some(chrono::Utc::now()),
        result: None,
        remote: None,
        nested: None,
        launch: Default::default(),
    }
}

fn on(name: &str, subagents: Vec<SubagentView>) -> SubagentRemote {
    SubagentRemote {
        machine_id: None,
        machine_name: name.into(),
        reachable: false,
        last_seen: None,
        native_subagents: Vec::new(),
        subagents,
    }
}

/// A repository on `main` with one branch that holds nothing new, one pushed
/// and one only here.
fn repository() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    run(dir, &["init", "-b", "main"]);
    run(dir, &["commit", "--allow-empty", "-m", "base"]);
    run(dir, &["branch", "merged"]);
    for branch in ["pushed", "local"] {
        run(dir, &["switch", "-c", branch, "main"]);
        run(dir, &["commit", "--allow-empty", "-m", branch]);
    }
    run(dir, &["update-ref", "refs/remotes/origin/pushed", "pushed"]);
    run(dir, &["switch", "main"]);
    tmp
}

fn settle(dir: &Path, children: Vec<SubagentView>) -> Vec<SubagentView> {
    let repos = children
        .iter()
        .filter(|view| view.branch.is_some())
        .map(|view| (view.subagent_id.to_string(), dir.to_owned()))
        .collect();
    Gathered {
        children,
        natives: Vec::new(),
        omitted: 0,
        repos,
        home: on("Laptop", Vec::new()),
        redactor: Arc::default(),
    }
    .settle(dir)
    .children
}

fn landing(view: &SubagentView) -> &SubagentLanding {
    view.result.as_ref().unwrap().landing.as_ref().unwrap()
}

#[test]
fn thread_move_finds_where_each_branch_landed() {
    let repo = repository();
    let dir = repo.path();
    let children = settle(
        dir,
        vec![
            view("merged", Some("merged"), dir),
            view("pushed", Some("pushed"), dir),
            view("local", Some("local"), dir),
            view("gone", Some("gone"), dir),
            view("shared", None, dir),
        ],
    );
    let states: Vec<State> = children.iter().map(|view| landing(view).state).collect();
    assert_eq!(
        states,
        [
            State::InThread,
            State::Pushed,
            State::LeftBehind,
            State::Missing,
            State::InThread
        ]
    );
    assert_eq!(
        landing(&children[1]).remote_ref.as_deref(),
        Some("origin/pushed")
    );
    let tip = run(dir, &["rev-parse", "local"]);
    assert_eq!(landing(&children[2]).commit.as_deref(), Some(tip.as_str()));
    assert_eq!(landing(&children[2]).computer, "Laptop");
}

#[test]
fn thread_move_never_reads_another_computers_folder_as_its_own() {
    let repo = repository();
    let dir = repo.path();
    let mut child = view("remote", None, dir);
    // The nested one's folder has the same path there as the thread's here.
    child.remote = Some(on("Studio", vec![view("nested", None, dir)]));
    let children = settle(dir, vec![child]);
    let nested = &children[0].remote.as_ref().unwrap().subagents[0];
    for view in [&children[0], nested] {
        assert_eq!(landing(view).state, State::Unknown);
        assert_eq!(landing(view).computer, "Studio");
    }
}

#[test]
fn thread_move_checks_an_earlier_landing_again() {
    let repo = repository();
    let dir = repo.path();
    let again = |commit: String, state| {
        let mut child = view("old", Some("anything"), dir);
        child.remote = Some(on("Studio", Vec::new()));
        child.result.get_or_insert_default().landing = Some(SubagentLanding {
            state,
            commit: Some(commit),
            remote_ref: None,
            computer: "Studio".into(),
        });
        landing(&settle(dir, vec![child])[0]).state
    };
    let merged = run(dir, &["rev-parse", "merged"]);
    // Merged since the first move.
    assert_eq!(again(merged, State::LeftBehind), State::InThread);
    // A commit this repository does not have.
    let absent = "a".repeat(40);
    assert_eq!(again(absent.clone(), State::LeftBehind), State::LeftBehind);
    assert_eq!(again(absent, State::InThread), State::Unknown);
}

#[test]
fn thread_move_records_cannot_be_followed_up() {
    assert!(refuse_carried(&SubagentId::new("sa_moved_0_th_1")).is_err());
    assert!(refuse_carried(&SubagentId::new_uuid_v7()).is_ok());
}
