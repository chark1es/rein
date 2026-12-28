//! GitHub's pull request discussion: edits, reactions, reviewers, labels,
//! reviews and review threads.
//!
//! GraphQL answers what the account may do to each comment (`viewerCan…`) and
//! its reactions in one read. Edits, reviews and thread resolution go through
//! the same guarded writes an agent's do (`pull_requests.rs`); what is added
//! here is the check that nobody changed the text meanwhile.

use rein_protocol::{
    ForgeDraftReviewVerdict, ForgeLabel, ForgePrChoiceKind, ForgePrChoices, ForgePrReviewTools,
    ForgePrSubject, ForgePrSubjectTools, ForgePrWrite, ForgePrWritten, ForgeReaction,
    ForgeReactionCount, ForgeRepoRef, ForgeReviewer, ForgeReviewerKind, ForgeTextEdit,
};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::GitHubClient;
use crate::common::{optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::http::encode_path_segment;
use crate::pr_review::{
    as_new_review, check, check_text, checked_edit, comment_number, no_comment,
};
use crate::pulls::full_sha;

/// Pages of comments and of threads read for their tools (100 rows each), as
/// many as the conversation itself shows.
const TOOL_PAGES: usize = 5;

/// Pages of labels or teams read for a picker (100 rows each).
const CHOICE_PAGES: usize = 5;

const TOOLS: &str = r#"
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    isArchived
    viewerPermission
    pullRequest(number: $number) {
      state
      headRefOid
      viewerCanUpdate
      viewerCanReact
      viewerDidAuthor
      reactionGroups { content viewerHasReacted reactors { totalCount } }
      reviewRequests(first: 100) {
        nodes {
          requestedReviewer {
            __typename
            ... on User { login name }
            ... on Bot { login }
            ... on Mannequin { login }
            ... on Team { slug name }
          }
        }
      }
    }
  }
}"#;

/// The part of [`TOOLS`] GitHub answers only for a token with `read:org`.
const TEAM_FIELDS: &str = "            ... on Team { slug name }\n";

const COMMENTS: &str = r#"
query($owner: String!, $repo: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      comments(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          databaseId
          viewerCanUpdate
          viewerCanReact
          reactionGroups { content viewerHasReacted reactors { totalCount } }
        }
      }
    }
  }
}"#;

const THREADS: &str = r#"
query($owner: String!, $repo: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          isResolved
          viewerCanResolve
          viewerCanUnresolve
          comments(first: 100) {
            nodes {
              databaseId
              viewerCanUpdate
              viewerCanReact
              reactionGroups { content viewerHasReacted reactors { totalCount } }
            }
          }
        }
      }
    }
  }
}"#;

const REVIEWERS: &str = r#"
query($owner: String!, $repo: String!, $number: Int!, $query: String) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) { author { login } }
    assignableUsers(first: 100, query: $query) {
      pageInfo { hasNextPage }
      nodes { login name }
    }
  }
}"#;

impl GitHubClient {
    pub(super) async fn read_review_tools(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrReviewTools> {
        validate_repo(repo)?;
        let variables = json!({"owner": repo.owner, "repo": repo.repo, "number": number});
        let (data, comments, threads) = tokio::try_join!(
            self.tools_data(variables),
            self.tool_pages(COMMENTS, repo, number, "comments"),
            self.tool_pages(THREADS, repo, number, "reviewThreads"),
        )?;
        map_tools(repo, number, &data["repository"], &comments, &threads)
    }

    /// Reads [`TOOLS`]. GitHub refuses the whole query when the token may not
    /// read a team's name (`read:org`, which rein's own sign-in does not ask
    /// for), so it is asked again without the teams: a requested team is then
    /// missing from the list, and everything else works.
    async fn tools_data(&self, variables: Value) -> Result<Value> {
        match self.action_data(TOOLS, variables.clone()).await {
            Err(ForgeError::Forbidden { .. }) => {
                self.action_data(&TOOLS.replace(TEAM_FIELDS, ""), variables)
                    .await
            }
            answer => answer,
        }
    }

    /// Every node of one paged connection of the pull request.
    async fn tool_pages(
        &self,
        query: &str,
        repo: &ForgeRepoRef,
        number: u32,
        connection: &str,
    ) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..TOOL_PAGES {
            let mut data = self
                .action_data(
                    query,
                    json!({
                        "owner": repo.owner,
                        "repo": repo.repo,
                        "number": number,
                        "cursor": cursor,
                    }),
                )
                .await?;
            let page = data["repository"]["pullRequest"][connection].take();
            let rows = page["nodes"].as_array().ok_or_else(|| {
                ForgeError::Parse("GitHub returned an incomplete discussion".into())
            })?;
            nodes.extend(rows.iter().cloned());
            if page["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
                break;
            }
            cursor = page["pageInfo"]["endCursor"].clone();
        }
        Ok(nodes)
    }

