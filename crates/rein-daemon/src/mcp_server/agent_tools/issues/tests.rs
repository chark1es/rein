//! Reach and argument rules, then whole calls over a mock GitHub, Linear and
//! Jira.

use async_trait::async_trait;
use chrono::Utc;
use rein_protocol::jira::{JiraAccount, JiraProject, JiraProjectBinding};
use rein_protocol::{
    ForgeAccount, ForgeCredentialSource, ForgeIssuePerson, ForgeLabel, HostId, LinearAccount,
};
use wiremock::matchers::{body_json, body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::issue_links::{IssueThreadSink, TrackerIssueSource};
use crate::jira::JiraService;
use crate::journal::SqliteJournal;

const LINEAR_ID: &str = "0b1c2d3e-4f50-4617-8899-aabbccddeeff";

fn repo(forge: ForgeKind, base_url: &str, owner: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.into(),
        owner: owner.into(),
        repo: "widget".into(),
    }
}

fn github(owner: &str) -> ForgeRepoRef {
    repo(ForgeKind::GitHub, "https://github.com", owner)
}

fn remote(name: &str, repo: ForgeRepoRef) -> ForgeRemote {
    ForgeRemote {
        remote: name.into(),
        url: format!("{}.git", repo.web_url()),
        repo,
    }
}

fn team() -> LinearProjectTeam {
    LinearProjectTeam {
        project_id: "proj_1".into(),
        account_id: "lin_1".into(),
        team_id: "team_1".into(),
        team_key: "ENG".into(),
        team_name: "Engineering".into(),
    }
}

const JIRA_SITE: &str = "https://acme.atlassian.net";

fn jira_binding(service_desk: bool) -> JiraProjectBinding {
    JiraProjectBinding {
        project_id: "proj_1".into(),
        account_id: "jira_1".into(),
        project: JiraProject {
            id: "10000".into(),
            key: "OPS".into(),
            name: "Operations".into(),
            service_desk,
        },
    }
}

fn bound() -> Bound {
    Bound {
        site: JIRA_SITE.into(),
        binding: jira_binding(true),
    }
}

fn record(scope: IssueScope, issue_id: &str, identifier: Option<&str>) -> IssueLinkRecord {
    IssueLinkRecord {
        thread_id: ThreadId::new("th_1"),
        account_id: "acct_linked".into(),
        scope,
        issue_id: issue_id.into(),
        identifier: identifier.map(Into::into),
        title: None,
        linked_at: Utc::now(),
    }
}

fn wanted(issue: &str) -> Wanted {
    Wanted::parse(issue, None).unwrap()
}

fn number(number: u32, repository: Option<&str>) -> Wanted {
    Wanted::Number {
        number,
        repository: repository.map(Into::into),
    }
}

#[test]
fn every_name_has_one_strict_definition() {
    let tools = definitions();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, NAMES);
    let mut read_only = Vec::new();
    for tool in &tools {
        assert_eq!(tool.input_schema["additionalProperties"], false);
        for field in tool.input_schema["required"].as_array().unwrap() {
            assert!(
                tool.input_schema["properties"]
                    .get(field.as_str().unwrap())
                    .is_some(),
                "{} requires an unknown {field}",
                tool.name
            );
        }
        if tool
            .annotations
            .as_ref()
            .is_some_and(|hints| hints.read_only_hint == Some(true))
        {
            read_only.push(tool.name.as_str());
        }
    }
    assert_eq!(
        read_only,
        [
            "list_issues",
            "issue_read",
            "list_thread_issues",
            "list_issue_filters"
        ]
    );
}

#[test]
fn an_issue_is_named_the_way_people_write_it() {
    assert_eq!(wanted("12"), number(12, None));
    assert_eq!(wanted(" #12 "), number(12, None));
    assert_eq!(wanted("acme/widget#12"), number(12, Some("acme/widget")));
    assert_eq!(
        Wanted::parse("12", Some("upstream")).unwrap(),
        number(12, Some("upstream"))
    );
    assert_eq!(wanted("eng-7"), Wanted::Key("ENG-7".into()));
    assert_eq!(wanted(LINEAR_ID), Wanted::Key(LINEAR_ID.into()));
    assert_eq!(
        wanted("https://linear.app/acme/issue/ENG-7/rate-limit?x=1"),
        Wanted::Key("ENG-7".into())
    );
    let url = "https://github.com/acme/widget/issues/12#issuecomment-3";
    assert_eq!(wanted(url), Wanted::Url(url.into()));

    for bad in ["", "0", "#", "widget", "acme/widget#x", "-1", "7-ENG"] {
        assert!(Wanted::parse(bad, None).is_err(), "{bad:?} parsed");
    }
    // Two different repositories, or one beside an address that has its own.
    assert!(Wanted::parse("acme/widget#12", Some("acme/other")).is_err());
    assert!(Wanted::parse(url, Some("acme/widget")).is_err());
}

