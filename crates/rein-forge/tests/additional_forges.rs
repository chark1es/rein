//! Bitbucket Data Center, GitCafe, TanStack Source and Cursor Origin against
//! recorded answers.
//!
//! The bodies are trimmed to the fields the clients read, with the providers'
//! own names, from their published API descriptions. Nothing here leaves the
//! machine: three forges talk to a local wiremock server, and Origin to a
//! script that stands in for its CLI.

use std::time::Duration;

use rein_forge::{
    BitbucketDataCenterClient, Forge, ForgeError, GitCafeClient, TanStackSourceClient,
    open_pr_idempotent,
};
use rein_protocol::{
    ForgeCheckStatus, ForgeChecksState, ForgeFileStatus, ForgeKind, ForgeMergeable, ForgeNewPr,
    ForgePrFilter, ForgePrState, ForgeRepoRef, ForgeReviewState,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn get(server: &MockServer, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ok(body))
        .mount(server)
        .await;
}

fn new_pr(draft: bool) -> ForgeNewPr {
    ForgeNewPr {
        title: "Checkout".into(),
        body: "Why".into(),
        head: "feature".into(),
        head_repo: None,
        base: "main".into(),
        draft,
    }
}

async fn sent(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

// ---------------------------------------------------------------------------
// Bitbucket Data Center
// ---------------------------------------------------------------------------

const DC_REPO: &str = "/bitbucket/rest/api/latest/projects/WEB/repos/shop";

fn dc_repo(server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge: ForgeKind::BitbucketDataCenter,
        base_url: format!("{}/bitbucket", server.uri()),
        owner: "WEB".into(),
        repo: "shop".into(),
    }
}

fn dc_client(server: &MockServer) -> BitbucketDataCenterClient {
    BitbucketDataCenterClient::new(&format!("{}/bitbucket", server.uri()), "dc-token", 600).unwrap()
}

fn dc_pr(number: u64) -> Value {
    let repository = json!({"slug": "shop", "id": 1, "project": {"key": "WEB"}});
    json!({
        "id": number, "version": 3, "title": "Checkout", "description": "Why",
        "state": "OPEN", "draft": false,
        "createdDate": 1_767_225_600_000_i64, "updatedDate": 1_767_312_000_000_i64,
        "fromRef": {"id": "refs/heads/feature", "displayId": "feature", "latestCommit": HEAD, "repository": repository},
        "toRef": {"id": "refs/heads/main", "displayId": "main", "latestCommit": BASE, "repository": repository},
        "author": {"user": {"name": "ada", "displayName": "Ada"}},
        "reviewers": [{"user": {"name": "grace"}, "status": "NEEDS_WORK"}],
        "links": {"self": [{"href": format!("https://acme.test/bitbucket/projects/WEB/repos/shop/pull-requests/{number}")}]}
    })
}

