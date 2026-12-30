//! GitHub's pull request lifecycle: merge, auto-merge, merge queue, draft,
//! close, branch update and deletion, revert and held workflow approval.
//!
//! One GraphQL read answers what the account may do. GitHub works out the
//! `viewerCan…` fields itself, so the page never guesses a permission. The
//! fields need github.com or GitHub Enterprise Server 3.12 (merge queues).

use rein_protocol::{
    ForgeAutoMerge, ForgeLifecycleMergeMethod, ForgeMergeBlock, ForgeMergeQueue, ForgeOpenedPr,
    ForgePrActionKind, ForgePrActionOutcome, ForgePrLifecycle, ForgePrLifecycleAction,
    ForgeRepoRef, ForgeUpdateMethod,
};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitHubClient, encode_segment, graphql_rate_limit};
use crate::common::{optional_deadline, optional_read, optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::pr_actions::{branch_in_use, branch_moved, guard};
use crate::pulls::{MergeRequest, full_sha};
use crate::signals::optional;

/// The commit id that stands for "no commit" in a ref update.
const NO_COMMIT: &str = "0000000000000000000000000000000000000000";

/// The most held runs approved in one action.
const MAX_HELD_RUNS: usize = 50;

const LIFECYCLE: &str = r#"
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    isArchived
    viewerPermission
    viewerDefaultMergeMethod
    mergeCommitAllowed
    squashMergeAllowed
    rebaseMergeAllowed
    pullRequest(number: $number) {
      id
      state
      isDraft
      isCrossRepository
      headRefName
      headRefOid
      headRef { target { oid } }
      headRepository { id name owner { login } defaultBranchRef { name } }
      mergeable
      mergeStateStatus
      isInMergeQueue
      isMergeQueueEnabled
      mergeQueueEntry { position }
      autoMergeRequest { mergeMethod }
      viewerCanUpdate
      viewerCanClose
      viewerCanReopen
      viewerCanUpdateBranch
      viewerCanEnableAutoMerge
      viewerCanDisableAutoMerge
      viewerCanDeleteHeadRef
    }
  }
}"#;

/// A workflow run a maintainer has to allow.
struct HeldRun {
    id: u64,
    name: String,
}

/// What an action needs besides the offered actions.
struct Read {
    lifecycle: ForgePrLifecycle,
    pull: Value,
    held: Vec<HeldRun>,
}

impl GitHubClient {
    pub(super) async fn read_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrLifecycle> {
        let mut now = self.lifecycle(repo, number).await?.lifecycle;
        let merges = |kind: &ForgePrActionKind| {
            matches!(
                kind,
                ForgePrActionKind::Merge
                    | ForgePrActionKind::JoinMergeQueue
                    | ForgePrActionKind::EnableAutoMerge
            )
        };
        // A stack can use a method even while this layer is behind its
        // temporary base and GitHub offers no immediate merge action.
        if !now.merge_methods.is_empty() || now.actions.iter().any(merges) {
            let snapshot = self.snapshot(repo, number);
            let reviews = snapshot
                .reviews
                .complete
                .get_or_init(|| self.fetch_reviews(repo, number, &snapshot.reviews));
            if !matches!(
                optional_read(optional_deadline(), reviews).await,
                Some(Ok(_))
            ) {
                now.actions.retain(|kind| !merges(kind));
                now.merge_blocked = Some(ForgeMergeBlock::Checking);
                now.merge_methods.clear();
                now.default_merge_method = None;
            }
        }
        Ok(now)
    }

    async fn lifecycle(&self, repo: &ForgeRepoRef, number: u32) -> Result<Read> {
        validate_repo(repo)?;
        let data = self
            .action_data(
                LIFECYCLE,
                json!({"owner": repo.owner, "repo": repo.repo, "number": number}),
            )
            .await?;
        let repository = &data["repository"];
        let pull = repository["pullRequest"].clone();
        let mut lifecycle = map_lifecycle(repo, number, repository, &pull)?;
        let mut held = Vec::new();
        // GitHub holds only the runs of a fork's pull request.
        if can_write(repository)
            && pull["state"] == "OPEN"
            && pull["isCrossRepository"].as_bool() == Some(true)
        {
            let runs = self.held_runs(repo, &lifecycle.head_sha).await;
            held = optional("held workflows", runs)?.unwrap_or_default();
            lifecycle.held_workflows = held.iter().map(|run| run.name.clone()).collect();
            if !held.is_empty() {
                lifecycle.actions.push(ForgePrActionKind::ApproveWorkflows);
            }
        }
        Ok(Read {
            lifecycle,
            pull,
            held,
        })
    }

