//! The Jira Cloud client: projects, issues, workflow moves and comments.
//!
//! # Who reads a comment
//!
//! A Jira Service Management project answers customers. Jira's ordinary
//! comment endpoint makes every comment there public unless told otherwise, so
//! this client never uses it for such a project. It uses the service desk
//! endpoint, whose `public` field is always sent, and only after:
//!
//! - the issue was read fresh and Jira said which kind of project it is in
//!   ([`JiraClient::writable`]), so a missing or stale answer posts nothing;
//! - the caller chose [`JiraCommentVisibility`]; there is no default.
//!
//! A refused post is an error. It is never sent again another way, because the
//! other way is public. The answer is checked too: a comment Jira stored for
//! another audience than asked is reported as a failure.

mod document;

use std::time::Duration;

use chrono::{DateTime, Utc};
use rein_protocol::issues::{
    ForgeIssueCapabilities, ForgeIssueFilter, ForgeIssueState, ForgeIssueUpdate, NewIssue,
};
use rein_protocol::jira::{
    JiraCommentVisibility, JiraIssue, JiraIssueComment, JiraIssuePage, JiraIssueSummary,
    JiraIssueType, JiraLinkedPr, JiraProject, JiraStatusCategory, JiraTransition,
};
use reqwest::Method;
use reqwest::header::{HeaderName, RETRY_AFTER};
use serde_json::{Value, json};
use url::Url;

use crate::error::{ForgeError, Result};
use crate::http::{MAX_BODY_BYTES, basic_auth_header, redact_configured};
use crate::issues::prepared;

/// Issues, projects and comments read per page.
const PAGE_SIZE: usize = 50;
/// Most pages of projects read for one list.
const PROJECT_PAGES: usize = 10;
/// Longest part of Jira's own message that is passed on.
const MAX_MESSAGE: usize = 600;

const SUMMARY_FIELDS: [&str; 9] = [
    "summary",
    "status",
    "issuetype",
    "project",
    "assignee",
    "reporter",
    "creator",
    "labels",
    "updated",
];

/// What Jira's issue tracker can do through this client.
pub fn capabilities() -> ForgeIssueCapabilities {
    ForgeIssueCapabilities {
        read: true,
        write: true,
        comments: true,
        labels: true,
        assignees: true,
        // A resolution is a field of a transition's own screen.
        close_reason: false,
        search: true,
        assigned_filter: true,
        created_filter: true,
        mentioning_filter: false,
        linked_pull_requests: true,
        create: true,
        expected_destination: true,
    }
}

/// A Jira Cloud site's address from what a person types: the site's name, its
/// address, or the address of any page on it.
///
/// Only `*.atlassian.net` is accepted. The token is sent to this address, so
/// a mistyped or look-alike host must not receive it. Errors never repeat the
/// input, which may be a token pasted in the wrong field.
pub fn normalize_site(input: &str) -> Result<String> {
    let refused = || {
        ForgeError::InvalidRequest(
            "enter a Jira Cloud site such as acme.atlassian.net; Jira Data Center is not supported"
                .into(),
        )
    };
    let input = input.trim();
    let address = if input.contains("://") {
        input.to_owned()
    } else if input.contains('.') {
        format!("https://{input}")
    } else {
        format!("https://{input}.atlassian.net")
    };
    let url = Url::parse(&address).map_err(|_| refused())?;
    let host = url.host_str().unwrap_or_default();
    let name = host.strip_suffix(".atlassian.net").unwrap_or_default();
    let named = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if url.scheme() != "https"
        || !named
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(refused());
    }
    Ok(format!("https://{host}"))
}

/// Whether a status family is a closed one.
pub fn is_closed(category: JiraStatusCategory) -> bool {
    category == JiraStatusCategory::Done
}

/// Who a token belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JiraViewer {
    /// Display name.
    pub name: String,
}

/// An issue read just now, whose project kind Jira stated.
///
/// Only [`JiraClient::writable`] builds one, so a comment can never be sent on
/// a guess about whether customers read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WritableIssue(JiraIssueSummary);

impl WritableIssue {
    /// The issue as it was read.
    pub fn summary(&self) -> &JiraIssueSummary {
        &self.0
    }
}

/// Where an issue should move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JiraMove {
    /// To the one status that opens or closes it.
    State(ForgeIssueState),
    /// To a status, by its name or its transition's.
    Status(String),
    /// Through one transition, by id.
    Transition(String),
}

/// What a request was about, which decides what a 404 means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum About {
    Issue,
    /// A comment through the service desk.
    Request,
    Other,
}

/// A small Jira Cloud REST client.
///
/// The token lives only here and is redacted from every error.
pub struct JiraClient {
    client: reqwest::Client,
    site: String,
    endpoint: String,
    auth: (HeaderName, String),
}

impl JiraClient {
    /// Builds a client for a site from [`normalize_site`].
    pub fn new(site: &str, email: &str, api_token: &str) -> Result<Self> {
        Self::with_endpoint(site, email, api_token, site)
    }