#[tokio::test]
async fn data_center_pages_by_the_start_the_server_names() {
    let server = MockServer::start().await;
    let list = format!("{DC_REPO}/pull-requests");
    Mock::given(method("GET"))
        .and(path(&list))
        .and(header("authorization", "Bearer dc-token"))
        .and(query_param("state", "OPEN"))
        .and(query_param_is_missing("start"))
        // The server skipped rows this account cannot see.
        .respond_with(ok(
            json!({"values": [dc_pr(9)], "isLastPage": false, "nextPageStart": 73}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(&list))
        .and(query_param("start", "73"))
        .respond_with(ok(
            json!({"values": [dc_pr(7)], "isLastPage": true, "nextPageStart": null}),
        ))
        .mount(&server)
        .await;
    let (client, repo) = (dc_client(&server), dc_repo(&server));

    let first = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .unwrap();
    assert!(first.has_more);
    let pr = &first.prs[0];
    assert_eq!((pr.number, pr.author.as_str()), (9, "ada"));
    assert_eq!(pr.review, ForgeReviewState::ChangesRequested);
    assert_eq!(pr.updated_at.to_rfc3339(), "2026-01-02T00:00:00+00:00");
    let second = client
        .list_prs(&repo, &ForgePrFilter::Open, 2)
        .await
        .unwrap();
    assert_eq!(second.prs[0].number, 7);
    assert!(!second.has_more);
}

#[tokio::test]
async fn data_center_reads_detail_diff_and_builds() {
    let server = MockServer::start().await;
    let pr = format!("{DC_REPO}/pull-requests/7");
    get(&server, &pr, dc_pr(7)).await;
    get(
        &server,
        &format!("{pr}/diff-stats-summary/"),
        json!({"filesChanged": 1, "totalInsertions": 2, "totalDeletions": 3}),
    )
    .await;
    get(
        &server,
        &format!("{pr}/commits"),
        json!({"values": [
            {"id": HEAD, "message": "Second\n\nBody", "author": {"name": "ada", "displayName": "Ada", "slug": "ada"}, "authorTimestamp": 1_767_312_000_000_i64},
            {"id": BASE, "message": "First", "author": {"name": "Unknown"}, "authorTimestamp": 1_767_225_600_000_i64}
        ], "isLastPage": true}),
    )
    .await;
    get(
        &server,
        &format!("{pr}/merge"),
        json!({"canMerge": false, "conflicted": true, "outcome": "CONFLICTED"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{pr}.diff")))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "diff --git src://a.rs dst://a.rs\n--- src://a.rs\n+++ dst://a.rs\n@@ -1 +1 @@\n-old\n+new\n",
        ))
        .mount(&server)
        .await;
    get(
        &server,
        &format!("/bitbucket/rest/build-status/latest/commits/{HEAD}"),
        json!({"values": [
            {"key": "BUILD-1", "name": "build", "state": "SUCCESSFUL", "url": "https://ci.test/1"},
            {"key": "TEST-1", "state": "INPROGRESS"}
        ], "isLastPage": true}),
    )
    .await;
    let (client, repo) = (dc_client(&server), dc_repo(&server));

    let detail = client.get_pr(&repo, 7).await.unwrap();
    assert_eq!(detail.mergeable, ForgeMergeable::Conflicting);
    assert_eq!((detail.additions, detail.deletions), (2, 3));
    assert!(detail.line_counts_known && detail.changed_files_known);
    assert_eq!(detail.commits, 2);

    let diff = client.get_diff(&repo, 7, 1, 30).await.unwrap();
    assert_eq!(diff.files[0].path, "a.rs");
    assert_eq!((diff.files[0].additions, diff.files[0].deletions), (1, 1));

    let commits = client.list_commits(&repo, 7).await.unwrap().commits;
    assert_eq!(commits[0].title, "First");
    // An author no account has the email of has no login.
    assert_eq!(commits[0].author_login, None);
    assert_eq!(commits[1].author_login.as_deref(), Some("ada"));

    let checks = client.list_checks(&repo, 7).await.unwrap();
    assert_eq!(checks.state, ForgeChecksState::Pending);
    assert_eq!(checks.checks[1].name, "TEST-1");
}

#[tokio::test]
async fn data_center_names_the_account_and_refuses_a_silent_server() {
    let server = MockServer::start().await;
    let properties = "/bitbucket/rest/api/latest/application-properties";
    // The page answers signed-out readers too, without the header.
    get(&server, properties, json!({"version": "8.9.0"})).await;
    let client = dc_client(&server);
    let error = client.viewer().await.expect_err("no account");
    assert!(
        matches!(error, ForgeError::Unauthorized { .. }),
        "{error:?}"
    );

    // A server without drafts would open this ready for review.
    let error = client
        .open_pr(&dc_repo(&server), &new_pr(true))
        .await
        .expect_err("no drafts");
    assert!(matches!(error, ForgeError::Unsupported(_)), "{error:?}");
    assert!(
        sent(&server)
            .await
            .iter()
            .all(|sent| !sent.starts_with("POST"))
    );
}

#[tokio::test]
async fn data_center_opens_between_branches_and_finds_a_lost_answer() {
    let server = MockServer::start().await;
    let list = format!("{DC_REPO}/pull-requests");
    let side = |branch: &str| {
        json!({
            "id": format!("refs/heads/{branch}"),
            "repository": {"slug": "shop", "project": {"key": "WEB"}}
        })
    };
    // The first attempt was stored but its answer lost, so this is refused.
    Mock::given(method("POST"))
        .and(path(&list))
        .and(body_json(json!({
            "title": "Checkout", "description": "Why",
            "fromRef": side("feature"), "toRef": side("main"),
        })))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"errors": [{
            "message": "Only one pull request may be open for a given source and target branch",
            "exceptionName": "com.atlassian.bitbucket.pull.DuplicatePullRequestException"
        }]})))
        .mount(&server)
        .await;
    let mut elsewhere = dc_pr(8);
    elsewhere["toRef"]["repository"]["project"]["key"] = json!("UPSTREAM");
    Mock::given(method("GET"))
        .and(path(&list))
        .and(query_param("direction", "OUTGOING"))
        .and(query_param("at", "refs/heads/feature"))
        .respond_with(ok(
            json!({"values": [elsewhere, dc_pr(7)], "isLastPage": true}),
        ))
        .mount(&server)
        .await;
    get(&server, &format!("{list}/7"), dc_pr(7)).await;
    let (client, repo) = (dc_client(&server), dc_repo(&server));

    let budget = Duration::from_secs(10);
    let pr = open_pr_idempotent(&client, &repo, &new_pr(false), Some(HEAD), budget)
        .await
        .unwrap();
    assert_eq!(pr.summary.number, 7);
    // For another commit it is not the same request, and the reason is plain.
    let error = open_pr_idempotent(&client, &repo, &new_pr(false), Some(BASE), budget)
        .await
        .expect_err("another commit");
    assert_eq!(
        error.to_string(),
        "Only one pull request may be open for a given source and target branch"
    );
}

