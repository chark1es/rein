//! Pull request lifecycle actions against fake forges.
//!
//! Two promises are tested: the read offers only what works now, and an
//! action that is no longer offered, or was decided from an older commit,
//! sends no write at all.

use rein_forge::{Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient};
use rein_protocol::{
    ForgeKind, ForgeLifecycleMergeMethod, ForgeMergeBlock, ForgePrActionKind,
    ForgePrLifecycleAction, ForgeRepoRef, ForgeUpdateMethod,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use ForgePrActionKind as Kind;

const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const OTHER: &str = "0000000000000000000000000000000000000001";

fn repo(forge: ForgeKind, server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn mount(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

fn merged_with(mut base: Value, extra: &Value) -> Value {
    for (key, value) in extra.as_object().expect("object") {
        base[key] = value.clone();
    }
    base
}

/// The requests that could have changed something. A GraphQL query is a POST
/// that only reads.
async fn writes(server: &MockServer) -> Vec<Request> {
    server
        .received_requests()
        .await
        .expect("requests")
        .into_iter()
        .filter(|request| request.method.as_str() != "GET")
        .filter(|request| {
            !request.url.path().ends_with("/graphql")
                || String::from_utf8_lossy(&request.body).contains("\"mutation")
        })
        .collect()
}

mod github {
    use super::*;

    const API: &str = "/api/v3/repos/acme/widget";

    fn pull(extra: Value) -> Value {
        merged_with(
            json!({
                "id": "PR_42",
                "state": "OPEN",
                "isDraft": false,
                "isCrossRepository": false,
                "headRefName": "fix",
                "headRefOid": HEAD,
                "headRef": {"target": {"oid": HEAD}},
                "headRepository": {
                    "id": "R_1", "name": "widget", "owner": {"login": "acme"},
                    "defaultBranchRef": {"name": "main"}
                },
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "isInMergeQueue": false,
                "isMergeQueueEnabled": false,
                "mergeQueueEntry": null,
                "autoMergeRequest": null,
                "viewerCanUpdate": true,
                "viewerCanClose": true,
                "viewerCanReopen": false,
                "viewerCanUpdateBranch": false,
                "viewerCanEnableAutoMerge": false,
                "viewerCanDisableAutoMerge": false,
                "viewerCanDeleteHeadRef": false,
            }),
            &extra,
        )
    }

    async fn server(repository: Value, extra: Value) -> (MockServer, GitHubClient, ForgeRepoRef) {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            &format!("{API}/pulls/42/reviews"),
            ok(json!([])),
        )
        .await;
        let repository = merged_with(
            json!({
                "isArchived": false,
                "viewerPermission": "WRITE",
                "viewerDefaultMergeMethod": "SQUASH",
                "mergeCommitAllowed": true,
                "squashMergeAllowed": true,
                "rebaseMergeAllowed": false,
                "pullRequest": pull(extra),
            }),
            &repository,
        );
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains("viewerPermission"))
            .respond_with(ok(json!({"data": {"repository": repository}})))
            .mount(&server)
            .await;
        let client = GitHubClient::new(&server.uri(), "tok-test", 600).expect("client");
        let repo = repo(ForgeKind::GitHub, &server);
        (server, client, repo)
    }

    /// Accepts one mutation that carries `input`.
    async fn accept(server: &MockServer, field: &str, input: Value, payload: Value) {
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains(format!("{{ {field}(")))
            .and(body_partial_json(json!({"variables": {"input": input}})))
            .respond_with(ok(json!({"data": {field: payload}})))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn missing_reviews_hold_only_actions_that_can_merge() {
        for (extra, kind, action) in [
            (
                json!({}),
                Kind::Merge,
                ForgePrLifecycleAction::Merge {
                    method: ForgeLifecycleMergeMethod::Squash,
                },
            ),
            (
                json!({"isMergeQueueEnabled":true}),
                Kind::JoinMergeQueue,
                ForgePrLifecycleAction::JoinMergeQueue,
            ),
            (
                json!({"viewerCanEnableAutoMerge":true,"mergeStateStatus":"BLOCKED"}),
                Kind::EnableAutoMerge,
                ForgePrLifecycleAction::EnableAutoMerge { method: None },
            ),
        ] {
            let (server, client, repo) = server(json!({}), extra).await;
            assert!(
                client
                    .pr_lifecycle(&repo, 42)
                    .await
                    .unwrap()
                    .actions
                    .contains(&kind)
            );
            Mock::given(method("GET"))
                .and(path(format!("{API}/pulls/42/reviews")))
                .respond_with(ResponseTemplate::new(403))
                .with_priority(1)
                .mount(&server)
                .await;
            let now = client.pr_lifecycle(&repo, 42).await.unwrap();
            assert_eq!(now.merge_blocked, Some(ForgeMergeBlock::Checking));
            assert!(!now.actions.contains(&kind));
            assert!(now.actions.contains(&Kind::Close));
            assert!(
                client
                    .apply_pr_lifecycle(&repo, 42, HEAD, action)
                    .await
                    .is_err()
            );
            assert!(writes(&server).await.is_empty());
        }
    }

    #[tokio::test]
    async fn the_read_offers_only_what_works_now() {
        for (what, repository, extra, actions, block) in [
            (
                "ready",
                json!({}),
                json!({}),
                vec![Kind::Merge, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "still being worked out",
                json!({}),
                json!({"mergeable": "UNKNOWN", "mergeStateStatus": "UNKNOWN"}),
                vec![Kind::Merge, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "blocked, auto-merge allowed",
                json!({}),
                json!({"mergeStateStatus": "BLOCKED", "viewerCanEnableAutoMerge": true}),
                vec![Kind::EnableAutoMerge, Kind::ConvertToDraft, Kind::Close],
                Some(ForgeMergeBlock::Rules),
            ),
            (
                "waiting for its checks",
                json!({}),
                json!({
                    "mergeStateStatus": "BLOCKED", "viewerCanDisableAutoMerge": true,
                    "autoMergeRequest": {"mergeMethod": "SQUASH"}
                }),
                vec![Kind::DisableAutoMerge, Kind::ConvertToDraft, Kind::Close],
                Some(ForgeMergeBlock::Rules),
            ),
            (
                "draft",
                json!({}),
                json!({
                    "isDraft": true, "mergeStateStatus": "DRAFT", "viewerCanEnableAutoMerge": true
                }),
                vec![Kind::MarkReady, Kind::Close],
                Some(ForgeMergeBlock::Draft),
            ),
            (
                "behind",
                json!({}),
                json!({"mergeStateStatus": "BEHIND", "viewerCanUpdateBranch": true}),
                vec![Kind::ConvertToDraft, Kind::UpdateBranch, Kind::Close],
                Some(ForgeMergeBlock::Behind),
            ),
            (
                "behind and conflicting",
                json!({}),
                json!({
                    "mergeable": "CONFLICTING", "mergeStateStatus": "DIRTY",
                    "viewerCanUpdateBranch": true
                }),
                vec![Kind::ConvertToDraft, Kind::Close],
                Some(ForgeMergeBlock::Conflicts),
            ),
            (
                "queue",
                json!({}),
                json!({"isMergeQueueEnabled": true}),
                vec![Kind::JoinMergeQueue, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "queued",
                json!({}),
                json!({
                    "isMergeQueueEnabled": true, "isInMergeQueue": true,
                    "mergeQueueEntry": {"position": 3}
                }),
                vec![Kind::LeaveMergeQueue, Kind::Close],
                None,
            ),
            (
                "read-only account",
                json!({"viewerPermission": "READ"}),
                json!({"viewerCanUpdate": false, "viewerCanClose": false}),
                vec![],
                None,
            ),
            (
                "archived",
                json!({"isArchived": true}),
                json!({"viewerCanUpdate": false, "viewerCanClose": false}),
                vec![],
                None,
            ),
            (
                "closed",
                json!({}),
                json!({
                    "state": "CLOSED", "viewerCanReopen": true, "viewerCanDeleteHeadRef": true
                }),
                vec![Kind::Reopen, Kind::DeleteBranch],
                None,
            ),
            (
                "merged",
                json!({}),
                json!({"state": "MERGED", "viewerCanDeleteHeadRef": true}),
                vec![Kind::DeleteBranch, Kind::Revert],
                None,
            ),
            (
                "merged from the default branch",
                json!({}),
                json!({
                    "state": "MERGED", "viewerCanDeleteHeadRef": true, "headRefName": "main"
                }),
                vec![Kind::Revert],
                None,
            ),
            (
                "merged, branch gone",
                json!({}),
                json!({"state": "MERGED", "viewerCanDeleteHeadRef": true, "headRef": null}),
                vec![Kind::Revert],
                None,
            ),
        ] {
            let (_server, client, repo) = server(repository, extra).await;
            let now = client.pr_lifecycle(&repo, 42).await.expect(what);
            assert_eq!(now.actions, actions, "{what}");
            assert_eq!(now.merge_blocked, block, "{what}");
            assert_eq!(now.head_sha, HEAD, "{what}");
        }
    }

    #[tokio::test]
    async fn the_methods_are_the_repositorys_own() {
        let (_server, client, repo) = server(json!({}), json!({})).await;
        let now = client.pr_lifecycle(&repo, 42).await.expect("read");
        assert_eq!(
            now.merge_methods,
            [
                ForgeLifecycleMergeMethod::Merge,
                ForgeLifecycleMergeMethod::Squash
            ]
        );
        assert_eq!(
            now.default_merge_method,
            Some(ForgeLifecycleMergeMethod::Squash)
        );

        // A queue has its own method.
        let (_server, client, repo) = server(
            json!({}),
            json!({"isMergeQueueEnabled": true, "mergeQueueEntry": {"position": 2}}),
        )
        .await;
        let now = client.pr_lifecycle(&repo, 42).await.expect("read");
        assert!(now.merge_methods.is_empty());
        assert_eq!(now.merge_queue.and_then(|queue| queue.position), Some(2));
    }

    /// The merge goes through the guarded merge an agent's does, with the
    /// commit the person saw.
    #[tokio::test]
    async fn a_merge_uses_the_chosen_method_and_the_seen_head() {
        let (server, client, repo) = server(json!({}), json!({})).await;
        mount(
            &server,
            "GET",
            &format!("{API}/pulls/42"),
            ok(json!({
                "state": "open", "merged": false, "draft": false,
                "mergeable_state": "clean", "head": {"sha": HEAD}
            })),
        )
        .await;
        Mock::given(method("PUT"))
            .and(path(format!("{API}/pulls/42/merge")))
            .and(body_partial_json(
                json!({"sha": HEAD, "merge_method": "squash"}),
            ))
            .respond_with(ok(json!({"merged": true, "sha": "abc"})))
            .expect(1)
            .mount(&server)
            .await;
        let action = ForgePrLifecycleAction::Merge {
            method: ForgeLifecycleMergeMethod::Squash,
        };
        let outcome = client
            .apply_pr_lifecycle(&repo, 42, HEAD, action)
            .await
            .expect("merge");
        assert_eq!(outcome.commit.as_deref(), Some("abc"));
        assert_eq!(writes(&server).await.len(), 1);
    }

    #[tokio::test]
    async fn each_mutation_names_the_pull_request_and_its_head() {
        let pinned = json!({"pullRequestId": "PR_42", "expectedHeadOid": HEAD});
        let named = json!({"pullRequestId": "PR_42"});
        for (extra, action, field, input) in [
            (
                json!({"mergeStateStatus": "BLOCKED", "viewerCanEnableAutoMerge": true}),
                ForgePrLifecycleAction::EnableAutoMerge {
                    method: Some(ForgeLifecycleMergeMethod::Squash),
                },
                "enablePullRequestAutoMerge",
                merged_with(pinned.clone(), &json!({"mergeMethod": "SQUASH"})),
            ),
            (
                json!({"autoMergeRequest": {"mergeMethod": "MERGE"}, "viewerCanDisableAutoMerge": true}),
                ForgePrLifecycleAction::DisableAutoMerge,
                "disablePullRequestAutoMerge",
                named.clone(),
            ),
            (
                json!({"isMergeQueueEnabled": true}),
                ForgePrLifecycleAction::JoinMergeQueue,
                "enqueuePullRequest",
                pinned.clone(),
            ),
            (
                json!({"isMergeQueueEnabled": true, "isInMergeQueue": true}),
                ForgePrLifecycleAction::LeaveMergeQueue,
                "dequeuePullRequest",
                json!({"id": "PR_42"}),
            ),
            (
                json!({"isDraft": true}),
                ForgePrLifecycleAction::MarkReady,
                "markPullRequestReadyForReview",
                named.clone(),
            ),
            (
                json!({}),
                ForgePrLifecycleAction::ConvertToDraft,
                "convertPullRequestToDraft",
                named.clone(),
            ),
            (
                json!({}),
                ForgePrLifecycleAction::Close,
                "closePullRequest",
                named.clone(),
            ),
            (
                json!({"state": "CLOSED", "viewerCanReopen": true}),
                ForgePrLifecycleAction::Reopen,
                "reopenPullRequest",
                named.clone(),
            ),
            (
                json!({"viewerCanUpdateBranch": true}),
                ForgePrLifecycleAction::UpdateBranch {
                    method: ForgeUpdateMethod::Rebase,
                },
                "updatePullRequestBranch",
                merged_with(pinned.clone(), &json!({"updateMethod": "REBASE"})),
            ),
        ] {
            let (server, client, repo) = server(json!({}), extra).await;
            accept(&server, field, input, json!({"clientMutationId": null})).await;
            let outcome = client.apply_pr_lifecycle(&repo, 42, HEAD, action).await;
            assert_eq!(outcome.expect(field).action, action.kind());
            assert_eq!(writes(&server).await.len(), 1, "{field}");
        }
    }

    #[tokio::test]
    async fn a_revert_reports_the_pull_request_it_opened() {
        let (server, client, repo) = server(json!({}), json!({"state": "MERGED"})).await;
        accept(
            &server,
            "revertPullRequest",
            json!({"pullRequestId": "PR_42"}),
            json!({"revertPullRequest": {"number": 43, "url": "https://example.test/43"}}),
        )
        .await;
        let outcome = client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::Revert)
            .await
            .expect("revert");
        let opened = outcome.opened.expect("opened");
        assert_eq!(
            (opened.number, opened.web_url.as_str()),
            (43, "https://example.test/43")
        );
    }

    #[tokio::test]
    async fn a_stale_or_unavailable_action_sends_nothing() {
        let merge = ForgePrLifecycleAction::Merge {
            method: ForgeLifecycleMergeMethod::Merge,
        };
        for (what, extra, expected, action) in [
            ("moved head", json!({}), OTHER, merge),
            (
                "short head",
                json!({}),
                "9f2c1d0",
                ForgePrLifecycleAction::Close,
            ),
            (
                "blocked",
                json!({"mergeStateStatus": "BLOCKED"}),
                HEAD,
                merge,
            ),
            (
                "method the repository forbids",
                json!({}),
                HEAD,
                ForgePrLifecycleAction::Merge {
                    method: ForgeLifecycleMergeMethod::Rebase,
                },
            ),
            (
                "not merged",
                json!({}),
                HEAD,
                ForgePrLifecycleAction::Revert,
            ),
            (
                "still open",
                json!({}),
                HEAD,
                ForgePrLifecycleAction::DeleteBranch,
            ),
            (
                "not queued",
                json!({}),
                HEAD,
                ForgePrLifecycleAction::LeaveMergeQueue,
            ),
            (
                "nothing held",
                json!({}),
                HEAD,
                ForgePrLifecycleAction::ApproveWorkflows,
            ),
        ] {
            let (server, client, repo) = server(json!({}), extra).await;
            let result = client.apply_pr_lifecycle(&repo, 42, expected, action).await;
            assert!(
                matches!(
                    result,
                    Err(ForgeError::Conflict(_) | ForgeError::InvalidRequest(_))
                ),
                "{what}: {result:?}"
            );
            assert!(writes(&server).await.is_empty(), "{what}");
        }
    }

    #[tokio::test]
    async fn a_branch_is_deleted_only_at_the_merged_commit_and_unused() {
        let merged = |oid: &str| {
            json!({
                "state": "MERGED", "viewerCanDeleteHeadRef": true,
                "headRef": {"target": {"oid": oid}}
            })
        };
        let dependents = |rows: Value| {
            Mock::given(method("GET"))
                .and(path(format!("{API}/pulls")))
                .and(query_param("base", "fix"))
                .respond_with(ok(rows))
        };

        let (server_, client, repo) = server(json!({}), merged(HEAD)).await;
        dependents(json!([])).mount(&server_).await;
        accept(
            &server_,
            "updateRefs",
            json!({
                "repositoryId": "R_1",
                "refUpdates": [{
                    "name": "refs/heads/fix",
                    "beforeOid": HEAD,
                    "afterOid": "0000000000000000000000000000000000000000",
                }],
            }),
            json!({"clientMutationId": null}),
        )
        .await;
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::DeleteBranch)
            .await
            .expect("deleted");

        let (server_, client, repo) = server(json!({}), merged(OTHER)).await;
        let error = client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::DeleteBranch)
            .await
            .expect_err("newer commits");
        assert!(error.to_string().contains("not deleted"), "{error}");
        assert!(writes(&server_).await.is_empty());

        let (server_, client, repo) = server(json!({}), merged(HEAD)).await;
        dependents(json!([{"number": 50}])).mount(&server_).await;
        let error = client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::DeleteBranch)
            .await
            .expect_err("a stacked pull request");
        assert!(error.to_string().contains("merges into fix"), "{error}");
        assert!(writes(&server_).await.is_empty());
    }

    #[tokio::test]
    async fn held_fork_runs_are_named_and_approved_but_not_deployments() {
        let (server, client, repo) = server(json!({}), json!({"isCrossRepository": true})).await;
        Mock::given(method("GET"))
            .and(path(format!("{API}/actions/runs")))
            .and(query_param("head_sha", HEAD))
            .respond_with(ok(json!({"total_count": 4, "workflow_runs": [
                {"id": 1, "name": "CI", "workflow_id": 10, "event": "pull_request",
                 "run_number": 1, "status": "completed", "conclusion": "action_required"},
                {"id": 2, "name": "CI", "workflow_id": 10, "event": "pull_request",
                 "run_number": 2, "status": "completed", "conclusion": "action_required"},
                {"id": 3, "name": "Deploy", "workflow_id": 11, "event": "pull_request",
                 "run_number": 1, "status": "waiting", "conclusion": null},
                {"id": 4, "name": "Lint", "workflow_id": 12, "event": "pull_request",
                 "run_number": 1, "status": "completed", "conclusion": "success"},
            ]})))
            .mount(&server)
            .await;
        let now = client.pr_lifecycle(&repo, 42).await.expect("read");
        assert_eq!(now.held_workflows, ["CI"]);
        assert!(now.actions.contains(&Kind::ApproveWorkflows));

        Mock::given(method("POST"))
            .and(path(format!("{API}/actions/runs/2/approve")))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::ApproveWorkflows)
            .await
            .expect("approved");
        assert_eq!(writes(&server).await.len(), 1);
    }

    #[tokio::test]
    async fn githubs_reason_for_a_refusal_is_kept_without_secrets() {
        let (server, client, repo) = server(json!({}), json!({})).await;
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains("{ closePullRequest("))
            .respond_with(ok(json!({"data": {"closePullRequest": null}, "errors": [
                {"type": "UNPROCESSABLE", "message": "Could not close with tok-test"}
            ]})))
            .mount(&server)
            .await;
        let error = client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::Close)
            .await
            .expect_err("refused");
        assert!(matches!(&error, ForgeError::Conflict(_)), "{error:?}");
        assert!(error.to_string().contains("Could not close"), "{error}");
        assert!(!error.to_string().contains("tok-test"), "{error}");
    }
}

