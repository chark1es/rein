//! Jira Cloud connections, project bindings and issues.
//!
//! Jira keeps its own rows, like Linear, because its workflows (named statuses
//! reached through transitions) and its two comment audiences have no forge
//! equivalent. A project in Jira Service Management answers customers, so a
//! comment there is either internal or public, and nothing in this contract
//! has a default for that choice.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A connected Jira Cloud account. The API token never crosses this contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraAccount {
    /// Daemon-chosen connection id.
    pub account_id: String,
    /// The site's address (`https://acme.atlassian.net`), without a path.
    pub site: String,
    /// The Atlassian account's email, which the token signs in with.
    pub email: String,
    /// The account's display name.
    pub name: String,
    /// When the token was validated and stored.
    pub created_at: DateTime<Utc>,
}

/// One Jira project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraProject {
    /// Jira's own project id, which survives a renamed key.
    pub id: String,
    /// Short key (`OPS`).
    pub key: String,
    /// Display name.
    pub name: String,
    /// A Jira Service Management project, whose comments can reach customers.
    pub service_desk: bool,
}

/// The Jira project someone chose for a rein project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraProjectChoice {
    /// Jira connection.
    pub account_id: String,
    /// Jira's own project id.
    pub jira_project_id: String,
}

/// A rein project's Jira project, as Jira described it when it was chosen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraProjectBinding {
    /// rein project id.
    pub project_id: String,
    /// Jira connection.
    pub account_id: String,
    /// The Jira project.
    pub project: JiraProject,
}

/// An issue type a new issue can have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraIssueType {
    /// Jira's own id.
    pub id: String,
    /// Display name (`Task`).
    pub name: String,
}

/// Jira's three status families. Every status belongs to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum JiraStatusCategory {
    /// Not started.
    ToDo,
    /// Being worked on.
    InProgress,
    /// Finished, whichever way. This family counts as closed.
    Done,
}

/// One Jira issue row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraIssueSummary {
    /// Jira's own issue id, which survives a move to another project.
    pub id: String,
    /// Human key (`OPS-12`).
    pub key: String,
    /// Summary line.
    pub title: String,
    /// Status name.
    pub status_name: String,
    /// Status family.
    pub status_category: JiraStatusCategory,
    /// Issue type name.
    pub issue_type: String,
    /// The site's address.
    pub site: String,
    /// Jira's own project id.
    pub jira_project_id: String,
    /// Project key.
    pub project_key: String,
    /// The project is in Jira Service Management, so a comment needs a
    /// [`JiraCommentVisibility`].
    pub service_desk: bool,
    /// Reporter display name.
    pub author: String,
    /// Assignee display names; Jira has at most one.
    pub assignees: Vec<String>,
    /// Label names.
    pub labels: Vec<String>,
    /// Last update, when Jira reports one.
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    /// Browser URL.
    pub url: String,
}

/// Who can read a comment on a Jira Service Management issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum JiraCommentVisibility {
    /// The team only. Customers never see it.
    Internal,
    /// The customer who raised the request, and everyone it is shared with.
    Public,
}

/// One Jira comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraIssueComment {
    /// Jira comment id.
    pub id: String,
    /// Author display name.
    pub author: String,
    /// Markdown body, converted from Jira's document format.
    pub body: String,
    /// Who can read it. `None` outside Jira Service Management, and when Jira
    /// did not say.
    pub visibility: Option<JiraCommentVisibility>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// Last edit, when edited.
    pub updated_at: Option<DateTime<Utc>>,
}

/// A move the issue's workflow allows now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraTransition {
    /// Transition id.
    pub id: String,
    /// The transition's own name (`Resolve this issue`).
    pub name: String,
    /// Status it leads to.
    pub status_name: String,
    /// That status's family.
    pub status_category: JiraStatusCategory,
}

/// A pull request someone linked to a Jira issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraLinkedPr {
    /// Link title.
    pub title: String,
    /// Browser URL.
    pub url: String,
}

/// One Jira issue's detail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraIssue {
    /// Summary fields shared with the list.
    pub summary: JiraIssueSummary,
    /// Markdown description, converted from Jira's document format.
    pub description: String,
    /// The description survives the trip through Markdown. When false it holds
    /// something rein cannot write back (an image, a table, a mention), and an
    /// edit is refused instead of losing it.
    pub description_editable: bool,
    /// When it was opened, when Jira reports it.
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    /// Comments, oldest first.
    pub comments: Vec<JiraIssueComment>,
    /// Continuation for the next comment page, when there is one.
    #[serde(default)]
    pub comments_next_cursor: Option<String>,
    /// Moves the workflow allows this account now.
    pub transitions: Vec<JiraTransition>,
    /// Pull requests linked to the issue by address.
    pub linked_pull_requests: Vec<JiraLinkedPr>,
}

/// One page of Jira issues.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JiraIssuePage {
    /// Matching issues.
    pub issues: Vec<JiraIssueSummary>,
    /// Cursor for the next page, when there is one.
    pub next_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientRequest, IssueScope};

    #[test]
    fn a_comment_that_names_no_visibility_parses_as_none_never_as_public() {
        let request: ClientRequest = serde_json::from_value(serde_json::json!({
            "type": "jira_comment_issue",
            "account_id": "jira_1",
            "issue_id": "10001",
            "body": "Looking into it.",
        }))
        .unwrap();
        assert!(matches!(
            request,
            ClientRequest::JiraCommentIssue {
                visibility: None,
                ..
            }
        ));
    }

    #[test]
    fn an_unknown_visibility_is_refused() {
        for value in ["customer", "", "Public"] {
            assert!(
                serde_json::from_value::<JiraCommentVisibility>(serde_json::json!(value)).is_err(),
                "{value:?} parsed"
            );
        }
    }

    #[test]
    fn a_jira_scope_names_its_site() {
        // Two sites number their projects and issues alike.
        let scope = IssueScope::Jira {
            site: "https://acme.atlassian.net".into(),
            jira_project_id: "10000".into(),
        };
        let value = serde_json::to_value(&scope).unwrap();
        assert_eq!(value["tracker"], "jira");
        assert_eq!(value["site"], "https://acme.atlassian.net");
        assert_eq!(serde_json::from_value::<IssueScope>(value).unwrap(), scope);
    }
}
