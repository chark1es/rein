//! GitLab's merge request discussion: edits, reactions, reviewers, labels,
//! reviews and discussions.
//!
//! One GraphQL read per page of discussions answers what the account may do
//! to each note, with its reactions; REST has neither in one place.
//!
//! GitLab has no single request for a review. Its line comments and summary
//! are written as draft notes and published together, so nothing shows before
//! everything is in place. Publishing takes every draft the account has on the
//! merge request, so a review someone already started on GitLab stops this one.

use rein_protocol::{
    ForgeDraftReviewVerdict, ForgeLabel, ForgeLineComment, ForgePrChoiceKind, ForgePrChoices,
    ForgePrReviewTools, ForgePrSubject, ForgePrSubjectTools, ForgePrWrite, ForgePrWritten,
    ForgeReaction, ForgeReactionCount, ForgeRepoRef, ForgeReviewer, ForgeReviewerKind,
    ForgeTextEdit,
};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitLabClient, encode_query};
use crate::Forge as _;
use crate::common::{optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::pr_review::{
    check, check_text, checked_edit, comment_number, no_comment, tally, unconfirmed_review,
    unfinished_review,
};
use crate::pulls::{check_head, full_sha};

/// Pages of discussions read for their tools (100 each), as many as the
/// conversation itself shows.
const TOOL_PAGES: usize = 5;

/// Pages of labels read for a picker (100 rows each).
const LABEL_PAGES: usize = 5;

const TOOLS: &str = r#"
query($project: ID!, $iid: String!, $cursor: String) {
  currentUser { username }
  project(fullPath: $project) {
    archived
    mergeRequest(iid: $iid) {
      state
      diffHeadSha
      author { username }
      userPermissions { updateMergeRequest adminMergeRequest canApprove createNote }
      awardEmoji(first: 100) { nodes { name user { username } } }
      reviewers(first: 100) { nodes { username name } }
      discussions(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          resolvable
          resolved
          userPermissions { resolveNote }
          notes(first: 100) {
            nodes {
              id
              system
              userPermissions { adminNote awardEmoji }
              awardEmoji(first: 100) { nodes { name user { username } } }
            }
          }
        }
      }
    }
  }
}"#;

impl GitLabClient {
    pub(super) async fn read_review_tools(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrReviewTools> {
        validate_repo(repo)?;
        let mut first = None;
        let mut discussions = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..TOOL_PAGES {
            let mut data = self
                .graphql(
                    TOOLS,
                    json!({
                        "project": repo.full_name(),
                        "iid": number.to_string(),
                        "cursor": cursor,
                    }),
                )
                .await?;
            let page = data["project"]["mergeRequest"]["discussions"].take();
            let Some(rows) = page["nodes"].as_array() else {
                return Err(ForgeError::NotFound(format!(
                    "{}!{number} was not found",
                    repo.full_name()
                )));
            };
            discussions.extend(rows.iter().cloned());
            first.get_or_insert(data);
            if page["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
                break;
            }
            cursor = page["pageInfo"]["endCursor"].clone();
        }
        map_tools(repo, number, &first.unwrap_or_default(), &discussions)
    }

    /// Runs one GraphQL query and returns its `data`. Any error in the answer
    /// fails the call.
    async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let url = format!("{}/graphql", self.api.trim_end_matches("/v4"));
        let mut value = self
            .http
            .post_json(&url, &json!({"query": query, "variables": variables}))
            .await?;
        if let Some(error) = value["errors"].as_array().and_then(|errors| errors.first()) {
            return Err(ForgeError::Unsupported(format!(
                "this GitLab server did not answer what can be done here: {}",
                self.http.sanitize(&text(error, "message"))
            )));
        }
        Ok(value["data"].take())
    }