mod gitlab {
    use super::*;

    const PROJECT: &str = "/api/v4/projects/acme%2Fwidget";
    const LANDED: &str = "1111111111111111111111111111111111111111";

    async fn server(project: Value, extra: Value) -> (MockServer, GitLabClient, ForgeRepoRef) {
        let server = MockServer::start().await;
        let mr = merged_with(
            json!({
                "iid": 42,
                "title": "Fix the widget",
                "state": "opened",
                "draft": false,
                "sha": HEAD,
                "source_branch": "fix",
                "target_branch": "main",
                "source_project_id": 7,
                "target_project_id": 7,
                "detailed_merge_status": "mergeable",
                "merge_when_pipeline_succeeds": false,
                "diverged_commits_count": 0,
                "author": {"username": "alice"},
                "user": {"can_merge": true},
            }),
            &extra,
        );
        let project = merged_with(
            json!({
                "merge_method": "merge",
                "squash_option": "default_off",
                "merge_trains_enabled": false,
                "permissions": {"project_access": {"access_level": 30}, "group_access": null},
            }),
            &project,
        );
        mount(
            &server,
            "GET",
            &format!("{PROJECT}/merge_requests/42"),
            ok(mr),
        )
        .await;
        mount(&server, "GET", PROJECT, ok(project)).await;
        mount(
            &server,
            "GET",
            "/api/v4/user",
            ok(json!({"username": "bob"})),
        )
        .await;
        let client = GitLabClient::new(&server.uri(), "tok-test", 600).expect("client");
        let repo = repo(ForgeKind::GitLab, &server);
        (server, client, repo)
    }