// ---------------------------------------------------------------------------
// GitCafe
// ---------------------------------------------------------------------------

const CAFE_REPO: &str = "/api/repos/acme/widget";

fn cafe_repo(server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge: ForgeKind::GitCafe,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn cafe_client(server: &MockServer) -> GitCafeClient {
    GitCafeClient::new(&server.uri(), "gct_token", 600).unwrap()
}

fn cafe_pr() -> Value {
    json!({
        "id": "pr_1", "number": 7, "title": "Checkout", "state": "open", "draft": false,
        "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-02T00:00:00Z",
        "author": {"kind": "local", "actorId": "act_ada", "handle": "ada"},
        "sourceBranch": "feature", "targetBranch": "main", "headOid": HEAD,
        "version": 4, "additions": null, "deletions": null, "changedFiles": 2,
        "description": "Why", "observedBaseOid": BASE, "closedAt": null, "mergedAt": null
    })
}

#[tokio::test]
async fn gitcafe_filters_by_actor_id() {
    let server = MockServer::start().await;
    get(
        &server,
        "/api/auth/principal",
        json!({"actorId": "act_ada", "handle": "ada", "displayName": "Ada", "avatarUrl": null}),
    )
    .await;
    let mut row = cafe_pr();
    row["reviewVerdicts"] = json!({"items": [{"verdict": "approve"}], "truncated": false});
    Mock::given(method("GET"))
        .and(path(format!("{CAFE_REPO}/pulls/")))
        .and(header("authorization", "Bearer gct_token"))
        .and(query_param("authors", r#"["act_ada"]"#))
        .respond_with(ok(json!({"items": [row], "next": null})))
        .mount(&server)
        .await;
    let client = cafe_client(&server);
    assert_eq!(client.viewer().await.unwrap().login, "ada");
    let page = client
        .list_prs(&cafe_repo(&server), &ForgePrFilter::Mine, 1)
        .await
        .unwrap();
    assert_eq!(page.prs[0].author, "ada");
    assert_eq!(page.prs[0].review, ForgeReviewState::Approved);
    assert_eq!(
        page.prs[0].web_url,
        format!("{}/acme/widget/pull/7", server.uri())
    );
}

#[tokio::test]
async fn gitcafe_reads_changed_paths_then_their_hunks() {
    let server = MockServer::start().await;
    let pr = format!("{CAFE_REPO}/pulls/7");
    get(&server, &pr, cafe_pr()).await;
    Mock::given(method("GET"))
        .and(path(format!("{pr}/changes")))
        .and(query_param("expectedVersion", "4"))
        .respond_with(ok(json!({"version": 4, "items": [
            {"path": "a.rs", "status": "modified", "additions": 1, "deletions": 0},
            {"path": "logo.png", "status": "added", "binary": true}
        ], "next": "more"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{pr}/diff-files")))
        .and(body_json(json!({"paths": ["a.rs"], "expectedVersion": 4})))
        .respond_with(ok(json!({"items": [{
            "path": "a.rs", "status": "modified", "additions": 1, "deletions": 0,
            "hunks": [{"oldStart": 1, "oldLines": 0, "newStart": 1, "newLines": 1,
                "lines": [{"origin": "+", "content": "new\n"}]}]
        }]})))
        .mount(&server)
        .await;
    let page = cafe_client(&server)
        .get_diff(&cafe_repo(&server), 7, 1, 100)
        .await
        .unwrap();
    assert!(page.has_more);
    assert_eq!(
        page.files[0].patch.as_deref(),
        Some("@@ -1,0 +1,1 @@\n+new\n")
    );
    assert!(page.files[1].binary && page.files[1].patch.is_none());
}

#[tokio::test]
async fn gitcafe_threads_checks_and_unknown_totals() {
    let server = MockServer::start().await;
    let pr = format!("{CAFE_REPO}/pulls/7");
    get(&server, &pr, cafe_pr()).await;
    let comment = |id: &str, thread: &str, extra: Value| {
        let mut value = json!({
            "id": id, "threadId": thread, "body": id, "path": null, "line": null, "side": null,
            "author": {"kind": "local", "actorId": "act_ada", "handle": "ada"},
            "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z",
            "resolvedAt": null, "hiddenAt": null, "deletedAt": null
        });
        for (key, field) in extra.as_object().unwrap() {
            value[key] = field.clone();
        }
        value
    };
    get(
        &server,
        &format!("{pr}/comments/"),
        json!({"items": [
            comment("c1", "c1", json!({"path": "a.rs", "line": 4, "side": "right", "resolvedAt": "2026-01-03T00:00:00Z"})),
            comment("c2", "c1", json!({"path": "a.rs", "line": 4, "side": "right", "createdAt": "2026-01-02T00:00:00Z"})),
            comment("c3", "c3", json!({})),
            comment("c4", "c4", json!({"deletedAt": "2026-01-02T00:00:00Z", "body": null}))
        ], "next": null}),
    )
    .await;
    // The token may read pull requests but not their reviews.
    Mock::given(method("GET"))
        .and(path(format!("{pr}/reviews")))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"detail": "pr:review:read"})))
        .mount(&server)
        .await;
    get(
        &server,
        &format!("{pr}/status"),
        json!({"merge": {"conflicts": "none"}, "checks": {"contexts": [{"context": "test", "state": "failure", "required": true}]}}),
    )
    .await;
    get(
        &server,
        &format!("{CAFE_REPO}/commits/{HEAD}/checks"),
        json!({"items": [
            {"id": "1", "provider": "gitcafe", "name": "test", "status": "completed", "conclusion": "failure"},
            {"id": "2", "provider": "gitcafe", "name": "test", "status": "completed", "conclusion": "success"}
        ], "next": null, "unstarted": [{"id": "u1", "name": "deploy", "status": "queued", "conclusion": null}]}),
    )
    .await;
    let (client, repo) = (cafe_client(&server), cafe_repo(&server));

    let page = client.list_comments(&repo, 7).await.unwrap();
    assert_eq!(page.comments.len(), 1);
    assert_eq!(page.threads.len(), 1);
    assert!(page.threads[0].resolved);
    assert_eq!(
        page.threads[0].comments[1].in_reply_to.as_deref(),
        Some("c1")
    );
    assert!(page.reviews.is_empty());

    let checks = client.list_checks(&repo, 7).await.unwrap();
    let seen = checks
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.status, check.required))
        .collect::<Vec<_>>();
    assert_eq!(
        seen,
        [
            ("test", ForgeCheckStatus::Success, Some(true)),
            ("deploy", ForgeCheckStatus::Queued, None),
        ]
    );
    // A check that has not started keeps the pull request from passing.
    assert_eq!(checks.state, ForgeChecksState::Pending);

    let detail = client.get_pr(&repo, 7).await.unwrap();
    assert_eq!(detail.mergeable, ForgeMergeable::Mergeable);
    assert!(
        !detail.line_counts_known,
        "null totals are unknown, not zero"
    );
    assert!(detail.changed_files_known);
}

#[tokio::test]
async fn gitcafe_opens_then_makes_it_a_draft() {
    let server = MockServer::start().await;
    get(
        &server,
        CAFE_REPO,
        json!({"id": "repo_1", "name": "widget"}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("{CAFE_REPO}/pulls/")))
        .and(body_json(json!({
            "repo": "repo_1", "source": "feature", "target": "main",
            "title": "Checkout", "description": "Why",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(cafe_pr()))
        .mount(&server)
        .await;
    let draft = format!("{CAFE_REPO}/pulls/7/draft");
    Mock::given(method("POST"))
        .and(path(&draft))
        .and(body_json(json!({"expectedVersion": 4})))
        .respond_with(ok(cafe_pr()))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(&draft))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"detail": "stale"})))
        .mount(&server)
        .await;
    let (client, repo) = (cafe_client(&server), cafe_repo(&server));
    let pr = client.open_pr(&repo, &new_pr(true)).await.unwrap();
    assert_eq!(pr.summary.state, ForgePrState::Draft);
    // It exists even when the second step fails, and says what it is.
    let pr = client.open_pr(&repo, &new_pr(true)).await.unwrap();
    assert_eq!(pr.summary.number, 7);
    assert_eq!(pr.summary.state, ForgePrState::Open);
    assert!(!pr.summary.draft);
}