    /// The head commit's runs that wait for a maintainer. `None` when the
    /// token cannot see workflow runs.
    ///
    /// A run held by a deployment environment is not one of them: allowing it
    /// deploys, which is another decision.
    async fn held_runs(&self, repo: &ForgeRepoRef, sha: &str) -> Result<Option<Vec<HeldRun>>> {
        let url = format!(
            "{}/actions/runs?head_sha={sha}&per_page=100",
            self.repo_url(repo)
        );
        let Some(runs) = self.linked_pages(&url, Some("workflow_runs")).await? else {
            return Ok(None);
        };
        // A newer run of the same workflow replaces a held one.
        let mut newest = std::collections::HashMap::new();
        for run in &runs {
            let key = (run["workflow_id"].as_u64(), text(run, "event"));
            let started = run["run_number"].as_u64().unwrap_or_default();
            let top = newest.entry(key).or_insert(started);
            *top = started.max(*top);
        }
        Ok(Some(
            runs.iter()
                .filter(|run| {
                    run["conclusion"] == "action_required" || run["status"] == "action_required"
                })
                .filter(|run| {
                    let key = (run["workflow_id"].as_u64(), text(run, "event"));
                    newest.get(&key).copied()
                        == Some(run["run_number"].as_u64().unwrap_or_default())
                })
                .filter_map(|run| {
                    Some(HeldRun {
                        id: run["id"].as_u64()?,
                        name: optional_text(run, "name")
                            .filter(|name| !name.is_empty())
                            .unwrap_or_else(|| "workflow".into()),
                    })
                })
                .take(MAX_HELD_RUNS)
                .collect(),
        ))
    }

    pub(super) async fn perform(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected: &str,
        action: ForgePrLifecycleAction,
    ) -> Result<ForgePrActionOutcome> {
        full_sha(expected)?;
        let read = self.lifecycle(repo, number).await?;
        guard(&read.lifecycle, expected, action)?;
        if matches!(
            action,
            ForgePrLifecycleAction::EnableAutoMerge { .. } | ForgePrLifecycleAction::JoinMergeQueue
        ) {
            self.require_reviews(repo, number).await?;
        }
        let id = text(&read.pull, "id");
        let head = &read.lifecycle.head_sha;
        let mut outcome = ForgePrActionOutcome::done(action.kind());
        match action {
            ForgePrLifecycleAction::Merge { method } => {
                let merged = self
                    .merge_pull(
                        repo,
                        number,
                        &MergeRequest {
                            expected_head: head.clone(),
                            method: Some(method.into()),
                            title: None,
                            message: None,
                        },
                    )
                    .await?;
                outcome.commit = merged.merge_sha;
            }
            ForgePrLifecycleAction::EnableAutoMerge { method } => {
                let mut input = json!({"pullRequestId": id, "expectedHeadOid": head});
                if let Some(method) = method {
                    input["mergeMethod"] = json!(graphql_method(method));
                }
                self.mutate(
                    "enablePullRequestAutoMerge",
                    "EnablePullRequestAutoMergeInput",
                    "pullRequest { id }",
                    input,
                )
                .await?;
            }
            ForgePrLifecycleAction::DisableAutoMerge => {
                self.mutate(
                    "disablePullRequestAutoMerge",
                    "DisablePullRequestAutoMergeInput",
                    "pullRequest { id }",
                    json!({"pullRequestId": id}),
                )
                .await?;
            }
            ForgePrLifecycleAction::JoinMergeQueue => {
                self.mutate(
                    "enqueuePullRequest",
                    "EnqueuePullRequestInput",
                    "mergeQueueEntry { id }",
                    json!({"pullRequestId": id, "expectedHeadOid": head}),
                )
                .await?;
            }
            ForgePrLifecycleAction::LeaveMergeQueue => {
                self.mutate(
                    "dequeuePullRequest",
                    "DequeuePullRequestInput",
                    "mergeQueueEntry { id }",
                    json!({"id": id}),
                )
                .await?;
            }
            ForgePrLifecycleAction::MarkReady => {
                self.mutate(
                    "markPullRequestReadyForReview",
                    "MarkPullRequestReadyForReviewInput",
                    "pullRequest { id }",
                    json!({"pullRequestId": id}),
                )
                .await?;
            }
            ForgePrLifecycleAction::ConvertToDraft => {
                self.mutate(
                    "convertPullRequestToDraft",
                    "ConvertPullRequestToDraftInput",
                    "pullRequest { id }",
                    json!({"pullRequestId": id}),
                )
                .await?;
            }
            ForgePrLifecycleAction::Close => {
                self.mutate(
                    "closePullRequest",
                    "ClosePullRequestInput",
                    "pullRequest { id }",
                    json!({"pullRequestId": id}),
                )
                .await?;
            }
            ForgePrLifecycleAction::Reopen => {
                self.mutate(
                    "reopenPullRequest",
                    "ReopenPullRequestInput",
                    "pullRequest { id }",
                    json!({"pullRequestId": id}),
                )
                .await?;
            }
            ForgePrLifecycleAction::UpdateBranch { method } => {
                let method = match method {
                    ForgeUpdateMethod::Merge => "MERGE",
                    ForgeUpdateMethod::Rebase => "REBASE",
                };
                self.mutate(
                    "updatePullRequestBranch",
                    "UpdatePullRequestBranchInput",
                    "pullRequest { id }",
                    json!({
                        "pullRequestId": id,
                        "expectedHeadOid": head,
                        "updateMethod": method,
                    }),
                )
                .await?;
            }
            ForgePrLifecycleAction::DeleteBranch => {
                self.delete_head(repo, &read.pull, head).await?;
            }
            ForgePrLifecycleAction::Revert => {
                let payload = self
                    .mutate(
                        "revertPullRequest",
                        "RevertPullRequestInput",
                        "revertPullRequest { number url }",
                        json!({"pullRequestId": id}),
                    )
                    .await?;
                let opened = &payload["revertPullRequest"];
                outcome.opened = Some(ForgeOpenedPr {
                    number: opened["number"]
                        .as_u64()
                        .and_then(|number| u32::try_from(number).ok())
                        .ok_or_else(|| {
                            ForgeError::Parse("GitHub named no pull request for the revert".into())
                        })?,
                    web_url: text(opened, "url"),
                });
            }
            ForgePrLifecycleAction::ApproveWorkflows => self.approve_runs(repo, &read.held).await?,
        }
        Ok(outcome)
    }