    async fn branch(server: &MockServer, sha: &str) {
        mount(
            server,
            "GET",
            "/api/v4/projects/7/repository/branches/fix",
            ok(json!({
                "name": "fix", "protected": false, "default": false, "can_push": true,
                "commit": {"id": sha}
            })),
        )
        .await;
    }

    #[tokio::test]
    async fn the_read_offers_only_what_works_now() {
        for (what, project, extra, actions, block) in [
            (
                "ready",
                json!({}),
                json!({}),
                vec![Kind::Merge, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "pipeline running",
                json!({}),
                json!({
                    "detailed_merge_status": "ci_still_running",
                    "head_pipeline": {"status": "running"}
                }),
                vec![Kind::EnableAutoMerge, Kind::ConvertToDraft, Kind::Close],
                Some(ForgeMergeBlock::Checks),
            ),
            (
                "pipeline failed",
                json!({}),
                json!({
                    "detailed_merge_status": "ci_must_pass",
                    "head_pipeline": {"status": "failed"}
                }),
                vec![Kind::ConvertToDraft, Kind::Close],
                Some(ForgeMergeBlock::Checks),
            ),
            (
                "behind",
                json!({"merge_method": "ff"}),
                json!({"detailed_merge_status": "need_rebase", "diverged_commits_count": 2}),
                vec![Kind::ConvertToDraft, Kind::UpdateBranch, Kind::Close],
                Some(ForgeMergeBlock::Behind),
            ),
            (
                "draft",
                json!({}),
                json!({
                    "draft": true, "title": "Draft: Fix", "detailed_merge_status": "draft_status"
                }),
                vec![Kind::MarkReady, Kind::Close],
                Some(ForgeMergeBlock::Draft),
            ),
            (
                "merge trains",
                json!({"merge_trains_enabled": true}),
                json!({}),
                vec![Kind::JoinMergeQueue, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "someone else's, read-only",
                json!({"permissions": {"project_access": null, "group_access": null}}),
                json!({"user": {"can_merge": false}}),
                vec![],
                None,
            ),
            (
                "their own, read-only",
                json!({"permissions": {"project_access": null, "group_access": null}}),
                json!({"user": {"can_merge": false}, "author": {"username": "bob"}}),
                vec![Kind::ConvertToDraft, Kind::Close],
                None,
            ),
        ] {
            let (_server, client, repo) = server(project, extra).await;
            let now = client.pr_lifecycle(&repo, 42).await.expect(what);
            assert_eq!(now.actions, actions, "{what}");
            assert_eq!(now.merge_blocked, block, "{what}");
        }
    }

    #[tokio::test]
    async fn the_methods_follow_the_projects_settings() {
        for (project, methods) in [
            (
                json!({}),
                vec![
                    ForgeLifecycleMergeMethod::Merge,
                    ForgeLifecycleMergeMethod::Squash,
                ],
            ),
            (
                json!({"merge_method": "ff", "squash_option": "never"}),
                vec![ForgeLifecycleMergeMethod::Rebase],
            ),
            (
                json!({"squash_option": "always"}),
                vec![ForgeLifecycleMergeMethod::Squash],
            ),
        ] {
            let (_server, client, repo) = server(project, json!({})).await;
            let now = client.pr_lifecycle(&repo, 42).await.expect("read");
            assert_eq!(now.merge_methods, methods);
        }
    }

    #[tokio::test]
    async fn a_merge_sends_the_seen_head() {
        let (server, client, repo) = server(json!({}), json!({})).await;
        Mock::given(method("PUT"))
            .and(path(format!("{PROJECT}/merge_requests/42/merge")))
            .and(body_partial_json(json!({"sha": HEAD, "squash": true})))
            .respond_with(ok(json!({"state": "merged", "squash_commit_sha": LANDED})))
            .expect(1)
            .mount(&server)
            .await;
        let action = ForgePrLifecycleAction::Merge {
            method: ForgeLifecycleMergeMethod::Squash,
        };
        let outcome = client
            .apply_pr_lifecycle(&repo, 42, HEAD, action)
            .await
            .expect("merge");
        assert_eq!(outcome.commit.as_deref(), Some(LANDED));

        let error = client
            .apply_pr_lifecycle(&repo, 42, OTHER, action)
            .await
            .expect_err("stale");
        assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
        assert_eq!(writes(&server).await.len(), 1);
    }

    /// GitLab answers 401 when the account may not merge. That is no reason
    /// to throw the token away.
    #[tokio::test]
    async fn a_refused_merge_is_not_a_rejected_token() {
        let (server, client, repo) = server(json!({}), json!({})).await;
        mount(
            &server,
            "PUT",
            &format!("{PROJECT}/merge_requests/42/merge"),
            ResponseTemplate::new(401).set_body_json(json!({"message": "401 Unauthorized"})),
        )
        .await;
        let action = ForgePrLifecycleAction::Merge {
            method: ForgeLifecycleMergeMethod::Merge,
        };
        let error = client
            .apply_pr_lifecycle(&repo, 42, HEAD, action)
            .await
            .expect_err("refused");
        assert!(matches!(error, ForgeError::Forbidden { .. }), "{error:?}");
    }

    #[tokio::test]
    async fn a_queued_merge_request_leaves_the_train() {
        let (server, client, repo) = server(
            json!({"merge_trains_enabled": true}),
            json!({"merge_when_pipeline_succeeds": true}),
        )
        .await;
        mount(
            &server,
            "GET",
            &format!("{PROJECT}/merge_trains/merge_requests/42"),
            ok(json!({"id": 1, "status": "fresh"})),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(format!(
                "{PROJECT}/merge_requests/42/cancel_merge_when_pipeline_succeeds"
            )))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let now = client.pr_lifecycle(&repo, 42).await.expect("read");
        assert!(now.merge_queue.is_some_and(|queue| queue.queued));
        assert!(now.auto_merge.is_none());
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::LeaveMergeQueue)
            .await
            .expect("left");
    }

    #[tokio::test]
    async fn a_draft_is_marked_ready_by_its_title() {
        let (server, client, repo) =
            server(json!({}), json!({"draft": true, "title": "Draft: Fix"})).await;
        Mock::given(method("PUT"))
            .and(path(format!("{PROJECT}/merge_requests/42")))
            .and(body_partial_json(json!({"title": "Fix"})))
            .respond_with(ok(json!({"draft": false})))
            .expect(1)
            .mount(&server)
            .await;
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::MarkReady)
            .await
            .expect("ready");
    }