    pub(super) async fn read_choices(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        kind: ForgePrChoiceKind,
        query: &str,
    ) -> Result<ForgePrChoices> {
        validate_repo(repo)?;
        let project = self.project_url(repo);
        let mut pairs = vec![("per_page", "100".to_owned())];
        match kind {
            ForgePrChoiceKind::Labels => {
                if !query.is_empty() {
                    pairs.push(("search", query.to_owned()));
                }
                let url = format!("{project}/labels?{}", encode_query(&pairs));
                let (rows, truncated) = self.get_pages(&url, LABEL_PAGES).await?;
                Ok(ForgePrChoices {
                    labels: rows
                        .iter()
                        .map(|label| ForgeLabel {
                            name: text(label, "name"),
                            color: optional_text(label, "color")
                                .map(|color| color.trim_start_matches('#').to_owned()),
                        })
                        .collect(),
                    truncated,
                    ..ForgePrChoices::default()
                })
            }
            ForgePrChoiceKind::Reviewers => {
                if !query.is_empty() {
                    pairs.push(("query", query.to_owned()));
                }
                let url = format!("{project}/members/all?{}", encode_query(&pairs));
                let author = text(&self.fetch_mr(repo, number).await?["author"], "username");
                let (rows, truncated) = self.get_pages(&url, 1).await?;
                let mut reviewers: Vec<ForgeReviewer> = Vec::new();
                for member in &rows {
                    let id = text(member, "username");
                    // Someone in the project and its group is listed twice.
                    if id.is_empty()
                        || id == author
                        || member["state"]
                            .as_str()
                            .is_some_and(|state| state != "active")
                        || reviewers.iter().any(|known| known.id == id)
                    {
                        continue;
                    }
                    reviewers.push(ForgeReviewer {
                        kind: ForgeReviewerKind::User,
                        id,
                        name: optional_text(member, "name"),
                    });
                }
                Ok(ForgePrChoices {
                    reviewers,
                    truncated,
                    ..ForgePrChoices::default()
                })
            }
        }
    }

    pub(super) async fn write_review(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        write: &ForgePrWrite,
    ) -> Result<ForgePrWritten> {
        validate_repo(repo)?;
        check(write)?;
        let url = self.mr_url(repo, number);
        match write {
            ForgePrWrite::Edit { title, body } => {
                let mr = self.http.get_json_fresh(&url).await?;
                let Some(edit) = checked_edit(
                    title.as_ref(),
                    body.as_ref(),
                    &text(&mr, "title"),
                    &text(&mr, "description"),
                )?
                else {
                    return Ok(ForgePrWritten::done(false));
                };
                let mut change = serde_json::Map::new();
                if let Some(title) = edit.title {
                    change.insert("title".into(), json!(title));
                }
                if let Some(body) = edit.body {
                    change.insert("description".into(), json!(body));
                }
                self.http.put_json(&url, &Value::Object(change)).await?;
                Ok(ForgePrWritten::done(true))
            }
            ForgePrWrite::EditComment { subject, text } => {
                self.edit_note(repo, number, subject, text).await
            }
            ForgePrWrite::React {
                subject,
                reaction,
                on,
            } => self.react(repo, number, subject, *reaction, *on).await,
            ForgePrWrite::SetReviewers { add, remove } => {
                self.set_reviewers(&url, add, remove).await
            }
            ForgePrWrite::SetLabels { add, remove } => {
                self.set_labels(repo, &url, add, remove).await
            }
            ForgePrWrite::SubmitReview {
                verdict,
                body,
                comments,
                expected_head,
            } => {
                self.submit(&url, *verdict, body, comments, expected_head)
                    .await
            }
            ForgePrWrite::ResolveThread {
                thread_id,
                resolved,
            } => self.resolve(&url, thread_id, *resolved).await,
        }
    }

    async fn edit_note(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
        edit: &ForgeTextEdit,
    ) -> Result<ForgePrWritten> {
        let missing = || no_comment(&repo.full_name(), number);
        let id = comment_number(subject)?.ok_or_else(missing)?;
        // The address holds the merge request, so a note of another one is
        // not found.
        let url = format!("{}/notes/{id}", self.mr_url(repo, number));
        let note = match self.http.get_json_fresh(&url).await {
            Err(ForgeError::NotFound(_)) => return Err(missing()),
            read => read?,
        };
        check_text("the comment", edit, &text(&note, "body"))?;
        if edit.after == edit.before {
            return Ok(ForgePrWritten::done(false));
        }
        self.http
            .put_json(&url, &json!({"body": edit.after}))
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
        let base = self.mr_url(repo, number);
        let url = match comment_number(subject)? {
            Some(id) => format!("{base}/notes/{id}/award_emoji"),
            None => format!("{base}/award_emoji"),
        };
        // GitLab takes a reaction back by its id, and refuses a second one.
        let (awards, _) = self
            .get_pages(&format!("{url}?per_page=100"), TOOL_PAGES)
            .await?;
        let viewer = self.viewer().await?.login;
        let mine = awards.iter().find(|award| {
            parse_reaction(&text(award, "name")) == Some(reaction)
                && text(&award["user"], "username") == viewer
        });
        match (on, mine) {
            (true, Some(_)) | (false, None) => Ok(ForgePrWritten::done(false)),
            (true, None) => {
                self.http
                    .post_json(&url, &json!({"name": reaction_name(reaction)}))
                    .await?;
                Ok(ForgePrWritten::done(true))
            }
            (false, Some(award)) => {
                let id = award["id"]
                    .as_u64()
                    .ok_or_else(|| ForgeError::Parse("GitLab named no reaction id".into()))?;
                self.delete(&format!("{url}/{id}")).await?;
                Ok(ForgePrWritten::done(true))
            }
        }
    }