    /// Builds a client that names `site` in its answers but sends its requests
    /// to `endpoint`, for tests.
    pub fn with_endpoint(site: &str, email: &str, api_token: &str, endpoint: &str) -> Result<Self> {
        let (email, api_token) = (email.trim(), api_token.trim());
        if email.is_empty() || api_token.is_empty() {
            return Err(ForgeError::InvalidRequest(
                "Jira needs an email address and an API token".into(),
            ));
        }
        let auth = basic_auth_header(email, api_token).ok_or_else(|| {
            ForgeError::InvalidRequest("the Jira email or API token has invalid characters".into())
        })?;
        let client = reqwest::Client::builder()
            .user_agent(concat!("rein-forge/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            // A redirect turns a POST into a GET, or leads to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                ForgeError::Network(redact_configured(&error.to_string(), &auth.1))
            })?;
        Ok(Self {
            client,
            site: site.trim_end_matches('/').to_owned(),
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            auth,
        })
    }

    fn sanitize(&self, value: &str) -> String {
        redact_configured(value, &self.auth.1)
    }

    async fn get(&self, path: &str, query: &[(&str, &str)], about: About) -> Result<Value> {
        self.send(Method::GET, path, query, None, about).await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        about: About,
    ) -> Result<Value> {
        let mut url = Url::parse(&format!("{}{path}", self.endpoint))
            .map_err(|_| ForgeError::InvalidRequest("the Jira address is not valid".into()))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self
            .client
            .request(method, url)
            .header(self.auth.0.clone(), &self.auth.1)
            .header("accept", "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let network = |error: reqwest::Error| {
            ForgeError::Network(self.sanitize(&error.without_url().to_string()))
        };
        let mut response = request.send().await.map_err(network)?;
        let status = response.status();
        let wait = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if bytes.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(ForgeError::TooLarge(
                    "Jira's answer is larger than rein reads".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let parsed = serde_json::from_slice::<Value>(&bytes);
        if status.is_success() {
            if bytes.is_empty() {
                return Ok(Value::Null);
            }
            return parsed
                .map_err(|_| ForgeError::Parse("Jira returned something other than JSON".into()));
        }
        let message = self.message(&parsed.unwrap_or_default());
        Err(match status.as_u16() {
            401 => ForgeError::InvalidRequest(
                "Jira rejected the email or API token; connect the account again".into(),
            ),
            403 => ForgeError::JiraForbidden {
                message: format!("Jira refused the request: {message}"),
            },
            // Jira answers the same for what is gone and what is hidden.
            404 if about == About::Issue => ForgeError::NotFound(
                "the Jira issue was not found, or this account cannot see it".into(),
            ),
            404 if about == About::Request => ForgeError::NotFound(message),
            409 => ForgeError::Conflict(message),
            429 => ForgeError::JiraRateLimited {
                message: match wait {
                    Some(seconds) => format!("try again in {seconds}s"),
                    None => message,
                },
            },
            300..=399 => ForgeError::InvalidRequest(
                "this Jira site has another address now; connect it again with that address".into(),
            ),
            400 | 422 => ForgeError::InvalidRequest(message),
            status => ForgeError::Http { status, message },
        })
    }

    /// What Jira said went wrong, from either API's error shape.
    fn message(&self, body: &Value) -> String {
        let mut parts: Vec<String> = array(&body["errorMessages"])
            .filter_map(|message| message.as_str().map(ToOwned::to_owned))
            .collect();
        if let Some(fields) = body["errors"].as_object() {
            parts.extend(fields.iter().filter_map(|(field, message)| {
                message.as_str().map(|text| format!("{field}: {text}"))
            }));
        }
        for key in ["errorMessage", "message"] {
            if parts.is_empty() {
                parts.extend(optional(body, key));
            }
        }
        if parts.is_empty() {
            return "Jira gave no reason".into();
        }
        self.sanitize(&parts.join("; "))
            .chars()
            .take(MAX_MESSAGE)
            .collect()
    }

    /// Validates the token and says whose it is.
    pub async fn viewer(&self) -> Result<JiraViewer> {
        let me = self.get("/rest/api/3/myself", &[], About::Other).await?;
        // A site answers a page meant for people when the address is wrong.
        if text(&me, "accountId").is_empty() {
            return Err(ForgeError::Parse(
                "Jira did not say whose token this is".into(),
            ));
        }
        Ok(JiraViewer {
            name: text(&me, "displayName"),
        })
    }

    /// Projects the account can browse, by key, and whether there are more.
    pub async fn projects(&self) -> Result<(Vec<JiraProject>, bool)> {
        let mut projects = Vec::new();
        for _ in 0..PROJECT_PAGES {
            let start = projects.len().to_string();
            let page = self
                .get(
                    "/rest/api/3/project/search",
                    &[
                        ("startAt", &start),
                        ("maxResults", &PAGE_SIZE.to_string()),
                        ("orderBy", "key"),
                    ],
                    About::Other,
                )
                .await?;
            let before = projects.len();
            projects.extend(array(&page["values"]).filter_map(map_project));
            if page["isLast"].as_bool() != Some(false) || projects.len() == before {
                return Ok((projects, false));
            }
        }
        Ok((projects, true))
    }

    /// Reads one project.
    pub async fn project(&self, project_id: &str) -> Result<JiraProject> {
        let project_id = id(project_id)?;
        let project = self
            .get(
                &format!("/rest/api/3/project/{project_id}"),
                &[],
                About::Other,
            )
            .await
            .map_err(|error| match error {
                ForgeError::Http { status: 404, .. } => ForgeError::NotFound(
                    "the Jira project was not found, or this account cannot see it".into(),
                ),
                other => other,
            })?;
        map_project(&project)
            .ok_or_else(|| ForgeError::Parse("Jira returned a project without an id".into()))
    }

    /// The types a new issue can have, without subtasks, which need a parent.
    pub async fn issue_types(&self, project_id: &str) -> Result<Vec<JiraIssueType>> {
        let project_id = id(project_id)?;
        let page = self
            .get(
                &format!("/rest/api/3/issue/createmeta/{project_id}/issuetypes"),
                &[("maxResults", "100")],
                About::Other,
            )
            .await?;
        Ok(array(&page["issueTypes"])
            .chain(array(&page["values"]))
            .filter(|kind| kind["subtask"].as_bool() != Some(true))
            .filter_map(|kind| {
                Some(JiraIssueType {
                    id: optional(kind, "id")?,
                    name: text(kind, "name"),
                })
            })
            .collect())
    }

    /// Lists one project's issues, most recently updated first.
    pub async fn list_issues(
        &self,
        project_id: &str,
        filter: ForgeIssueFilter,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<JiraIssuePage> {
        let Some(jql) = jql(id(project_id)?, filter, query)? else {
            // Search text without a letter or digit matches nothing.
            return Ok(JiraIssuePage {
                issues: Vec::new(),
                next_cursor: None,
            });
        };
        let mut body = json!({"jql": jql, "fields": SUMMARY_FIELDS, "maxResults": PAGE_SIZE});
        if let Some(cursor) = cursor {
            body["nextPageToken"] = json!(cursor);
        }
        let page = self
            .send(
                Method::POST,
                "/rest/api/3/search/jql",
                &[],
                Some(&body),
                About::Other,
            )
            .await?;
        Ok(JiraIssuePage {
            issues: array(&page["issues"])
                .filter_map(|issue| self.map_summary(issue))
                .collect(),
            next_cursor: optional(&page, "nextPageToken").filter(|token| !token.is_empty()),
        })
    }

    async fn fields(&self, issue_id: &str, fields: &str) -> Result<Value> {
        self.get(
            &format!("/rest/api/3/issue/{}", id(issue_id)?),
            &[("fields", fields)],
            About::Issue,
        )
        .await
    }

    /// Reads one issue's summary.
    pub async fn summary(&self, issue_id: &str) -> Result<JiraIssueSummary> {
        let issue = self.fields(issue_id, &SUMMARY_FIELDS.join(",")).await?;
        self.map_summary(&issue).ok_or_else(no_issue)
    }

    /// Reads an issue that is about to change.
    ///
    /// Fails when Jira does not say what kind of project it is in: whether
    /// customers read its comments must be known, not assumed.
    pub async fn writable(&self, issue_id: &str) -> Result<WritableIssue> {
        let issue = self.fields(issue_id, &SUMMARY_FIELDS.join(",")).await?;
        let summary = self.map_summary(&issue).ok_or_else(no_issue)?;
        if project_kind(&issue["fields"]["project"]).is_none() {
            return Err(ForgeError::Parse(format!(
                "Jira did not say whether customers can read {}, so nothing was sent",
                summary.key
            )));
        }
        Ok(WritableIssue(summary))
    }

    /// Reads one issue, a page of its comments and its workflow's moves.
    pub async fn get_issue(
        &self,
        issue_id: &str,
        comments_after: Option<&str>,
    ) -> Result<JiraIssue> {
        let issue_id = id(issue_id)?;
        let start = match comments_after {
            None => 0,
            Some(cursor) => cursor.parse::<usize>().map_err(|_| {
                ForgeError::InvalidRequest("the comment cursor is not one Jira gave".into())
            })?,
        };
        let fields = format!("{},description,created", SUMMARY_FIELDS.join(","));
        let comments_path = format!("/rest/api/3/issue/{issue_id}/comment");
        let links_path = format!("/rest/api/3/issue/{issue_id}/remotelink");
        let (start_at, page_size) = (start.to_string(), PAGE_SIZE.to_string());
        let comment_query = [
            ("startAt", start_at.as_str()),
            ("maxResults", page_size.as_str()),
            ("orderBy", "created"),
        ];
        let (issue, comments, transitions, links) = futures::future::join4(
            self.fields(issue_id, &fields),
            self.get(&comments_path, &comment_query, About::Issue),
            self.transitions(issue_id),
            self.get(&links_path, &[], About::Issue),
        )
        .await;
        let issue = issue?;
        let (comments, transitions) = (comments?, transitions?);
        let summary = self.map_summary(&issue).ok_or_else(no_issue)?;
        let links = links.unwrap_or_else(|error| {
            // A site can turn issue links off, which must not hide the issue.
            tracing::debug!(%error, "could not read a Jira issue's links");
            Value::Null
        });
        let (description, description_editable) = document::read(&issue["fields"]["description"]);
        let read = start + array(&comments["comments"]).count();
        let more = array(&comments["comments"]).next().is_some()
            && comments["total"]
                .as_u64()
                .is_some_and(|total| total > read as u64);
        Ok(JiraIssue {
            description,
            description_editable,
            created_at: date(&issue["fields"]["created"]),
            comments: array(&comments["comments"])
                .filter_map(|comment| map_comment(comment, summary.service_desk))
                .collect(),
            comments_next_cursor: more.then(|| read.to_string()),
            transitions,
            linked_pull_requests: array(&links).filter_map(map_link).collect(),
            summary,
        })
    }

    /// Files an issue and returns what Jira stored.
    ///
    /// The type and the assignee are looked up first, so a name Jira does not
    /// know files nothing.
    pub async fn create_issue(
        &self,
        project_id: &str,
        issue: &NewIssue,
        issue_type: Option<&str>,
    ) -> Result<JiraIssue> {
        let project_id = id(project_id)?;
        let issue = prepared(issue)?;
        check_labels(&issue.labels)?;
        let assignee = match one_assignee(&issue.assignees)? {
            Some(name) => Some(self.person_id(("project", project_id), name).await?),
            None => None,
        };
        let kind = pick_type(&self.issue_types(project_id).await?, issue_type)?;
        let mut fields = json!({
            "project": {"id": project_id},
            "issuetype": {"id": kind},
            "summary": issue.title,
        });
        if !issue.body.trim().is_empty() {
            fields["description"] = document::to_adf(&issue.body);
        }
        if !issue.labels.is_empty() {
            fields["labels"] = json!(issue.labels);
        }
        if let Some(assignee) = assignee {
            fields["assignee"] = json!({"accountId": assignee});
        }
        let stored = self
            .send(
                Method::POST,
                "/rest/api/3/issue",
                &[],
                Some(&json!({"fields": fields})),
                About::Other,
            )
            .await
            .map_err(|error| {
                unclear(
                    error,
                    "the issue may already be filed, so look for it in Jira before filing it again",
                )
            })?;
        let key = text(&stored, "key");
        let stored_id = optional(&stored, "id").ok_or_else(|| {
            ForgeError::Parse(
                "Jira did not name the issue it filed; look for it before filing it again".into(),
            )
        })?;
        self.get_issue(&stored_id, None).await.map_err(|error| {
            ForgeError::Parse(format!(
                "{key} was filed but could not be read back ({error}); do not file it again"
            ))
        })
    }

    /// Changes an issue's fields, then its state.
    ///
    /// Everything that can be refused here is checked before the first write.
    pub async fn update_issue(
        &self,
        issue: &WritableIssue,
        update: &ForgeIssueUpdate,
    ) -> Result<()> {
        let current = issue.summary();
        if update.is_empty() {
            return Err(ForgeError::InvalidRequest("nothing to change".into()));
        }
        if update.close_reason.is_some() || update.duplicate_issue_id.is_some() {
            return Err(no_reason());
        }
        let mut fields = json!({});
        if let Some(title) = &update.title {
            if title.trim().is_empty() {
                return Err(ForgeError::InvalidRequest("the issue needs a title".into()));
            }
            fields["summary"] = json!(title.trim());
        }
        if let Some(labels) = &update.labels {
            check_labels(labels)?;
            fields["labels"] = json!(labels);
        }
        if let Some(body) = &update.body {
            let stored = self.fields(&current.id, "description").await?;
            if !document::read(&stored["fields"]["description"]).1 {
                return Err(ForgeError::Unsupported(format!(
                    "{}'s description has parts rein would lose, such as an image, a table or a mention; edit it in Jira",
                    current.key
                )));
            }
            fields["description"] = if body.trim().is_empty() {
                Value::Null
            } else {
                document::to_adf(body)
            };
        }
        if let Some(names) = &update.assignees {
            fields["assignee"] = match one_assignee(names)? {
                Some(name) => {
                    let person = self.person_id(("issueKey", &current.key), name).await?;
                    json!({"accountId": person})
                }
                None => Value::Null,
            };
        }
        let step = match update.state {
            Some(state) => self.step(issue, &JiraMove::State(state)).await?,
            None => None,
        };
        let edits = fields.as_object().is_some_and(|fields| !fields.is_empty());
        if edits {
            self.send(
                Method::PUT,
                &format!("/rest/api/3/issue/{}", current.id),
                &[],
                Some(&json!({"fields": fields})),
                About::Issue,
            )
            .await?;
        }
        if let Some(step) = step {
            self.take(current, &step).await.map_err(|error| {
                if edits {
                    ForgeError::Conflict(format!(
                        "the other changes were saved, but the status did not change: {error}"
                    ))
                } else {
                    error
                }
            })?;
        }
        Ok(())
    }

    /// The moves an issue's workflow allows this account now.
    async fn transitions(&self, issue_id: &str) -> Result<Vec<JiraTransition>> {
        let answer = self
            .get(
                &format!("/rest/api/3/issue/{}/transitions", id(issue_id)?),
                &[],
                About::Issue,
            )
            .await?;
        Ok(array(&answer["transitions"])
            .filter_map(|transition| {
                Some(JiraTransition {
                    id: optional(transition, "id")?,
                    name: text(transition, "name"),
                    status_name: text(&transition["to"], "name"),
                    status_category: category(&transition["to"]),
                })
            })
            .collect())
    }

    /// Moves an issue. `false` says it already was there.
    pub async fn move_issue(&self, issue: &WritableIssue, to: &JiraMove) -> Result<bool> {
        match self.step(issue, to).await? {
            Some(step) => self.take(issue.summary(), &step).await.map(|()| true),
            None => Ok(false),
        }
    }

    /// The transition a move takes, or `None` when there is nothing to do.
    async fn step(&self, issue: &WritableIssue, to: &JiraMove) -> Result<Option<JiraTransition>> {
        let current = issue.summary();
        match to {
            JiraMove::State(state)
                if is_closed(current.status_category) == (*state == ForgeIssueState::Closed) =>
            {
                return Ok(None);
            }
            JiraMove::Status(name) if name.trim().eq_ignore_ascii_case(&current.status_name) => {
                return Ok(None);
            }
            _ => {}
        }
        pick_step(&current.key, self.transitions(&current.id).await?, to).map(Some)
    }

    async fn take(&self, issue: &JiraIssueSummary, step: &JiraTransition) -> Result<()> {
        self.send(
            Method::POST,
            &format!("/rest/api/3/issue/{}/transitions", issue.id),
            &[],
            Some(&json!({"transition": {"id": step.id}})),
            About::Issue,
        )
        .await
        .map(|_| ())
    }

    /// Posts a comment for exactly the audience asked for, or fails.
    ///
    /// See the module's note: a refusal is final, and nothing is ever retried
    /// through the endpoint that would make it public.
    pub async fn comment(
        &self,
        issue: &WritableIssue,
        body: &str,
        visibility: Option<JiraCommentVisibility>,
    ) -> Result<JiraIssueComment> {
        let issue = issue.summary();
        if body.trim().is_empty() {
            return Err(ForgeError::InvalidRequest("the comment is empty".into()));
        }
        match (issue.service_desk, visibility) {
            (true, None) => Err(ForgeError::InvalidRequest(format!(
                "{} is in Jira Service Management: say whether the comment is internal or public. Nothing was posted",
                issue.key
            ))),
            (false, Some(_)) => Err(ForgeError::InvalidRequest(format!(
                "{} is not in Jira Service Management, so its comments are neither internal nor public: everyone who can see it reads them. Nothing was posted",
                issue.key
            ))),
            (true, Some(visibility)) => self.reply(issue, body, visibility).await,
            (false, None) => {
                let stored = self
                    .send(
                        Method::POST,
                        &format!("/rest/api/3/issue/{}/comment", issue.id),
                        &[],
                        Some(&json!({"body": document::to_adf(body)})),
                        About::Issue,
                    )
                    .await
                    .map_err(maybe_posted)?;
                map_comment(&stored, false).ok_or_else(|| {
                    maybe_posted(ForgeError::Parse("Jira did not return the comment".into()))
                })
            }
        }
    }

    async fn reply(
        &self,
        issue: &JiraIssueSummary,
        body: &str,
        visibility: JiraCommentVisibility,
    ) -> Result<JiraIssueComment> {
        let public = visibility == JiraCommentVisibility::Public;
        let stored = self
            .send(
                Method::POST,
                &format!("/rest/servicedeskapi/request/{}/comment", issue.id),
                &[],
                Some(&json!({"body": document::to_wiki(body), "public": public})),
                About::Request,
            )
            .await
            .map_err(|error| match error {
                ForgeError::NotFound(message) => ForgeError::Unsupported(format!(
                    "Jira has no customer request for {}, or this account is not an agent of its service desk, so the comment was not posted ({message})",
                    issue.key
                )),
                ForgeError::JiraForbidden { message } => ForgeError::JiraForbidden {
                    message: format!("{message}. The comment was not posted"),
                },
                other => maybe_posted(other),
            })?;
        match stored["public"].as_bool() {
            Some(stored) if stored == public => {}
            Some(true) => {
                return Err(ForgeError::Conflict(format!(
                    "Jira made the comment on {} PUBLIC although an internal one was asked for. Open the issue in Jira now; do not post it again",
                    issue.key
                )));
            }
            Some(false) => {
                return Err(ForgeError::Conflict(format!(
                    "Jira kept the comment on {} internal although a public one was asked for, so the customer cannot see it. Change it in Jira; do not post it again",
                    issue.key
                )));
            }
            None => {
                return Err(ForgeError::Parse(format!(
                    "Jira posted the comment on {} but did not say who can read it. Check it in Jira; do not post it again",
                    issue.key
                )));
            }
        }
        Ok(JiraIssueComment {
            id: text(&stored, "id"),
            author: text(&stored["author"], "displayName"),
            // What was sent; Jira answers with its wiki markup.
            body: body.to_owned(),
            visibility: Some(visibility),
            created_at: date(&stored["created"]["iso8601"]).unwrap_or_else(Utc::now),
            updated_at: None,
        })
    }

    /// The person a display name or an email means, among those the issue can
    /// be assigned to.
    async fn person_id(&self, scope: (&str, &str), name: &str) -> Result<String> {
        let found = self
            .get(
                "/rest/api/3/user/assignable/search",
                &[scope, ("query", name), ("maxResults", "50")],
                About::Other,
            )
            .await?;
        let matching: Vec<String> = array(&found)
            .filter(|person| {
                ["displayName", "emailAddress"]
                    .iter()
                    .any(|key| text(person, key).to_lowercase() == name.to_lowercase())
                    || text(person, "accountId") == name
            })
            .filter_map(|person| optional(person, "accountId"))
            .collect();
        match matching.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(ForgeError::InvalidRequest(format!(
                "nobody called {name} can be assigned in this Jira project; use the full display name, since many people hide their email address"
            ))),
            _ => Err(ForgeError::InvalidRequest(format!(
                "several people in this Jira project are called {name}; use an email address"
            ))),
        }
    }

    fn map_summary(&self, issue: &Value) -> Option<JiraIssueSummary> {
        let fields = &issue["fields"];
        let key = optional(issue, "key")?;
        let author = match text(&fields["reporter"], "displayName") {
            name if name.is_empty() => text(&fields["creator"], "displayName"),
            name => name,
        };
        Some(JiraIssueSummary {
            id: optional(issue, "id")?,
            title: text(fields, "summary"),
            status_name: text(&fields["status"], "name"),
            status_category: category(&fields["status"]),
            issue_type: text(&fields["issuetype"], "name"),
            site: self.site.clone(),
            jira_project_id: text(&fields["project"], "id"),
            project_key: text(&fields["project"], "key"),
            // Unknown reads as the careful answer, so the app asks who may
            // read a comment. Posting one needs the real answer.
            service_desk: project_kind(&fields["project"]).unwrap_or(true),
            author,
            assignees: optional(&fields["assignee"], "displayName")
                .into_iter()
                .collect(),
            labels: array(&fields["labels"])
                .filter_map(|label| label.as_str().map(ToOwned::to_owned))
                .collect(),
            updated_at: date(&fields["updated"]),
            url: format!("{}/browse/{key}", self.site),
            key,
        })
    }
}

// ---------------------------------------------------------------------------
// Choosing
// ---------------------------------------------------------------------------

/// The one transition a move means. Several are never guessed between: they
/// can tell a customer different things.
fn pick_step(key: &str, transitions: Vec<JiraTransition>, to: &JiraMove) -> Result<JiraTransition> {
    let all: Vec<String> = transitions
        .iter()
        .map(|step| step.status_name.clone())
        .collect();
    let mut found: Vec<JiraTransition> = transitions
        .into_iter()
        .filter(|step| match to {
            JiraMove::State(state) => {
                is_closed(step.status_category) == (*state == ForgeIssueState::Closed)
            }
            JiraMove::Status(name) => [&step.status_name, &step.name]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name.trim())),
            JiraMove::Transition(id) => step.id == *id,
        })
        .collect();
    if matches!(to, JiraMove::State(ForgeIssueState::Open))
        && found
            .iter()
            .any(|step| step.status_category == JiraStatusCategory::ToDo)
    {
        // Reopened work has not started again yet.
        found.retain(|step| step.status_category == JiraStatusCategory::ToDo);
    }
    // Two ways into one status end in the same place.
    let mut statuses: Vec<String> = Vec::new();
    found.retain(|step| {
        let new = !statuses.contains(&step.status_name);
        if new {
            statuses.push(step.status_name.clone());
        }
        new
    });
    let names = |names: &[String]| {
        if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        }
    };
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(ForgeError::Conflict(format!(
            "{key}'s workflow has no such move for this account now; statuses it can move to: {}",
            names(&all)
        ))),
        _ => Err(ForgeError::InvalidRequest(format!(
            "{key} can move to several statuses; name one of: {}",
            names(&statuses)
        ))),
    }
}