#[tokio::test]
async fn gitcafe_reads_back_a_request_whose_draft_step_failed() {
    let server = MockServer::start().await;
    get(
        &server,
        CAFE_REPO,
        json!({"id": "repo_1", "name": "widget"}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("{CAFE_REPO}/pulls/")))
        .respond_with(ResponseTemplate::new(201).set_body_json(cafe_pr()))
        .mount(&server)
        .await;
    // GitCafe made it a draft, but its answer was lost behind a proxy.
    Mock::given(method("POST"))
        .and(path(format!("{CAFE_REPO}/pulls/7/draft")))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;
    let mut drafted = cafe_pr();
    drafted["draft"] = json!(true);
    get(&server, &format!("{CAFE_REPO}/pulls/7"), drafted).await;

    let (client, repo) = (cafe_client(&server), cafe_repo(&server));
    let pr = client.open_pr(&repo, &new_pr(true)).await.unwrap();
    assert_eq!(pr.summary.state, ForgePrState::Draft);
    assert!(pr.summary.draft);
    let creates = format!("POST {CAFE_REPO}/pulls/");
    assert_eq!(
        sent(&server)
            .await
            .iter()
            .filter(|request| **request == creates)
            .count(),
        1,
        "the pull request is never opened twice"
    );
}

// ---------------------------------------------------------------------------
// TanStack Source
// ---------------------------------------------------------------------------