    #[tokio::test]
    async fn a_merged_branch_is_deleted_only_at_its_own_head() {
        for (sha, deleted) in [(HEAD, true), (OTHER, false)] {
            let (server, client, repo) = server(json!({}), json!({"state": "merged"})).await;
            branch(&server, sha).await;
            mount(
                &server,
                "GET",
                "/api/v4/projects/7/merge_requests",
                ok(json!([])),
            )
            .await;
            mount(
                &server,
                "DELETE",
                "/api/v4/projects/7/repository/branches/fix",
                ResponseTemplate::new(204),
            )
            .await;
            let result = client
                .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::DeleteBranch)
                .await;
            assert_eq!(result.is_ok(), deleted, "{result:?}");
            assert_eq!(writes(&server).await.len(), usize::from(deleted));
        }
    }

    /// A revert GitLab cannot do leaves no branch behind.
    #[tokio::test]
    async fn a_failed_revert_removes_the_branch_it_made() {
        for works in [true, false] {
            let (server, client, repo) = server(
                json!({}),
                json!({"state": "merged", "merge_commit_sha": LANDED}),
            )
            .await;
            mount(
                &server,
                "POST",
                &format!("{PROJECT}/repository/branches"),
                ResponseTemplate::new(201).set_body_json(json!({"name": "revert-11111111"})),
            )
            .await;
            mount(
                &server,
                "POST",
                &format!("{PROJECT}/repository/commits/{LANDED}/revert"),
                if works {
                    ResponseTemplate::new(201).set_body_json(json!({"id": OTHER}))
                } else {
                    ResponseTemplate::new(400).set_body_json(
                        json!({"message": "Sorry, we cannot revert this commit automatically."}),
                    )
                },
            )
            .await;
            mount(
                &server,
                "POST",
                &format!("{PROJECT}/merge_requests"),
                ResponseTemplate::new(201)
                    .set_body_json(json!({"iid": 43, "web_url": "https://example.test/43"})),
            )
            .await;
            mount(
                &server,
                "DELETE",
                "/api/v4/projects/7/repository/branches/revert-11111111",
                ResponseTemplate::new(204),
            )
            .await;
            let result = client
                .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::Revert)
                .await;
            let deletions = writes(&server)
                .await
                .iter()
                .filter(|request| request.method.as_str() == "DELETE")
                .count();
            if works {
                let opened = result.expect("revert").opened.expect("opened");
                assert_eq!(opened.number, 43);
                assert_eq!(deletions, 0);
            } else {
                let error = result.expect_err("refused");
                assert!(error.to_string().contains("nothing was changed"), "{error}");
                assert_eq!(deletions, 1);
            }
        }
    }
}