fn pick_type(types: &[JiraIssueType], wanted: Option<&str>) -> Result<String> {
    let named = |name: &str| {
        types
            .iter()
            .find(|kind| kind.id == name || kind.name.eq_ignore_ascii_case(name))
    };
    let known = || {
        types
            .iter()
            .map(|kind| kind.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let kind = match wanted.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => named(name).ok_or_else(|| {
            ForgeError::InvalidRequest(format!(
                "this Jira project has no issue type called {name}; it has: {}",
                known()
            ))
        }),
        None => named("Task").or(types.first()).ok_or_else(|| {
            ForgeError::Unsupported("this account cannot file issues in this Jira project".into())
        }),
    }?;
    Ok(kind.id.clone())
}

/// The search for one project's issues. `None` when the search text has no
/// word in it. The text is reduced to words, so it is never read as JQL nor as
/// the operators of Jira's text search.
fn jql(project_id: &str, filter: ForgeIssueFilter, query: Option<&str>) -> Result<Option<String>> {
    let mut clauses = vec![format!("project = \"{project_id}\"")];
    match filter {
        ForgeIssueFilter::Open => clauses.push("statusCategory != Done".into()),
        ForgeIssueFilter::Closed => clauses.push("statusCategory = Done".into()),
        ForgeIssueFilter::All => {}
        ForgeIssueFilter::Assigned => {
            clauses.push("statusCategory != Done AND assignee = currentUser()".into());
        }
        ForgeIssueFilter::Created => {
            clauses.push("statusCategory != Done AND creator = currentUser()".into());
        }
        ForgeIssueFilter::Mentioning => {
            return Err(ForgeError::Unsupported(
                "Jira has no issue filter for mentions; search instead".into(),
            ));
        }
    }
    if let Some(query) = query.map(str::trim).filter(|query| !query.is_empty()) {
        let words = query
            .to_lowercase()
            .split(|letter: char| !letter.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if words.is_empty() {
            return Ok(None);
        }
        clauses.push(format!("text ~ \"{words}\""));
    }
    Ok(Some(format!(
        "{} ORDER BY updated DESC",
        clauses.join(" AND ")
    )))
}

fn check_labels(labels: &[String]) -> Result<()> {
    match labels
        .iter()
        .find(|label| label.trim().is_empty() || label.contains(char::is_whitespace))
    {
        Some(label) => Err(ForgeError::InvalidRequest(format!(
            "a Jira label cannot contain spaces: `{label}`"
        ))),
        None => Ok(()),
    }
}

fn one_assignee(names: &[String]) -> Result<Option<&str>> {
    match names {
        [] => Ok(None),
        [name] => Ok(Some(name.trim())),
        _ => Err(ForgeError::Unsupported(
            "a Jira issue has one assignee".into(),
        )),
    }
}

/// The refusal for a close reason.
pub fn no_reason() -> ForgeError {
    ForgeError::Unsupported(
        "Jira records no close reason here; move the issue to the status that says it".into(),
    )
}

fn no_issue() -> ForgeError {
    ForgeError::Parse("Jira returned an issue without an id or a key".into())
}

/// An id or key that is safe inside a request path.
fn id(value: &str) -> Result<&str> {
    let value = value.trim();
    let safe = !value.is_empty()
        && value.len() <= 255
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    safe.then_some(value)
        .ok_or_else(|| ForgeError::InvalidRequest("that is not a Jira id or key".into()))
}

/// Adds `check` to a failure that can follow a write Jira did store.
fn unclear(error: ForgeError, check: &str) -> ForgeError {
    match error {
        ForgeError::Network(message) => ForgeError::Network(format!("{message}; {check}")),
        ForgeError::Parse(message) => ForgeError::Parse(format!("{message}; {check}")),
        ForgeError::TooLarge(message) => ForgeError::TooLarge(format!("{message}; {check}")),
        ForgeError::Http { status, message } => ForgeError::Http {
            status,
            message: format!("{message}; {check}"),
        },
        other => other,
    }
}

fn maybe_posted(error: ForgeError) -> ForgeError {
    unclear(
        error,
        "the comment may already be posted, so look for it in Jira before posting it again",
    )
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn text(value: &Value, key: &str) -> String {
    optional(value, key).unwrap_or_default()
}

/// A string, or a number as one: the two APIs disagree about ids.
fn optional(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Jira writes an offset without its colon, which RFC 3339 does not allow.
fn date(value: &Value) -> Option<DateTime<Utc>> {
    let text = value.as_str()?;
    DateTime::parse_from_rfc3339(text)
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn category(status: &Value) -> JiraStatusCategory {
    match status["statusCategory"]["key"].as_str() {
        Some("done") => JiraStatusCategory::Done,
        Some("indeterminate") => JiraStatusCategory::InProgress,
        _ => JiraStatusCategory::ToDo,
    }
}

/// Whether a project is in Jira Service Management, when Jira says.
fn project_kind(project: &Value) -> Option<bool> {
    project["projectTypeKey"]
        .as_str()
        .map(|kind| kind == "service_desk")
}

fn map_project(project: &Value) -> Option<JiraProject> {
    Some(JiraProject {
        id: optional(project, "id")?,
        key: text(project, "key"),
        name: text(project, "name"),
        service_desk: project_kind(project).unwrap_or(true),
    })
}

fn map_comment(comment: &Value, service_desk: bool) -> Option<JiraIssueComment> {
    let created_at = date(&comment["created"])?;
    Some(JiraIssueComment {
        id: optional(comment, "id")?,
        author: text(&comment["author"], "displayName"),
        body: document::read(&comment["body"]).0,
        // Outside a service desk Jira answers `true` for every comment.
        visibility: comment["jsdPublic"]
            .as_bool()
            .filter(|_| service_desk)
            .map(|public| {
                if public {
                    JiraCommentVisibility::Public
                } else {
                    JiraCommentVisibility::Internal
                }
            }),
        created_at,
        updated_at: date(&comment["updated"]).filter(|at| *at != created_at),
    })
}

fn map_link(link: &Value) -> Option<JiraLinkedPr> {
    let object = &link["object"];
    let url = optional(object, "url")?;
    let pull = ["/pull/", "/merge_requests/", "/pull-requests/", "/pulls/"]
        .iter()
        .any(|part| url.contains(part))
        || url.contains("/pullrequest/");
    (pull && (url.starts_with("https://") || url.starts_with("http://"))).then(|| JiraLinkedPr {
        title: text(object, "title"),
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &str, status: &str, category: JiraStatusCategory) -> JiraTransition {
        JiraTransition {
            id: id.into(),
            name: format!("Go to {status}"),
            status_name: status.into(),
            status_category: category,
        }
    }

    #[test]
    fn only_a_jira_cloud_site_receives_the_token() {
        for (input, site) in [
            ("acme", "https://acme.atlassian.net"),
            (" Acme.atlassian.net ", "https://acme.atlassian.net"),
            (
                "https://acme.atlassian.net/jira/software/projects/OPS/boards/1?x=1",
                "https://acme.atlassian.net",
            ),
        ] {
            assert_eq!(normalize_site(input).unwrap(), site, "{input}");
        }
        for input in [
            "",
            "http://acme.atlassian.net",
            "https://jira.example.test",
            "https://acme.atlassian.net.example.test",
            "https://a:b@acme.atlassian.net",
            "https://acme.atlassian.net:8443",
            "https://.atlassian.net",
            "a.b.atlassian.net",
            "ATATT3x/secret token",
        ] {
            let error = normalize_site(input).unwrap_err().to_string();
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn search_text_is_only_ever_words() {
        let open = |query| jql("10000", ForgeIssueFilter::Open, query).unwrap();
        assert_eq!(
            open(None).unwrap(),
            "project = \"10000\" AND statusCategory != Done ORDER BY updated DESC"
        );
        assert_eq!(
            open(Some("Crash\" OR project = SECRET (x*)")).unwrap(),
            "project = \"10000\" AND statusCategory != Done AND text ~ \"crash or project secret x\" ORDER BY updated DESC"
        );
        assert_eq!(open(Some("\"!*")), None);
        assert!(jql("10000", ForgeIssueFilter::Mentioning, None).is_err());
    }

    #[test]
    fn a_move_is_taken_only_when_one_status_fits() {
        use JiraStatusCategory::{Done, InProgress, ToDo};
        let steps = || {
            vec![
                step("1", "To Do", ToDo),
                step("2", "In Progress", InProgress),
                step("3", "Done", Done),
                step("4", "Done", Done),
            ]
        };
        let pick = |steps, to| pick_step("OPS-1", steps, &to).map(|step| step.id);
        let state = JiraMove::State;
        assert_eq!(pick(steps(), state(ForgeIssueState::Closed)).unwrap(), "3");
        assert_eq!(pick(steps(), state(ForgeIssueState::Open)).unwrap(), "1");
        assert_eq!(
            pick(steps(), JiraMove::Status("in progress".into())).unwrap(),
            "2"
        );
        let mut several = steps();
        several.push(step("5", "Declined", Done));
        let error = pick(several.clone(), state(ForgeIssueState::Closed))
            .unwrap_err()
            .to_string();
        assert!(error.contains("Done, Declined"), "{error}");
        assert_eq!(
            pick(several, JiraMove::Status("Go to Declined".into())).unwrap(),
            "5"
        );
        let error = pick(steps(), JiraMove::Transition("9".into())).unwrap_err();
        assert!(matches!(error, ForgeError::Conflict(_)), "{error}");
    }

    #[test]
    fn a_new_issue_is_a_task_unless_a_type_is_named() {
        let kind = |id: &str, name: &str| JiraIssueType {
            id: id.into(),
            name: name.into(),
        };
        let types = [kind("1", "Bug"), kind("2", "Task")];
        assert_eq!(pick_type(&types, None).unwrap(), "2");
        assert_eq!(pick_type(&types, Some("bug")).unwrap(), "1");
        assert_eq!(pick_type(&types[..1], Some(" ")).unwrap(), "1");
        assert!(pick_type(&types, Some("Epic")).is_err());
        assert!(pick_type(&[], None).is_err());
    }

    #[test]
    fn an_unknown_project_kind_is_never_an_ordinary_project() {
        assert_eq!(project_kind(&json!({"id": "1"})), None);
        let project = map_project(&json!({"id": "1", "key": "OPS"})).unwrap();
        assert!(project.service_desk);
    }

    #[test]
    fn jira_dates_without_a_colon_are_read() {
        let at = date(&json!("2026-01-02T03:04:05.678+0200")).unwrap();
        assert_eq!(at.to_rfc3339(), "2026-01-02T01:04:05.678+00:00");
        assert!(date(&json!("2026-01-02T03:04:05+0000")).is_some());
        assert!(date(&json!("yesterday")).is_none());
    }

    #[test]
    fn a_path_takes_only_an_id() {
        assert!(id("OPS-12").is_ok());
        for bad in ["", "../myself", "1/2", "1?x=1", "a b"] {
            assert!(id(bad).is_err(), "{bad}");
        }
    }
}
