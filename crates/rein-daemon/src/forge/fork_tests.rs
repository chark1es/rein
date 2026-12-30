//! A fork's one-click pull request, against real repositories and a fake
//! GitHub: the branch is pushed to the fork and the request opens on the
//! main project with the fork owner's head, as GitHub's own flow does.

use std::path::{Path, PathBuf};

use rein_protocol::{ForgeRepoInfo, ForgeRepoParent};

use rein_protocol::{ForgeKind, ForgePrFilter, ForgeRepoRef, GitTarget};
use serde_json::json;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{ForgeService, PinnedOpen, decide_open, pinned_workspace};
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

    /// The status with the fork Labs switch on, as the fork tests need.
    fn status(&self) -> rein_protocol::GitThreadStatus {
        self.status_with(true)
    }

    /// The status the daemon answers with the fork Labs switch `fork_prs`.
    fn status_with(&self, fork_prs: bool) -> rein_protocol::GitThreadStatus {
        let mut status = crate::git_actions::status_blocking(&self.work).expect("status");
        if let Some(target) = status.push_target.as_mut() {
            crate::git_actions::resolve_push_repo(&self.work, target, &hosts(), fork_prs);
        }
        status
    }

    /// The pin a client sends for a request on `base`, from the status it
    /// decided on.
    fn pin(&self, base: &ForgeRepoRef) -> GitTarget {
        let target = self.status().push_target.expect("a push target");
        GitTarget {
            head_commit: None,
            branch: target.branch.clone(),
            push_remote: Some(target.remote.clone()),
            push_url: Some(target.url.clone()),
            fetch_url: target.fetch_url.clone(),
            base_repo: Some(base.clone()),
        }
    }

    /// The daemon's decision for `pin`, with the forge's answer `info`.
    fn decide(
        &self,
        pin: &GitTarget,
        info: Option<&rein_protocol::ForgeRepoInfo>,
    ) -> Result<PinnedOpen, super::ForgeServiceError> {
        self.decide_with(pin, info, true)
    }

    /// [`Self::decide`] with the fork Labs switch `fork_prs`.
    fn decide_with(
        &self,
        pin: &GitTarget,
        info: Option<&rein_protocol::ForgeRepoInfo>,
        fork_prs: bool,
    ) -> Result<PinnedOpen, super::ForgeServiceError> {
        let pinned = pinned_workspace(&self.work, pin, &hosts(), fork_prs)?;
        decide_open(&pinned, pin.base_repo.as_ref(), pin, info, fork_prs)
    }
}

/// What the fake GitHub says about `alice/fork`: a fork of `acme/parent`.
fn fork_info(fork_default: &str, parent_default: &str) -> ForgeRepoInfo {
    ForgeRepoInfo {
        repo: github("alice", "fork"),
        default_branch: Some(fork_default.into()),
        parent: Some(ForgeRepoParent {
            repo: github("acme", "parent"),
            default_branch: Some(parent_default.into()),
        }),
    }
}

/// A repository the forge says is not a fork.
fn not_a_fork(repo: ForgeRepoRef) -> ForgeRepoInfo {
    ForgeRepoInfo {
        repo,
        default_branch: Some("main".into()),
        parent: None,
    }
}

/// A fake GitHub that answers `GET /repos/alice/fork` once (the daemon
/// keeps the answer) and opens a request on `acme/parent` from `alice:<head>`.
async fn fake_github(fork_default: &str, head: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/alice/fork"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "fork",
            "owner": {"login": "alice"},
            "fork": true,
            "default_branch": fork_default,
            "parent": {
                "name": "parent",
                "owner": {"login": "acme"},
                "default_branch": "main",
            },
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/parent/pulls"))
        .and(body_json(json!({
            "title": "Grow the widget",
            "body": "Grows the widget.",
            "head": format!("alice:{head}"),
            "head_repo": "fork",
            "base": "main",
            "draft": false,
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 9,
            "title": "Grow the widget",
            "state": "open",
            "draft": false,
            "user": {"login": "alice"},
            "head": {"ref": head, "sha": "abc123"},
            "base": {"ref": "main", "sha": "def456"},
            "updated_at": "2024-05-01T12:00:00Z",
            "html_url": "https://github.com/acme/parent/pull/9",
        })))
        .expect(1)
        .mount(&server)
        .await;
    server
}

