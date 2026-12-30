//! Jira Cloud requests.
//!
//! The service checks ownership and the comment's audience; this module
//! translates requests and writes the audit log.

use rein_forge::jira::JiraMove;
use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::jira::into_proto;
use crate::server::{AppState, Connection, SessionOrigin, record_audit};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::JiraListAccounts
            | ClientRequest::JiraConnect { .. }
            | ClientRequest::JiraRemoveAccount { .. }
            | ClientRequest::JiraListProjects { .. }
            | ClientRequest::JiraProjectBindings
            | ClientRequest::JiraSetProjectBinding { .. }
            | ClientRequest::JiraListIssueTypes { .. }
            | ClientRequest::JiraListIssues { .. }
            | ClientRequest::JiraGetIssue { .. }
            | ClientRequest::JiraCreateIssue { .. }
            | ClientRequest::JiraUpdateIssue { .. }
            | ClientRequest::JiraTransitionIssue { .. }
            | ClientRequest::JiraCommentIssue { .. }
    )
}

pub(super) async fn read(
    state: &crate::server::AppState,
    account: &super::forge::Account,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let jira = &state.jira;
    match request {
        ClientRequest::JiraListProjects { account_id } => jira
            .projects(&account_id)
            .await
            .map(|(projects, has_more)| ResponseBody::JiraProjects { projects, has_more })
            .map_err(into_proto),
        ClientRequest::JiraListIssueTypes { .. } => jira
            .issue_types(account.jira_binding()?)
            .await
            .map(|types| ResponseBody::JiraIssueTypes { types })
            .map_err(into_proto),
        ClientRequest::JiraListIssues {
            project_id,
            filter,
            cursor,
            query,
        } => {
            let read_only = !state
                .projects
                .list()
                .await
                .iter()
                .any(|p| p.id == project_id);
            jira.list_issues(
                account.jira_binding()?,
                filter,
                cursor.as_deref(),
                query.as_deref(),
            )
            .await
            .map(|(from, page)| ResponseBody::JiraIssues {
                from: Some(from),
                issues: page.issues,
                next_cursor: page.next_cursor,
                read_only,
            })
            .map_err(into_proto)
        }
        ClientRequest::JiraGetIssue {
            account_id,
            issue_id,
            comments_after,
        } => {
            let issue = jira
                .get_issue(&account_id, &issue_id, comments_after.as_deref())
                .await
                .map_err(into_proto)?;
            let projects = state.projects.list().await;
            let read_only = !jira.owned(&projects, &account_id, &issue.summary.jira_project_id);
            Ok(ResponseBody::JiraIssue { issue, read_only })
        }

        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Handles one Jira request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    ordered(&conn.state, &conn.origin, request).await
}

pub(super) async fn ordered(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let jira = &state.jira;
    match request {
        ClientRequest::JiraListAccounts => Ok(accounts(state)),
        ClientRequest::JiraConnect {
            site,
            email,
            api_token,
        } => {
            let account = jira
                .connect(&site, &email, &api_token)
                .await
                .map_err(into_proto)?;
            record_audit(
                state,
                origin,
                "jira.connected",
                Some("jira"),
                Some(&account.site),
                json!({"account": account.account_id}),
            );
            Ok(accounts(state))
        }
        ClientRequest::JiraRemoveAccount { account_id } => {
            let service = jira.clone();
            let id = account_id.clone();
            super::forge::remove_account(move || service.remove(&id).map_err(into_proto)).await?;
            record_audit(
                state,
                origin,
                "jira.removed",
                Some("jira"),
                Some(&account_id),
                json!({}),
            );
            Ok(ResponseBody::Ack)
        }
        ClientRequest::JiraProjectBindings => Ok(ResponseBody::JiraProjectBindings {
            bindings: jira.bindings(),
        }),
        ClientRequest::JiraSetProjectBinding { project_id, choice } => {
            if choice.is_some() {
                check_project(state, &project_id).await?;
            }
            let binding = jira
                .set_binding(&project_id, choice.as_ref())
                .await
                .map_err(into_proto)?;
            record_audit(
                state,
                origin,
                "jira.project_set",
                Some("project"),
                Some(&project_id),
                json!({"jira_project": binding.map(|binding| binding.project.key)}),
            );
            Ok(ResponseBody::JiraProjectBindings {
                bindings: jira.bindings(),
            })
        }
        ClientRequest::JiraCreateIssue {
            expected,
            project_id,
            issue,
            issue_type,
        } => {
            check_project(state, &project_id).await?;
            let projects = state.projects.list().await;
            let created = jira
                .create_issue(
                    &projects,
                    &project_id,
                    &issue,
                    issue_type.as_deref(),
                    expected.as_ref(),
                )
                .await
                .map_err(into_proto)?;
            record_audit(
                state,
                origin,
                "jira.issue_created",
                Some("jira_issue"),
                Some(&created.summary.key),
                json!({"project": project_id, "chars": issue.body.len()}),
            );
            Ok(ResponseBody::JiraIssue {
                issue: created,
                read_only: false,
            })
        }
        ClientRequest::JiraUpdateIssue {
            account_id,
            issue_id,
            update,
        } => {
            let projects = state.projects.list().await;
            let issue = jira
                .update_issue(&projects, &account_id, &issue_id, &update)
                .await
                .map_err(into_proto)?;
            record_audit(
                state,
                origin,
                "jira.issue_updated",
                Some("jira_issue"),
                Some(&issue.summary.key),
                json!({
                    "title": update.title.is_some(),
                    "description": update.body.is_some(),
                    "labels": update.labels.is_some(),
                    "assignee": update.assignees.is_some(),
                    "state": update.state,
                }),
            );
            Ok(ResponseBody::JiraIssue {
                issue,
                read_only: false,
            })
        }
        ClientRequest::JiraTransitionIssue {
            account_id,
            issue_id,
            transition_id,
        } => {
            let projects = state.projects.list().await;
            let (issue, _) = jira
                .move_issue(
                    &projects,
                    &account_id,
                    &issue_id,
                    &JiraMove::Transition(transition_id),
                )
                .await
                .map_err(into_proto)?;
            record_audit(
                state,
                origin,
                "jira.issue_moved",
                Some("jira_issue"),
                Some(&issue.summary.key),
                json!({"status": issue.summary.status_name}),
            );
            Ok(ResponseBody::JiraIssue {
                issue,
                read_only: false,
            })
        }
        ClientRequest::JiraCommentIssue {
            account_id,
            issue_id,
            body,
            visibility,
        } => {
            let projects = state.projects.list().await;
            let (issue, comment) = jira
                .comment(&projects, &account_id, &issue_id, &body, visibility)
                .await
                .map_err(into_proto)?;
            record_audit(
                state,
                origin,
                "jira.issue_comment",
                Some("jira_issue"),
                Some(&issue.key),
                json!({"chars": body.len(), "visibility": comment.visibility}),
            );
            Ok(ResponseBody::JiraIssueCommentPosted { comment })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

fn accounts(state: &AppState) -> ResponseBody {
    ResponseBody::JiraAccounts {
        accounts: state.jira.list_accounts(),
        capabilities: rein_forge::jira::capabilities(),
    }
}

/// Refuses a project that is no longer on this computer.
async fn check_project(state: &AppState, project_id: &str) -> Result<(), ProtoError> {
    let projects = state.projects.list().await;
    if projects.iter().any(|project| project.id == project_id) {
        return Ok(());
    }
    Err(ProtoError::new(
        ProtoErrorCode::NotFound,
        "that project is no longer on this computer",
        "Refresh the project list and choose another project",
    ))
}

/// Jira has no transient events: its issues are read on demand.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
