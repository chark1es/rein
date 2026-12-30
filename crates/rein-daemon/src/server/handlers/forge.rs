//! Forge requests and watched-PR checks forwarding.
//!
//! Every arm lives here so the forge layer can evolve without touching the
//! other services or the core request match.

use std::sync::atomic::Ordering;

use rein_protocol::{ClientRequest, Event, ProtoError, ResponseBody, ServerFrame};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::forge::{ForgeChecksUpdate, ForgeServiceError};
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::server::{AppState, Connection, SessionOrigin, record_audit};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeListAccounts
            | ClientRequest::ForgeAddAccount { .. }
            | ClientRequest::ForgeDeviceFlowStart { .. }
            | ClientRequest::ForgeDeviceFlowPoll { .. }
            | ClientRequest::ForgeImportCli { .. }
            | ClientRequest::ForgeRemoveAccount { .. }
            | ClientRequest::ForgeDetectRepo { .. }
            | ClientRequest::ForgeListPrs { .. }
            | ClientRequest::ForgeRepoInfo { .. }
            | ClientRequest::ForgeGetPr { .. }
            | ClientRequest::ForgeGetPrDiff { .. }
            | ClientRequest::ForgeListPrComments { .. }
            | ClientRequest::ForgeListChecks { .. }
            | ClientRequest::ForgeListPrCommits { .. }
            | ClientRequest::ForgeRerunChecks { .. }
            | ClientRequest::ForgePrActions { .. }
            | ClientRequest::ForgeActOnPr { .. }
            | ClientRequest::ForgeReply { .. }
            | ClientRequest::ForgeComment { .. }
            | ClientRequest::ForgeOpenPr { .. }
            | ClientRequest::ForgeHandPrToAgent { .. }
            | ClientRequest::LinkPullRequest { .. }
            | ClientRequest::UnlinkPullRequest { .. }
            | ClientRequest::ListThreadPullRequests { .. }
            | ClientRequest::ListPrThreads { .. }
            | ClientRequest::WatchPullRequest { .. }
            | ClientRequest::UnwatchPullRequest { .. }
            | ClientRequest::ForgeListIssues { .. }
            | ClientRequest::ForgeGetIssue { .. }
            | ClientRequest::ForgeListIssueComments { .. }
            | ClientRequest::ForgeCommentIssue { .. }
            | ClientRequest::ForgeUpdateIssue { .. }
            | ClientRequest::ForgeCreateIssue { .. }
            | ClientRequest::LinearCreateIssue { .. }
            | ClientRequest::ListIssueFilters
            | ClientRequest::SaveIssueFilter { .. }
            | ClientRequest::DeleteIssueFilter { .. }
            | ClientRequest::LinearListAccounts
            | ClientRequest::LinearConnect { .. }
            | ClientRequest::LinearRemoveAccount { .. }
            | ClientRequest::LinearListTeams { .. }
            | ClientRequest::LinearProjectTeams
            | ClientRequest::LinearSetProjectTeam { .. }
            | ClientRequest::LinearListIssues { .. }
            | ClientRequest::LinearGetIssue { .. }
            | ClientRequest::LinearCommentIssue { .. }
            | ClientRequest::LinkIssue { .. }
            | ClientRequest::UnlinkIssue { .. }
            | ClientRequest::ListThreadIssues { .. }
    )
}

/// Merges and rate-limited comments can take many seconds (ADR-266).
pub(crate) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeActOnPr { .. }
            | ClientRequest::ForgeOpenPr { .. }
            | ClientRequest::ForgeComment { .. }
            | ClientRequest::ForgeCommentIssue { .. }
            | ClientRequest::ForgeReply { .. }
    )
}