/// The whole pinned open against the fake GitHub: the forge's answer for
/// the push repository (asked twice, fetched once), the decision, the push
/// to the fork and the request on the main project.
async fn open_into_parent(repo: &Fork, head: &str, fork_default: &str) {
    let server = fake_github(fork_default, head).await;
    let client = rein_forge::GitHubClient::new(&server.uri(), "", 120).expect("client");
    let data = tempfile::tempdir().expect("data dir");
    let service = ForgeService::open(data.path()).expect("forge service");
    service.shutdown();

    let generation = rein_protocol::ForgeAccount {
        account_id: "one".into(),
        base_url: "https://github.com".into(),
        forge: ForgeKind::GitHub,
        username: None,
        display_name: None,
        scopes: vec![],
        source: rein_protocol::ForgeCredentialSource::Pat,
        created_at: chrono::Utc::now(),
    };
    let other = rein_protocol::ForgeAccount {
        account_id: "two".into(),
        ..generation.clone()
    };
    service
        .accounts
        .write()
        .unwrap()
        .extend([generation.clone(), other.clone()]);
    service.clients.write().unwrap().insert(
        "one".into(),
        std::sync::Arc::new(rein_forge::GitHubClient::new(&server.uri(), "", 120).unwrap()),
    );
    // The button's forge lookup, then the open's own confirmation: one GET.
    let info = service
        .repo_info(Some("one"), &github("alice", "fork"))
        .await
        .expect("repo info");
    assert_eq!(info, fork_info(fork_default, "main"));
    let again = service
        .repo_info(Some("one"), &github("alice", "fork"))
        .await
        .expect("cached");
    assert_eq!(again, info);
    let fork = github("alice", "fork");
    assert!(service.cached_repo_info(&other, &fork).unwrap().is_none());
    service.remove_account("one").unwrap();
    assert!(
        service
            .store_repo_info(&generation, &fork, info.clone())
            .is_err()
    );
    assert!(service.repo_infos.lock().unwrap().is_empty());

    let pin = repo.pin(&github("acme", "parent"));
    let plan = repo.decide(&pin, Some(&info)).expect("plan");
    assert_eq!(plan.repo, github("acme", "parent"));
    assert_eq!(plan.head_repo, Some(github("alice", "fork")));

    let pr = service
        .open_pr_until(
            &repo.work,
            plan.repo.clone(),
            &plan.push_remote,
            plan.head_repo.as_ref(),
            Some((
                &pin,
                crate::git_actions::RemotePin::read(&repo.work, &plan.push_remote).unwrap(),
            )),
            "Grow the widget",
            "Grows the widget.",
            "main",
            false,
            &client,
            None,
            crate::git_actions::Deadline::after(crate::git_actions::OPEN_PR_BUDGET),
        )
        .await
        .expect("open");
    assert_eq!(pr.summary.number, 9);
    let head_commit = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(
        Fork::bare_head(&repo.fork, head).as_deref(),
        Some(head_commit.as_str()),
        "the branch was pushed to the fork"
    );
    assert_ne!(
        Fork::bare_head(&repo.parent, head).as_deref(),
        Some(head_commit.as_str()),
        "nothing was pushed to the main project"
    );
}

#[tokio::test]
async fn a_fork_through_pushurl_opens_its_pull_request_on_the_confirmed_main_project() {
    let repo = Fork::via_pushurl();
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    // The push remote's fetch URL nominates the main project.
    let candidate = &target.pr_candidates[0];
    assert_eq!(candidate.remote, "origin");
    assert_eq!(candidate.repo, github("acme", "parent"));
    assert_eq!(candidate.default_branch.as_deref(), Some("main"));
    assert_eq!(candidate.ahead_of_default, Some(1));
    open_into_parent(&repo, "feature", "main").await;
}

#[tokio::test]
async fn a_fork_with_an_upstream_remote_opens_its_pull_request_on_the_confirmed_main_project() {
    let repo = Fork::via_upstream_remote();
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.remote, "origin");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    assert_eq!(target.pr_candidates.len(), 1);
    assert_eq!(target.pr_candidates[0].remote, "upstream");
    assert_eq!(target.pr_candidates[0].ahead_of_default, Some(1));
    open_into_parent(&repo, "feature", "main").await;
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
    assert!(target.pr_candidates.is_empty());
    let pin = repo.pin(&github("alice", "fork"));
    // Nothing to confirm: no forge answer is needed.
    let plan = repo.decide(&pin, None).expect("plan");
    assert_eq!(plan.repo, github("alice", "fork"));
    assert_eq!(plan.head_repo, None, "the head is the plain branch name");
}