    async fn delete(&self, url: &str) -> Result<()> {
        let response = self.http.request(Method::DELETE, url, None, false).await?;
        self.http.json(response).map(drop)
    }

    /// GitLab replaces the whole list, so the change is applied to a fresh
    /// read of it.
    async fn set_reviewers(
        &self,
        url: &str,
        add: &[ForgeReviewer],
        remove: &[ForgeReviewer],
    ) -> Result<ForgePrWritten> {
        if add
            .iter()
            .chain(remove)
            .any(|reviewer| reviewer.kind == ForgeReviewerKind::Team)
        {
            return Err(ForgeError::Unsupported(
                "GitLab has no team reviewers; ask a person".into(),
            ));
        }
        let mr = self.http.get_json_fresh(url).await?;
        let current = mr["reviewers"].as_array().cloned().unwrap_or_default();
        let has = |list: &[Value], login: &str| {
            list.iter()
                .any(|user| text(user, "username").eq_ignore_ascii_case(login))
        };
        let mut ids: Vec<u64> = current
            .iter()
            .filter(|user| {
                let login = text(user, "username");
                !remove
                    .iter()
                    .any(|gone| gone.id.eq_ignore_ascii_case(&login))
            })
            .filter_map(|user| user["id"].as_u64())
            .collect();
        let mut changed = ids.len() != current.len();
        for reviewer in add {
            if !has(&current, &reviewer.id) {
                ids.push(self.user_id(&reviewer.id).await?);
                changed = true;
            }
        }
        if !changed {
            return Ok(ForgePrWritten::done(false));
        }
        if ids.is_empty() {
            // GitLab's way to say nobody.
            ids.push(0);
        }
        let now = self
            .http
            .put_json(url, &json!({"reviewer_ids": ids}))
            .await?;
        let now = now["reviewers"].as_array().cloned().unwrap_or_default();
        let dropped = names(
            add.iter()
                .map(|reviewer| reviewer.id.as_str())
                .filter(|login| !has(&now, login)),
        );
        let kept = names(
            remove
                .iter()
                .map(|reviewer| reviewer.id.as_str())
                .filter(|login| has(&now, login)),
        );
        Ok(ForgePrWritten {
            problem: left_out(dropped, kept, "; some GitLab plans allow only one reviewer"),
            ..ForgePrWritten::done(true)
        })
    }

    async fn user_id(&self, login: &str) -> Result<u64> {
        let url = format!(
            "{}/users?{}",
            self.api,
            encode_query(&[("username", login.to_owned())])
        );
        self.http
            .get_json(&url)
            .await?
            .as_array()
            .and_then(|users| {
                users
                    .iter()
                    .find(|user| text(user, "username").eq_ignore_ascii_case(login))
            })
            .and_then(|user| user["id"].as_u64())
            .ok_or_else(|| ForgeError::InvalidRequest(format!("GitLab has no user called {login}")))
    }

