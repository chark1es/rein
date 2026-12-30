//! The issue tools' Jira side: how an address names an issue, what a row
//! looks like, and the writes.
//!
//! In a Jira Service Management project a comment is read by the customer or
//! only by the team. The agent must say which (`visibility`); nothing here
//! picks one, and a refusal is passed on instead of being tried another way.

use rein_forge::jira::{JiraMove, is_closed, no_reason};
use rein_protocol::jira::{
    JiraCommentVisibility, JiraIssue, JiraIssueComment, JiraIssueSummary, JiraProjectBinding,
    JiraStatusCategory,
};
use rein_protocol::{ForgeIssueState, NewIssue};
use serde_json::{Value, json};

use super::{BODY_CHARS, COMMENT_CHARS, Desk, ToolError, clip, linear_identifier, tracker_error};
use crate::jira::JiraService;

/// The Jira project of the thread's project, with its site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bound {
    pub(super) site: String,
    pub(super) binding: JiraProjectBinding,
}

impl Bound {
    /// The Jira project a rein project uses.
    pub(super) fn of(jira: &JiraService, project_id: &str) -> Option<Self> {
        let binding = jira
            .bindings()
            .into_iter()
            .find(|binding| binding.project_id == project_id)?;
        Some(Self {
            site: jira.site(&binding.account_id)?,
            binding,
        })
    }

    pub(super) fn label(&self) -> String {
        format!("Jira project {}", self.binding.project.key)
    }
}

/// A Jira issue inside the thread's reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct JiraTarget {
    pub(super) account: String,
    /// The Jira project it must still be in to count as this thread's.
    pub(super) jira_project_id: String,
    /// Jira's id, or the key, which Jira takes as well.
    pub(super) issue_id: String,
}

/// The site and key a Jira Cloud address names: an issue's own page, or a
/// board or queue with the issue open on it.
pub(super) fn address(url: &str) -> Option<(String, String)> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https" || !host.ends_with(".atlassian.net") {
        return None;
    }
    let selected = url
        .query_pairs()
        .find(|(name, _)| name == "selectedIssue")
        .map(|(_, key)| key.into_owned());
    let key = match selected {
        Some(key) => key,
        None => url.path().trim_end_matches('/').rsplit('/').next()?.into(),
    };
    // A uuid is a Linear id, never a Jira key.
    let key = linear_identifier(&key).filter(|key| uuid::Uuid::parse_str(key).is_err())?;
    Some((format!("https://{host}"), key))
}

pub(super) fn row(issue: &JiraIssueSummary) -> Value {
    json!({
        "tracker": "jira",
        "issue": issue.key,
        "url": issue.url,
        "title": issue.title,
        "state": if is_closed(issue.status_category) { "closed" } else { "open" },
        "workflow_state": issue.status_name,
        "type": issue.issue_type,
        "author": issue.author,
        "labels": issue.labels,
        "assignees": issue.assignees,
        // A comment here needs `visibility`.
        "customers_read_public_comments": issue.service_desk,
        "updated_at": issue.updated_at,
    })
}

pub(super) fn detail(issue: &JiraIssue) -> Value {
    let mut value = row(&issue.summary);
    value["body"] = json!(clip(&issue.description, BODY_CHARS));
    value["created_at"] = json!(issue.created_at);
    value["can_move_to"] = issue
        .transitions
        .iter()
        .map(|step| step.status_name.as_str())
        .collect();
    value["linked_pull_requests"] = issue
        .linked_pull_requests
        .iter()
        .map(|pr| json!({"title": pr.title, "url": pr.url}))
        .collect();
    value
}

pub(super) fn comment(comment: &JiraIssueComment) -> Value {
    json!({
        "comment_id": comment.id,
        "author": comment.author,
        "created_at": comment.created_at,
        "visibility": comment.visibility,
        "body": clip(&comment.body, COMMENT_CHARS),
    })
}

/// Where a state change goes: the status named, or the one that opens or
/// closes the issue.
fn destination(state: ForgeIssueState, status: Option<&str>) -> JiraMove {
    match status {
        Some(name) => JiraMove::Status(name.to_owned()),
        None => JiraMove::State(state),
    }
}

fn in_reach(issue: &JiraIssueSummary, target: &JiraTarget) -> Result<(), ToolError> {
    if issue.jira_project_id == target.jira_project_id {
        return Ok(());
    }
    Err(ToolError::tool(format!(
        "{} belongs to another Jira project than this thread's",
        issue.key
    )))
}