/// Finding 1: `branch.<name>.pushRemote` names the fork while `origin`
/// fetches the main project. `git push` goes to the fork, and so does rein.
#[tokio::test]
async fn a_branch_push_remote_is_honoured_over_origin() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", PARENT_URL]);
    repo.git(&["remote", "add", "fork", FORK_URL]);
    repo.git(&["fetch", "-q", "origin"]);
    repo.git(&["remote", "set-head", "origin", "main"]);
    repo.feature();
    repo.git(&["config", "branch.feature.pushRemote", "fork"]);
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.remote, "fork");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    let pushed = crate::git_actions::push_blocking(&repo.work, true).expect("push");
    assert_eq!(pushed.remote_branch, "fork/feature");
    let head = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(Fork::bare_head(&repo.fork, "feature"), Some(head));
    assert_eq!(
        Fork::bare_head(&repo.parent, "feature"),
        None,
        "nothing reached the main project"
    );

    // `remote.pushDefault` is honoured the same way when the branch sets none.
    repo.git(&["config", "--unset", "branch.feature.pushRemote"]);
    repo.git(&["config", "remote.pushDefault", "fork"]);
    assert_eq!(
        repo.status().push_target.expect("a push target").remote,
        "fork"
    );
}

/// Finding 2: the fork is `origin` (by `remote.pushDefault`) and `feature`
/// tracks the main project's `main`. The push publishes to the fork without
/// rewriting the tracking, and the open still accepts the pin it was given.
#[tokio::test]
async fn a_push_never_rewrites_the_branchs_tracking_and_the_open_keeps_its_pin() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", FORK_URL]);
    repo.git(&["remote", "add", "project", PARENT_URL]);
    for remote in ["origin", "project"] {
        repo.git(&["fetch", "-q", remote]);
        repo.git(&["remote", "set-head", remote, "main"]);
    }
    repo.git(&["config", "remote.pushDefault", "origin"]);
    repo.git(&["switch", "-q", "-c", "feature", "--track", "project/main"]);
    std::fs::write(repo.work.join("a.txt"), "two\n").expect("write");
    repo.git(&["commit", "-qam", "Grow the widget"]);

    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.remote, "origin");
    assert_eq!(target.pr_candidates[0].remote, "project");
    let pin = repo.pin(&github("acme", "parent"));

    crate::git_actions::push_blocking(&repo.work, true).expect("push");
    assert_eq!(repo.git(&["config", "branch.feature.remote"]), "project");
    assert_eq!(
        repo.git(&["config", "branch.feature.merge"]),
        "refs/heads/main"
    );
    let plan = repo
        .decide(&pin, Some(&fork_info("main", "main")))
        .expect("the pin still holds after the push");
    assert_eq!(plan.repo, github("acme", "parent"));

    // Without `pushDefault` the branch's remote is not used either: it
    // tracks `main` there, another name, so git's `simple` push would not go
    // to it, and the push stays on `origin`.
    repo.git(&["config", "--unset", "remote.pushDefault"]);
    assert_eq!(
        repo.status().push_target.expect("a push target").remote,
        "origin"
    );
}

/// Finding 3: with `pushurl`, `origin/HEAD` is the main project's default,
/// while the fork's own default (`trunk`) only the forge knows. Both come
/// back from the forge, separately.
#[tokio::test]
async fn the_forks_own_default_and_the_parents_default_come_from_the_forge() {
    let repo = Fork::via_pushurl();
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(
        target.default_branch.as_deref(),
        Some("main"),
        "all git can see is the fetch repository's default"
    );
    open_into_parent(&repo, "feature", "trunk").await;
}

/// Finding 4: a standalone repository with an unrelated `upstream` remote.
/// The forge says it is not a fork, so the request stays on the repository
/// itself, and a pin naming the unrelated project is refused.
#[tokio::test]
async fn an_unrelated_upstream_remote_is_never_a_pull_request_base() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", FORK_URL]);
    repo.git(&["remote", "add", "upstream", PARENT_URL]);
    for remote in ["origin", "upstream"] {
        repo.git(&["fetch", "-q", remote]);
    }
    repo.feature();
    let info = not_a_fork(github("alice", "fork"));
    let same = repo
        .decide(&repo.pin(&github("alice", "fork")), Some(&info))
        .expect("same-repository request");
    assert_eq!(same.repo, github("alice", "fork"));
    let error = repo
        .decide(&repo.pin(&github("acme", "parent")), Some(&info))
        .expect_err("not a fork");
    assert!(error.to_string().contains("not a fork"), "{error}");
}