#[test]
fn an_issue_address_is_read_in_each_forges_own_shape() {
    let cases = [
        (
            github("acme"),
            "https://github.com/Acme/widget/issues/12?x=1#c",
            Some(12),
        ),
        // A pull request's address is not an issue's.
        (
            github("acme"),
            "https://github.com/acme/widget/pull/12",
            None,
        ),
        (
            github("acme"),
            "https://github.com/acme/widget-two/issues/12",
            None,
        ),
        (
            repo(ForgeKind::GitLab, "https://gitlab.com", "acme/team"),
            "https://gitlab.com/acme/team/widget/-/work_items/4",
            Some(4),
        ),
        (
            repo(ForgeKind::Gitea, "https://gitea.com", "acme"),
            "https://gitea.com/acme/widget/issues/9/",
            Some(9),
        ),
        (
            repo(
                ForgeKind::AzureDevOps,
                "https://dev.azure.com/acme",
                "Platform Team",
            ),
            "https://dev.azure.com/acme/Platform%20Team/_workitems/edit/21",
            Some(21),
        ),
    ];
    for (repo, url, expected) in cases {
        assert_eq!(number_in(&repo, url), expected, "{url}");
    }
}

#[test]
fn a_tool_reaches_only_the_threads_own_trackers_and_links() {
    let mut reach = Reach {
        remotes: vec![remote("origin", github("acme"))],
        team: Some(team()),
        jira: None,
        linked: Vec::new(),
    };
    let target = |account: Option<&str>, owner: &str, number| Target::Forge {
        account: account.map(Into::into),
        repo: github(owner),
        number,
    };
    assert_eq!(
        reach.resolve(&wanted("12")).unwrap(),
        target(None, "acme", 12)
    );
    assert_eq!(
        reach.resolve(&wanted("ENG-7")).unwrap(),
        Target::Linear {
            account: "lin_1".into(),
            team_id: "team_1".into(),
            issue_id: "ENG-7".into(),
        }
    );
    for outside in [
        "other/widget#12",
        "https://github.com/other/widget/issues/12",
        "OPS-7",
    ] {
        let error = reach.resolve(&wanted(outside)).unwrap_err();
        assert!(error.message.contains("outside this thread"), "{error:?}");
    }

    // Linked, the same issues are within reach, with the account that read
    // them.
    reach.linked = vec![
        record(
            IssueScope::Forge {
                repo: github("other"),
            },
            "12",
            None,
        ),
        record(
            IssueScope::Linear {
                team_id: "team_ops".into(),
            },
            LINEAR_ID,
            Some("OPS-7"),
        ),
    ];
    assert_eq!(
        reach.resolve(&wanted("other/widget#12")).unwrap(),
        target(Some("acct_linked"), "other", 12)
    );
    assert_eq!(
        reach.resolve(&wanted("OPS-7")).unwrap(),
        Target::Linear {
            account: "acct_linked".into(),
            team_id: "team_ops".into(),
            issue_id: LINEAR_ID.into(),
        }
    );
    // A bare number still means the workspace's own repository.
    assert_eq!(
        reach.resolve(&wanted("12")).unwrap(),
        target(None, "acme", 12)
    );
}

#[test]
fn a_bare_number_is_not_guessed_between_two_remotes() {
    let mut reach = Reach {
        remotes: vec![
            remote("origin", github("fork")),
            remote("upstream", github("acme")),
        ],
        ..Reach::default()
    };
    let error = reach.resolve(&wanted("12")).unwrap_err();
    assert!(error.message.contains("more than one"), "{error:?}");
    assert!(reach.resolve(&number(12, Some("upstream"))).is_ok());

    // One linked issue with that number settles it; two do not.
    let linked = |owner: &str| {
        record(
            IssueScope::Forge {
                repo: github(owner),
            },
            "12",
            None,
        )
    };
    reach.linked = vec![linked("acme")];
    assert!(matches!(
        reach.resolve(&wanted("12")).unwrap(),
        Target::Forge { repo, .. } if repo.owner == "acme"
    ));
    reach.linked.push(linked("fork"));
    let error = reach.resolve(&wanted("12")).unwrap_err();
    assert!(error.message.contains("several linked"), "{error:?}");
}

