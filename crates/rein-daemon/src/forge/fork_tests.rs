//! A fork's one-click pull request, against real repositories and a fake
//! GitHub: the branch is pushed to the fork and the request opens on the
//! main project with the fork owner's head, as GitHub's own flow does.

use std::path::{Path, PathBuf};

use rein_protocol::{ForgeKind, ForgePrFilter, ForgeRepoRef, GitTarget};
use serde_json::json;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{ForgeService, pinned_open};
use rein_forge::Forge;

const PARENT_URL: &str = "https://github.com/acme/parent.git";
const FORK_URL: &str = "https://github.com/alice/fork.git";

fn hosts() -> rein_forge::ForgeHosts {
    let mut hosts = rein_forge::ForgeHosts::empty();
    hosts.insert("github.com", ForgeKind::GitHub, "https://github.com");
    hosts
}

fn github(owner: &str, repo: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: "https://github.com".into(),
        owner: owner.into(),
        repo: repo.into(),
    }
}

fn run(cwd: Option<&Path>, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    if let Some(cwd) = cwd {
        command.arg("-C").arg(cwd);
    }
    let output = command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A checkout with two local bare remotes standing in for the main project
/// and the fork. Their GitHub URLs are rewritten to the bare paths, so git
/// never leaves the machine while every URL rein reads still names GitHub.
struct Fork {
    _dirs: Vec<tempfile::TempDir>,
    work: PathBuf,
    parent: PathBuf,
    fork: PathBuf,
}

impl Fork {
    fn new() -> Self {
        let work = tempfile::tempdir().expect("work");
        let parent = tempfile::tempdir().expect("parent");
        let fork = tempfile::tempdir().expect("fork");
        for bare in [parent.path(), fork.path()] {
            run(
                None,
                &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
            );
        }
        let repo = Self {
            work: work.path().to_path_buf(),
            parent: parent.path().to_path_buf(),
            fork: fork.path().to_path_buf(),
            _dirs: vec![work, parent, fork],
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.name", "rein test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        for (url, bare) in [(PARENT_URL, &repo.parent), (FORK_URL, &repo.fork)] {
            repo.git(&[
                "config",
                &format!("url.file://{}.insteadOf", bare.display()),
                url,
            ]);
        }
        std::fs::write(repo.work.join("a.txt"), "one\n").expect("write");
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "-qm", "Initial commit"]);
        // Both projects start with the same main, as a fresh fork does.
        for bare in [&repo.parent, &repo.fork] {
            repo.git(&["push", "-q", &format!("file://{}", bare.display()), "main"]);
        }
        repo
    }

    /// `origin` fetches the main project and pushes to the fork.
    fn via_pushurl() -> Self {
        let repo = Self::new();
        repo.git(&["remote", "add", "origin", PARENT_URL]);
        repo.git(&["remote", "set-url", "--push", "origin", FORK_URL]);
        repo.git(&["fetch", "-q", "origin"]);
        repo.git(&["remote", "set-head", "origin", "main"]);
        repo.feature();
        repo
    }

    /// `origin` is the fork; `upstream` is the main project.
    fn via_upstream_remote() -> Self {
        let repo = Self::new();
        repo.git(&["remote", "add", "origin", FORK_URL]);
        repo.git(&["remote", "add", "upstream", PARENT_URL]);
        for remote in ["origin", "upstream"] {
            repo.git(&["fetch", "-q", remote]);
            repo.git(&["remote", "set-head", remote, "main"]);
        }
        repo.feature();
        repo
    }

    fn feature(&self) {
        self.git(&["switch", "-q", "-c", "feature"]);
        std::fs::write(self.work.join("a.txt"), "two\n").expect("write");
        self.git(&["commit", "-qam", "Grow the widget"]);
    }

    fn git(&self, args: &[&str]) -> String {
        run(Some(&self.work), args)
    }

    fn bare_head(bare: &Path, branch: &str) -> Option<String> {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(bare)
            .args(["rev-parse", "--verify", "--quiet", branch])
            .output()
            .expect("rev-parse");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn status(&self) -> rein_protocol::GitThreadStatus {
        let mut status = crate::git_actions::status_blocking(&self.work).expect("status");
        if let Some(target) = status.push_target.as_mut() {
            crate::git_actions::resolve_push_repo(&self.work, target, &hosts());
        }
        status
    }

    /// The pin a client sends, from the status it decided on.
    fn pin(&self) -> GitTarget {
        let target = self.status().push_target.expect("a push target");
        GitTarget {
            branch: target.branch.clone(),
            push_remote: Some(target.remote.clone()),
            push_url: Some(target.url.clone()),
            base_repo: Some(
                target
                    .pr_base
                    .map(|base| base.repo)
                    .or(target.repo)
                    .expect("a forge repository"),
            ),
        }
    }
}

/// Opens the pinned request against a fake GitHub that expects it on the
/// main project with an owner-qualified head.
async fn open_into_parent(repo: &Fork) {
    let pin = repo.pin();
    let plan = pinned_open(&repo.work, pin.base_repo.as_ref(), &pin, &hosts()).expect("plan");
    assert_eq!(plan.repo, github("acme", "parent"));
    assert_eq!(plan.head_repo, Some(github("alice", "fork")));
    assert_eq!(plan.push_remote, "origin");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/parent/pulls"))
        .and(body_json(json!({
            "title": "Grow the widget",
            "body": "Grows the widget.",
            "head": "alice:feature",
            "base": "main",
            "draft": false,
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 9,
            "title": "Grow the widget",
            "state": "open",
            "draft": false,
            "user": {"login": "alice"},
            "head": {"ref": "feature", "sha": "abc123"},
            "base": {"ref": "main", "sha": "def456"},
            "updated_at": "2024-05-01T12:00:00Z",
            "html_url": "https://github.com/acme/parent/pull/9",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = rein_forge::GitHubClient::new(&server.uri(), "", 120).expect("client");
    let data = tempfile::tempdir().expect("data dir");
    let service = ForgeService::open(data.path()).expect("forge service");
    service.shutdown();
    let pr = service
        .open_pr_until(
            &repo.work,
            plan.repo.clone(),
            &plan.push_remote,
            plan.head_repo.as_ref(),
            "Grow the widget",
            "Grows the widget.",
            "main",
            false,
            &client,
            crate::git_actions::Deadline::after(crate::git_actions::OPEN_PR_BUDGET),
        )
        .await
        .expect("open");
    assert_eq!(pr.summary.number, 9);
    let head = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(
        Fork::bare_head(&repo.fork, "feature").as_deref(),
        Some(head.as_str()),
        "the branch was pushed to the fork"
    );
    assert_eq!(
        Fork::bare_head(&repo.parent, "feature"),
        None,
        "nothing was pushed to the main project"
    );
}

#[tokio::test]
async fn a_fork_through_pushurl_opens_its_pull_request_on_the_main_project() {
    let repo = Fork::via_pushurl();
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    let base = target.pr_base.expect("the main project is the base");
    assert_eq!(base.remote, "origin");
    assert_eq!(base.repo, github("acme", "parent"));
    assert_eq!(base.default_branch.as_deref(), Some("main"));
    assert_eq!(base.ahead_of_default, Some(1));
    open_into_parent(&repo).await;
}

#[tokio::test]
async fn a_fork_with_an_upstream_remote_opens_its_pull_request_on_the_main_project() {
    let repo = Fork::via_upstream_remote();
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.remote, "origin");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    // The fork's own default branch decides the "push to main?" question.
    assert_eq!(target.default_branch.as_deref(), Some("main"));
    let base = target.pr_base.expect("the main project is the base");
    assert_eq!(base.remote, "upstream");
    assert_eq!(base.repo, github("acme", "parent"));
    assert_eq!(base.default_branch.as_deref(), Some("main"));
    assert_eq!(base.ahead_of_default, Some(1));
    open_into_parent(&repo).await;
}

#[tokio::test]
async fn a_repository_that_is_not_a_fork_opens_on_its_own_repository() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", FORK_URL]);
    repo.git(&["fetch", "-q", "origin"]);
    repo.git(&["remote", "set-head", "origin", "main"]);
    repo.feature();
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    assert_eq!(target.pr_base, None);
    let pin = repo.pin();
    assert_eq!(pin.base_repo, Some(github("alice", "fork")));
    let plan = pinned_open(&repo.work, pin.base_repo.as_ref(), &pin, &hosts()).expect("plan");
    assert_eq!(plan.repo, github("alice", "fork"));
    assert_eq!(plan.head_repo, None, "the head is the plain branch name");
}

/// The open request is looked up on the main project, by the fork's head,
/// which is how the chain finds a request opened in a browser.
#[tokio::test]
async fn the_open_request_for_a_forks_branch_is_found_on_the_main_project() {
    let repo = Fork::via_upstream_remote();
    let pin = repo.pin();
    let plan = pinned_open(&repo.work, pin.base_repo.as_ref(), &pin, &hosts()).expect("plan");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/parent/pulls"))
        .and(query_param("head", "alice:feature"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "number": 9,
            "title": "Grow the widget",
            "state": "open",
            "draft": false,
            "user": {"login": "alice"},
            "head": {"ref": "feature", "sha": "abc123"},
            "base": {"ref": "main", "sha": "def456"},
            "updated_at": "2024-05-01T12:00:00Z",
            "html_url": "https://github.com/acme/parent/pull/9",
        }])))
        .expect(1)
        .mount(&server)
        .await;
    let client = rein_forge::GitHubClient::new(&server.uri(), "", 120).expect("client");
    let page = client
        .list_prs(
            &plan.repo,
            &ForgePrFilter::ByBranch {
                branch: pin.branch.clone(),
                owner: plan.head_repo.as_ref().map(|fork| fork.owner.clone()),
            },
            1,
        )
        .await
        .expect("list");
    assert_eq!(
        page.prs.iter().map(|pr| pr.number).collect::<Vec<_>>(),
        vec![9]
    );
}