mod gitea {
    use super::*;

    const API: &str = "/api/v1/repos/acme/widget";
    const BASE_SHA: &str = "2222222222222222222222222222222222222222";

    /// A server with PR #42, its timeline and the head commit's status.
    async fn server(
        extra: Value,
        timeline: Value,
        status: Value,
    ) -> (MockServer, GiteaClient, ForgeRepoRef) {
        let server = MockServer::start().await;
        let pull = merged_with(
            json!({
                "number": 42,
                "title": "Fix the widget",
                "state": "open",
                "merged": false,
                "draft": false,
                "mergeable": true,
                "merge_base": BASE_SHA,
                "user": {"login": "alice"},
                "head": {"ref": "fix/it", "sha": HEAD, "repo": {
                    "full_name": "acme/widget", "default_branch": "main"
                }},
                "base": {"ref": "main", "sha": BASE_SHA},
            }),
            &extra,
        );
        mount(&server, "GET", &format!("{API}/pulls/42"), ok(pull)).await;
        mount(
            &server,
            "GET",
            API,
            ok(json!({
                "permissions": {"push": true},
                "allow_merge_commits": true,
                "allow_squash_merge": true,
                "allow_rebase": false,
                "allow_rebase_update": true,
                "default_merge_style": "squash",
            })),
        )
        .await;
        mount(
            &server,
            "GET",
            &format!("{API}/issues/42/timeline"),
            ok(timeline),
        )
        .await;
        mount(
            &server,
            "GET",
            &format!("{API}/commits/{HEAD}/status"),
            ok(status),
        )
        .await;
        let client =
            GiteaClient::new(ForgeKind::Gitea, &server.uri(), "tok-test", 600).expect("client");
        let repo = repo(ForgeKind::Gitea, &server);
        (server, client, repo)
    }