const SOURCE_REPO: &str = "/api/v1/repos/acme/widget";

fn source_repo(server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge: ForgeKind::TanStackSource,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn source_client(server: &MockServer) -> TanStackSourceClient {
    TanStackSourceClient::new(&server.uri(), "tsp_token", 600).unwrap()
}

fn source_pr(number: u64) -> Value {
    json!({
        "number": number, "title": "Checkout", "state": "open", "draft": false,
        "author": "ada", "labels": ["bug"], "head": "refs/heads/feature", "base": "main",
        "createdAt": 1_767_225_600_000_i64, "body": "Why", "headRepo": "acme/widget",
        "headSha": HEAD, "baseSha": BASE, "mergeCommitSha": null, "mergedAt": null,
        "mergeable": true, "changedFiles": 2, "reviewRequests": ["grace"]
    })
}

#[tokio::test]
async fn source_rows_are_read_in_full_a_few_at_a_time() {
    let server = MockServer::start().await;
    let rows = (1..=30)
        .map(|number| json!({"number": number, "title": "Checkout"}))
        .collect::<Vec<_>>();
    Mock::given(method("GET"))
        .and(path(format!("{SOURCE_REPO}/pulls")))
        .and(header("authorization", "Bearer tsp_token"))
        .and(query_param("author", "@me"))
        .respond_with(ok(json!({"items": rows, "next": null})))
        .mount(&server)
        .await;
    for number in 1..=30 {
        // One was deleted between the two reads.
        if number != 3 {
            let at = format!("{SOURCE_REPO}/pulls/{number}");
            get(&server, &at, source_pr(number)).await;
        }
    }
    let (client, repo) = (source_client(&server), source_repo(&server));
    let first = client
        .list_prs(&repo, &ForgePrFilter::Mine, 1)
        .await
        .unwrap();
    assert_eq!(first.prs.len(), 24);
    assert!(first.has_more);
    assert_eq!(first.prs[0].base_branch, "main");
    assert_eq!(first.prs[0].head_branch, "feature");
    let second = client
        .list_prs(&repo, &ForgePrFilter::Mine, 2)
        .await
        .unwrap();
    assert_eq!(second.prs.len(), 5);
    assert_eq!(second.prs[0].number, 26);
    assert!(!second.has_more);
}

#[tokio::test]
async fn source_splits_the_timeline_from_the_line_threads() {
    let server = MockServer::start().await;
    get(
        &server,
        &format!("{SOURCE_REPO}/issues/7"),
        json!({"timeline": [
            {"id": 1, "comment": "Hello", "author": "grace", "at": 1_767_225_600_000_i64},
            {"event": "head_updated"},
            {"id": 2, "comment": "Looks good", "author": "grace", "at": 1_767_225_700_000_i64, "review": "approved"},
            {"id": 3, "comment": "On a line", "author": "grace", "at": 1_767_225_800_000_i64, "path": "a.rs"},
            {"id": 4, "comment": "spam", "author": "x", "at": 1_767_225_900_000_i64, "moderation": "held"}
        ], "next": null}),
    )
    .await;
    get(
        &server,
        &format!("{SOURCE_REPO}/pulls/7/comments"),
        json!([{
            "id": 3, "path": "a.rs", "side": "old", "line": 4, "outdated": true, "resolved": false,
            "comments": [
                {"id": 3, "comment": "On a line", "author": "grace", "at": 1_767_225_800_000_i64},
                {"id": 5, "comment": "Fixed", "author": "ada", "at": 1_767_225_900_000_i64}
            ]
        }]),
    )
    .await;
    let page = source_client(&server)
        .list_comments(&source_repo(&server), 7)
        .await
        .unwrap();
    assert_eq!(page.comments.len(), 1);
    assert_eq!(page.comments[0].body, "Hello");
    assert_eq!(page.reviews.len(), 1);
    assert_eq!(page.reviews[0].state, ForgeReviewState::Approved);
    assert_eq!(page.threads.len(), 1);
    assert!(page.threads[0].outdated);
    assert_eq!(
        page.threads[0].comments[1].in_reply_to.as_deref(),
        Some("3")
    );
}

#[tokio::test]
async fn source_lists_the_files_a_cut_patch_leaves_out() {
    let server = MockServer::start().await;
    let pr = format!("{SOURCE_REPO}/pulls/7");
    get(&server, &pr, source_pr(7)).await;
    get(
        &server,
        &format!("{pr}/diff"),
        json!({"available": true, "truncated": true,
            "patch": "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n"}),
    )
    .await;
    get(
        &server,
        &format!("{pr}/files"),
        json!({"available": true, "truncated": false, "files": [
            {"path": "a.rs", "status": "modified", "additions": 1, "deletions": 1},
            {"path": "b.rs", "status": "added", "additions": 9, "deletions": 0}
        ]}),
    )
    .await;
    let page = source_client(&server)
        .get_diff(&source_repo(&server), 7, 1, 30)
        .await
        .unwrap();
    assert_eq!(page.files.len(), 2);
    assert!(page.files[0].truncated);
    assert_eq!(page.files[1].status, ForgeFileStatus::Added);
    assert_eq!((page.files[1].additions, &page.files[1].patch), (9, &None));
}

#[tokio::test]
async fn source_opens_and_replies_with_what_the_answer_leaves_out() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("{SOURCE_REPO}/pulls")))
        .and(body_json(json!({
            "title": "Checkout", "head": "feature", "base": "main", "draft": true, "body": "Why",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 7})))
        .mount(&server)
        .await;
    get(&server, &format!("{SOURCE_REPO}/pulls/7"), source_pr(7)).await;
    get(&server, "/api/v1/user", json!({"username": "ada"})).await;
    Mock::given(method("POST"))
        .and(path(format!("{SOURCE_REPO}/pulls/7/comments")))
        .and(body_json(json!({"replyTo": 3, "body": "Fixed"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 5})))
        .mount(&server)
        .await;
    let (client, repo) = (source_client(&server), source_repo(&server));
    let pr = client.open_pr(&repo, &new_pr(true)).await.unwrap();
    assert_eq!(pr.summary.number, 7);
    assert_eq!(pr.reviewers[0].author, "grace");

    let reply = client
        .reply(&repo, 7, Some("3"), "3", "Fixed")
        .await
        .unwrap();
    assert_eq!(
        (reply.comment_id.as_str(), reply.author.as_str()),
        ("5", "ada")
    );
    assert_eq!(reply.body, "Fixed");
    let error = client.reply(&repo, 7, Some("../7/merge"), "3", "x").await;
    assert!(matches!(error, Err(ForgeError::InvalidRequest(_))));
}