    async fn set_labels(
        &self,
        repo: &ForgeRepoRef,
        url: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<ForgePrWritten> {
        // The request separates names with commas, which GitLab does not
        // allow inside one.
        if add.iter().chain(remove).any(|name| name.contains(',')) {
            return Err(ForgeError::InvalidRequest(
                "a GitLab label name has no comma".into(),
            ));
        }
        // Adding a name the project does not have would create it.
        for name in add {
            let search = format!(
                "{}/labels?{}",
                self.project_url(repo),
                encode_query(&[("per_page", "100".into()), ("search", name.clone())])
            );
            let (rows, _) = self.get_pages(&search, LABEL_PAGES).await?;
            if !rows.iter().any(|label| text(label, "name") == *name) {
                return Err(ForgeError::InvalidRequest(format!(
                    "the project has no label called {name}; create it on GitLab first"
                )));
            }
        }
        let mut change = serde_json::Map::new();
        if !add.is_empty() {
            change.insert("add_labels".into(), json!(add.join(",")));
        }
        if !remove.is_empty() {
            change.insert("remove_labels".into(), json!(remove.join(",")));
        }
        let mr = self.http.put_json(url, &Value::Object(change)).await?;
        let has = |name: &&String| {
            mr["labels"]
                .as_array()
                .is_some_and(|labels| labels.iter().any(|label| label == name.as_str()))
        };
        // GitLab answers a label change this account may not make with 200.
        let dropped = names(add.iter().filter(|name| !has(name)).map(String::as_str));
        let kept = names(remove.iter().filter(has).map(String::as_str));
        Ok(ForgePrWritten {
            problem: left_out(dropped, kept, ""),
            ..ForgePrWritten::done(true)
        })
    }

    async fn resolve(&self, url: &str, thread_id: &str, resolved: bool) -> Result<ForgePrWritten> {
        if !thread_id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(ForgeError::InvalidRequest(
                "this is not a GitLab discussion id".into(),
            ));
        }
        let url = format!("{url}/discussions/{thread_id}");
        let discussion = self.http.get_json_fresh(&url).await?;
        if is_resolved(&discussion) == Some(resolved) {
            return Ok(ForgePrWritten::done(false));
        }
        let now = self
            .http
            .put_json(&url, &json!({"resolved": resolved}))
            .await?;
        if is_resolved(&now) == Some(resolved) {
            Ok(ForgePrWritten::done(true))
        } else {
            Err(ForgeError::Parse(
                "GitLab did not confirm the discussion's new state".into(),
            ))
        }
    }

    async fn submit(
        &self,
        url: &str,
        verdict: ForgeDraftReviewVerdict,
        body: &str,
        comments: &[ForgeLineComment],
        expected: &str,
    ) -> Result<ForgePrWritten> {
        let mr = self.http.get_json_fresh(url).await?;
        let refs = &mr["diff_refs"];
        // The comments are placed on the diff, so its head has to be the
        // reviewed one, not only the branch's.
        check_head(expected, &text(&mr, "sha"), "submitted")?;
        if !comments.is_empty() {
            check_head(expected, &text(refs, "head_sha"), "submitted")?;
        }
        let summary = !body.trim().is_empty();
        let writes = summary || !comments.is_empty();
        if writes {
            self.publish(url, refs, verdict, body, comments).await?;
        }
        let mut done = ForgePrWritten::done(true);
        match verdict {
            ForgeDraftReviewVerdict::Comment => {}
            ForgeDraftReviewVerdict::Approve => {
                let approved = self
                    .http
                    .post_json(&format!("{url}/approve"), &json!({"sha": expected}))
                    .await
                    .map_err(|error| match error {
                        // The token just read the merge request, so this is a
                        // missing permission, not a rejected token.
                        ForgeError::Unauthorized { forge, .. } => ForgeError::Forbidden {
                            forge,
                            message: "this account may not approve here, or GitLab asks for its \
                                      password first"
                                .into(),
                        },
                        error => error,
                    });
                match approved {
                    Ok(_) => {}
                    Err(error) if !writes => return Err(error),
                    Err(error) => {
                        done.problem = Some(format!(
                            "the comments were published, but the merge request was not \
                             approved: {error}"
                        ));
                    }
                }
            }
            ForgeDraftReviewVerdict::RequestChanges => {
                // Older servers ignore the state, and so does GitLab for an
                // account that may not set it.
                if !self.changes_requested(url).await {
                    done.problem = Some(
                        "the comments were published, but GitLab did not record a request for \
                         changes"
                            .into(),
                    );
                }
            }
        }
        Ok(done)
    }