    fn done() -> Value {
        json!({"state": "success", "total_count": 1})
    }

    #[tokio::test]
    async fn the_read_offers_only_what_works_now() {
        let pending = json!({"state": "pending", "total_count": 1});
        for (what, extra, timeline, status, actions, block) in [
            (
                "ready",
                json!({}),
                json!([]),
                done(),
                vec![Kind::Merge, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "checks running",
                json!({}),
                json!([]),
                pending.clone(),
                vec![
                    Kind::Merge,
                    Kind::EnableAutoMerge,
                    Kind::ConvertToDraft,
                    Kind::Close,
                ],
                None,
            ),
            (
                "scheduled",
                json!({}),
                json!([
                    {"type": "pull_scheduled_merge"}, {"type": "pull_cancel_scheduled_merge"},
                    {"type": "pull_scheduled_merge"}, {"type": "comment"}
                ]),
                pending,
                vec![Kind::DisableAutoMerge, Kind::ConvertToDraft, Kind::Close],
                None,
            ),
            (
                "draft",
                json!({"draft": true, "title": "WIP: Fix", "mergeable": false}),
                json!([]),
                done(),
                vec![Kind::MarkReady, Kind::Close],
                Some(ForgeMergeBlock::Draft),
            ),
            (
                "behind",
                json!({"merge_base": OTHER}),
                json!([]),
                done(),
                vec![
                    Kind::Merge,
                    Kind::ConvertToDraft,
                    Kind::Close,
                    Kind::UpdateBranch,
                ],
                None,
            ),
        ] {
            let (_server, client, repo) = server(extra, timeline, status).await;
            let now = client.pr_lifecycle(&repo, 42).await.expect(what);
            assert_eq!(now.actions, actions, "{what}");
            assert_eq!(now.merge_blocked, block, "{what}");
            assert_eq!(
                now.default_merge_method,
                Some(ForgeLifecycleMergeMethod::Squash)
            );
        }
    }

    #[tokio::test]
    async fn a_merge_never_forces_and_a_refusal_changes_nothing() {
        let (server, client, repo) = server(json!({}), json!([]), done()).await;
        mount(
            &server,
            "POST",
            &format!("{API}/pulls/42/merge"),
            ResponseTemplate::new(405)
                .set_body_json(json!({"message": "Does not have enough approvals"})),
        )
        .await;
        let action = ForgePrLifecycleAction::Merge {
            method: ForgeLifecycleMergeMethod::Squash,
        };
        let error = client
            .apply_pr_lifecycle(&repo, 42, HEAD, action)
            .await
            .expect_err("refused");
        assert!(matches!(&error, ForgeError::Conflict(_)), "{error:?}");
        assert!(error.to_string().contains("enough approvals"), "{error}");
        let sent = writes(&server).await;
        let body: Value = serde_json::from_slice(&sent[0].body).expect("json");
        assert_eq!(body, json!({"Do": "squash", "head_commit_id": HEAD}));
    }

    #[tokio::test]
    async fn auto_merge_is_scheduled_and_cancelled() {
        let pending = json!({"state": "pending", "total_count": 2});
        let (server_, client, repo) = server(json!({}), json!([]), pending.clone()).await;
        Mock::given(method("POST"))
            .and(path(format!("{API}/pulls/42/merge")))
            .and(body_partial_json(json!({
                "Do": "merge", "head_commit_id": HEAD, "merge_when_checks_succeed": true
            })))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&server_)
            .await;
        let action = ForgePrLifecycleAction::EnableAutoMerge {
            method: Some(ForgeLifecycleMergeMethod::Merge),
        };
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, action)
            .await
            .expect("scheduled");