// ---------------------------------------------------------------------------
// Cursor Origin
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod cursor_origin {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use rein_forge::{CURSOR_ORIGIN_BASE_URL, CursorOriginClient};

    use super::*;

    /// A stand-in for `origin`. `auth status` prints the `account` file, and
    /// `api <path>` the file named after the path, or a 404 the way the CLI
    /// prints one. Every call and body is recorded.
    fn fake_origin(dir: &Path, email: &str) -> String {
        sign_in(dir, email);
        let script = dir.join("origin");
        let d = dir.display();
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> '{d}/calls'
if [ "$1" = auth ]; then cat '{d}/account'; [ ! -f '{d}/fail-auth' ]; exit $?; fi
case "$*" in *--input*) cat > '{d}/body' ;; esac
name=$(printf '%s' "$2" | sed 's/?.*//; s/[^A-Za-z0-9]/_/g')
if [ -f "{d}/$name" ]; then cat "{d}/$name"; exit 0; fi
printf '{{"code":5,"message":"resource not found","details":[]}}\n' >&2
printf 'Error: origin api: HTTP 404 Not Found\n' >&2
exit 1
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.display().to_string()
    }

    fn sign_in(dir: &Path, email: &str) {
        let status = json!({"authenticated": true, "account": {"email": email}});
        std::fs::write(dir.join("account"), status.to_string()).unwrap();
    }

    fn answer(dir: &Path, name: &str, body: &Value) {
        std::fs::write(dir.join(name), body.to_string()).unwrap();
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn repo() -> ForgeRepoRef {
        ForgeRepoRef {
            forge: ForgeKind::CursorOrigin,
            base_url: CURSOR_ORIGIN_BASE_URL.into(),
            owner: "acme".into(),
            repo: "rocket".into(),
        }
    }

    fn pr() -> Value {
        json!({
            "number": "17", "state": "open", "draft": false, "merged": false,
            "title": "Add telemetry", "body": "Why",
            "head": {"ref": "refs/heads/feature", "sha": HEAD}, "base": {"ref": "main", "sha": BASE},
            "author": {"user": {"id": "user_1", "email": "ada@acme.dev", "handle": "ada"}},
            "createdAt": "2026-08-01T09:30:00Z", "updatedAt": "2026-08-02T14:45:00Z",
            "additions": 128, "deletions": 46, "changedFiles": 5, "labels": [],
            "webUrl": "https://cursor.com/codebase/acme/rocket/pull/17"
        })
    }

    #[tokio::test]
    async fn requests_run_through_the_cli_and_carry_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_origin(dir.path(), "ada@acme.dev");
        answer(
            dir.path(),
            "_repos_acme_rocket_pulls",
            &json!({"pullRequests": [pr()], "nextPageToken": ""}),
        );
        let client = CursorOriginClient::with_program(&program, Some("ada@acme.dev"));
        assert_eq!(client.viewer().await.unwrap().login, "ada@acme.dev");
        let page = client
            .list_prs(&repo(), &ForgePrFilter::Mine, 1)
            .await
            .unwrap();
        // 64-bit numbers come as strings.
        assert_eq!(page.prs[0].number, 17);
        assert_eq!(page.prs[0].head_branch, "feature");
        assert_eq!(page.prs[0].author, "ada@acme.dev");
        assert!(!page.has_more);
        let calls = calls(dir.path());
        // Who is signed in is asked once, not before every request.
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(
            calls[1],
            "api /repos/acme/rocket/pulls?state=open&sortBy=updated&pageSize=50\
             &author=ada%40acme.dev --method GET"
        );
    }

    #[tokio::test]
    async fn a_reply_goes_to_its_thread_through_standard_input() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_origin(dir.path(), "ada@acme.dev");
        answer(
            dir.path(),
            "_repos_acme_rocket_pulls_17_comments",
            &json!({
                "id": "cmt_2", "body": "Fixed `$(id)`", "createdAt": "2026-08-02T00:00:00Z",
                "author": {"user": {"email": "ada@acme.dev"}},
                "thread": {"id": "thr_1", "path": "a.rs", "side": "right", "startLine": 4}
            }),
        );
        let client = CursorOriginClient::with_program(&program, Some("ada@acme.dev"));
        let reply = client
            .reply(&repo(), 17, Some("thr_1"), "cmt_1", "Fixed `$(id)`")
            .await
            .unwrap();
        assert_eq!((reply.path.as_str(), reply.line), ("a.rs", Some(4)));
        let body: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("body")).unwrap()).unwrap();
        assert_eq!(body, json!({"body": "Fixed `$(id)`", "threadId": "thr_1"}));
        // What a person wrote never shows in the process list.
        assert!(calls(dir.path()).iter().all(|call| !call.contains("Fixed")));
    }

    #[tokio::test]
    async fn a_cached_read_never_authorizes_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_origin(dir.path(), "ada@acme.dev");
        let client = CursorOriginClient::with_program(&program, Some("ada@acme.dev"));
        client.viewer().await.unwrap();
        sign_in(dir.path(), "grace@acme.dev");
        let error = client
            .create_comment(&repo(), 17, "hello")
            .await
            .unwrap_err();
        assert!(matches!(error, ForgeError::Unauthorized { .. }));
        assert_eq!(calls(dir.path()).len(), 2);
        assert!(
            calls(dir.path())
                .iter()
                .all(|call| call.starts_with("auth status"))
        );
    }

    #[tokio::test]
    async fn explicit_invalidity_or_a_failed_status_refuses_even_a_matching_email() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_origin(dir.path(), "ada@acme.dev");
        let client = CursorOriginClient::with_program(&program, Some("ada@acme.dev"));
        for status in [
            json!({"authenticated":true, "tokenValid":false, "account":{"email":"ada@acme.dev"}}),
            json!({"account":{"email":"ada@acme.dev"}}),
        ] {
            client.viewer().await.unwrap();
            answer(dir.path(), "account", &status);
            assert!(matches!(
                client.create_comment(&repo(), 17, "hello").await,
                Err(ForgeError::Unauthorized { .. })
            ));
            assert!(client.viewer().await.is_err());
            sign_in(dir.path(), "ada@acme.dev");
        }
        client.viewer().await.unwrap();
        std::fs::write(dir.path().join("fail-auth"), "").unwrap();
        assert!(matches!(
            client.create_comment(&repo(), 17, "hello").await,
            Err(ForgeError::Unauthorized { .. })
        ));
        assert!(
            calls(dir.path())
                .iter()
                .all(|call| call.starts_with("auth status"))
        );
    }

    #[tokio::test]
    async fn another_login_never_acts_for_this_account() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_origin(dir.path(), "grace@acme.dev");
        let client = CursorOriginClient::with_program(&program, Some("ada@acme.dev"));
        let error = client
            .create_comment(&repo(), 17, "hello")
            .await
            .expect_err("someone else");
        assert!(
            matches!(&error, ForgeError::Unauthorized { message, .. } if message.contains("grace@acme.dev")),
            "{error:?}"
        );
        assert!(
            calls(dir.path())
                .iter()
                .all(|call| !call.starts_with("api"))
        );
    }

    #[tokio::test]
    async fn refusals_and_a_missing_cli_say_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_origin(dir.path(), "ada@acme.dev");
        let client = CursorOriginClient::with_program(&program, None);
        let error = client.get_pr(&repo(), 99).await.expect_err("no such one");
        assert!(
            matches!(&error, ForgeError::NotFound(message) if message == "resource not found"),
            "{error:?}"
        );
        std::fs::write(
            dir.path().join("account"),
            json!({"authenticated": false, "reason": "Not logged in."}).to_string(),
        )
        .unwrap();
        let error = client.viewer().await.expect_err("signed out");
        assert!(error.to_string().contains("origin auth login"), "{error}");

        let absent = dir.path().join("absent").display().to_string();
        let error = CursorOriginClient::with_program(&absent, None)
            .viewer()
            .await
            .expect_err("not installed");
        assert!(matches!(error, ForgeError::NotConfigured(_)), "{error:?}");
    }
}