/// Finding 5: the branch's remote is a collaborator's fork. It is a
/// candidate, but the forge names `acme/parent` as the parent, so only that
/// can be the base.
#[tokio::test]
async fn a_collaborators_fork_is_never_taken_for_the_parent() {
    let repo = Fork::via_upstream_remote();
    let bob = tempfile::tempdir().expect("bob");
    run(
        None,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            bob.path().to_str().unwrap(),
        ],
    );
    let bob_url = "https://github.com/bob/fork.git";
    repo.git(&[
        "config",
        &format!("url.file://{}.insteadOf", bob.path().display()),
        bob_url,
    ]);
    repo.git(&["remote", "add", "bob", bob_url]);
    repo.git(&["config", "branch.feature.remote", "bob"]);
    repo.git(&["config", "branch.feature.merge", "refs/heads/main"]);
    repo.git(&["config", "remote.pushDefault", "origin"]);
    let target = repo.status().push_target.expect("a push target");
    let names: Vec<_> = target
        .pr_candidates
        .iter()
        .map(|candidate| candidate.repo.full_name())
        .collect();
    assert_eq!(names, vec!["bob/fork", "acme/parent"]);
    let error = repo
        .decide(
            &repo.pin(&github("bob", "fork")),
            Some(&fork_info("main", "main")),
        )
        .expect_err("bob's fork is not the parent");
    assert!(
        error.to_string().contains("its parent is acme/parent"),
        "{error}"
    );
    let plan = repo
        .decide(
            &repo.pin(&github("acme", "parent")),
            Some(&fork_info("main", "main")),
        )
        .expect("the confirmed parent");
    assert_eq!(plan.repo, github("acme", "parent"));
}

/// Finding 6: a pull request from the fork's own default branch
/// (`alice:main` into `acme/parent:main`) opens once the parent is confirmed.
#[tokio::test]
async fn a_pull_request_from_the_forks_default_branch_opens_on_the_parent() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", FORK_URL]);
    repo.git(&["remote", "add", "upstream", PARENT_URL]);
    for remote in ["origin", "upstream"] {
        repo.git(&["fetch", "-q", remote]);
        repo.git(&["remote", "set-head", remote, "main"]);
    }
    std::fs::write(repo.work.join("a.txt"), "two\n").expect("write");
    repo.git(&["commit", "-qam", "Grow the widget"]);
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.branch, "main");
    assert_eq!(target.pr_candidates[0].ahead_of_default, Some(1));
    open_into_parent(&repo, "main", "main").await;
}

/// The open request is looked up on the main project, by the fork's head,
/// which is how the chain finds a request opened in a browser.
#[tokio::test]
async fn the_open_request_for_a_forks_branch_is_found_on_the_main_project() {
    let repo = Fork::via_upstream_remote();
    let pin = repo.pin(&github("acme", "parent"));
    let plan = repo
        .decide(&pin, Some(&fork_info("main", "main")))
        .expect("plan");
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
    let info = fork_info("main", "main");
    let repo = Fork::via_upstream_remote();
    let pin = repo.pin(&github("acme", "parent"));
    repo.git(&[
        "remote",
        "set-url",
        "upstream",
        "https://github.com/other/parent.git",
    ]);
    let error = repo
        .decide(&pin, Some(&info))
        .expect_err("the upstream moved");
    assert!(
        error
            .to_string()
            .contains("no remote of this workspace fetches acme/parent"),
        "{error}"
    );

    // With `pushurl`: the push URL is unchanged, but the remote now fetches
    // another project.
    let repo = Fork::via_pushurl();
    let pin = repo.pin(&github("acme", "parent"));
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/other/parent.git",
    ]);
    repo.decide(&pin, Some(&info))
        .expect_err("the fetch URL moved");

    // The upstream removed: refused, rather than opening on the fork.
    let repo = Fork::via_upstream_remote();
    let pin = repo.pin(&github("acme", "parent"));
    repo.git(&["remote", "remove", "upstream"]);
    repo.decide(&pin, Some(&info))
        .expect_err("the upstream is gone");
}