    /// Deletes the pull request's source branch while it still ends at the
    /// pull request's own head.
    async fn delete_head(&self, repo: &ForgeRepoRef, pull: &Value, head: &str) -> Result<()> {
        let branch = text(pull, "headRefName");
        if pull["headRef"]["target"]["oid"].as_str() != Some(head) {
            return Err(branch_moved(&branch));
        }
        let source = &pull["headRepository"];
        let (Some(id), Some(owner), Some(name)) = (
            source["id"].as_str(),
            source["owner"]["login"].as_str(),
            source["name"].as_str(),
        ) else {
            return Err(ForgeError::Parse(
                "GitHub named no repository for the source branch".into(),
            ));
        };
        let source = ForgeRepoRef {
            owner: owner.to_owned(),
            repo: name.to_owned(),
            ..repo.clone()
        };
        validate_repo(&source)?;
        let dependents = self
            .http
            .get_json_fresh(&format!(
                "{}/pulls?state=open&per_page=1&base={}",
                self.repo_url(&source),
                encode_segment(&branch)
            ))
            .await?;
        match dependents.as_array().map(Vec::len) {
            Some(0) => {}
            Some(_) => return Err(branch_in_use(&branch)),
            None => return Err(ForgeError::Parse("GitHub returned no PR list".into())),
        }
        // `beforeOid` makes GitHub refuse the deletion when someone pushes in
        // the meantime, which the REST endpoint cannot do.
        self.mutate(
            "updateRefs",
            "UpdateRefsInput",
            "clientMutationId",
            json!({
                "repositoryId": id,
                "refUpdates": [{
                    "name": format!("refs/heads/{branch}"),
                    "beforeOid": head,
                    "afterOid": NO_COMMIT,
                }],
            }),
        )
        .await?;
        Ok(())
    }