    pub(super) async fn read_choices(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        kind: ForgePrChoiceKind,
        query: &str,
    ) -> Result<ForgePrChoices> {
        validate_repo(repo)?;
        match kind {
            ForgePrChoiceKind::Labels => {
                // GitHub has no label search inside a repository, so the
                // page filters the list itself.
                let url = format!("{}/labels?per_page=100", self.repo_url(repo));
                let labels = self.get_all(&url, CHOICE_PAGES).await?;
                Ok(ForgePrChoices {
                    truncated: labels.len() >= CHOICE_PAGES * 100,
                    labels: labels
                        .iter()
                        .map(|label| ForgeLabel {
                            name: text(label, "name"),
                            color: optional_text(label, "color"),
                        })
                        .collect(),
                    ..ForgePrChoices::default()
                })
            }
            ForgePrChoiceKind::Reviewers => {
                let data = self
                    .action_data(
                        REVIEWERS,
                        json!({
                            "owner": repo.owner,
                            "repo": repo.repo,
                            "number": number,
                            "query": (!query.is_empty()).then_some(query),
                        }),
                    )
                    .await?;
                let repository = &data["repository"];
                let author = text(&repository["pullRequest"]["author"], "login");
                let users = &repository["assignableUsers"];
                let mut reviewers: Vec<ForgeReviewer> = users["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|user| ForgeReviewer {
                        kind: ForgeReviewerKind::User,
                        id: text(user, "login"),
                        name: optional_text(user, "name").filter(|name| !name.is_empty()),
                    })
                    .filter(|user| !user.id.is_empty() && !user.id.eq_ignore_ascii_case(&author))
                    .collect();
                let (teams, teams_hidden) = self.teams(repo, query).await?;
                reviewers.extend(teams);
                Ok(ForgePrChoices {
                    reviewers,
                    truncated: users["pageInfo"]["hasNextPage"].as_bool() == Some(true),
                    teams_hidden,
                    ..ForgePrChoices::default()
                })
            }
        }
    }

    /// The repository's teams that match `query`, and whether the token was
    /// refused the list. A repository of a person has none.
    async fn teams(&self, repo: &ForgeRepoRef, query: &str) -> Result<(Vec<ForgeReviewer>, bool)> {
        let url = format!("{}/teams?per_page=100", self.repo_url(repo));
        let rows = match self.get_all(&url, CHOICE_PAGES).await {
            Ok(rows) => rows,
            Err(ForgeError::Forbidden { .. } | ForgeError::NotFound(_)) => {
                return Ok((Vec::new(), true));
            }
            Err(error) => return Err(error),
        };
        let wanted = query.to_lowercase();
        let teams = rows
            .iter()
            .map(|team| ForgeReviewer {
                kind: ForgeReviewerKind::Team,
                id: text(team, "slug"),
                name: optional_text(team, "name").filter(|name| !name.is_empty()),
            })
            .filter(|team| {
                !team.id.is_empty()
                    && (team.id.to_lowercase().contains(&wanted)
                        || team
                            .name
                            .as_ref()
                            .is_some_and(|name| name.to_lowercase().contains(&wanted)))
            })
            .collect();
        Ok((teams, false))
    }

    pub(super) async fn write_review(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        write: &ForgePrWrite,
    ) -> Result<ForgePrWritten> {
        validate_repo(repo)?;
        check(write)?;
        match write {
            ForgePrWrite::Edit { title, body } => {
                let pull = self
                    .http
                    .get_json_fresh(&format!("{}/pulls/{number}", self.repo_url(repo)))
                    .await?;
                let edit = checked_edit(
                    title.as_ref(),
                    body.as_ref(),
                    &text(&pull, "title"),
                    &text(&pull, "body"),
                )?;
                if let Some(edit) = &edit {
                    self.edit_pull(repo, number, edit).await?;
                }
                Ok(ForgePrWritten::done(edit.is_some()))
            }
            ForgePrWrite::EditComment { subject, text } => {
                self.edit_comment(repo, number, subject, text).await
            }
            ForgePrWrite::React {
                subject,
                reaction,
                on,
            } => self.react(repo, number, subject, *reaction, *on).await,
            ForgePrWrite::SetReviewers { add, remove } => {
                self.set_reviewers(repo, number, add, remove).await
            }
            ForgePrWrite::SetLabels { add, remove } => {
                self.set_labels(repo, number, add, remove).await
            }
            ForgePrWrite::SubmitReview {
                verdict,
                body,
                comments,
                expected_head,
            } => {
                let review = as_new_review(*verdict, body, comments, expected_head);
                let submitted = self.post_review(repo, number, &review).await?;
                Ok(ForgePrWritten {
                    web_url: submitted.web_url,
                    ..ForgePrWritten::done(true)
                })
            }
            ForgePrWrite::ResolveThread {
                thread_id,
                resolved,
            } => Ok(ForgePrWritten::done(
                self.resolve_thread(repo, number, thread_id, *resolved)
                    .await?,
            )),
        }
    }

    /// The comment as it is now, with its address. A number of another pull
    /// request's comment finds nothing.
    async fn fresh_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
    ) -> Result<(String, Value)> {
        let base = self.repo_url(repo);
        let missing = || no_comment(&repo.full_name(), number);
        let id = comment_number(subject)?.ok_or_else(missing)?;
        let (url, owner, suffix) = match subject {
            ForgePrSubject::ReviewComment { .. } => (
                format!("{base}/pulls/comments/{id}"),
                "pull_request_url",
                format!("/pulls/{number}"),
            ),
            _ => (
                format!("{base}/issues/comments/{id}"),
                "issue_url",
                format!("/issues/{number}"),
            ),
        };
        let comment = match self.http.get_json_fresh(&url).await {
            Err(ForgeError::NotFound(_)) => return Err(missing()),
            read => read?,
        };
        if text(&comment, owner).ends_with(&suffix) {
            Ok((url, comment))
        } else {
            Err(missing())
        }
    }

    async fn edit_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
        edit: &ForgeTextEdit,
    ) -> Result<ForgePrWritten> {
        let (url, comment) = self.fresh_comment(repo, number, subject).await?;
        check_text("the comment", edit, &text(&comment, "body"))?;
        if edit.after == edit.before {
            return Ok(ForgePrWritten::done(false));
        }
        self.http
            .patch_json(&url, &json!({"body": edit.after}))
            .await?;
        Ok(ForgePrWritten::done(true))
    }

    async fn react(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
        reaction: ForgeReaction,
        on: bool,
    ) -> Result<ForgePrWritten> {
        let value = if *subject == ForgePrSubject::PullRequest {
            self.http
                .get_json_fresh(&format!("{}/pulls/{number}", self.repo_url(repo)))
                .await?
        } else {
            self.fresh_comment(repo, number, subject).await?.1
        };
        let id = optional_text(&value, "node_id")
            .ok_or_else(|| ForgeError::Parse("GitHub named no node to react to".into()))?;
        let (field, input) = if on {
            ("addReaction", "AddReactionInput")
        } else {
            ("removeReaction", "RemoveReactionInput")
        };
        self.mutate(
            field,
            input,
            "subject { id }",
            json!({"subjectId": id, "content": reaction_name(reaction)}),
        )
        .await?;
        Ok(ForgePrWritten::done(true))
    }

    async fn set_reviewers(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        add: &[ForgeReviewer],
        remove: &[ForgeReviewer],
    ) -> Result<ForgePrWritten> {
        let url = format!("{}/pulls/{number}/requested_reviewers", self.repo_url(repo));
        let mut done = ForgePrWritten::done(false);
        for (verb, reviewers) in [(Method::POST, add), (Method::DELETE, remove)] {
            if reviewers.is_empty() {
                continue;
            }
            let ids = |kind| -> Vec<&str> {
                reviewers
                    .iter()
                    .filter(|reviewer| reviewer.kind == kind)
                    .map(|reviewer| reviewer.id.as_str())
                    .collect()
            };
            let body = json!({
                "reviewers": ids(ForgeReviewerKind::User),
                "team_reviewers": ids(ForgeReviewerKind::Team),
            });
            let response = self.http.request(verb, &url, Some(&body), false).await?;
            if !response.status.is_success() {
                let error = self.http.validation_error(&response);
                if !done.changed {
                    return Err(error);
                }
                done.problem = Some(format!(
                    "the new requests were sent, but the others were not removed: {error}"
                ));
                return Ok(done);
            }
            done.changed = true;
        }
        Ok(done)
    }

    async fn set_labels(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        add: &[String],
        remove: &[String],
    ) -> Result<ForgePrWritten> {
        let base = self.repo_url(repo);
        // Adding a name the repository does not have would create it.
        for name in add {
            match self
                .http
                .get_json(&format!("{base}/labels/{}", encode_path_segment(name)))
                .await
            {
                Err(ForgeError::NotFound(_)) => {
                    return Err(ForgeError::InvalidRequest(format!(
                        "the repository has no label called {name}; create it on the forge first"
                    )));
                }
                read => read.map(drop)?,
            }
        }
        let labels = format!("{base}/issues/{number}/labels");
        let mut done = ForgePrWritten::done(false);
        if !add.is_empty() {
            self.http
                .post_json(&labels, &json!({"labels": add}))
                .await?;
            done.changed = true;
        }
        for name in remove {
            let url = format!("{labels}/{}", encode_path_segment(name));
            let response = self.http.request(Method::DELETE, &url, None, false).await;
            let answer = response.and_then(|response| {
                // Someone else removed it first.
                if response.status == StatusCode::NOT_FOUND {
                    Ok(false)
                } else {
                    self.http.json(response).map(|_| true)
                }
            });
            match answer {
                Ok(changed) => done.changed |= changed,
                Err(error) if !done.changed => return Err(error),
                Err(error) => {
                    done.problem = Some(format!("the label {name} was not removed: {error}"));
                    break;
                }
            }
        }
        Ok(done)
    }
}