/// A client older than `base_repo` sends no base: the request opens on the
/// push repository, exactly as before, and the forge is not asked.
#[tokio::test]
async fn a_pin_without_a_base_repository_opens_on_the_push_repository() {
    let repo = Fork::via_upstream_remote();
    let mut pin = repo.pin(&github("acme", "parent"));
    pin.base_repo = None;
    let pinned = pinned_workspace(&repo.work, &pin, &hosts(), true).expect("pinned");
    assert!(!pinned.wants_parent(&pin));
    let fork = github("alice", "fork");
    let plan = decide_open(&pinned, Some(&fork), &pin, None, true).expect("plan");
    assert_eq!(plan.repo, fork);
    assert_eq!(plan.head_repo, None);
}

/// Finding 6 of round 2: the `gh repo fork` layout with no `pushRemote` or
/// `pushDefault`. The work branch tracks `upstream/main`; the push goes to the
/// fork, and the request opens on the confirmed parent.
#[tokio::test]
async fn the_gh_repo_fork_layout_pushes_to_origin_and_opens_on_the_parent() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", FORK_URL]);
    repo.git(&["remote", "add", "upstream", PARENT_URL]);
    for remote in ["origin", "upstream"] {
        repo.git(&["fetch", "-q", remote]);
        repo.git(&["remote", "set-head", remote, "main"]);
    }
    repo.git(&["switch", "-q", "-c", "feature", "--track", "upstream/main"]);
    std::fs::write(repo.work.join("a.txt"), "two\n").expect("write");
    repo.git(&["commit", "-qam", "Grow the widget"]);
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.remote, "origin");
    assert!(!target.counts_unknown, "origin fetches and pushes the fork");
    crate::git_actions::push_blocking(&repo.work, true).expect("push");
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "upstream/main"
    );
    open_into_parent(&repo, "feature", "main").await;
}

/// Finding 1 of round 2: `origin` fetches the main project and pushes to the
/// fork. After the main project moves on, `origin/main` (the main project's)
/// is "ahead 1, behind 1" of the fork's `main`, which says nothing about the
/// fork: the status marks those counts unknown, and the request from
/// `alice:main` still opens on the parent.
#[tokio::test]
async fn split_fetch_and_push_urls_mark_the_remote_counts_unknown() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", PARENT_URL]);
    repo.git(&["remote", "set-url", "--push", "origin", FORK_URL]);
    // The main project gets a commit the fork never saw.
    repo.git(&["switch", "-q", "-c", "parent-work"]);
    std::fs::write(repo.work.join("b.txt"), "parent\n").expect("write");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "-qm", "Parent work"]);
    repo.git(&[
        "push",
        "-q",
        &format!("file://{}", repo.parent.display()),
        "parent-work:main",
    ]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["fetch", "-q", "origin"]);
    repo.git(&["remote", "set-head", "origin", "main"]);
    std::fs::write(repo.work.join("a.txt"), "two\n").expect("write");
    repo.git(&["commit", "-qam", "Grow the widget"]);
    // The fork is level with local main except for this commit.
    let target = repo.status().push_target.expect("a push target");
    assert_eq!(target.behind, 1, "what origin/main alone would say");
    assert!(target.fetches_elsewhere);
    assert!(target.counts_unknown, "origin/main is the main project's");
    open_into_parent(&repo, "main", "main").await;
}

/// Opens the request on `alice/fork` itself, as #170 did: the plain branch
/// name as the head, no head repository.
async fn open_in_fork(repo: &Fork, plan: &PinnedOpen, head: &str) {
    let pin = repo.pin(&plan.repo);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/alice/fork/pulls"))
        .and(body_json(json!({
            "title": "Grow the widget",
            "body": "Grows the widget.",
            "head": head,
            "base": "main",
            "draft": false,
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 3,
            "title": "Grow the widget",
            "state": "open",
            "draft": false,
            "user": {"login": "alice"},
            "head": {"ref": head, "sha": "abc123"},
            "base": {"ref": "main", "sha": "def456"},
            "updated_at": "2024-05-01T12:00:00Z",
            "html_url": "https://github.com/alice/fork/pull/3",
        })))
        .expect(1)
        .mount(&server)
        .await;
    // The forge is never asked about the repository with Labs off.
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/alice/fork"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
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
            Some((
                &pin,
                crate::git_actions::RemotePin::read(&repo.work, &plan.push_remote).unwrap(),
            )),
            "Grow the widget",
            "Grows the widget.",
            "main",
            false,
            &client,
            None,
            crate::git_actions::Deadline::after(crate::git_actions::OPEN_PR_BUDGET),
        )
        .await
        .expect("open");
    assert_eq!(pr.summary.number, 3);
}