    /// Writes the summary and line comments as draft notes, then publishes
    /// them together.
    async fn publish(
        &self,
        url: &str,
        refs: &Value,
        verdict: ForgeDraftReviewVerdict,
        body: &str,
        comments: &[ForgeLineComment],
    ) -> Result<()> {
        let drafts = format!("{url}/draft_notes");
        let (existing, _) = self.get_pages(&format!("{drafts}?per_page=1"), 1).await?;
        if !existing.is_empty() {
            return Err(unfinished_review(self.kind()));
        }
        let mut notes = Vec::new();
        if !body.trim().is_empty() {
            notes.push(json!({"note": body}));
        }
        notes.extend(comments.iter().map(|comment| {
            json!({
                "note": comment.body,
                "position": position(refs, comment),
            })
        }));
        let mut written = Vec::new();
        for note in &notes {
            let answer = self.http.post_json(&drafts, note).await.and_then(|draft| {
                draft["id"]
                    .as_u64()
                    .ok_or_else(|| ForgeError::Parse("GitLab named no draft note".into()))
            });
            match answer {
                Ok(id) => written.push(id),
                Err(error) => return Err(self.discard(&drafts, &written, error).await),
            }
        }
        let state = match verdict {
            ForgeDraftReviewVerdict::Comment => json!({"reviewer_state": "reviewed"}),
            ForgeDraftReviewVerdict::RequestChanges => {
                json!({"reviewer_state": "requested_changes"})
            }
            ForgeDraftReviewVerdict::Approve => json!({}),
        };
        match self
            .http
            .post_json(&format!("{drafts}/bulk_publish"), &state)
            .await
        {
            Ok(_) => Ok(()),
            Err(ForgeError::Unanswered(_)) => Err(unconfirmed_review(self.kind())),
            Err(error) => Err(self.discard(&drafts, &written, error).await),
        }
    }

    /// Takes back the draft notes of a review that could not be submitted.
    async fn discard(&self, drafts: &str, written: &[u64], error: ForgeError) -> ForgeError {
        let mut left = 0;
        for id in written {
            if self.delete(&format!("{drafts}/{id}")).await.is_err() {
                left += 1;
            }
        }
        if left == 0 {
            return error;
        }
        ForgeError::Conflict(format!(
            "{error}. Nothing was published, but {left} draft comment(s) are left on GitLab; \
             delete them there before you submit again"
        ))
    }

    async fn changes_requested(&self, url: &str) -> bool {
        let (Ok(viewer), Ok(reviewers)) = (
            self.viewer().await,
            self.http.get_json_fresh(&format!("{url}/reviewers")).await,
        ) else {
            return false;
        };
        reviewers.as_array().into_iter().flatten().any(|reviewer| {
            text(&reviewer["user"], "username") == viewer.login
                && reviewer["state"] == "requested_changes"
        })
    }
}

/// Where a line comment goes. GitLab wants both lines for an unchanged one.
fn position(refs: &Value, comment: &ForgeLineComment) -> Value {
    let mut position = json!({
        "position_type": "text",
        "base_sha": refs["base_sha"],
        "start_sha": refs["start_sha"],
        "head_sha": refs["head_sha"],
        "old_path": comment.previous_path.as_ref().unwrap_or(&comment.path),
        "new_path": comment.path,
    });
    if let Some(line) = comment.old_line {
        position["old_line"] = json!(line);
    }
    if let Some(line) = comment.new_line {
        position["new_line"] = json!(line);
    }
    position
}

/// Whether every resolvable note of a discussion is resolved. `None` when
/// none is resolvable.
fn is_resolved(discussion: &Value) -> Option<bool> {
    let mut notes = discussion["notes"]
        .as_array()?
        .iter()
        .filter(|note| note["resolvable"].as_bool() == Some(true))
        .peekable();
    notes.peek()?;
    Some(notes.all(|note| note["resolved"].as_bool() == Some(true)))
}

fn names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.collect::<Vec<_>>().join(", ")
}

/// Says what GitLab left as it was, in a request it accepted.
fn left_out(dropped: String, kept: String, why: &str) -> Option<String> {
    match (dropped.is_empty(), kept.is_empty()) {
        (true, true) => None,
        (false, true) => Some(format!("GitLab did not add {dropped}{why}")),
        (true, false) => Some(format!("GitLab did not remove {kept}")),
        (false, false) => Some(format!(
            "GitLab did not add {dropped} and did not remove {kept}"
        )),
    }
}