/// Handles one deferred forge request (see [`defers_reply`]).
pub(crate) async fn handle_deferred(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ForgeReply {
            account_id,
            repo,
            number,
            thread_id,
            comment_id,
            body,
        } => {
            let result = state
                .forge
                .reply(
                    account_id.as_deref(),
                    &repo,
                    number,
                    thread_id.as_deref(),
                    &comment_id,
                    &body,
                )
                .await;
            if result.is_ok() {
                record_audit(
                    state,
                    origin,
                    "forge.reply",
                    Some("forge_pr"),
                    Some(&format!("{}#{number}", repo.full_name())),
                    json!({"thread": thread_id, "comment": comment_id, "chars": body.len()}),
                );
            }
            result
                .map(|comment| ResponseBody::ForgeReviewCommentPosted { comment })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeComment {
            account_id,
            repo,
            number,
            body,
        } => {
            let result = state
                .forge
                .create_comment(account_id.as_deref(), &repo, number, &body)
                .await;
            if result.is_ok() {
                record_audit(
                    state,
                    origin,
                    "forge.comment",
                    Some("forge_pr"),
                    Some(&format!("{}#{number}", repo.full_name())),
                    json!({"chars": body.len()}),
                );
            }
            result
                .map(|comment| ResponseBody::ForgeCommentPosted { comment })
                .map_err(ForgeServiceError::into_proto)
        }
        // Issue writes are audited once, by the forge service that performs
        // them.
        ClientRequest::ForgeCommentIssue {
            account_id,
            repo,
            number,
            body,
        } => {
            if !repo_is_owned_fresh(state, &repo).await {
                return Err(read_only_repo(&repo));
            }
            state
                .forge
                .comment_issue(account_id.as_deref(), &repo, number, &body)
                .await
                .map(|comment| ResponseBody::ForgeIssueCommentPosted { comment })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeOpenPr {
            thread_id,
            repo,
            title,
            body,
            base,
            draft,
            long_push,
            expect,
        } => {
            let result = state
                .forge
                .open_pr(
                    &state.manager,
                    &thread_id,
                    repo,
                    &title,
                    &body,
                    &base,
                    draft,
                    expect.as_ref(),
                    state.git_settings.fork_prs(),
                    long_push,
                )
                .await;
            if let Ok(pr) = &result {
                if let Err(error) = state
                    .pr_links
                    .link_opened(&thread_id, &pr.summary.repo, pr.summary.number)
                    .await
                {
                    tracing::warn!(%error, "could not link the PR just opened");
                }
                record_audit(
                    state,
                    origin,
                    "forge.open_pr",
                    Some("forge_pr"),
                    Some(&format!(
                        "{}#{}",
                        pr.summary.repo.full_name(),
                        pr.summary.number
                    )),
                    json!({
                        "thread": thread_id,
                        "base": base,
                        "draft": pr.summary.draft,
                        "draft_requested": draft,
                    }),
                );
            }
            result
                .map(|pr| ResponseBody::ForgePrOpened { pr })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeActOnPr {
            account_id,
            repo,
            number,
            head_sha,
            action,
        } => {
            let acted = state
                .forge
                .act_on_pr(account_id.as_deref(), &repo, number, &head_sha, &action)
                .await;
            // Whatever came of it: a merge whose answer was lost may have
            // gone through, and only this trail says which device asked.
            record_audit(
                state,
                origin,
                "forge.act_on_pr",
                Some("forge_pr"),
                Some(&format!("{}#{number}", repo.full_name())),
                json!({
                    "action": crate::forge::action_name(&action),
                    "head": head_sha,
                    "outcome": crate::forge::action_outcome(&acted),
                }),
            );
            let acted = acted.map_err(ForgeServiceError::into_proto)?;
            if let Some(pr) = &acted.pr {
                state.pr_links.note_acted(&pr.summary).await;
                state.manager.sweep_settled_soon();
            }
            Ok(ResponseBody::ForgePrActed {
                pr: acted.pr,
                notice: acted.notice,
            })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

pub(crate) fn independent_read(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::JiraListProjects { .. }
            | ClientRequest::JiraListIssueTypes { .. }
            | ClientRequest::JiraListIssues { .. }
            | ClientRequest::JiraGetIssue { .. }
            | ClientRequest::ForgeDetectRepo { .. }
            | ClientRequest::ForgePrActions { .. }
            | ClientRequest::ForgeListPrs { .. }
            | ClientRequest::ForgeRepoInfo { .. }
            | ClientRequest::ForgeGetPr { .. }
            | ClientRequest::ForgeGetPrDiff { .. }
            | ClientRequest::ForgeListPrComments { .. }
            | ClientRequest::ForgeListChecks { .. }
            | ClientRequest::ForgeListPrCommits { .. }
            | ClientRequest::ForgeListIssues { .. }
            | ClientRequest::ForgeGetIssue { .. }
            | ClientRequest::ForgeListIssueComments { .. }
            | ClientRequest::LinearListTeams { .. }
            | ClientRequest::LinearListIssues { .. }
            | ClientRequest::LinearGetIssue { .. }
    )
}

// Link records name accounts in the journal. Take a single generation
// snapshot at admission, without queuing journal work on the connection.
// A removed account can still be listed with its per-link error.
#[derive(PartialEq, Eq)]
pub(crate) struct LinkAccounts {
    forge: Vec<rein_protocol::ForgeAccount>,
    trackers: Option<(
        Vec<rein_protocol::LinearAccount>,
        Vec<rein_protocol::JiraAccount>,
    )>,
}

impl LinkAccounts {
    fn snapshot(state: &AppState, issues: bool) -> Self {
        Self {
            forge: state.forge.list_accounts().0,
            trackers: issues.then(|| (state.linear.list_accounts(), state.jira.list_accounts())),
        }
    }
}

#[derive(Clone)]
pub(crate) enum Account {
    Links(std::sync::Arc<LinkAccounts>),
    None,
    Inferred(std::sync::Arc<std::sync::OnceLock<rein_protocol::ForgeAccount>>),
    Forge(rein_protocol::ForgeAccount),
    Linear(
        rein_protocol::LinearAccount,
        Option<rein_protocol::LinearProjectTeam>,
    ),
    Jira(
        rein_protocol::JiraAccount,
        Option<rein_protocol::JiraProjectBinding>,
    ),
}

fn changed() -> ProtoError {
    ProtoError::new(
        rein_protocol::ProtoErrorCode::Conflict,
        "The connection or project has changed.",
        "Refresh and choose the account again",
    )
}

impl Account {
    pub(super) fn jira_binding(&self) -> Result<&rein_protocol::JiraProjectBinding, ProtoError> {
        match self {
            Account::Jira(_, Some(binding)) => Ok(binding),
            _ => Err(changed()),
        }
    }

    pub(crate) fn publish<T>(
        &self,
        state: &AppState,
        send: impl FnOnce(Result<(), ProtoError>) -> T,
    ) -> T {
        let valid = |ok: bool| ok.then_some(()).ok_or_else(changed);
        match self {
            Account::None => send(Ok(())),
            Account::Links(accounts) => send(valid(
                **accounts == LinkAccounts::snapshot(state, accounts.trackers.is_some()),
            )),
            Account::Inferred(selected) => match selected.get() {
                Some(account) => Account::Forge(account.clone()).publish(state, send),
                None => send(Ok(())),
            },
            Account::Forge(a) => match state.forge.current_account(a) {
                Ok(_current) => send(Ok(())),
                Err(e) => send(Err(e.into_proto())),
            },
            Account::Linear(a, p) => state
                .linear
                .with_current(a, p.as_ref(), |ok| send(valid(ok))),
            Account::Jira(a, p) => state.jira.with_current(a, p.as_ref(), |ok| send(valid(ok))),
        }
    }
}

pub(crate) fn account(state: &AppState, request: &ClientRequest) -> Result<Account, ProtoError> {
    use ClientRequest::*;
    let linear = |id: &str| {
        state
            .linear
            .list_accounts()
            .into_iter()
            .find(|a| a.account_id == id)
            .ok_or_else(changed)
    };
    let jira = |id: &str| {
        state
            .jira
            .list_accounts()
            .into_iter()
            .find(|a| a.account_id == id)
            .ok_or_else(changed)
    };
    match request {
        ListThreadPullRequests { .. }
        | ListThreadIssues { .. }
        | WatchPullRequest { .. }
        | LinkIssue { .. } => Ok(Account::Links(std::sync::Arc::new(LinkAccounts::snapshot(
            state,
            matches!(request, ListThreadIssues { .. } | LinkIssue { .. }),
        )))),
        ForgeOpenPr { repo: None, .. } => Ok(Account::Inferred(Default::default())),
        ForgeOpenPr {
            repo: Some(repo), ..
        } => state
            .forge
            .account_for(None, repo)
            .map(Account::Forge)
            .map_err(ForgeServiceError::into_proto),
        LinearSetProjectTeam {
            team: Some(team), ..
        } => Ok(Account::Linear(linear(&team.account_id)?, None)),
        LinearListTeams { account_id }
        | LinearGetIssue { account_id, .. }
        | LinearCommentIssue { account_id, .. } => Ok(Account::Linear(linear(account_id)?, None)),
        LinearListIssues { project_id, .. } | LinearCreateIssue { project_id, .. } => {
            let project = state
                .linear
                .mapping(project_id)
                .map_err(ForgeServiceError::into_proto)?;
            Ok(Account::Linear(linear(&project.account_id)?, Some(project)))
        }
        JiraSetProjectBinding {
            choice: Some(choice),
            ..
        } => Ok(Account::Jira(jira(&choice.account_id)?, None)),
        JiraListProjects { account_id }
        | JiraGetIssue { account_id, .. }
        | JiraUpdateIssue { account_id, .. }
        | JiraTransitionIssue { account_id, .. }
        | JiraCommentIssue { account_id, .. } => Ok(Account::Jira(jira(account_id)?, None)),
        JiraListIssueTypes { project_id }
        | JiraListIssues { project_id, .. }
        | JiraCreateIssue { project_id, .. } => {
            let project = state
                .jira
                .binding(project_id)
                .map_err(crate::jira::into_proto)?;
            Ok(Account::Jira(jira(&project.account_id)?, Some(project)))
        }
        ForgeReply {
            account_id, repo, ..
        }
        | ForgeComment {
            account_id, repo, ..
        }
        | ForgeCommentIssue {
            account_id, repo, ..
        }
        | ForgeRerunChecks {
            account_id, repo, ..
        }
        | ForgeHandPrToAgent {
            account_id, repo, ..
        }
        | LinkPullRequest {
            account_id, repo, ..
        }
        | ForgeCreateIssue {
            account_id, repo, ..
        }
        | ForgeUpdateIssue {
            account_id, repo, ..
        }
        | ForgeGetPrLifecycle {
            account_id, repo, ..
        }
        | ForgeApplyPrLifecycle {
            account_id, repo, ..
        }
        | ForgeListPrArtifacts {
            account_id, repo, ..
        }
        | ForgeOpenPrArtifact {
            account_id, repo, ..
        }
        | ForgeReadPrArtifact {
            account_id, repo, ..
        }
        | ForgeGetPrReviewTools {
            account_id, repo, ..
        }
        | ForgeListPrChoices {
            account_id, repo, ..
        }
        | ForgeWritePr {
            account_id, repo, ..
        }
        | ForgeGetPrStack {
            account_id, repo, ..
        }
        | ForgeMergePrStack {
            account_id, repo, ..
        }
        | ForgeRestackPrs {
            account_id, repo, ..
        }
        | ForgeActOnPr {
            account_id, repo, ..
        }
        | StartOnPullRequest {
            account_id, repo, ..
        }
        | ForgePrActions {
            account_id, repo, ..
        }
        | ForgeListPrs {
            account_id, repo, ..
        }
        | ForgeRepoInfo {
            account_id, repo, ..
        }
        | ForgeGetPr {
            account_id, repo, ..
        }
        | ForgeGetPrDiff {
            account_id, repo, ..
        }
        | ForgeListPrComments {
            account_id, repo, ..
        }
        | ForgeListChecks {
            account_id, repo, ..
        }
        | ForgeListPrCommits {
            account_id, repo, ..
        }
        | ForgeListIssues {
            account_id, repo, ..
        }
        | ForgeGetIssue {
            account_id, repo, ..
        }
        | ForgeListIssueComments {
            account_id, repo, ..
        } => state
            .forge
            .account_for(account_id.as_deref(), repo)
            .map(Account::Forge)
            .map_err(ForgeServiceError::into_proto),
        _ => Ok(Account::None),
    }
}

pub(crate) async fn read(
    state: &AppState,
    account: &Account,
    viewer: u64,
    current: impl Fn() -> bool,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListPrThreads { repo, number } => state
            .pr_links
            .list_for_pr(&repo, number)
            .await
            .map(|threads| ResponseBody::PrThreads {
                repo,
                number,
                threads,
            })
            .map_err(crate::pr_links::PrLinkError::into_proto),
        ClientRequest::ListThreadPullRequests { thread_id } => state
            .pr_links
            .list(&thread_id)
            .await
            .map(|pulls| ResponseBody::ThreadPullRequests { thread_id, pulls })
            .map_err(crate::pr_links::PrLinkError::into_proto),
        ClientRequest::ListThreadIssues { thread_id } => state
            .issue_links
            .list(&thread_id)
            .await
            .map(|issues| ResponseBody::ThreadIssues { thread_id, issues })
            .map_err(crate::issue_links::IssueLinkError::into_proto),
        ClientRequest::JiraListProjects { .. }
        | ClientRequest::JiraListIssueTypes { .. }
        | ClientRequest::JiraListIssues { .. }
        | ClientRequest::JiraGetIssue { .. } => super::jira::read(state, account, request).await,
        ClientRequest::ForgePrActions {
            account_id,
            repo,
            number,
        } => state
            .forge
            .pr_actions(account_id.as_deref(), &repo, number)
            .await
            .map(|actions| ResponseBody::ForgePrActions { actions })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeDetectRepo { workspace } => state
            .forge
            .detect_repo_async(&workspace)
            .await
            .map(|repos| ResponseBody::ForgeRepos { repos })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeListPrs {
            account_id,
            repo,
            filter,
            page,
        } => state
            .forge
            .list_prs(account_id.as_deref(), &repo, &filter, page)
            .await
            .map(|result| ResponseBody::ForgePrs {
                prs: result.prs,
                page: result.page,
                has_more: result.has_more,
            })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeRepoInfo { account_id, repo } => state
            .forge
            .repo_info(account_id.as_deref(), &repo)
            .await
            .map(|info| ResponseBody::ForgeRepoInfo { info })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeGetPr {
            account_id,
            repo,
            number,
        } => {
            let account = state
                .forge
                .account_for(account_id.as_deref(), &repo)
                .map_err(ForgeServiceError::into_proto)?;
            let read = state
                .forge
                .get_pr(Some(&account.account_id), &repo, number)
                .await;
            if read.is_ok() {
                // This connection now listens for the PR's pushed checks
                // (ADR-123).
                state
                    .forge
                    .note_reader_if(viewer, &account.account_id, &repo, number, current);
            }
            read.map(|pr| ResponseBody::ForgePr { pr })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeGetPrDiff {
            account_id,
            repo,
            number,
            page,
            per_page,
        } => state
            .forge
            .get_diff(account_id.as_deref(), &repo, number, page, per_page)
            .await
            .map(|diff| ResponseBody::ForgeDiff { diff })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeListPrComments {
            account_id,
            repo,
            number,
        } => {
            let account = state
                .forge
                .account_for(account_id.as_deref(), &repo)
                .map_err(ForgeServiceError::into_proto)?;
            let read = state
                .forge
                .list_comments(Some(&account.account_id), &repo, number)
                .await;
            if read.is_ok() {
                // This connection now listens for the PR's pushed checks
                // (ADR-123).
                state
                    .forge
                    .note_reader_if(viewer, &account.account_id, &repo, number, current);
            }
            read.map(|page| ResponseBody::ForgeComments { page })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeListChecks {
            account_id,
            repo,
            number,
        } => {
            let account = state
                .forge
                .account_for(account_id.as_deref(), &repo)
                .map_err(ForgeServiceError::into_proto)?;
            let read = state
                .forge
                .list_checks(Some(&account.account_id), &repo, number)
                .await;
            if read.is_ok() {
                // This connection now listens for the PR's pushed checks
                // (ADR-123).
                state
                    .forge
                    .note_reader_if(viewer, &account.account_id, &repo, number, current);
            }
            read.map(|checks| ResponseBody::ForgeChecks { checks })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeListPrCommits {
            account_id,
            repo,
            number,
        } => state
            .forge
            .list_commits(account_id.as_deref(), &repo, number)
            .await
            .map(|commits| ResponseBody::ForgeCommits { commits })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeListIssues {
            account_id,
            repo,
            filter,
            page,
            query,
        } => {
            let read_only = !repo_is_owned(state, &repo).await;
            state
                .forge
                .list_issues(account_id.as_deref(), &repo, filter, page, query.as_deref())
                .await
                .map(|result| ResponseBody::ForgeIssues {
                    issues: result.issues,
                    page: result.page,
                    has_more: result.has_more,
                    read_only,
                })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeGetIssue {
            account_id,
            repo,
            number,
        } => {
            let read_only = !repo_is_owned(state, &repo).await;
            state
                .forge
                .get_issue(account_id.as_deref(), &repo, number)
                .await
                .map(|issue| ResponseBody::ForgeIssue { issue, read_only })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeListIssueComments {
            account_id,
            repo,
            number,
            cursor,
        } => state
            .forge
            .list_issue_comments(account_id.as_deref(), &repo, number, cursor.as_deref())
            .await
            .map(|page| ResponseBody::ForgeIssueComments { page })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::LinearListTeams { account_id } => state
            .linear
            .teams(&account_id)
            .await
            .map(|teams| ResponseBody::LinearTeams { teams })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::LinearListIssues {
            project_id,
            filter,
            cursor,
            query,
        } => {
            let read_only = !project_is_known(state, &project_id).await;
            // Use the mapping the read gate checks again at publication.
            let Account::Linear(_, Some(mapping)) = account else {
                return Err(changed());
            };
            state
                .linear
                .list_issues(mapping, filter, cursor.as_deref(), query.as_deref())
                .await
                .map(|(from, page)| ResponseBody::LinearIssues {
                    from: Some(from),
                    issues: page.issues,
                    next_cursor: page.next_cursor,
                    read_only,
                })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::LinearGetIssue {
            account_id,
            issue_id,
            comments_after,
        } => {
            // One read serves both the detail and the ownership check: the
            // issue already carries its team id.
            let issue = state
                .linear
                .get_issue(&account_id, &issue_id, comments_after.as_deref())
                .await
                .map_err(ForgeServiceError::into_proto)?;
            let read_only = !linear_team_owned(state, &account_id, &issue.summary.team_id).await;
            Ok(ResponseBody::LinearIssue { issue, read_only })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

// Removing a credential can block in the OS keychain. Keep the reply
// pending until cleanup completes without blocking the connection runtime.
pub(super) async fn remove_account(
    remove: impl FnOnce() -> Result<(), ProtoError> + Send + 'static,
) -> Result<(), ProtoError> {
    tokio::task::spawn_blocking(crate::server::checked_worker(move || {
        crate::server::check_effect()?;
        remove()
    }))
    .await
    .map_err(|error| {
        ProtoError::plain(rein_protocol::ProtoErrorCode::Internal, error.to_string())
    })?
}

#[tokio::test]
async fn keychain_removal_runs_off_the_connection_worker() {
    let connection = std::thread::current().id();
    remove_account(move || {
        assert_ne!(std::thread::current().id(), connection);
        Ok(())
    })
    .await
    .unwrap();
}

/// These operations may wait on a remote service. The caller checks the
/// target host before admission and keeps the viewer separate from the write.
pub(crate) async fn change(
    state: &AppState,
    origin: &SessionOrigin,
    viewer: u64,
    current: impl Fn() -> bool,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ForgeRerunChecks {
            account_id,
            repo,
            number,
            expected_head,
        } => {
            let account = state
                .forge
                .account_for(account_id.as_deref(), &repo)
                .map_err(ForgeServiceError::into_proto)?;
            let forge = &state.forge;
            let chosen = Some(account.account_id.as_str());
            let read = match expected_head {
                Some(head) => forge.rerun_checks_at(chosen, &repo, number, &head).await,
                None => forge.rerun_checks(chosen, &repo, number).await,
            };
            if read.is_ok() {
                // This connection now listens for the PR's pushed checks
                // (ADR-123).
                forge.note_reader_if(viewer, &account.account_id, &repo, number, current);
            }
            read.map(|checks| ResponseBody::ForgeChecks { checks })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeHandPrToAgent {
            account_id,
            repo,
            number,
            thread_id,
            target,
            review_thread_id,
        } => state
            .forge
            .hand_pr_to_agent(
                &state.manager,
                account_id.as_deref(),
                &repo,
                number,
                thread_id.as_ref(),
                target,
                review_thread_id.as_deref(),
            )
            .await
            .map(|handoff| ResponseBody::ForgeHandoff { handoff })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::LinkPullRequest {
            thread_id,
            account_id,
            repo,
            number,
        } => state
            .pr_links
            .link(&thread_id, account_id.as_deref(), &repo, number)
            .await
            .map(|pull| ResponseBody::ThreadPullRequest { pull })
            .map_err(crate::pr_links::PrLinkError::into_proto),
        ClientRequest::UnlinkPullRequest {
            thread_id,
            repo,
            number,
        } => state
            .pr_links
            .unlink(&thread_id, &repo, number)
            .await
            .map(|()| ResponseBody::Ack)
            .map_err(crate::pr_links::PrLinkError::into_proto),
        ClientRequest::WatchPullRequest {
            thread_id,
            repo,
            number,
        } => state
            .pr_links
            .watch(&thread_id, &repo, number)
            .await
            .map(|()| ResponseBody::Ack)
            .map_err(crate::pr_links::PrLinkError::into_proto),
        ClientRequest::UnwatchPullRequest {
            thread_id,
            repo,
            number,
        } => {
            state
                .pr_links
                .unwatch(&thread_id, &repo, number)
                .await
                .map_err(crate::pr_links::PrLinkError::into_proto)?;
            Ok(ResponseBody::Ack)
        }
        ClientRequest::LinkIssue {
            thread_id,
            account_id,
            scope,
            issue_id,
        } => state
            .issue_links
            .link(&thread_id, account_id.as_deref(), &scope, &issue_id)
            .await
            .map(|issue| ResponseBody::ThreadIssue { issue })
            .map_err(crate::issue_links::IssueLinkError::into_proto),
        ClientRequest::UnlinkIssue {
            thread_id,
            scope,
            issue_id,
        } => state
            .issue_links
            .unlink(&thread_id, &scope, &issue_id)
            .await
            .map(|()| ResponseBody::Ack)
            .map_err(crate::issue_links::IssueLinkError::into_proto),
        ClientRequest::ForgeUpdateIssue {
            account_id,
            repo,
            number,
            update,
        } => {
            // One fresh ownership check per request: the write and the
            // read-only flag the response carries are the same answer, and a
            // cached read answer must never authorise the write.
            let read_only = !repo_is_owned_fresh(state, &repo).await;
            if read_only {
                return Err(read_only_repo(&repo));
            }
            state
                .forge
                .update_issue(account_id.as_deref(), &repo, number, &update)
                .await
                .map(|issue| ResponseBody::ForgeIssue { issue, read_only })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeCreateIssue {
            account_id,
            repo,
            issue,
        } => {
            if !repo_is_owned_fresh(state, &repo).await {
                return Err(read_only_repo(&repo));
            }
            state
                .forge
                .create_issue(account_id.as_deref(), &repo, &issue)
                .await
                .map(|issue| ResponseBody::ForgeIssue {
                    issue,
                    read_only: false,
                })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::LinearCreateIssue {
            project_id,
            issue,
            expected,
        } => {
            if !project_is_known(state, &project_id).await {
                return Err(ProtoError::new(
                    rein_protocol::ProtoErrorCode::NotFound,
                    "that project is no longer on this computer",
                    "Refresh the project list and choose another project",
                ));
            }
            let result = state
                .linear
                .create_issue(&project_id, &issue, expected.as_ref())
                .await;
            if let Ok(created) = &result {
                record_audit(
                    state,
                    origin,
                    "linear.issue_created",
                    Some("linear_issue"),
                    Some(&created.summary.identifier),
                    json!({"project": project_id, "chars": issue.body.len()}),
                );
            }
            result
                .map(|issue| ResponseBody::LinearIssue {
                    issue,
                    read_only: false,
                })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::LinearCommentIssue {
            account_id,
            issue_id,
            body,
        } => {
            if !linear_issue_owned(state, &account_id, &issue_id).await? {
                return Err(ProtoError::new(
                    rein_protocol::ProtoErrorCode::Forbidden,
                    "this Linear team is not attached to a project on this host, so its issues are read-only",
                    "Choose the team for a project in Settings → Source control",
                ));
            }
            let result = state.linear.comment(&account_id, &issue_id, &body).await;
            if result.is_ok() {
                record_audit(
                    state,
                    origin,
                    "linear.issue_comment",
                    Some("linear_issue"),
                    Some(&issue_id),
                    json!({"chars": body.len()}),
                );
            }
            result
                .map(|comment| ResponseBody::LinearIssueCommentPosted { comment })
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeListAccounts => {
            let (accounts, capabilities) = state.forge.list_accounts();
            Ok(ResponseBody::ForgeAccounts {
                accounts,
                capabilities,
                linear: Some(crate::linear::capabilities()),
            })
        }
        ClientRequest::ForgeAddAccount {
            forge,
            base_url,
            token,
            username,
            source,
            repository,
        } => state
            .forge
            .add_account(forge, &base_url, &token, username, source, repository)
            .await
            .map(|account| ResponseBody::ForgeAccount { account })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeDeviceFlowStart { base_url } => state
            .forge
            .start_device_flow(base_url)
            .await
            .map(|flow| ResponseBody::ForgeDeviceFlow { flow })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeDeviceFlowPoll { flow_id } => state
            .forge
            .poll_device_flow(&flow_id)
            .await
            .map(|status| ResponseBody::ForgeDeviceFlowStatus { status })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeImportCli { forge, base_url } => state
            .forge
            .import_cli_account(forge, base_url)
            .await
            .map(|account| ResponseBody::ForgeAccount { account })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeRemoveAccount { account_id } => {
            let forge = state.forge.clone();
            remove_account(move || {
                forge
                    .remove_account(&account_id)
                    .map_err(ForgeServiceError::into_proto)
            })
            .await?;
            Ok(ResponseBody::Ack)
        }
        ClientRequest::LinearListAccounts => Ok(ResponseBody::LinearAccounts {
            accounts: state.linear.list_accounts(),
        }),
        ClientRequest::LinearConnect { api_key } => state
            .linear
            .connect(&api_key)
            .await
            .map(|account| {
                record_audit(
                    state,
                    origin,
                    "linear.connected",
                    Some("linear"),
                    Some(&account.name),
                    json!({}),
                );
                ResponseBody::LinearAccounts {
                    accounts: state.linear.list_accounts(),
                }
            })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::LinearRemoveAccount { account_id } => {
            let linear = state.linear.clone();
            let id = account_id.clone();
            let result =
                remove_account(move || linear.remove(&id).map_err(ForgeServiceError::into_proto))
                    .await;
            if result.is_ok() {
                record_audit(
                    state,
                    origin,
                    "linear.removed",
                    Some("linear"),
                    Some(&account_id),
                    json!({}),
                );
            }
            result.map(|()| ResponseBody::Ack)
        }
        ClientRequest::LinearProjectTeams => Ok(ResponseBody::LinearProjectTeams {
            teams: state.linear.project_teams(),
        }),
        ClientRequest::LinearSetProjectTeam { project_id, team } => {
            let result = state.linear.set_project_team(&project_id, team).await;
            if let Ok(Some(mapping)) = &result {
                record_audit(
                    state,
                    origin,
                    "linear.team_set",
                    Some("project"),
                    Some(&project_id),
                    json!({"account": mapping.account_id, "team": mapping.team_key}),
                );
            }
            result
                .map(|_| ResponseBody::LinearProjectTeams {
                    teams: state.linear.project_teams(),
                })
                .map_err(ForgeServiceError::into_proto)
        }
        other if super::jira::matches(&other) => super::jira::ordered(state, origin, other).await,
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Handles one forge request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListIssueFilters => issue_filters(conn.state.forge.issue_filters().list()),
        ClientRequest::SaveIssueFilter {
            filter_id,
            name,
            filter,
            query,
        } => issue_filters(conn.state.forge.issue_filters().save(
            filter_id.as_deref(),
            &name,
            filter,
            query.as_deref(),
        )),
        ClientRequest::DeleteIssueFilter { filter_id } => {
            issue_filters(conn.state.forge.issue_filters().delete(&filter_id))
        }
        request @ (ClientRequest::ListPrThreads { .. }
        | ClientRequest::ListThreadPullRequests { .. }
        | ClientRequest::ListThreadIssues { .. }) => match account(&conn.state, &request) {
            Ok(from) => read(&conn.state, &from, conn.viewer_id, || true, request).await,
            Err(error) => Err(error),
        },
        // The read loop defers these; handling one here is the same work.
        other => handle_deferred(&conn.state, &conn.origin, other).await,
    }
}

/// The answer to every saved-filter request: the filters as they now are.
fn issue_filters(
    filters: Result<Vec<rein_protocol::SavedIssueFilter>, ForgeServiceError>,
) -> Result<ResponseBody, ProtoError> {
    filters
        .map(|filters| ResponseBody::IssueFilters { filters })
        .map_err(ForgeServiceError::into_proto)
}

/// Whether a registered project designates this repository for writes.
///
/// An issue read through a repository no local project checks out is shown
/// read-only: the daemon cannot prove the person has write access there. Only
/// the project's first remote counts, so a fork's secondary `upstream` remote
/// never makes the parent writable.
async fn repo_is_owned(state: &AppState, repo: &rein_protocol::ForgeRepoRef) -> bool {
    let projects = state.projects.list().await;
    state.forge.repo_is_designated(&projects, repo).await
}

/// The ownership answer for a write, read from the checkouts again.
///
/// Reads may reuse the brief cache, but a write must see a project that was
/// just removed or whose `origin` just became a fork.
async fn repo_is_owned_fresh(state: &AppState, repo: &rein_protocol::ForgeRepoRef) -> bool {
    let projects = state.projects.list().await;
    state.forge.repo_is_designated_fresh(&projects, repo).await
}

/// The refusal for a write through a repository no project owns.
fn read_only_repo(repo: &rein_protocol::ForgeRepoRef) -> ProtoError {
    ProtoError::new(
        rein_protocol::ProtoErrorCode::Forbidden,
        format!(
            "{} is not checked out by a project on this host, so its issues are read-only",
            repo.full_name()
        ),
        "Open the repository as a project on this host to comment or edit",
    )
}

/// Whether a Linear issue's team is attached to a project on this host.
async fn linear_issue_owned(
    state: &AppState,
    account_id: &str,
    issue_id: &str,
) -> Result<bool, ProtoError> {
    let team_id = state
        .linear
        .team_id(account_id, issue_id)
        .await
        .map_err(ForgeServiceError::into_proto)?;
    Ok(linear_team_owned(state, account_id, &team_id).await)
}

/// Whether a Linear team is attached to a project that still exists.
async fn linear_team_owned(state: &AppState, account_id: &str, team_id: &str) -> bool {
    let projects = state.projects.list().await;
    state.linear.team_owned(&projects, account_id, team_id)
}

/// Whether a registered project still exists.
async fn project_is_known(state: &AppState, project_id: &str) -> bool {
    state
        .projects
        .list()
        .await
        .iter()
        .any(|project| project.id == project_id)
}

/// Spawns this service's transient-event forwarder for one connection.
///
/// The task holds the connection's [`crate::forge::ForgeListener`]: while it
/// runs, PRs this connection read keep being polled (ADR-123).
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let listener = conn.state.forge.listen(conn.viewer_id);
    let forge = conn.state.forge.clone();
    let viewer = conn.viewer_id;
    let devices = conn.state.devices.clone();
    let origin = conn.origin.clone();
    let generation = conn.reads.generation.clone();
    let forward = forward_loop(
        conn.state.forge.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "forge checks broadcast",
            topic: None,
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        move |update: ForgeChecksUpdate, last| {
            let forge = forge.clone();
            let account = update.generation;
            let repo = update.repo.clone();
            let number = update.number;
            let devices = devices.clone();
            let origin = origin.clone();
            let seen = generation.subscribe();
            let permission = crate::server::Permission::new(move || {
                crate::remote::authorize_scope(&devices, &origin, rein_protocol::PairScope::View)?;
                if *seen.borrow()
                    || !matches!(seen.has_changed(), Ok(false))
                    || !forge.has_reader(viewer, &account.account_id, &repo, number)
                {
                    return Err(changed());
                }
                drop(
                    forge
                        .current_account(&account)
                        .map_err(ForgeServiceError::into_proto)?,
                );
                Ok(())
            });
            permission.check().ok()?;
            let mut forward = ForwardFrame::transient(ServerFrame::Event {
                // Checks updates are transient: they carry the durable sequence
                // this connection has already reached, not a new journal row.
                seq: last.load(Ordering::Relaxed),
                event: Event::ForgeChecksUpdated {
                    repo: update.repo,
                    number: update.number,
                    checks: update.checks,
                },
            });
            forward.permission = Some(permission);
            Some(forward)
        },
    );
    tokio::spawn(async move {
        let _listener = listener;
        forward.await;
    })
}

#[cfg(test)]
mod tests {
    use super::read_only_repo;
    use rein_protocol::{ForgeKind, ForgeRepoRef, ProtoErrorCode};

    #[test]
    fn rate_limited_comments_leave_the_connection_free() {
        use super::ClientRequest;
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "parent".into(),
            repo: "widget".into(),
        };
        for body in [
            ClientRequest::ForgeReply {
                account_id: None,
                repo: repo.clone(),
                number: 1,
                thread_id: None,
                comment_id: "2".into(),
                body: "reply".into(),
            },
            ClientRequest::ForgeComment {
                account_id: None,
                repo: repo.clone(),
                number: 1,
                body: "comment".into(),
            },
            ClientRequest::ForgeCommentIssue {
                account_id: None,
                repo,
                number: 1,
                body: "comment".into(),
            },
        ] {
            assert!(super::defers_reply(&body));
        }
    }

    #[test]
    fn a_repository_the_project_does_not_designate_is_refused_for_writes() {
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "parent".into(),
            repo: "widget".into(),
        };
        let error = read_only_repo(&repo);
        assert_eq!(error.code, ProtoErrorCode::Forbidden);
        assert!(error.message.contains("parent/widget"), "{error:?}");
    }

    /// A merge whose answer was lost may have gone through, so the trail names
    /// the device that asked for it, and says how it ended.
    #[tokio::test]
    async fn the_remote_trail_names_the_device_whatever_came_of_the_action() {
        use std::sync::Arc;

        use rein_protocol::{ClientRequest, ForgeMergeMethod, ForgePrAction, HostId};
        use wiremock::matchers::method;
        use wiremock::{Mock, ResponseTemplate};

        use crate::config::Config;
        use crate::daemon::DaemonBuilder;
        use crate::remote::{RemoteAudit, SessionOrigin};

        let head = "aaaa1111bbbb2222cccc3333dddd4444eeee5555";
        let (server, _forge_dir, service, repo) = crate::forge::tests::service_with_pr(head).await;
        let data = tempfile::tempdir().expect("daemon dir");
        let audit_dir = tempfile::tempdir().expect("audit dir");
        let daemon = DaemonBuilder::new(Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: crate::remote::TailscaleMode::Off,
            network_access: None,
            network_port: 0,
        })
        .with_local_host(HostId::new("host_pr_audit"), "pr audit")
        .without_title_agents()
        .with_catalog(Arc::new(crate::harnesses::StaticHarnessCatalog::with(
            Arc::new(rein_harness::FakeHarness::new()),
        )))
        .build()
        .await
        .expect("build daemon");
        let bound = daemon.bind().await.expect("bind daemon");
        let mut state = bound.app_state().clone();
        state.forge = service;
        state.remote = Some(Arc::new(RemoteAudit::local(audit_dir.path())));
        let origin = SessionOrigin::relay(Some("dev_phone".into()), None);
        let merge = |head_sha: &str| ClientRequest::ForgeActOnPr {
            account_id: None,
            repo: repo.clone(),
            number: 7,
            head_sha: head_sha.to_owned(),
            action: ForgePrAction::Merge {
                method: ForgeMergeMethod::Squash,
            },
        };

        super::handle_deferred(&state, &origin, merge(head))
            .await
            .expect("merged");
        let stale = "ffff1111bbbb2222cccc3333dddd4444eeee5555";
        super::handle_deferred(&state, &origin, merge(stale))
            .await
            .expect_err("the head moved");
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(502))
            .with_priority(1)
            .mount(&server)
            .await;
        super::handle_deferred(&state, &origin, merge(head))
            .await
            .expect_err("the answer was lost");

        let trail = std::fs::read_to_string(audit_dir.path().join("remote-audit.jsonl"))
            .expect("remote trail");
        let entries: Vec<serde_json::Value> = trail
            .lines()
            .map(|line| serde_json::from_str(line).expect("entry"))
            .collect();
        let outcomes: Vec<_> = entries
            .iter()
            .map(|entry| entry["metadata"]["outcome"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(outcomes, ["done", "refused", "unknown"], "{trail}");
        for entry in &entries {
            assert_eq!(entry["device_id"], "dev_phone");
            assert_eq!(entry["target_id"], "acme/widget#7");
        }
    }
}