/// Labs off: every fork layout behaves exactly as #170. The status names no
/// candidates and no unknown counts, the request opens on the repository the
/// branch is pushed to, and a pin naming the parent is refused.
#[tokio::test]
async fn with_labs_off_every_fork_layout_opens_on_the_push_repository_as_before() {
    for (name, repo, split) in [
        ("pushurl", Fork::via_pushurl(), true),
        ("upstream remote", Fork::via_upstream_remote(), false),
    ] {
        let target = repo.status_with(false).push_target.expect("a push target");
        assert!(target.pr_candidates.is_empty(), "{name}: no candidates");
        assert!(!target.counts_unknown, "{name}: counts as before");
        assert_eq!(target.fetches_elsewhere, split, "{name}: possible PR push");
        assert_eq!(target.repo, Some(github("alice", "fork")), "{name}");
        let refused = repo
            .decide_with(&repo.pin(&github("acme", "parent")), None, false)
            .expect_err("Labs off refuses another repository");
        assert!(
            refused.to_string().contains("Settings → Labs"),
            "{name}: {refused}"
        );
        let plan = repo
            .decide_with(&repo.pin(&github("alice", "fork")), None, false)
            .expect("the push repository");
        assert_eq!(plan.repo, github("alice", "fork"), "{name}");
        assert_eq!(plan.head_repo, None, "{name}");
        open_in_fork(&repo, &plan, "feature").await;
    }
}

/// Labs off, the `gh repo fork` layout: the branch cut from `upstream/main`
/// pushes to the fork (the git-compat rule stays) and the request opens in
/// the fork, as #170 did.
#[tokio::test]
async fn with_labs_off_the_gh_repo_fork_layout_opens_the_request_in_the_fork() {
    let repo = Fork::new();
    repo.git(&["remote", "add", "origin", FORK_URL]);
    repo.git(&["remote", "add", "upstream", PARENT_URL]);
    for remote in ["origin", "upstream"] {
        repo.git(&["fetch", "-q", remote]);
        repo.git(&["remote", "set-head", remote, "main"]);
    }
    repo.git(&["switch", "-q", "-c", "feature", "--track", "upstream/main"]);
    std::fs::write(repo.work.join("a.txt"), "two\n").expect("write");
    repo.git(&["commit", "-qam", "Grow the widget"]);
    let target = repo.status_with(false).push_target.expect("a push target");
    assert_eq!(target.remote, "origin");
    assert!(target.pr_candidates.is_empty());
    crate::git_actions::push_blocking(&repo.work, true).expect("push");
    // Pinned to the push repository, as a Labs-off client sends it; the
    // forge asked about nothing but the open.
    let pin = repo.pin(&github("alice", "fork"));
    let plan = repo.decide_with(&pin, None, false).expect("plan");
    assert_eq!(plan.repo, github("alice", "fork"));
    open_in_fork(&repo, &plan, "feature").await;
}

/// Finding B of round 3: split https/ssh URLs that do not both name forge
/// repositories (a host the table does not know, a mirror path) are not a
/// fork: no unknown counts, so a push never asks about a default branch.
#[tokio::test]
async fn split_urls_that_are_not_two_forge_repositories_keep_their_counts() {
    let repo = Fork::new();
    let mirror = tempfile::tempdir().expect("mirror");
    run(
        None,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            mirror.path().to_str().unwrap(),
        ],
    );
    // Fetches from an unknown host, pushes to a local mirror path.
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://git.internal.invalid/team/widget.git",
    ]);
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        &format!("file://{}", mirror.path().display()),
    ]);
    repo.feature();
    let target = repo.status_with(true).push_target.expect("a push target");
    assert!(!target.counts_unknown);
    assert!(!target.fetches_elsewhere);
    assert!(target.pr_candidates.is_empty());
    // A forge push URL with an unrecognised fetch host is not one either.
    repo.git(&["remote", "set-url", "--push", "origin", FORK_URL]);
    let target = repo.status_with(true).push_target.expect("a push target");
    assert_eq!(target.repo, Some(github("alice", "fork")));
    assert!(!target.counts_unknown);
    assert!(!target.fetches_elsewhere);
}