        let (server_, client, repo) = server(
            json!({}),
            json!([{"type": "pull_scheduled_merge"}]),
            pending,
        )
        .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{API}/pulls/42/merge")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server_)
            .await;
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::DisableAutoMerge)
            .await
            .expect("cancelled");
    }

    #[tokio::test]
    async fn the_branch_is_updated_with_the_chosen_method() {
        let (server, client, repo) = server(json!({"merge_base": OTHER}), json!([]), done()).await;
        Mock::given(method("POST"))
            .and(path(format!("{API}/pulls/42/update")))
            .and(query_param("style", "rebase"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let action = ForgePrLifecycleAction::UpdateBranch {
            method: ForgeUpdateMethod::Rebase,
        };
        client
            .apply_pr_lifecycle(&repo, 42, HEAD, action)
            .await
            .expect("updated");
    }

    #[tokio::test]
    async fn a_merged_branch_is_deleted_unless_another_pull_request_needs_it() {
        for (dependents, deleted) in [
            (json!([]), true),
            (json!([{"base": {"ref": "fix/it"}}]), false),
        ] {
            let (server, client, repo) = server(
                json!({"state": "closed", "merged": true}),
                json!([]),
                done(),
            )
            .await;
            let branch = format!("{API}/branches/fix/it");
            mount(
                &server,
                "GET",
                &branch,
                ok(json!({
                    "protected": false, "user_can_push": true, "commit": {"id": HEAD}
                })),
            )
            .await;
            mount(&server, "GET", &format!("{API}/pulls"), ok(dependents)).await;
            mount(&server, "DELETE", &branch, ResponseTemplate::new(204)).await;
            let now = client.pr_lifecycle(&repo, 42).await.expect("read");
            assert_eq!(now.actions, [Kind::DeleteBranch]);
            let result = client
                .apply_pr_lifecycle(&repo, 42, HEAD, ForgePrLifecycleAction::DeleteBranch)
                .await;
            assert_eq!(result.is_ok(), deleted, "{result:?}");
            assert_eq!(writes(&server).await.len(), usize::from(deleted));
        }
    }
}

#[tokio::test]
async fn a_forge_without_actions_says_so_and_sends_nothing() {
    let client = rein_forge::BitbucketClient::new("https://bitbucket.org", "tok-test", None, 600)
        .expect("client");
    let repo = ForgeRepoRef {
        forge: ForgeKind::Bitbucket,
        base_url: "https://bitbucket.org".into(),
        owner: "acme".into(),
        repo: "widget".into(),
    };
    assert!(matches!(
        client.pr_lifecycle(&repo, 1).await,
        Err(ForgeError::Unsupported(_))
    ));
    assert!(matches!(
        client
            .apply_pr_lifecycle(&repo, 1, HEAD, ForgePrLifecycleAction::Close)
            .await,
        Err(ForgeError::Unsupported(_))
    ));
    // The review page's own actions reach more forges than the lifecycle, but
    // not one whose client only reads and comments.
    let client =
        rein_forge::GitCafeClient::new("https://git.cafe", "tok-test", 600).expect("client");
    let repo = ForgeRepoRef {
        forge: ForgeKind::GitCafe,
        base_url: "https://git.cafe".into(),
        ..repo
    };
    assert!(matches!(
        client.pr_actions(&repo, 1).await,
        Err(ForgeError::Unsupported(_))
    ));
}