fn reaction_name(reaction: ForgeReaction) -> &'static str {
    match reaction {
        ForgeReaction::ThumbsUp => "THUMBS_UP",
        ForgeReaction::ThumbsDown => "THUMBS_DOWN",
        ForgeReaction::Laugh => "LAUGH",
        ForgeReaction::Hooray => "HOORAY",
        ForgeReaction::Confused => "CONFUSED",
        ForgeReaction::Heart => "HEART",
        ForgeReaction::Rocket => "ROCKET",
        ForgeReaction::Eyes => "EYES",
    }
}

fn map_reactions(value: &Value) -> Vec<ForgeReactionCount> {
    let groups = value["reactionGroups"].as_array();
    ForgeReaction::ALL
        .into_iter()
        .filter_map(|reaction| {
            let group = groups?
                .iter()
                .find(|group| group["content"] == reaction_name(reaction))?;
            let count = group["reactors"]["totalCount"].as_u64()?;
            (count > 0).then(|| ForgeReactionCount {
                reaction,
                count: u32::try_from(count).unwrap_or(u32::MAX),
                mine: group["viewerHasReacted"].as_bool() == Some(true),
            })
        })
        .collect()
}

fn map_subject(subject: ForgePrSubject, value: &Value) -> ForgePrSubjectTools {
    ForgePrSubjectTools {
        subject,
        can_edit: value["viewerCanUpdate"].as_bool() == Some(true),
        can_react: value["viewerCanReact"].as_bool() == Some(true),
        reactions: map_reactions(value),
    }
}

