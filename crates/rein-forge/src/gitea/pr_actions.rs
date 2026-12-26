//! Gitea's and Forgejo's pull request lifecycle: merge, auto-merge, draft,
//! close, branch update and source branch deletion.
//!
//! The merge request never sets `force_merge`, so an administrator's token
//! does not get past branch protection by accident. The API reports neither
//! missing approvals nor a scheduled merge on the pull request: a missing
//! approval is refused by the merge itself, and a scheduled merge is read
//! from the timeline. There is no request that reverts a pull request, lists
//! a queue or approves held runs, so those are never offered.

use rein_protocol::{
    ForgeAutoMerge, ForgeLifecycleMergeMethod, ForgeMergeBlock, ForgePrActionKind,
    ForgePrActionOutcome, ForgePrLifecycle, ForgePrLifecycleAction, ForgeRepoRef,
    ForgeUpdateMethod,
};
use reqwest::Method;
use serde_json::{Value, json};

use super::GiteaClient;
use crate::Forge as _;
use crate::common::{draft_title, optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::http::encode_path_segment;
use crate::pr_actions::{branch_in_use, branch_moved, guard, ready_title};
use crate::pulls::full_sha;
use crate::signals::optional;

/// Title markers a server reads as a draft unless it was configured otherwise.
const DRAFT_MARKERS: &[&str] = &["WIP:", "[WIP]"];

/// Timeline pages read for a scheduled merge (50 events each). A longer
/// timeline leaves it unknown, and auto-merge is then not offered.
const TIMELINE_PAGES: usize = 6;

/// What an action needs besides the offered actions.
struct Read {
    lifecycle: ForgePrLifecycle,
    pull: Value,
}

impl GiteaClient {
    pub(super) async fn read_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrLifecycle> {
        Ok(self.lifecycle(repo, number).await?.lifecycle)
    }

    /// The source branch as it is now, `None` when it is gone or this account
    /// cannot see it.
    async fn source_branch(&self, repo: &ForgeRepoRef, pull: &Value) -> Result<Option<Value>> {
        let Some(source) = head_repo(repo, pull) else {
            return Ok(None);
        };
        self.fresh_or_none(&self.branch_url(&source, &text(&pull["head"], "ref")))
            .await
    }

    fn branch_url(&self, repo: &ForgeRepoRef, branch: &str) -> String {
        // The route takes the rest of the path, slashes included.
        let branch = branch
            .split('/')
            .map(encode_path_segment)
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/branches/{branch}", self.repo_url(repo))
    }

    async fn fresh_or_none(&self, url: &str) -> Result<Option<Value>> {
        match self.http.get_json_fresh(url).await {
            Ok(value) => Ok(Some(value)),
            Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whether a merge is scheduled for when the checks pass. `None` when the
    /// timeline cannot say.
    async fn merge_scheduled(&self, repo: &ForgeRepoRef, number: u32) -> Result<Option<bool>> {
        let (events, more) = self
            .get_all_paged(
                &format!("{}/issues/{number}/timeline", self.repo_url(repo)),
                TIMELINE_PAGES,
            )
            .await?;
        if more {
            return Ok(None);
        }
        // Oldest first: the last of the two kinds decides.
        Ok(Some(
            events
                .iter()
                .rev()
                .find_map(|event| match event["type"].as_str() {
                    Some("pull_scheduled_merge") => Some(true),
                    Some("pull_cancel_scheduled_merge") => Some(false),
                    _ => None,
                })
                .unwrap_or(false),
        ))
    }

    async fn lifecycle(&self, repo: &ForgeRepoRef, number: u32) -> Result<Read> {
        validate_repo(repo)?;
        let pull = self.http.get_json_fresh(&self.pr_url(repo, number)).await?;
        let settings = self.http.get_json(&self.repo_url(repo)).await?;
        let head_sha =
            full_sha(pull["head"]["sha"].as_str().unwrap_or_default()).map_err(|_| {
                ForgeError::Parse(format!(
                    "{} named no head commit",
                    self.kind().display_name()
                ))
            })?;
        let archived = settings["archived"].as_bool() == Some(true);
        let may_push = |repository: &Value| {
            repository["permissions"]["push"].as_bool() == Some(true)
                || repository["permissions"]["admin"].as_bool() == Some(true)
        };
        let write = !archived && may_push(&settings);
        let merged = pull["merged"].as_bool() == Some(true);
        let open = !merged && pull["state"] == "open";
        let closed = !merged && !open;
        let can_edit = write
            || (!archived && !merged && self.viewer().await?.login == text(&pull["user"], "login"));
        // Older servers do not report `draft`; the title says it there.
        let draft = pull["draft"]
            .as_bool()
            .unwrap_or_else(|| ready_title(&text(&pull, "title"), DRAFT_MARKERS).is_some());
        let blocked = if draft {
            Some(ForgeMergeBlock::Draft)
        } else if pull["mergeable"].as_bool() == Some(false) {
            Some(ForgeMergeBlock::Conflicts)
        } else {
            None
        };
        let merge_methods: Vec<ForgeLifecycleMergeMethod> = [
            ("allow_merge_commits", ForgeLifecycleMergeMethod::Merge),
            ("allow_squash_merge", ForgeLifecycleMergeMethod::Squash),
            ("allow_rebase", ForgeLifecycleMergeMethod::Rebase),
        ]
        .into_iter()
        .filter(|(key, _)| settings[*key].as_bool() == Some(true))
        .map(|(_, method)| method)
        .collect();
        let may_merge = open && write && !merge_methods.is_empty();

        let mut scheduled = None;
        let mut checks_run = false;
        if may_merge {
            scheduled = optional("scheduled merge", self.merge_scheduled(repo, number).await)?;
            if scheduled == Some(false) && blocked.is_none() {
                let status = self
                    .fresh_or_none(&format!(
                        "{}/commits/{head_sha}/status",
                        self.repo_url(repo)
                    ))
                    .await;
                checks_run = optional("commit status", status)?.is_some_and(|status| {
                    status["state"] == "pending"
                        && status["total_count"]
                            .as_u64()
                            .is_some_and(|count| count > 0)
                });
            }
        }
        let source = if open {
            None
        } else {
            self.source_branch(repo, &pull).await?
        };
        let same_repo = head_repo(repo, &pull)
            .is_some_and(|source| source.full_name().eq_ignore_ascii_case(&repo.full_name()));
        let behind = match (pull["merge_base"].as_str(), pull["base"]["sha"].as_str()) {
            (Some(merge_base), Some(base)) => merge_base != base,
            _ => false,
        };
        let update = open
            && behind
            && blocked != Some(ForgeMergeBlock::Conflicts)
            && ((same_repo && write)
                || (!archived && may_push(&pull["head"]["repo"]))
                || (write && pull["allow_maintainer_edit"].as_bool() == Some(true)));

        let mut actions = Vec::new();
        let mut offer = |when: bool, action: ForgePrActionKind| {
            if when {
                actions.push(action);
            }
        };
        offer(
            may_merge && blocked.is_none() && scheduled != Some(true),
            ForgePrActionKind::Merge,
        );
        // With every check done the server would merge at once instead.
        offer(may_merge && checks_run, ForgePrActionKind::EnableAutoMerge);
        offer(scheduled == Some(true), ForgePrActionKind::DisableAutoMerge);
        offer(
            open && draft
                && can_edit
                && ready_title(&text(&pull, "title"), DRAFT_MARKERS).is_some(),
            ForgePrActionKind::MarkReady,
        );
        offer(
            open && !draft && can_edit,
            ForgePrActionKind::ConvertToDraft,
        );
        offer(open && can_edit, ForgePrActionKind::Close);
        offer(
            closed && can_edit && source.is_some(),
            ForgePrActionKind::Reopen,
        );
        offer(update, ForgePrActionKind::UpdateBranch);
        let default_branch = pull["head"]["repo"]["default_branch"].as_str();
        offer(
            !archived
                && source.as_ref().is_some_and(|branch| {
                    branch["user_can_push"].as_bool() == Some(true)
                        && branch["protected"].as_bool() == Some(false)
                })
                && default_branch != pull["head"]["ref"].as_str(),
            ForgePrActionKind::DeleteBranch,
        );

        let default_merge_method = match settings["default_merge_style"].as_str() {
            Some("merge") => Some(ForgeLifecycleMergeMethod::Merge),
            Some("squash") => Some(ForgeLifecycleMergeMethod::Squash),
            Some("rebase") => Some(ForgeLifecycleMergeMethod::Rebase),
            _ => None,
        }
        .filter(|method| merge_methods.contains(method));
        let mut update_methods = Vec::new();
        if update {
            update_methods.push(ForgeUpdateMethod::Merge);
            if settings["allow_rebase_update"].as_bool() == Some(true) {
                update_methods.push(ForgeUpdateMethod::Rebase);
            }
        }
        let lifecycle = ForgePrLifecycle {
            repo: repo.clone(),
            number,
            head_sha,
            actions,
            merge_methods,
            default_merge_method,
            merge_blocked: blocked.filter(|_| may_merge),
            update_methods,
            auto_merge: (scheduled == Some(true)).then_some(ForgeAutoMerge { method: None }),
            merge_queue: None,
            held_workflows: Vec::new(),
        };
        Ok(Read { lifecycle, pull })
    }

    pub(super) async fn perform(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected: &str,
        action: ForgePrLifecycleAction,
    ) -> Result<ForgePrActionOutcome> {
        full_sha(expected)?;
        let Read { lifecycle, pull } = self.lifecycle(repo, number).await?;
        guard(&lifecycle, expected, action)?;
        let head = lifecycle.head_sha.as_str();
        let url = self.pr_url(repo, number);
        let mut outcome = ForgePrActionOutcome::done(action.kind());
        match action {
            ForgePrLifecycleAction::Merge { method } => {
                outcome.commit = self.merge_now(repo, number, head, method).await?;
            }
            ForgePrLifecycleAction::EnableAutoMerge {
                method: Some(method),
            } => {
                let body = json!({
                    "Do": style(method),
                    "head_commit_id": head,
                    "merge_when_checks_succeed": true,
                });
                self.merge_write(Method::POST, &format!("{url}/merge"), Some(&body))
                    .await?;
            }
            ForgePrLifecycleAction::DisableAutoMerge => {
                self.merge_write(Method::DELETE, &format!("{url}/merge"), None)
                    .await?;
            }
            ForgePrLifecycleAction::MarkReady => {
                let title = ready_title(&text(&pull, "title"), DRAFT_MARKERS)
                    .ok_or_else(|| ForgeError::Conflict("the title marks no draft".into()))?;
                self.retitle(&url, &title, false).await?;
            }
            ForgePrLifecycleAction::ConvertToDraft => {
                let title = draft_title(&text(&pull, "title"), "WIP: ", DRAFT_MARKERS);
                self.retitle(&url, &title, true).await?;
            }
            ForgePrLifecycleAction::Close => {
                self.http
                    .patch_json(&url, &json!({"state": "closed"}))
                    .await?;
            }
            ForgePrLifecycleAction::Reopen => {
                self.http
                    .patch_json(&url, &json!({"state": "open"}))
                    .await?;
            }
            ForgePrLifecycleAction::UpdateBranch { method } => {
                let style = match method {
                    ForgeUpdateMethod::Merge => "merge",
                    ForgeUpdateMethod::Rebase => "rebase",
                };
                self.http
                    .post_json(&format!("{url}/update?style={style}"), &json!({}))
                    .await?;
            }
            ForgePrLifecycleAction::DeleteBranch => self.delete_source(repo, &pull, head).await?,
            ForgePrLifecycleAction::EnableAutoMerge { method: None }
            | ForgePrLifecycleAction::JoinMergeQueue
            | ForgePrLifecycleAction::LeaveMergeQueue
            | ForgePrLifecycleAction::Revert
            | ForgePrLifecycleAction::ApproveWorkflows => {
                return Err(ForgeError::Unsupported(format!(
                    "{} has no API for this",
                    self.kind().display_name()
                )));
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
        let url = self.pr_url(repo, number);
        let body = json!({"Do": style(method), "head_commit_id": head});
        let sent = self
            .merge_write(Method::POST, &format!("{url}/merge"), Some(&body))
            .await;
        let unconfirmed = match sent {
            Ok(_) => None,
            Err(ForgeError::Unanswered(message)) => Some(message),
            Err(error) => return Err(error),
        };
        // The merge answers with an empty body, and a lost answer does not
        // say whether it happened. The pull request says both.
        let now = self.http.get_json_fresh(&url).await;
        match (unconfirmed, now) {
            (_, Ok(now)) if now["merged"].as_bool() == Some(true) => {
                Ok(optional_text(&now, "merge_commit_sha"))
            }
            (None, _) => Ok(None),
            (Some(message), _) => Err(ForgeError::Unanswered(format!(
                "{message}; the merge was sent but not confirmed, so read the pull request \
                 before trying again"
            ))),
        }
    }

    /// Sends a merge request to the server with its refusals in plain words.
    async fn merge_write(&self, verb: Method, url: &str, body: Option<&Value>) -> Result<()> {
        let response = self.http.request(verb, url, body, false).await?;
        match self.http.json(response) {
            Ok(_) => Ok(()),
            // 405: not allowed as asked (a rule, a missing approval). 409:
            // the head moved. 423: the repository is archived.
            Err(
                ForgeError::Http {
                    status: 405 | 423,
                    message,
                }
                | ForgeError::Conflict(message),
            ) => Err(ForgeError::Conflict(format!(
                "{} refused, so nothing was merged: {message}",
                self.kind().display_name()
            ))),
            Err(error) => Err(error),
        }
    }

    async fn retitle(&self, url: &str, title: &str, draft: bool) -> Result<()> {
        let value = self.http.patch_json(url, &json!({"title": title})).await?;
        // A server can be configured with other draft markers.
        if value["draft"].as_bool().is_none_or(|now| now == draft) {
            Ok(())
        } else {
            Err(ForgeError::Conflict(format!(
                "{} changed the title but not the draft state: this server marks drafts \
                 another way",
                self.kind().display_name()
            )))
        }
    }

    /// Deletes the source branch while it still ends at the pull request's
    /// own head.
    async fn delete_source(&self, repo: &ForgeRepoRef, pull: &Value, head: &str) -> Result<()> {
        let branch = text(&pull["head"], "ref");
        let gone = || ForgeError::NotFound(format!("the branch {branch} is already gone"));
        let source = head_repo(repo, pull).ok_or_else(gone)?;
        let now = self.source_branch(repo, pull).await?.ok_or_else(gone)?;
        if now["commit"]["id"].as_str() != Some(head) {
            return Err(branch_moved(&branch));
        }
        let (dependents, more) = self
            .get_all_paged(&format!("{}/pulls?state=open", self.repo_url(&source)), 6)
            .await?;
        if dependents
            .iter()
            .any(|pull| pull["base"]["ref"].as_str() == Some(branch.as_str()))
        {
            return Err(branch_in_use(&branch));
        }
        if more {
            return Err(ForgeError::Conflict(format!(
                "{} has too many open pull requests to check whether one merges into {branch}, \
                 so it was not deleted",
                source.full_name()
            )));
        }
        let response = self
            .http
            .request(
                Method::DELETE,
                &self.branch_url(&source, &branch),
                None,
                false,
            )
            .await?;
        self.http.json(response).map(drop)
    }
}

/// The repository the source branch lives in, `None` when it was deleted.
fn head_repo(repo: &ForgeRepoRef, pull: &Value) -> Option<ForgeRepoRef> {
    let name = pull["head"]["repo"]["full_name"].as_str()?;
    let (owner, name) = name.split_once('/')?;
    let source = ForgeRepoRef {
        owner: owner.to_owned(),
        repo: name.to_owned(),
        ..repo.clone()
    };
    validate_repo(&source).ok()?;
    Some(source)
}

/// The merge style's name in the API.
fn style(method: ForgeLifecycleMergeMethod) -> &'static str {
    match method {
        ForgeLifecycleMergeMethod::Merge => "merge",
        ForgeLifecycleMergeMethod::Squash => "squash",
        ForgeLifecycleMergeMethod::Rebase => "rebase",
    }
}