#[test]
fn a_tracker_is_never_guessed_between_a_forge_and_linear() {
    let both = Reach {
        remotes: vec![remote("origin", github("acme"))],
        team: Some(team()),
        jira: None,
        linked: Vec::new(),
    };
    let error = both.place(None, None, true).unwrap_err();
    assert!(error.message.contains("`tracker`"), "{error:?}");
    assert_eq!(
        both.place(Some(Tracker::Linear), None, true).unwrap(),
        Place::Linear(team())
    );
    assert_eq!(
        both.place(None, Some("origin"), false).unwrap(),
        Place::Forge(github("acme"))
    );
    assert!(
        both.place(Some(Tracker::Linear), Some("origin"), false)
            .is_err()
    );
    assert!(both.place(None, Some("elsewhere"), false).is_err());

    // Bitbucket has no issue tracker, so its project's Linear team is the
    // only one there is.
    let bitbucket = Reach {
        remotes: vec![remote(
            "origin",
            repo(ForgeKind::Bitbucket, "https://bitbucket.org", "acme"),
        )],
        team: Some(team()),
        jira: None,
        linked: Vec::new(),
    };
    assert_eq!(
        bitbucket.place(None, None, true).unwrap(),
        Place::Linear(team())
    );

    // In a fork a new issue goes to `origin`; a list asks which.
    let fork = Reach {
        remotes: vec![
            remote("origin", github("fork")),
            remote("upstream", github("acme")),
        ],
        ..Reach::default()
    };
    assert_eq!(
        fork.place(None, None, true).unwrap(),
        Place::Forge(github("fork"))
    );
    assert!(fork.place(None, None, false).is_err());
    assert!(Reach::default().place(None, None, false).is_err());
}

#[test]
fn a_long_comment_page_is_handed_out_in_parts_without_losing_any() {
    let items: Vec<Value> = (0..30)
        .map(|index| json!({"comment_id": index, "body": "x".repeat(3_000)}))
        .collect();
    let mut seen = Vec::new();
    let mut cursor: Option<String> = Some("0:7".into());
    let mut parts = 0;
    while let Some(at) = cursor {
        let (skip, page) = split_cursor(Some(&at)).unwrap();
        if page != Some("7") {
            assert_eq!(
                (skip, page),
                (0, Some("8")),
                "then the provider's next page"
            );
            break;
        }
        let part = comments_value(items.clone(), skip, page, Some("8"));
        assert!(part.to_string().len() < DISCUSSION_CHARS + 5_000);
        seen.extend(
            part["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["comment_id"].as_u64().unwrap()),
        );
        cursor = part["next_cursor"].as_str().map(Into::into);
        parts += 1;
        assert!(parts < 10, "the cursor always moves on");
    }
    assert_eq!(seen, (0..30).collect::<Vec<u64>>());
    assert!(parts > 1);

    assert_eq!(split_cursor(None).unwrap(), (0, None));
    assert_eq!(split_cursor(Some("5:")).unwrap(), (5, None));
    assert!(split_cursor(Some("7")).is_err());
    assert!(comments_value(Vec::new(), 0, None, None)["next_cursor"].is_null());
}

#[test]
fn names_the_tracker_dropped_are_reported() {
    let summary = ForgeIssueSummary {
        repo: github("acme"),
        number: 1,
        title: "Fix".into(),
        state: ForgeIssueState::Open,
        author: "alice".into(),
        labels: vec![ForgeLabel {
            name: "Bug".into(),
            color: None,
        }],
        assignees: vec![ForgeIssuePerson {
            login: "bob".into(),
            name: None,
        }],
        comment_count: 0,
        updated_at: None,
        web_url: String::new(),
    };
    let stored = ForgeIssue {
        summary,
        body: String::new(),
        created_at: None,
        closed_at: None,
        close_reason: None,
        linked_pull_requests: Vec::new(),
    };
    let wanted = NewIssue {
        title: "Fix".into(),
        labels: vec![" bug ".into(), "ui".into()],
        assignees: vec!["Bob".into(), "carol".into()],
        ..NewIssue::default()
    };
    assert_eq!(left_out(&wanted, &stored), vec!["ui", "carol"]);
}

// ---------------------------------------------------------------------------
// Whole calls
// ---------------------------------------------------------------------------

struct OneThread;

#[async_trait]
impl IssueThreadSink for OneThread {
    async fn thread_title(&self, thread_id: &ThreadId) -> Option<String> {
        (thread_id.as_str() == "th_1").then(|| "Fix flicker".into())
    }
}

/// A fork checkout registered as a project, over one mock server that plays
/// both GitHub and Linear.
struct Rig {
    server: MockServer,
    forge: Arc<ForgeService>,
    linear: Arc<LinearService>,
    links: Arc<IssueLinkService>,
    project: Project,
    _data: tempfile::TempDir,
    _checkout: tempfile::TempDir,
}

fn git(folder: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(folder)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?}");
}