    async fn approve_runs(&self, repo: &ForgeRepoRef, held: &[HeldRun]) -> Result<()> {
        for (done, run) in held.iter().enumerate() {
            let url = format!("{}/actions/runs/{}/approve", self.repo_url(repo), run.id);
            let answer = match self.http.request(Method::POST, &url, None, false).await {
                Ok(response) => self.http.json(response).map(drop),
                Err(error) => Err(error),
            };
            match answer {
                Ok(()) => {}
                Err(error) if done == 0 => return Err(error),
                Err(error) => {
                    return Err(ForgeError::Conflict(format!(
                        "{done} of {} workflow runs were approved, then {} was not: {error}",
                        held.len(),
                        run.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// Runs one mutation and returns its payload.
    pub(super) async fn mutate(
        &self,
        field: &str,
        input_type: &str,
        selection: &str,
        input: Value,
    ) -> Result<Value> {
        let query = format!(
            "mutation($input: {input_type}!) {{ {field}(input: $input) {{ {selection} }} }}"
        );
        let mut data = self
            .action_data(&query, json!({"input": input}))
            .await
            .map_err(|error| match error {
                ForgeError::Unanswered(message) => ForgeError::Unanswered(format!(
                    "{message}; the change was sent but not confirmed, so read the pull request \
                     before trying again"
                )),
                error => error,
            })?;
        let payload = data[field].take();
        if payload.is_null() {
            return Err(ForgeError::Unanswered(
                "GitHub did not confirm the change; read the pull request again".into(),
            ));
        }
        Ok(payload)
    }

    /// Runs one GraphQL operation and returns its `data`. Any error in the
    /// answer fails the call. GitHub's reason is kept, with secrets removed
    /// as for a REST error: it says which rule stopped the action.
    pub(super) async fn action_data(&self, query: &str, variables: Value) -> Result<Value> {
        let mut value = self
            .http
            .post_json(
                &self.graphql,
                &json!({"query": query, "variables": variables}),
            )
            .await?;
        if let Some(error) = graphql_rate_limit(&value) {
            return Err(error);
        }
        if let Some(errors) = value["errors"].as_array().filter(|list| !list.is_empty()) {
            let message = errors
                .iter()
                .filter_map(|error| error["message"].as_str())
                .map(|message| self.http.sanitize(message))
                .collect::<Vec<_>>()
                .join("; ");
            let any = |kinds: &[&str]| {
                errors.iter().any(|error| {
                    error["type"]
                        .as_str()
                        .is_some_and(|kind| kinds.contains(&kind))
                })
            };
            return Err(if any(&["NOT_FOUND"]) {
                ForgeError::NotFound(message)
            } else if any(&["FORBIDDEN", "INSUFFICIENT_SCOPES"]) {
                ForgeError::Forbidden {
                    forge: self.http.forge(),
                    message,
                }
            } else if errors
                .iter()
                .any(|error| error["extensions"]["code"] == "undefinedField")
            {
                ForgeError::Unsupported(
                    "this GitHub Enterprise Server is too old for pull request actions; rein \
                     needs 3.12 or newer"
                        .into(),
                )
            } else {
                ForgeError::Conflict(format!("GitHub refused: {message}"))
            });
        }
        Ok(value["data"].take())
    }
}

/// Whether the account may push to the repository.
fn can_write(repository: &Value) -> bool {
    repository["isArchived"].as_bool() != Some(true)
        && matches!(
            repository["viewerPermission"].as_str(),
            Some("WRITE" | "MAINTAIN" | "ADMIN")
        )
}

fn graphql_method(method: ForgeLifecycleMergeMethod) -> &'static str {
    match method {
        ForgeLifecycleMergeMethod::Merge => "MERGE",
        ForgeLifecycleMergeMethod::Squash => "SQUASH",
        ForgeLifecycleMergeMethod::Rebase => "REBASE",
    }
}

fn parse_method(value: &Value) -> Option<ForgeLifecycleMergeMethod> {
    match value.as_str()? {
        "MERGE" => Some(ForgeLifecycleMergeMethod::Merge),
        "SQUASH" => Some(ForgeLifecycleMergeMethod::Squash),
        "REBASE" => Some(ForgeLifecycleMergeMethod::Rebase),
        _ => None,
    }
}

fn map_lifecycle(
    repo: &ForgeRepoRef,
    number: u32,
    repository: &Value,
    pull: &Value,
) -> Result<ForgePrLifecycle> {
    let head_sha = full_sha(pull["headRefOid"].as_str().unwrap_or_default())
        .map_err(|_| ForgeError::Parse("GitHub named no head commit".into()))?;
    let flag = |name: &str| pull[name].as_bool() == Some(true);
    let state = pull["state"].as_str().unwrap_or_default();
    let open = state == "OPEN";
    let draft = flag("isDraft");
    let write = can_write(repository);
    let queued = flag("isInMergeQueue");
    let queue = flag("isMergeQueueEnabled") || queued;
    let auto_merge = pull["autoMergeRequest"]
        .is_object()
        .then(|| ForgeAutoMerge {
            method: parse_method(&pull["autoMergeRequest"]["mergeMethod"]),
        });
    let merge_methods: Vec<ForgeLifecycleMergeMethod> = [
        ("mergeCommitAllowed", ForgeLifecycleMergeMethod::Merge),
        ("squashMergeAllowed", ForgeLifecycleMergeMethod::Squash),
        ("rebaseMergeAllowed", ForgeLifecycleMergeMethod::Rebase),
    ]
    .into_iter()
    .filter(|(key, _)| repository[*key].as_bool() == Some(true))
    .map(|(_, method)| method)
    .collect();
    // An unknown state is not a block: the merge itself waits for GitHub to
    // work it out, and refuses when the answer is no.
    let blocked = if draft {
        Some(ForgeMergeBlock::Draft)
    } else if pull["mergeable"] == "CONFLICTING" {
        Some(ForgeMergeBlock::Conflicts)
    } else {
        match pull["mergeStateStatus"].as_str() {
            Some("CLEAN" | "UNSTABLE" | "HAS_HOOKS" | "UNKNOWN") => None,
            Some("DRAFT") => Some(ForgeMergeBlock::Draft),
            Some("DIRTY") => Some(ForgeMergeBlock::Conflicts),
            Some("BEHIND") => Some(ForgeMergeBlock::Behind),
            _ => Some(ForgeMergeBlock::Rules),
        }
    };
    let branch_exists = pull["headRef"].is_object();
    let default_branch =
        pull["headRepository"]["defaultBranchRef"]["name"].as_str() == pull["headRefName"].as_str();

    let mut actions = Vec::new();
    let mut offer = |when: bool, action: ForgePrActionKind| {
        if when {
            actions.push(action);
        }
    };
    let may_merge = open && write && !queued;
    offer(
        may_merge && !queue && blocked.is_none() && !merge_methods.is_empty(),
        ForgePrActionKind::Merge,
    );
    offer(
        may_merge && queue && blocked.is_none(),
        ForgePrActionKind::JoinMergeQueue,
    );
    // GitHub refuses auto-merge for a pull request that can merge right now.
    offer(
        open && !queued
            && auto_merge.is_none()
            && blocked.is_some_and(|block| block != ForgeMergeBlock::Draft)
            && flag("viewerCanEnableAutoMerge")
            && (queue || !merge_methods.is_empty()),
        ForgePrActionKind::EnableAutoMerge,
    );
    offer(
        auto_merge.is_some() && flag("viewerCanDisableAutoMerge"),
        ForgePrActionKind::DisableAutoMerge,
    );
    offer(queued && write, ForgePrActionKind::LeaveMergeQueue);
    offer(
        open && draft && flag("viewerCanUpdate"),
        ForgePrActionKind::MarkReady,
    );
    offer(
        open && !draft && !queued && flag("viewerCanUpdate"),
        ForgePrActionKind::ConvertToDraft,
    );
    let update = open
        && !queued
        && flag("viewerCanUpdateBranch")
        && blocked != Some(ForgeMergeBlock::Conflicts);
    offer(update, ForgePrActionKind::UpdateBranch);
    offer(open && flag("viewerCanClose"), ForgePrActionKind::Close);
    offer(
        state == "CLOSED" && flag("viewerCanReopen"),
        ForgePrActionKind::Reopen,
    );
    // Deleting the branch of an open pull request would close it.
    offer(
        !open && branch_exists && !default_branch && flag("viewerCanDeleteHeadRef"),
        ForgePrActionKind::DeleteBranch,
    );
    offer(state == "MERGED" && write, ForgePrActionKind::Revert);

    let default_merge_method = parse_method(&repository["viewerDefaultMergeMethod"])
        .filter(|method| merge_methods.contains(method));
    Ok(ForgePrLifecycle {
        repo: repo.clone(),
        number,
        head_sha,
        actions,
        // A queue merges its own way.
        merge_methods: if queue { Vec::new() } else { merge_methods },
        default_merge_method: default_merge_method.filter(|_| !queue),
        merge_blocked: blocked.filter(|_| may_merge),
        update_methods: if update {
            vec![ForgeUpdateMethod::Merge, ForgeUpdateMethod::Rebase]
        } else {
            Vec::new()
        },
        auto_merge,
        merge_queue: queue.then(|| ForgeMergeQueue {
            queued,
            position: pull["mergeQueueEntry"]["position"]
                .as_u64()
                .and_then(|position| u32::try_from(position).ok()),
        }),
        held_workflows: Vec::new(),
    })
}
