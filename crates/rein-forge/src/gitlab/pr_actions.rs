//! GitLab's merge request lifecycle: merge, auto-merge, merge train, draft,
//! close, rebase, source branch deletion and revert.
//!
//! GitLab says whether the account may merge (`user.can_merge`) and names one
//! blocker at a time (`detailed_merge_status`). The rest comes from the
//! account's access level on the project. GitLab has no request that merges
//! the target branch into the source, so the only update is a rebase, and it
//! holds no runs for a maintainer to approve the way GitHub does.

use rein_protocol::{
    ForgeAutoMerge, ForgeLifecycleMergeMethod, ForgeMergeBlock, ForgeMergeQueue, ForgeOpenedPr,
    ForgePrActionKind, ForgePrActionOutcome, ForgePrLifecycle, ForgePrLifecycleAction,
    ForgeRepoRef, ForgeUpdateMethod,
};
use reqwest::Method;
use serde_json::{Value, json};

use super::GitLabClient;
use crate::Forge as _;
use crate::common::{draft_title, optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::http::encode_path_segment;
use crate::pr_actions::{branch_in_use, branch_moved, guard, ready_title};
use crate::pulls::full_sha;
use crate::signals::optional;

/// Title markers GitLab reads as a draft.
const DRAFT_MARKERS: &[&str] = &["Draft:", "[Draft]", "(Draft)"];

/// The access level that may push and merge by default (Developer).
const DEVELOPER: u64 = 30;

/// What an action needs besides the offered actions.
struct Read {
    lifecycle: ForgePrLifecycle,
    mr: Value,
}

impl GitLabClient {
    pub(super) async fn read_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrLifecycle> {
        Ok(self.lifecycle(repo, number).await?.lifecycle)
    }

    async fn fresh_mr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.http
            .get_json_fresh(&format!(
                "{}?include_diverged_commits_count=true&include_rebase_in_progress=true",
                self.mr_url(repo, number)
            ))
            .await
    }

    /// The source branch as it is now, `None` when it is gone or this account
    /// cannot see it.
    async fn source_branch(&self, mr: &Value) -> Result<Option<Value>> {
        let (Some(project), branch) = (mr["source_project_id"].as_u64(), text(mr, "source_branch"))
        else {
            return Ok(None);
        };
        let read = self
            .http
            .get_json_fresh(&format!(
                "{}/projects/{project}/repository/branches/{}",
                self.api,
                encode_path_segment(&branch)
            ))
            .await;
        match read {
            Ok(branch) => Ok(Some(branch)),
            Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn lifecycle(&self, repo: &ForgeRepoRef, number: u32) -> Result<Read> {
        validate_repo(repo)?;
        let mr = self.fresh_mr(repo, number).await?;
        let project = self.http.get_json(&self.project_url(repo)).await?;
        let archived = project["archived"].as_bool() == Some(true);
        let access = ["project_access", "group_access"]
            .iter()
            .filter_map(|kind| project["permissions"][*kind]["access_level"].as_u64())
            .max()
            .unwrap_or_default();
        let write = !archived && access >= DEVELOPER;
        let can_merge = !archived && mr["user"]["can_merge"].as_bool() == Some(true);
        let state = mr["state"].as_str().unwrap_or_default();
        let open = state == "opened";
        // An author without access to the project can still edit and close
        // their own merge request.
        let can_edit = write
            || (!archived
                && matches!(state, "opened" | "closed")
                && self.viewer().await?.login == text(&mr["author"], "username"));

        let head_sha = full_sha(mr["sha"].as_str().unwrap_or_default())
            .map_err(|_| ForgeError::Parse("GitLab named no head commit".into()))?;
        let draft = mr["draft"].as_bool() == Some(true);
        let waiting = open && mr["merge_when_pipeline_succeeds"].as_bool() == Some(true);
        let trains = project["merge_trains_enabled"].as_bool() == Some(true);
        let on_train = if waiting && trains {
            let car = self
                .http
                .get_json_fresh(&format!(
                    "{}/merge_trains/merge_requests/{number}",
                    self.project_url(repo)
                ))
                .await;
            optional("merge train", car.map(Some))?.is_some()
        } else {
            false
        };
        let source = if matches!(state, "merged" | "closed") {
            self.source_branch(&mr).await?
        } else {
            None
        };

        let blocked = merge_block(&mr, draft);
        let merge_methods = merge_methods(&project);
        let pipeline_runs = matches!(
            mr["head_pipeline"]["status"].as_str(),
            Some("created" | "waiting_for_resource" | "preparing" | "pending" | "running")
        );
        let behind = mr["diverged_commits_count"]
            .as_u64()
            .is_some_and(|count| count > 0)
            || mr["detailed_merge_status"] == "need_rebase";
        let same_project = mr["source_project_id"] == mr["target_project_id"];
        let can_push_source = (same_project && write)
            || (can_merge && mr["allow_collaboration"].as_bool() == Some(true));

        let mut actions = Vec::new();
        let mut offer = |when: bool, action: ForgePrActionKind| {
            if when {
                actions.push(action);
            }
        };
        let may_merge = open && can_merge && !waiting;
        // A direct merge would jump a merge train and restart every car.
        offer(
            may_merge && !trains && blocked.is_none(),
            ForgePrActionKind::Merge,
        );
        offer(
            may_merge && trains && blocked.is_none(),
            ForgePrActionKind::JoinMergeQueue,
        );
        // Without a running pipeline GitLab would merge at once instead.
        offer(
            may_merge
                && !trains
                && pipeline_runs
                && matches!(blocked, None | Some(ForgeMergeBlock::Checks)),
            ForgePrActionKind::EnableAutoMerge,
        );
        offer(
            waiting && !on_train && (can_merge || can_edit),
            ForgePrActionKind::DisableAutoMerge,
        );
        offer(on_train && can_merge, ForgePrActionKind::LeaveMergeQueue);
        offer(
            open && draft && can_edit && ready_title(&text(&mr, "title"), DRAFT_MARKERS).is_some(),
            ForgePrActionKind::MarkReady,
        );
        offer(
            open && !draft && !waiting && can_edit,
            ForgePrActionKind::ConvertToDraft,
        );
        let update = open
            && behind
            && can_push_source
            && !waiting
            && !matches!(
                blocked,
                Some(ForgeMergeBlock::Conflicts | ForgeMergeBlock::Checking)
            );
        offer(update, ForgePrActionKind::UpdateBranch);
        offer(open && can_edit, ForgePrActionKind::Close);
        // GitLab cannot reopen a merge request whose source branch is gone.
        offer(
            state == "closed" && can_edit && source.is_some(),
            ForgePrActionKind::Reopen,
        );
        offer(
            source.as_ref().is_some_and(|branch| {
                branch["can_push"].as_bool() == Some(true)
                    && branch["protected"].as_bool() == Some(false)
                    && branch["default"].as_bool() != Some(true)
            }),
            ForgePrActionKind::DeleteBranch,
        );
        offer(
            state == "merged" && write && landed_commit(&mr).is_some(),
            ForgePrActionKind::Revert,
        );

        let default_merge_method = Some(ForgeLifecycleMergeMethod::Squash)
            .filter(|method| {
                mr["squash_on_merge"].as_bool() == Some(true) && merge_methods.contains(method)
            })
            .or_else(|| merge_methods.first().copied());
        let lifecycle = ForgePrLifecycle {
            repo: repo.clone(),
            number,
            head_sha,
            actions,
            merge_methods: if trains { Vec::new() } else { merge_methods },
            default_merge_method: default_merge_method.filter(|_| !trains),
            merge_blocked: blocked.filter(|_| may_merge),
            update_methods: if update {
                vec![ForgeUpdateMethod::Rebase]
            } else {
                Vec::new()
            },
            auto_merge: (waiting && !on_train).then(|| ForgeAutoMerge {
                method: mr["squash_on_merge"]
                    .as_bool()
                    .filter(|squash| *squash)
                    .map(|_| ForgeLifecycleMergeMethod::Squash),
            }),
            merge_queue: trains.then_some(ForgeMergeQueue {
                queued: on_train,
                position: None,
            }),
            held_workflows: Vec::new(),
        };
        Ok(Read { lifecycle, mr })
    }

    pub(super) async fn perform(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected: &str,
        action: ForgePrLifecycleAction,
    ) -> Result<ForgePrActionOutcome> {
        full_sha(expected)?;
        let Read { lifecycle, mr } = self.lifecycle(repo, number).await?;
        guard(&lifecycle, expected, action)?;
        let head = lifecycle.head_sha.as_str();
        let url = self.mr_url(repo, number);
        let mut outcome = ForgePrActionOutcome::done(action.kind());
        match action {
            ForgePrLifecycleAction::Merge { method } => {
                outcome.commit = self.merge_now(repo, number, head, method).await?;
            }
            ForgePrLifecycleAction::EnableAutoMerge { method } => {
                let body = json!({
                    "sha": head,
                    "squash": method == Some(ForgeLifecycleMergeMethod::Squash),
                    // The name before and after GitLab 17.11.
                    "merge_when_pipeline_succeeds": true,
                    "auto_merge": true,
                });
                let value = self
                    .merge_write(Method::PUT, &format!("{url}/merge"), &body)
                    .await?;
                if value["state"] != "merged"
                    && value["merge_when_pipeline_succeeds"].as_bool() != Some(true)
                {
                    return Err(ForgeError::Conflict(
                        "GitLab did not turn on auto-merge".into(),
                    ));
                }
            }
            // One request cancels either: GitLab takes a merge request on a
            // train off it.
            ForgePrLifecycleAction::DisableAutoMerge | ForgePrLifecycleAction::LeaveMergeQueue => {
                self.merge_write(
                    Method::POST,
                    &format!("{url}/cancel_merge_when_pipeline_succeeds"),
                    &json!({}),
                )
                .await?;
            }
            ForgePrLifecycleAction::JoinMergeQueue => {
                self.merge_write(
                    Method::POST,
                    &format!(
                        "{}/merge_trains/merge_requests/{number}",
                        self.project_url(repo)
                    ),
                    &json!({
                        "sha": head,
                        "squash": mr["squash_on_merge"].as_bool() == Some(true),
                    }),
                )
                .await?;
            }
            ForgePrLifecycleAction::MarkReady => {
                let title = ready_title(&text(&mr, "title"), DRAFT_MARKERS)
                    .ok_or_else(|| ForgeError::Conflict("the title marks no draft".into()))?;
                self.retitle(&url, &title, false).await?;
            }
            ForgePrLifecycleAction::ConvertToDraft => {
                let title = draft_title(&text(&mr, "title"), "Draft: ", DRAFT_MARKERS);
                self.retitle(&url, &title, true).await?;
            }
            ForgePrLifecycleAction::Close | ForgePrLifecycleAction::Reopen => {
                let event = if action == ForgePrLifecycleAction::Close {
                    "close"
                } else {
                    "reopen"
                };
                self.http
                    .put_json(&url, &json!({"state_event": event}))
                    .await?;
            }
            ForgePrLifecycleAction::UpdateBranch { .. } => {
                self.http
                    .put_json(&format!("{url}/rebase"), &json!({}))
                    .await?;
                // GitLab rebases in the background.
                outcome.in_progress = true;
            }
            ForgePrLifecycleAction::DeleteBranch => self.delete_source(&mr, head).await?,
            ForgePrLifecycleAction::Revert => {
                outcome.opened = Some(self.revert(repo, number, &mr).await?);
            }
            ForgePrLifecycleAction::ApproveWorkflows => {
                return Err(ForgeError::Unsupported(
                    "GitLab holds no workflow runs for approval".into(),
                ));
            }
        }
        Ok(outcome)
    }

    async fn merge_now(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        head: &str,
        method: ForgeLifecycleMergeMethod,
    ) -> Result<Option<String>> {
        let landed = |value: &Value| {
            (value["state"] == "merged").then(|| landed_commit(value).map(ToOwned::to_owned))
        };
        let body = json!({"sha": head, "squash": method == ForgeLifecycleMergeMethod::Squash});
        let url = format!("{}/merge", self.mr_url(repo, number));
        match self.merge_write(Method::PUT, &url, &body).await {
            Ok(value) => landed(&value).ok_or_else(|| {
                ForgeError::Conflict("GitLab did not merge the merge request".into())
            }),
            // A lost answer does not say whether GitLab merged. Look, so
            // nobody is told to retry a merge that happened.
            Err(ForgeError::Unanswered(message)) => {
                let now = self.fresh_mr(repo, number).await.unwrap_or_default();
                landed(&now).ok_or_else(|| {
                    ForgeError::Unanswered(format!(
                        "{message}; the merge was sent but not confirmed, so read the merge \
                         request before trying again"
                    ))
                })
            }
            Err(error) => Err(error),
        }
    }

    /// Sends a merge request to GitLab with its refusals in plain words.
    async fn merge_write(&self, verb: Method, url: &str, body: &Value) -> Result<Value> {
        let response = self.http.request(verb, url, Some(body), false).await?;
        match self.http.json(response) {
            // The token just read the merge request, so a 401 here is a
            // missing permission, not a rejected token.
            Err(ForgeError::Unauthorized { forge, .. }) => Err(ForgeError::Forbidden {
                forge,
                message: "this account may not merge here".into(),
            }),
            // 405: not allowed as asked. 409: the head moved. 422: conflicts.
            Err(
                ForgeError::Http {
                    status: 405,
                    message,
                }
                | ForgeError::Conflict(message),
            ) => Err(ForgeError::Conflict(format!(
                "GitLab refused, so nothing was merged: {message}"
            ))),
            answer => answer,
        }
    }

    async fn retitle(&self, url: &str, title: &str, draft: bool) -> Result<()> {
        let value = self.http.put_json(url, &json!({"title": title})).await?;
        if value["draft"].as_bool() == Some(draft) {
            Ok(())
        } else {
            Err(ForgeError::Conflict(
                "GitLab changed the title but not the draft state".into(),
            ))
        }
    }

    /// Deletes the source branch while it still ends at the merge request's
    /// own head.
    async fn delete_source(&self, mr: &Value, head: &str) -> Result<()> {
        let branch = text(mr, "source_branch");
        let project = mr["source_project_id"]
            .as_u64()
            .ok_or_else(|| ForgeError::Parse("GitLab named no source project".into()))?;
        let now = self
            .source_branch(mr)
            .await?
            .ok_or_else(|| ForgeError::NotFound(format!("the branch {branch} is already gone")))?;
        if now["commit"]["id"].as_str() != Some(head) {
            return Err(branch_moved(&branch));
        }
        let dependents = self
            .http
            .get_json_fresh(&format!(
                "{}/projects/{project}/merge_requests?{}",
                self.api,
                super::encode_query(&[
                    ("state", "opened".to_owned()),
                    ("per_page", "1".to_owned()),
                    ("target_branch", branch.clone()),
                ])
            ))
            .await?;
        match dependents.as_array().map(Vec::len) {
            Some(0) => {}
            Some(_) => return Err(branch_in_use(&branch)),
            None => {
                return Err(ForgeError::Parse(
                    "GitLab returned no merge request list".into(),
                ));
            }
        }
        self.delete_branch(project, &branch).await
    }

    async fn delete_branch(&self, project: u64, branch: &str) -> Result<()> {
        let url = format!(
            "{}/projects/{project}/repository/branches/{}",
            self.api,
            encode_path_segment(branch)
        );
        let response = self.http.request(Method::DELETE, &url, None, false).await?;
        self.http.json(response).map(drop)
    }

    /// Reverts a merged merge request the way GitLab's own page does: on a
    /// new branch, with a merge request for it.
    async fn revert(&self, repo: &ForgeRepoRef, number: u32, mr: &Value) -> Result<ForgeOpenedPr> {
        let commit = landed_commit(mr)
            .ok_or_else(|| ForgeError::Parse("GitLab named no merge commit".into()))?;
        let project = mr["target_project_id"]
            .as_u64()
            .ok_or_else(|| ForgeError::Parse("GitLab named no target project".into()))?;
        let target = text(mr, "target_branch");
        let branch = format!("revert-{}", commit.get(..8).unwrap_or(commit));
        let base = self.project_url(repo);
        self.http
            .post_json(
                &format!("{base}/repository/branches"),
                &json!({"branch": branch, "ref": target}),
            )
            .await
            .map_err(|error| match error {
                // GitLab answers 400 when the branch exists.
                ForgeError::InvalidRequest(message) => ForgeError::Conflict(format!(
                    "GitLab could not create the branch {branch} for the revert: {message}"
                )),
                error => error,
            })?;
        let opened = async {
            self.http
                .post_json(
                    &format!("{base}/repository/commits/{commit}/revert"),
                    &json!({"branch": branch}),
                )
                .await
                .map_err(|error| match error {
                    ForgeError::InvalidRequest(message) => ForgeError::Conflict(format!(
                        "GitLab could not revert it, so nothing was changed: {message}"
                    )),
                    error => error,
                })?;
            self.http
                .post_json(
                    &format!("{base}/merge_requests"),
                    &json!({
                        "source_branch": branch,
                        "target_branch": target,
                        "title": format!("Revert \"{}\"", text(mr, "title")),
                        "description": format!("This reverts merge request !{number}"),
                        "remove_source_branch": true,
                    }),
                )
                .await
        }
        .await;
        match opened {
            Ok(value) => Ok(ForgeOpenedPr {
                number: value["iid"]
                    .as_u64()
                    .and_then(|iid| u32::try_from(iid).ok())
                    .ok_or_else(|| {
                        ForgeError::Parse("GitLab named no merge request for the revert".into())
                    })?,
                web_url: text(&value, "web_url"),
            }),
            // After a lost answer the merge request may exist, so its branch
            // stays.
            Err(error @ ForgeError::Unanswered(_)) => Err(error),
            Err(error) => {
                if let Err(cleanup) = self.delete_branch(project, &branch).await {
                    tracing::warn!(%cleanup, branch, "could not delete an unused revert branch");
                }
                Err(error)
            }
        }
    }
}

/// The commit a merge put on the target branch. A fast-forward merge of
/// several commits has none, so there is nothing single to revert.
fn landed_commit(mr: &Value) -> Option<&str> {
    ["merge_commit_sha", "squash_commit_sha"]
        .iter()
        .find_map(|key| mr[*key].as_str())
        .filter(|sha| !sha.is_empty())
}

/// The merge methods a project's settings allow.
///
/// GitLab fixes how a merge lands per project; the person only chooses
/// whether to squash. A fast-forward project adds no merge commit, which is
/// what a rebase means elsewhere.
fn merge_methods(project: &Value) -> Vec<ForgeLifecycleMergeMethod> {
    let plain = if project["merge_method"] == "ff" {
        ForgeLifecycleMergeMethod::Rebase
    } else {
        ForgeLifecycleMergeMethod::Merge
    };
    match project["squash_option"].as_str() {
        Some("never") => vec![plain],
        Some("always") => vec![ForgeLifecycleMergeMethod::Squash],
        Some("default_on") => vec![ForgeLifecycleMergeMethod::Squash, plain],
        _ => vec![plain, ForgeLifecycleMergeMethod::Squash],
    }
}

/// Why GitLab would refuse the merge now.
fn merge_block(mr: &Value, draft: bool) -> Option<ForgeMergeBlock> {
    if draft {
        return Some(ForgeMergeBlock::Draft);
    }
    if mr["rebase_in_progress"].as_bool() == Some(true) {
        return Some(ForgeMergeBlock::Checking);
    }
    if mr["has_conflicts"].as_bool() == Some(true) {
        return Some(ForgeMergeBlock::Conflicts);
    }
    match optional_text(mr, "detailed_merge_status").as_deref() {
        Some("mergeable") => None,
        Some("draft_status") => Some(ForgeMergeBlock::Draft),
        Some("conflict" | "cannot_be_merged") => Some(ForgeMergeBlock::Conflicts),
        Some("need_rebase") => Some(ForgeMergeBlock::Behind),
        Some("not_approved" | "requested_changes") => Some(ForgeMergeBlock::Reviews),
        Some("ci_must_pass" | "ci_still_running" | "status_checks_must_pass") => {
            Some(ForgeMergeBlock::Checks)
        }
        Some("discussions_not_resolved") => Some(ForgeMergeBlock::Discussions),
        Some("unchecked" | "checking" | "preparing" | "approvals_syncing") => {
            Some(ForgeMergeBlock::Checking)
        }
        Some(_) => Some(ForgeMergeBlock::Rules),
        // Before GitLab 15.6 only the coarse status exists.
        None => match mr["merge_status"].as_str() {
            Some("can_be_merged") => None,
            Some("cannot_be_merged") => Some(ForgeMergeBlock::Conflicts),
            _ => Some(ForgeMergeBlock::Checking),
        },
    }
}