impl Rig {
    async fn new(with_team: bool) -> Self {
        Self::open(with_team, None).await
    }

    /// With `OPS` as the project's Jira project, in a service desk or not.
    async fn with_jira(service_desk: bool) -> Self {
        Self::open(false, Some(service_desk)).await
    }

    async fn open(with_team: bool, service_desk: Option<bool>) -> Self {
        let server = MockServer::start().await;
        let data = tempfile::tempdir().unwrap();
        let write = |name: &str, value: Value| {
            std::fs::write(data.path().join(name), value.to_string()).unwrap();
        };
        let account = ForgeAccount {
            account_id: "acct_1".into(),
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            username: Some("alice".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        write(crate::forge::ACCOUNTS_FILE, json!([account]));
        write(
            crate::forge::HOSTS_FILE,
            json!({"hosts": [{"host": "github.com", "forge": "github", "base_url": server.uri()}]}),
        );
        let connection = LinearAccount {
            account_id: "lin_1".into(),
            name: "Acme".into(),
            email: None,
            created_at: Utc::now(),
        };
        write(crate::linear::ACCOUNTS_FILE, json!([connection]));
        if with_team {
            write(crate::linear::PROJECTS_FILE, json!([team()]));
        }
        let jira_account = JiraAccount {
            account_id: "jira_1".into(),
            site: JIRA_SITE.into(),
            email: "alice@example.test".into(),
            name: "Alice Example".into(),
            created_at: Utc::now(),
        };
        write(crate::jira::ACCOUNTS_FILE, json!([jira_account]));
        if let Some(service_desk) = service_desk {
            write(
                crate::jira::PROJECTS_FILE,
                json!([jira_binding(service_desk)]),
            );
        }
        for token in [
            "forge-token-acct_1",
            "linear-token-lin_1",
            "jira-token-jira_1",
        ] {
            rein_transport::keys::write_secret_file(&data.path().join(token), b"test-token")
                .unwrap();
        }
        let forge = ForgeService::open(data.path()).unwrap();
        forge.shutdown();
        let linear =
            LinearService::open_with_endpoint(data.path(), &format!("{}/graphql", server.uri()))
                .unwrap();
        let jira = JiraService::open_with_endpoint(data.path(), Some(&server.uri())).unwrap();
        let links = IssueLinkService::new(
            Arc::new(SqliteJournal::in_memory().await.unwrap()),
            Arc::new(
                TrackerIssueSource::new(Arc::clone(&forge), Arc::clone(&linear)).with_jira(jira),
            ),
            Arc::new(OneThread),
        );
        let checkout = tempfile::tempdir().unwrap();
        git(checkout.path(), &["init", "--quiet"]);
        for (name, owner) in [("origin", "acme"), ("upstream", "parent")] {
            let url = format!("https://github.com/{owner}/widget.git");
            git(checkout.path(), &["remote", "add", name, &url]);
        }
        let project = Project {
            id: "proj_1".into(),
            host: HostId::new("host_test"),
            path: checkout.path().to_string_lossy().into_owned(),
            name: "widget".into(),
            created_at: Utc::now(),
            git: true,
            repo: None,
        };
        Self {
            server,
            forge,
            linear,
            links,
            project,
            _data: data,
            _checkout: checkout,
        }
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        let desk = Desk {
            forge: &self.forge,
            linear: &self.linear,
            links: &self.links,
            projects: vec![self.project.clone()],
            workspace: self.project.path.clone(),
            thread: ThreadId::new("th_1"),
        };
        desk.call(name, &args)
            .await
            .map(|result| result.structured_content.expect("structured"))
            .map_err(|error| error.message)
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.call(name, args).await {
            Ok(value) => panic!("{name} was not refused: {value}"),
            Err(error) => error,
        }
    }

    async fn get(&self, at: &str, value: Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .mount(&self.server)
            .await;
    }

    /// Answers one Linear document.
    async fn linear(&self, document: &str, data: Value) {
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_partial_json(json!({"query": document})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": data})))
            .mount(&self.server)
            .await;
    }

    /// The forge requests that would have changed something.
    async fn forge_writes(&self) -> Vec<String> {
        self.server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .filter(|request| request.method.as_str() != "GET" && request.url.path() != "/graphql")
            .map(|request| format!("{} {}", request.method, request.url.path()))
            .collect()
    }
}

fn github_issue(number: u32, state: &str) -> Value {
    json!({
        "number": number,
        "title": "Dark mode flickers",
        "state": state,
        "user": {"login": "alice"},
        "labels": [{"name": "bug", "color": "d73a4a"}],
        "assignees": [],
        "comments": 0,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "html_url": format!("https://github.com/acme/widget/issues/{number}"),
        "body": "The list flashes."
    })
}

#[tokio::test]
async fn a_filed_issue_is_linked_listed_and_unlinked() {
    let rig = Rig::new(false).await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/issues"))
        .and(body_json(json!({
            "title": "Dark mode flickers",
            "body": "The list flashes.",
            "labels": ["bug", "ui"]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(github_issue(31, "open")))
        .expect(1)
        .mount(&rig.server)
        .await;
    rig.get(
        "/api/v3/repos/acme/widget/issues/31",
        github_issue(31, "open"),
    )
    .await;

    let filed = rig
        .ok(
            "issue_create",
            json!({
                "title": "Dark mode flickers",
                "body": "The list flashes.",
                "labels": ["bug", "ui"]
            }),
        )
        .await;
    assert_eq!(filed["issue"]["issue"], "acme/widget#31");
    assert_eq!(filed["linked"], true);
    assert_eq!(filed["not_applied"], json!(["ui"]));

    let linked = rig.ok("list_thread_issues", json!({})).await;
    assert_eq!(linked["issues"][0]["issue"], "acme/widget#31");
    assert_eq!(linked["issues"][0]["state"], "open");

    let gone = rig
        .ok("unlink_issue", json!({"issue": "acme/widget#31"}))
        .await;
    assert_eq!(gone["unlinked"], "acme/widget#31");
    let linked = rig.ok("list_thread_issues", json!({})).await;
    assert_eq!(linked["issues"], json!([]));
    let again = rig
        .refused("unlink_issue", json!({"issue": "acme/widget#31"}))
        .await;
    assert!(again.contains("not linked"), "{again}");
}

#[tokio::test]
async fn an_issue_that_was_filed_but_not_linked_is_not_reported_as_a_failure() {
    let rig = Rig::new(false).await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(github_issue(31, "open")))
        .mount(&rig.server)
        .await;
    // Linking reads the issue once; nothing answers that read.
    let filed = rig
        .ok("issue_create", json!({"title": "Flicker", "body": ""}))
        .await;
    assert_eq!(filed["linked"], false);
    assert!(filed["link_error"].is_string(), "{filed}");
}

#[tokio::test]
async fn a_pull_requests_number_is_never_commented_on_or_closed() {
    let rig = Rig::new(false).await;
    let mut pull = github_issue(7, "open");
    pull["pull_request"] = json!({"url": "x"});
    rig.get("/api/v3/repos/acme/widget/issues/7", pull).await;
    for (tool, args) in [
        (
            "issue_comment",
            json!({"issue": "7", "repository": "origin", "body": "hi"}),
        ),
        (
            "issue_set_state",
            json!({"issue": "7", "repository": "origin", "state": "closed"}),
        ),
        ("link_issue", json!({"issue": "7", "repository": "origin"})),
    ] {
        let error = rig.refused(tool, args).await;
        assert!(error.contains("is a pull request"), "{tool}: {error}");
    }
    assert_eq!(rig.forge_writes().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_forks_parent_can_be_read_but_not_written_to() {
    let rig = Rig::new(false).await;
    rig.get(
        "/api/v3/repos/parent/widget/issues/4",
        github_issue(4, "open"),
    )
    .await;
    rig.get("/api/v3/repos/parent/widget/issues/4/comments", json!([]))
        .await;
    let read = rig
        .ok("issue_read", json!({"issue": "parent/widget#4"}))
        .await;
    assert_eq!(read["issue"]["title"], "Dark mode flickers");
    assert_eq!(read["comments"]["items"], json!([]));

    for (tool, args) in [
        (
            "issue_comment",
            json!({"issue": "parent/widget#4", "body": "hi"}),
        ),
        (
            "issue_set_state",
            json!({"issue": "parent/widget#4", "state": "closed"}),
        ),
        (
            "issue_create",
            json!({"title": "Hi", "body": "", "repository": "upstream"}),
        ),
    ] {
        let error = rig.refused(tool, args).await;
        assert!(error.contains("read-only"), "{tool}: {error}");
    }
    assert_eq!(rig.forge_writes().await, Vec::<String>::new());
}

#[tokio::test]
async fn closing_sends_the_reason_and_a_closed_issue_is_left_alone() {
    let rig = Rig::new(false).await;
    rig.get(
        "/api/v3/repos/acme/widget/issues/4",
        github_issue(4, "open"),
    )
    .await;
    rig.get(
        "/api/v3/repos/acme/widget/issues/5",
        github_issue(5, "closed"),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v3/repos/acme/widget/issues/4"))
        .and(body_json(
            json!({"state": "closed", "state_reason": "not_planned"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(github_issue(4, "closed")))
        .expect(1)
        .mount(&rig.server)
        .await;
    let closed = rig
        .ok(
            "issue_set_state",
            json!({"issue": "acme/widget#4", "state": "closed", "reason": "not_planned"}),
        )
        .await;
    assert_eq!(closed["changed"], true);
    assert_eq!(closed["issue"]["state"], "closed");
    let same = rig
        .ok(
            "issue_set_state",
            json!({"issue": "acme/widget#5", "state": "closed"}),
        )
        .await;
    assert_eq!(same["changed"], false);

    for args in [
        json!({"issue": "acme/widget#4", "state": "open", "reason": "completed"}),
        json!({"issue": "acme/widget#4", "state": "closed", "reason": "duplicate"}),
        json!({"issue": "acme/widget#4", "state": "closed", "duplicate_of": 3}),
        json!({"issue": "acme/widget#4", "state": "closed", "extra": true}),
    ] {
        rig.refused("issue_set_state", args).await;
    }
    assert_eq!(rig.forge_writes().await.len(), 1);
}

#[tokio::test]
async fn a_saved_filter_lists_and_the_calls_own_arguments_win() {
    let rig = Rig::new(false).await;
    rig.forge
        .issue_filters()
        .save(None, "Crashes", ForgeIssueFilter::Closed, Some("crash"))
        .unwrap();
    let filters = rig.ok("list_issue_filters", json!({})).await;
    assert_eq!(
        filters["filters"],
        json!([{"name": "Crashes", "filter": "closed", "query": "crash"}])
    );
    for (terms, number) in [
        ("repo:acme/widget is:issue is:closed crash", 8),
        ("repo:acme/widget is:issue is:open crash", 9),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v3/search/issues"))
            .and(query_param("q", terms))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"items": [github_issue(number, "open")]})),
            )
            .mount(&rig.server)
            .await;
    }
    let base = json!({"repository": "origin", "saved_filter": "crashes"});
    let listed = rig.ok("list_issues", base.clone()).await;
    assert_eq!(listed["issues"][0]["issue"], "acme/widget#8");
    let mut changed = base;
    changed["filter"] = json!("open");
    let listed = rig.ok("list_issues", changed).await;
    assert_eq!(listed["issues"][0]["issue"], "acme/widget#9");

    let error = rig
        .refused(
            "list_issues",
            json!({"repository": "origin", "saved_filter": "nope"}),
        )
        .await;
    assert!(error.contains("Crashes"), "{error}");
}

fn linear_issue(team: &str) -> Value {
    json!({"issue": {
        "id": LINEAR_ID,
        "identifier": "ENG-7",
        "title": "Rate limit the import",
        "description": "Imports hammer the API.",
        "updatedAt": "2026-06-02T00:00:00Z",
        "url": "https://linear.app/acme/issue/ENG-7",
        "state": {"name": "In Progress", "type": "started"},
        "team": {"id": team, "key": "ENG"},
        "assignee": null,
        "labels": {"nodes": []}
    }})
}

#[tokio::test]
async fn a_linear_issue_is_linked_by_its_own_id_and_removed_by_its_name() {
    let rig = Rig::new(true).await;
    rig.linear(
        rein_forge::issues::LINEAR_DETAIL_QUERY,
        linear_issue("team_1"),
    )
    .await;
    let linked = rig.ok("link_issue", json!({"issue": "ENG-7"})).await;
    assert_eq!(linked["issue"]["issue"], "ENG-7");
    assert_eq!(linked["issue"]["state"], "open");
    let records = rig.links.records(&ThreadId::new("th_1")).await.unwrap();
    assert_eq!(records[0].issue_id, LINEAR_ID);
    rig.ok(
        "unlink_issue",
        json!({"issue": "https://linear.app/acme/issue/ENG-7/rate-limit"}),
    )
    .await;
    let records = rig.links.records(&ThreadId::new("th_1")).await.unwrap();
    assert!(records.is_empty());
}

#[tokio::test]
async fn a_linear_issue_of_another_team_is_refused() {
    let rig = Rig::new(true).await;
    rig.linear(
        rein_forge::issues::LINEAR_DETAIL_QUERY,
        linear_issue("team_2"),
    )
    .await;
    // The id says nothing about the team, so only the read can tell.
    for (tool, args) in [
        ("issue_read", json!({"issue": LINEAR_ID})),
        ("issue_comment", json!({"issue": LINEAR_ID, "body": "hi"})),
        (
            "issue_set_state",
            json!({"issue": LINEAR_ID, "state": "closed"}),
        ),
        ("link_issue", json!({"issue": LINEAR_ID})),
    ] {
        let error = rig.refused(tool, args).await;
        assert!(error.contains("another Linear team"), "{tool}: {error}");
    }
}

#[tokio::test]
async fn a_linear_team_no_project_uses_is_read_only() {
    let rig = Rig::new(true).await;
    rig.linear(
        rein_forge::issues::LINEAR_DETAIL_QUERY,
        linear_issue("team_1"),
    )
    .await;
    rig.ok("link_issue", json!({"issue": "ENG-7"})).await;
    // The person detaches the team; the link stays and can still be read.
    rig.linear.set_project_team("proj_1", None).await.unwrap();
    let read = rig.ok("issue_read", json!({"issue": "ENG-7"})).await;
    assert_eq!(read["issue"]["workflow_state"], "In Progress");
    let error = rig
        .refused("issue_comment", json!({"issue": "ENG-7", "body": "hi"}))
        .await;
    assert!(error.contains("read-only"), "{error}");
}

// ---------------------------------------------------------------------------
// Jira
// ---------------------------------------------------------------------------

#[test]
fn a_jira_issue_is_named_by_its_key_or_any_address_it_is_open_on() {
    let jira = |key: &str| Wanted::Jira {
        site: JIRA_SITE.into(),
        key: key.into(),
    };
    for url in [
        "https://acme.atlassian.net/browse/OPS-7",
        "https://acme.atlassian.net/browse/ops-7?focusedCommentId=1",
        "https://acme.atlassian.net/jira/software/projects/OPS/boards/1?selectedIssue=OPS-7",
        "https://acme.atlassian.net/jira/servicedesk/projects/OPS/queues/custom/2/OPS-7",
    ] {
        assert_eq!(wanted(url), jira("OPS-7"), "{url}");
    }
    assert_eq!(wanted("my_ops-7"), Wanted::Key("MY_OPS-7".into()));
    // A look-alike host is only an address nobody here owns.
    let other = "https://acme.atlassian.net.example.test/browse/OPS-7";
    assert_eq!(wanted(other), Wanted::Url(other.into()));
}

#[test]
fn a_jira_key_reaches_only_the_threads_jira_project() {
    let mut reach = Reach {
        jira: Some(bound()),
        ..Reach::default()
    };
    let target = |id: &str| {
        Target::Jira(JiraTarget {
            account: "jira_1".into(),
            jira_project_id: "10000".into(),
            issue_id: id.into(),
        })
    };
    for named in ["OPS-7", "https://acme.atlassian.net/browse/OPS-7"] {
        assert_eq!(reach.resolve(&wanted(named)).unwrap(), target("OPS-7"));
    }
    for outside in ["HR-7", "https://other.atlassian.net/browse/OPS-7"] {
        let error = reach.resolve(&wanted(outside)).unwrap_err();
        assert!(error.message.contains("outside this thread"), "{error:?}");
    }
    assert_eq!(reach.place(None, None, true).unwrap(), Place::Jira(bound()));

    // A Linear team with the same key is not guessed against.
    let mut ops = team();
    ops.team_key = "OPS".into();
    reach.team = Some(ops);
    let error = reach.resolve(&wanted("OPS-7")).unwrap_err();
    assert!(error.message.contains("web address"), "{error:?}");
    assert!(reach.place(None, None, true).is_err());
    assert_eq!(
        reach.place(Some(Tracker::Jira), None, true).unwrap(),
        Place::Jira(bound())
    );
}

const REPLY: &str = "/rest/servicedeskapi/request/10001/comment";
const JIRA_COMMENTS: &str = "/rest/api/3/issue/10001/comment";
const JIRA_MOVES: &str = "/rest/api/3/issue/10001/transitions";

/// Plays `OPS-1`, by its key and its id.
async fn jira_desk(service_desk: bool) -> Rig {
    let rig = Rig::with_jira(service_desk).await;
    let kind = if service_desk {
        "service_desk"
    } else {
        "software"
    };
    let issue = json!({"id": "10001", "key": "OPS-1", "fields": {
        "summary": "Printer is on fire",
        "status": {"name": "To Do", "statusCategory": {"key": "new"}},
        "issuetype": {"name": "Task"},
        "project": {"id": "10000", "key": "OPS", "projectTypeKey": kind},
        "labels": []
    }});
    for name in ["OPS-1", "10001"] {
        rig.get(&format!("/rest/api/3/issue/{name}"), issue.clone())
            .await;
        rig.get(
            &format!("/rest/api/3/issue/{name}/comment"),
            json!({"comments": [], "total": 0}),
        )
        .await;
        rig.get(
            &format!("/rest/api/3/issue/{name}/transitions"),
            json!({"transitions": [
                {"id": "31", "name": "Resolve", "to": {"name": "Resolved", "statusCategory": {"key": "done"}}},
                {"id": "41", "name": "Decline", "to": {"name": "Declined", "statusCategory": {"key": "done"}}}
            ]}),
        )
        .await;
    }
    rig
}

impl Rig {
    async fn post(&self, at: &str, status: u16, body: Value) {
        Mock::given(method("POST"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&self.server)
            .await;
    }
}

#[tokio::test]
async fn an_agent_must_say_who_reads_a_service_desk_comment() {
    let rig = jira_desk(true).await;
    let error = rig
        .refused("issue_comment", json!({"issue": "OPS-1", "body": "Hi"}))
        .await;
    assert!(error.contains("internal or public"), "{error}");
    for bad in ["customer", ""] {
        rig.refused(
            "issue_comment",
            json!({"issue": "OPS-1", "body": "Hi", "visibility": bad}),
        )
        .await;
    }
    assert_eq!(rig.forge_writes().await, Vec::<String>::new());

    Mock::given(method("POST"))
        .and(path(REPLY))
        .and(body_json(json!({"body": "Hi", "public": false})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "7", "public": false})))
        .expect(1)
        .mount(&rig.server)
        .await;
    let posted = rig
        .ok(
            "issue_comment",
            json!({"issue": "OPS-1", "body": "Hi", "visibility": "internal"}),
        )
        .await;
    assert_eq!(posted["comment"]["visibility"], "internal");
    assert_eq!(rig.forge_writes().await, vec![format!("POST {REPLY}")]);
}

#[tokio::test]
async fn a_refused_internal_comment_stays_unposted() {
    let rig = jira_desk(true).await;
    rig.post(REPLY, 403, json!({"errorMessage": "Not an agent"}))
        .await;
    rig.post(JIRA_COMMENTS, 201, json!({"id": "8"})).await;
    let error = rig
        .refused(
            "issue_comment",
            json!({"issue": "OPS-1", "body": "Secret", "visibility": "internal"}),
        )
        .await;
    assert!(error.contains("not posted"), "{error}");
    assert_eq!(rig.forge_writes().await, vec![format!("POST {REPLY}")]);
}

#[tokio::test]
async fn visibility_is_refused_where_there_is_only_one_audience() {
    let rig = jira_desk(false).await;
    rig.get(
        "/api/v3/repos/acme/widget/issues/4",
        github_issue(4, "open"),
    )
    .await;
    for issue in ["OPS-1", "acme/widget#4"] {
        let error = rig
            .refused(
                "issue_comment",
                json!({"issue": issue, "body": "Secret", "visibility": "internal"}),
            )
            .await;
        assert!(error.contains("Nothing was posted"), "{issue}: {error}");
    }
    assert_eq!(rig.forge_writes().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_jira_issue_is_linked_and_moved_only_where_it_was_told() {
    let rig = jira_desk(true).await;
    let linked = rig.ok("link_issue", json!({"issue": "OPS-1"})).await;
    assert_eq!(linked["issue"]["issue"], "OPS-1");
    let records = rig.links.records(&ThreadId::new("th_1")).await.unwrap();
    assert_eq!(records[0].issue_id, "10001");

    rig.post(JIRA_MOVES, 204, Value::Null).await;
    let read = rig.ok("issue_read", json!({"issue": "OPS-1"})).await;
    assert_eq!(
        read["issue"]["can_move_to"],
        json!(["Resolved", "Declined"])
    );
    for (args, said) in [
        (json!({"state": "closed"}), "Resolved, Declined"),
        (json!({"state": "open", "status": "Resolved"}), "a closed"),
        (
            json!({"state": "closed", "reason": "not_planned"}),
            "no close reason",
        ),
    ] {
        let mut args = args;
        args["issue"] = json!("OPS-1");
        let error = rig.refused("issue_set_state", args).await;
        assert!(error.contains(said), "{error}");
    }
    assert_eq!(rig.forge_writes().await, Vec::<String>::new());
    let moved = rig
        .ok(
            "issue_set_state",
            json!({"issue": "OPS-1", "state": "closed", "status": "resolved"}),
        )
        .await;
    assert_eq!(moved["changed"], true);
    assert_eq!(rig.forge_writes().await, vec![format!("POST {JIRA_MOVES}")]);
}