fn map_requested(value: &Value) -> Option<ForgeReviewer> {
    let reviewer = &value["requestedReviewer"];
    let (kind, id) = match reviewer["__typename"].as_str()? {
        "Team" => (ForgeReviewerKind::Team, reviewer["slug"].as_str()?),
        _ => (ForgeReviewerKind::User, reviewer["login"].as_str()?),
    };
    Some(ForgeReviewer {
        kind,
        id: id.to_owned(),
        name: optional_text(reviewer, "name").filter(|name| !name.is_empty()),
    })
}

fn map_tools(
    repo: &ForgeRepoRef,
    number: u32,
    repository: &Value,
    comments: &[Value],
    threads: &[Value],
) -> Result<ForgePrReviewTools> {
    let pull = &repository["pullRequest"];
    let head_sha = full_sha(pull["headRefOid"].as_str().unwrap_or_default())
        .map_err(|_| ForgeError::Parse("GitHub named no head commit".into()))?;
    let archived = repository["isArchived"].as_bool() == Some(true);
    // Labels and review requests need the triage role.
    let triage = !archived
        && matches!(
            repository["viewerPermission"].as_str(),
            Some("TRIAGE" | "WRITE" | "MAINTAIN" | "ADMIN")
        );
    let open = pull["state"] == "OPEN";
    let mut subjects = vec![map_subject(ForgePrSubject::PullRequest, pull)];
    let id = |comment: &Value| comment["databaseId"].as_u64().map(|id| id.to_string());
    subjects.extend(comments.iter().filter_map(|comment| {
        let comment_id = id(comment)?;
        Some(map_subject(ForgePrSubject::Comment { comment_id }, comment))
    }));
    let (mut resolvable_threads, mut reopenable_threads) = (Vec::new(), Vec::new());
    for thread in threads {
        let resolved = thread["isResolved"].as_bool() == Some(true);
        let (list, allowed) = if resolved {
            (&mut reopenable_threads, "viewerCanUnresolve")
        } else {
            (&mut resolvable_threads, "viewerCanResolve")
        };
        if thread[allowed].as_bool() == Some(true) {
            list.push(text(thread, "id"));
        }
        subjects.extend(
            thread["comments"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|comment| {
                    let comment_id = id(comment)?;
                    Some(map_subject(
                        ForgePrSubject::ReviewComment { comment_id },
                        comment,
                    ))
                }),
        );
    }
    let verdicts = if !open || archived {
        Vec::new()
    } else if pull["viewerDidAuthor"].as_bool() == Some(true) {
        // GitHub refuses an author's verdict on their own pull request.
        vec![ForgeDraftReviewVerdict::Comment]
    } else {
        vec![
            ForgeDraftReviewVerdict::Comment,
            ForgeDraftReviewVerdict::Approve,
            ForgeDraftReviewVerdict::RequestChanges,
        ]
    };
    Ok(ForgePrReviewTools {
        repo: repo.clone(),
        number,
        head_sha,
        subjects,
        requested_reviewers: pull["reviewRequests"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(map_requested)
            .collect(),
        can_request_reviewers: triage && open,
        can_label: triage,
        verdicts,
        resolvable_threads,
        reopenable_threads,
    })
}