fn reaction_name(reaction: ForgeReaction) -> &'static str {
    match reaction {
        ForgeReaction::ThumbsUp => "thumbsup",
        ForgeReaction::ThumbsDown => "thumbsdown",
        ForgeReaction::Laugh => "laughing",
        ForgeReaction::Hooray => "tada",
        ForgeReaction::Confused => "confused",
        ForgeReaction::Heart => "heart",
        ForgeReaction::Rocket => "rocket",
        ForgeReaction::Eyes => "eyes",
    }
}

fn parse_reaction(name: &str) -> Option<ForgeReaction> {
    ForgeReaction::ALL
        .into_iter()
        .find(|reaction| reaction_name(*reaction) == name)
}

fn map_awards(value: &Value, viewer: &str) -> Vec<ForgeReactionCount> {
    tally(
        value["awardEmoji"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|award| {
                Some((
                    award["name"].as_str()?,
                    award["user"]["username"].as_str().unwrap_or_default(),
                ))
            }),
        parse_reaction,
        viewer,
    )
}

/// The last part of a global id such as `gid://gitlab/DiffNote/12`.
fn local_id(value: &Value) -> Option<&str> {
    value["id"].as_str()?.rsplit('/').next()
}

fn map_tools(
    repo: &ForgeRepoRef,
    number: u32,
    data: &Value,
    discussions: &[Value],
) -> Result<ForgePrReviewTools> {
    let project = &data["project"];
    let mr = &project["mergeRequest"];
    let head_sha = full_sha(mr["diffHeadSha"].as_str().unwrap_or_default())
        .map_err(|_| ForgeError::Parse("GitLab named no head commit".into()))?;
    let viewer = text(&data["currentUser"], "username");
    let archived = project["archived"].as_bool() == Some(true);
    let may =
        |permission: &str| !archived && mr["userPermissions"][permission].as_bool() == Some(true);
    let mut subjects = vec![ForgePrSubjectTools {
        subject: ForgePrSubject::PullRequest,
        can_edit: may("updateMergeRequest"),
        can_react: may("createNote"),
        reactions: map_awards(mr, &viewer),
    }];
    let (mut resolvable_threads, mut reopenable_threads) = (Vec::new(), Vec::new());
    for discussion in discussions {
        let notes = discussion["notes"]["nodes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        // One note on the diff makes the whole discussion a review thread.
        let inline = notes.iter().any(|note| {
            note["id"]
                .as_str()
                .is_some_and(|id| id.contains("DiffNote/"))
        });
        for note in notes {
            let Some(comment_id) = local_id(note).filter(|_| note["system"] != true) else {
                continue;
            };
            let comment_id = comment_id.to_owned();
            let permission =
                |name: &str| !archived && note["userPermissions"][name].as_bool() == Some(true);
            subjects.push(ForgePrSubjectTools {
                subject: if inline {
                    ForgePrSubject::ReviewComment { comment_id }
                } else {
                    ForgePrSubject::Comment { comment_id }
                },
                can_edit: permission("adminNote"),
                can_react: permission("awardEmoji"),
                reactions: map_awards(note, &viewer),
            });
        }
        if !archived
            && discussion["resolvable"].as_bool() == Some(true)
            && discussion["userPermissions"]["resolveNote"].as_bool() == Some(true)
            && let Some(id) = local_id(discussion)
        {
            if discussion["resolved"].as_bool() == Some(true) {
                reopenable_threads.push(id.to_owned());
            } else {
                resolvable_threads.push(id.to_owned());
            }
        }
    }
    let open = mr["state"] == "opened";
    let mut verdicts = Vec::new();
    if open && may("createNote") {
        verdicts.push(ForgeDraftReviewVerdict::Comment);
        if may("canApprove") {
            verdicts.push(ForgeDraftReviewVerdict::Approve);
        }
        if text(&mr["author"], "username") != viewer {
            verdicts.push(ForgeDraftReviewVerdict::RequestChanges);
        }
    }
    Ok(ForgePrReviewTools {
        repo: repo.clone(),
        number,
        head_sha,
        subjects,
        requested_reviewers: mr["reviewers"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|user| ForgeReviewer {
                kind: ForgeReviewerKind::User,
                id: text(user, "username"),
                name: optional_text(user, "name"),
            })
            .collect(),
        can_request_reviewers: open && may("adminMergeRequest"),
        can_label: may("adminMergeRequest"),
        verdicts,
        resolvable_threads,
        reopenable_threads,
    })
}