#[tokio::test]
async fn a_pinned_open_is_refused_when_the_upstream_url_changes() {
    let repo = Fork::via_upstream_remote();
    let pin = repo.pin();
    repo.git(&[
        "remote",
        "set-url",
        "upstream",
        "https://github.com/other/parent.git",
    ]);
    let error = pinned_open(&repo.work, pin.base_repo.as_ref(), &pin, &hosts())
        .expect_err("the upstream moved");
    let text = error.to_string();
    assert!(
        text.contains("other/parent") && text.contains("acme/parent"),
        "the refusal names both repositories: {text}"
    );

    // The same with `pushurl`: the push URL is unchanged, but the remote now
    // fetches another project, so the request would open elsewhere.
    let repo = Fork::via_pushurl();
    let pin = repo.pin();
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/other/parent.git",
    ]);
    pinned_open(&repo.work, pin.base_repo.as_ref(), &pin, &hosts())
        .expect_err("the fetch URL moved");

    // Removing the upstream makes it a plain repository: still refused, as
    // the request would now open on the fork.
    let repo = Fork::via_upstream_remote();
    let pin = repo.pin();
    repo.git(&["remote", "remove", "upstream"]);
    pinned_open(&repo.work, pin.base_repo.as_ref(), &pin, &hosts())
        .expect_err("the upstream is gone");
}

/// A client older than `base_repo` sends no base: the request opens on the
/// push repository, exactly as before.
#[tokio::test]
async fn a_pin_without_a_base_repository_opens_on_the_push_repository() {
    let repo = Fork::via_upstream_remote();
    let mut pin = repo.pin();
    pin.base_repo = None;
    let fork = github("alice", "fork");
    let plan = pinned_open(&repo.work, Some(&fork), &pin, &hosts()).expect("plan");
    assert_eq!(plan.repo, fork);
    assert_eq!(plan.head_repo, None);
}