impl Desk<'_> {
    fn jira(&self) -> Result<&JiraService, ToolError> {
        self.links
            .jira()
            .map(|jira| &**jira)
            .ok_or_else(|| ToolError::tool("Jira is not available here"))
    }

    /// Reads an issue and checks it is where the reach said it was: a key can
    /// have moved to another project since.
    pub(super) async fn jira_issue(
        &self,
        target: &JiraTarget,
        comments_after: Option<&str>,
    ) -> Result<JiraIssue, ToolError> {
        let issue = self
            .jira()?
            .get_issue(&target.account, &target.issue_id, comments_after)
            .await
            .map_err(tracker_error)?;
        in_reach(&issue.summary, target)?;
        Ok(issue)
    }

    /// [`Self::jira_issue`] without the discussion.
    pub(super) async fn jira_summary(
        &self,
        target: &JiraTarget,
    ) -> Result<JiraIssueSummary, ToolError> {
        let issue = self
            .jira()?
            .summary(&target.account, &target.issue_id)
            .await
            .map_err(tracker_error)?;
        in_reach(&issue, target)?;
        Ok(issue)
    }

    pub(super) async fn jira_list(
        &self,
        bound: &Bound,
        filter: rein_protocol::ForgeIssueFilter,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>), ToolError> {
        let page = self
            .jira()?
            .list_issues(&bound.binding.project_id, filter, cursor, query)
            .await
            .map_err(tracker_error)?;
        Ok((page.issues.iter().map(row).collect(), page.next_cursor))
    }

    pub(super) async fn jira_create(
        &self,
        bound: &Bound,
        issue: &NewIssue,
        issue_type: Option<&str>,
    ) -> Result<JiraIssue, ToolError> {
        let filed = self
            .jira()?
            .create_issue(
                &self.projects,
                &bound.binding.project_id,
                issue,
                issue_type,
                Some(&rein_protocol::jira::JiraProjectChoice {
                    account_id: bound.binding.account_id.clone(),
                    jira_project_id: bound.binding.project.id.clone(),
                }),
            )
            .await
            .map_err(tracker_error)?;
        tracing::info!(
            thread = %self.thread,
            issue = %filed.summary.key,
            "an agent filed a Jira issue"
        );
        Ok(filed)
    }

    pub(super) async fn jira_comment(
        &self,
        target: &JiraTarget,
        body: &str,
        visibility: Option<JiraCommentVisibility>,
    ) -> Result<(String, Value), ToolError> {
        let id = self.jira_summary(target).await?.id;
        let (issue, posted) = self
            .jira()?
            .comment(&self.projects, &target.account, &id, body, visibility)
            .await
            .map_err(tracker_error)?;
        tracing::info!(
            thread = %self.thread,
            issue = %issue.key,
            visibility = ?posted.visibility,
            "an agent commented on a Jira issue"
        );
        Ok((issue.key, comment(&posted)))
    }

    pub(super) async fn jira_set_state(
        &self,
        target: &JiraTarget,
        state: ForgeIssueState,
        status: Option<&str>,
        reason: bool,
    ) -> Result<(Value, bool), ToolError> {
        if reason {
            return Err(tracker_error(no_reason().into()));
        }
        let current = self.jira_issue(target, None).await?;
        if let Some(name) = status {
            // `state` and `status` must agree, so a slip cannot close work.
            let closed = state == ForgeIssueState::Closed;
            let wrong = |name: &str, category: JiraStatusCategory| {
                name.eq_ignore_ascii_case(status.unwrap_or_default())
                    && is_closed(category) != closed
            };
            let summary = &current.summary;
            if wrong(&summary.status_name, summary.status_category)
                || current
                    .transitions
                    .iter()
                    .any(|step| wrong(&step.status_name, step.status_category))
            {
                return Err(ToolError::invalid(format!(
                    "`{name}` is {} status, so it does not go with this `state`",
                    if closed { "an open" } else { "a closed" }
                )));
            }
        }
        let (moved, changed) = self
            .jira()?
            .move_issue(
                &self.projects,
                &target.account,
                &current.summary.id,
                &destination(state, status),
            )
            .await
            .map_err(tracker_error)?;
        tracing::info!(
            thread = %self.thread,
            issue = %moved.summary.key,
            changed,
            "an agent set a Jira issue's state"
        );
        Ok((row(&moved.summary), changed))
    }
}
