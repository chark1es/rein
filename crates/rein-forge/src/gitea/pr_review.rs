//! Gitea's and Forgejo's pull request discussion: edits, reactions,
//! reviewers, labels and reviews.
//!
//! The API answers reactions one comment at a time and never says what the
//! account may change, so permissions come from the repository and the
//! comment's author, and only the newest comments get their reactions read.
//! Resolving is not offered: Forgejo has no request for it, and rein shows a
//! review's comments as one thread while Gitea resolves each line.

use futures::StreamExt;
use rein_protocol::{
    ForgeLabel, ForgePrChoiceKind, ForgePrChoices, ForgePrReviewTools, ForgePrSubject,
    ForgePrSubjectTools, ForgePrWrite, ForgePrWritten, ForgeReaction, ForgeReactionCount,
    ForgeRepoRef, ForgeReviewVerdict, ForgeReviewer, ForgeReviewerKind, ForgeTextEdit,
};
use reqwest::Method;
use serde_json::{Value, json};

use super::GiteaClient;
use crate::Forge as _;
use crate::common::{optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::pr_review::{
    as_new_review, check, check_text, checked_edit, comment_number, no_comment, tally,
    unconfirmed_review, unfinished_review,
};
use crate::pulls::{check_head, full_sha};
use crate::signals::optional;

/// The newest comments whose reactions are read, one request each.
const REACTION_READS: usize = 20;

/// Reaction requests in flight at once.
const REACTION_CONCURRENCY: usize = 6;

/// Pages of labels, reviewers or reviews read (50 rows each).
const LIST_PAGES: usize = 6;

impl GiteaClient {
    pub(super) async fn read_review_tools(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrReviewTools> {
        validate_repo(repo)?;
        let pull = self.http.get_json_fresh(&self.pr_url(repo, number)).await?;
        let settings = self.http.get_json(&self.repo_url(repo)).await?;
        let viewer = self.viewer().await?.login;
        let page = self.list_comments(repo, number).await?;
        let head_sha =
            full_sha(pull["head"]["sha"].as_str().unwrap_or_default()).map_err(|_| {
                ForgeError::Parse(format!(
                    "{} named no head commit",
                    self.kind().display_name()
                ))
            })?;
        let archived = settings["archived"].as_bool() == Some(true);
        let has = |permission: &str| settings["permissions"][permission].as_bool() == Some(true);
        let admin = !archived && has("admin");
        let write = admin || (!archived && has("push"));
        let own = |login: &str| !archived && login.eq_ignore_ascii_case(&viewer);
        let author = own(&text(&pull["user"], "login"));
        let talks = !archived && (write || pull["is_locked"].as_bool() != Some(true));

        // Oldest first, so the newest ones are at the end.
        let mut comments = Vec::new();
        for comment in &page.comments {
            let comment_id = comment.comment_id.clone();
            comments.push((
                comment.created_at,
                ForgePrSubject::Comment { comment_id },
                own(&comment.author),
            ));
        }
        for comment in page.threads.iter().flat_map(|thread| &thread.comments) {
            let comment_id = comment.comment_id.clone();
            comments.push((
                comment.created_at,
                ForgePrSubject::ReviewComment { comment_id },
                own(&comment.author),
            ));
        }
        comments.sort_by_key(|(created_at, _, _)| *created_at);
        let unread = comments.len().saturating_sub(REACTION_READS);
        let mut wanted = vec![(ForgePrSubject::PullRequest, write || author, true)];
        wanted.extend(
            comments
                .into_iter()
                .enumerate()
                .map(|(index, (_, subject, mine))| (subject, mine || admin, index >= unread)),
        );
        let viewer = viewer.as_str();
        let read = futures::stream::iter(wanted.into_iter().map(
            |(subject, can_edit, read)| async move {
                let reactions = if read && talks {
                    let rows = self.reactions(repo, number, &subject, viewer).await;
                    optional("reactions", rows.map(Some))?
                } else {
                    None
                };
                Ok::<_, ForgeError>(ForgePrSubjectTools {
                    subject,
                    can_edit,
                    can_react: reactions.is_some(),
                    reactions: reactions.unwrap_or_default(),
                })
            },
        ))
        .buffered(REACTION_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        let subjects = read.into_iter().collect::<Result<Vec<_>>>()?;

        let open = pull["merged"].as_bool() != Some(true) && pull["state"] == "open";
        let verdicts = match (open && talks, author) {
            (false, _) => Vec::new(),
            // The server refuses an author's verdict on their own.
            (true, true) => vec![ForgeReviewVerdict::Comment],
            (true, false) => vec![
                ForgeReviewVerdict::Comment,
                ForgeReviewVerdict::Approve,
                ForgeReviewVerdict::RequestChanges,
            ],
        };
        let users = rows(&pull["requested_reviewers"]).map(map_user);
        let teams = rows(&pull["requested_reviewers_teams"]).map(map_team);
        Ok(ForgePrReviewTools {
            repo: repo.clone(),
            number,
            head_sha,
            subjects,
            requested_reviewers: users
                .chain(teams)
                .filter(|reviewer| !reviewer.id.is_empty())
                .collect(),
            can_request_reviewers: open && write,
            can_label: write,
            verdicts,
            resolvable_threads: Vec::new(),
            reopenable_threads: Vec::new(),
        })
    }

    fn reactions_url(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
    ) -> Result<String> {
        let base = self.repo_url(repo);
        Ok(match comment_number(subject)? {
            Some(id) => format!("{base}/issues/comments/{id}/reactions"),
            None => format!("{base}/issues/{number}/reactions"),
        })
    }

    async fn reactions(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
        viewer: &str,
    ) -> Result<Vec<ForgeReactionCount>> {
        let value = self
            .http
            .get_json_fresh(&self.reactions_url(repo, number, subject)?)
            .await?;
        Ok(tally(
            rows(&value).filter_map(|row| {
                Some((
                    row["content"].as_str()?,
                    row["user"]["login"].as_str().unwrap_or_default(),
                ))
            }),
            parse_reaction,
            viewer,
        ))
    }

    pub(super) async fn read_choices(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        kind: ForgePrChoiceKind,
        query: &str,
    ) -> Result<ForgePrChoices> {
        validate_repo(repo)?;
        let base = self.repo_url(repo);
        match kind {
            ForgePrChoiceKind::Labels => {
                let (mut labels, truncated) = self
                    .get_all_paged(&format!("{base}/labels"), LIST_PAGES)
                    .await?;
                // An organization's labels are a second list. A person's
                // account has none, and a token may not read it.
                let shared = self
                    .get_all(
                        &format!("{}/orgs/{}/labels", self.api, super::urlencode(&repo.owner)),
                        LIST_PAGES,
                    )
                    .await;
                labels
                    .extend(optional("organization labels", shared.map(Some))?.unwrap_or_default());
                Ok(ForgePrChoices {
                    labels: labels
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
                let author = text(&self.fetch_pr(repo, number).await?["user"], "login");
                let users = self.http.get_json(&format!("{base}/reviewers")).await?;
                let (teams, teams_hidden) = match self.http.get_json(&format!("{base}/teams")).await
                {
                    Ok(teams) => (teams, false),
                    Err(ForgeError::Forbidden { .. }) => (Value::Null, true),
                    // The repository belongs to a person.
                    Err(ForgeError::NotFound(_) | ForgeError::Http { status: 405, .. }) => {
                        (Value::Null, false)
                    }
                    Err(error) => return Err(error),
                };
                let wanted = query.to_lowercase();
                Ok(ForgePrChoices {
                    reviewers: rows(&users)
                        .map(map_user)
                        .filter(|user| !user.id.eq_ignore_ascii_case(&author))
                        .chain(rows(&teams).map(map_team))
                        .filter(|reviewer| {
                            !reviewer.id.is_empty()
                                && std::iter::once(&reviewer.id)
                                    .chain(&reviewer.name)
                                    .any(|name| name.to_lowercase().contains(&wanted))
                        })
                        .collect(),
                    teams_hidden,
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
        let url = self.pr_url(repo, number);
        match write {
            ForgePrWrite::Edit { title, body } => {
                let pull = self.http.get_json_fresh(&url).await?;
                let Some(edit) = checked_edit(
                    title.as_ref(),
                    body.as_ref(),
                    &text(&pull, "title"),
                    &text(&pull, "body"),
                )?
                else {
                    return Ok(ForgePrWritten::done(false));
                };
                let mut change = serde_json::Map::new();
                if let Some(title) = edit.title {
                    change.insert("title".into(), json!(title));
                }
                if let Some(body) = edit.body {
                    change.insert("body".into(), json!(body));
                }
                // Newer Gitea refuses the edit itself when the text moved on
                // after the read above.
                if let Some(version) = pull["content_version"].as_i64() {
                    change.insert("content_version".into(), json!(version));
                }
                self.http.patch_json(&url, &Value::Object(change)).await?;
                Ok(ForgePrWritten::done(true))
            }
            ForgePrWrite::EditComment { subject, text } => {
                self.edit_comment(repo, number, subject, text).await
            }
            ForgePrWrite::React {
                subject,
                reaction,
                on,
            } => {
                if *subject != ForgePrSubject::PullRequest {
                    self.fresh_text(repo, number, subject).await?;
                }
                // Both are no-ops when it already is that way.
                self.send(
                    if *on { Method::POST } else { Method::DELETE },
                    &self.reactions_url(repo, number, subject)?,
                    Some(&json!({"content": reaction_name(*reaction)})),
                )
                .await?;
                Ok(ForgePrWritten::done(true))
            }
            ForgePrWrite::SetReviewers { add, remove } => {
                self.set_reviewers(&format!("{url}/requested_reviewers"), add, remove)
                    .await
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
                let pull = self.http.get_json_fresh(&url).await?;
                check_head(expected_head, &text(&pull["head"], "sha"), "submitted")?;
                let reviews = format!("{url}/reviews");
                // Only the account itself sees its pending review.
                if self
                    .get_all(&reviews, LIST_PAGES)
                    .await?
                    .iter()
                    .any(|review| review["state"] == "PENDING")
                {
                    return Err(unfinished_review(self.kind()));
                }
                let review = as_new_review(*verdict, body, comments, expected_head);
                let lines: Vec<Value> = review
                    .comments
                    .iter()
                    .map(|comment| {
                        let side = match comment.side {
                            rein_protocol::ForgeDiffSide::Left => "old_position",
                            _ => "new_position",
                        };
                        json!({"path": comment.path, "body": comment.body, side: comment.line})
                    })
                    .collect();
                let event = match verdict {
                    ForgeReviewVerdict::Comment => "COMMENT",
                    ForgeReviewVerdict::Approve => "APPROVED",
                    ForgeReviewVerdict::RequestChanges => "REQUEST_CHANGES",
                };
                let answer = self
                    .http
                    .post_json(
                        &reviews,
                        &json!({
                            "body": body,
                            "event": event,
                            "commit_id": expected_head,
                            "comments": lines,
                        }),
                    )
                    .await;
                match answer {
                    Ok(review) => Ok(ForgePrWritten {
                        web_url: optional_text(&review, "html_url"),
                        ..ForgePrWritten::done(true)
                    }),
                    Err(ForgeError::Network(_) | ForgeError::Parse(_)) => {
                        Err(unconfirmed_review(self.kind()))
                    }
                    Err(error) => Err(error),
                }
            }
            ForgePrWrite::ResolveThread { .. } => Err(ForgeError::Unsupported(format!(
                "rein cannot resolve or reopen a review thread on {} yet; do it on the forge's \
                 website",
                self.kind().display_name()
            ))),
        }
    }

    async fn send(&self, verb: Method, url: &str, body: Option<&Value>) -> Result<Value> {
        let response = self.http.request(verb, url, body, false).await?;
        self.http.json(response)
    }

    /// A comment's text as it is now. The API reads a general comment by its
    /// number, but a review comment only through its review.
    async fn fresh_text(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        subject: &ForgePrSubject,
    ) -> Result<String> {
        let missing = || no_comment(&repo.full_name(), number);
        let id = comment_number(subject)?.ok_or_else(missing)?;
        if matches!(subject, ForgePrSubject::ReviewComment { .. }) {
            return self
                .list_comments(repo, number)
                .await?
                .threads
                .into_iter()
                .flat_map(|thread| thread.comments)
                .find(|comment| comment.comment_id == id)
                .map(|comment| comment.body)
                .ok_or_else(missing);
        }
        let url = format!("{}/issues/comments/{id}", self.repo_url(repo));
        let comment = match self.http.get_json_fresh(&url).await {
            Err(ForgeError::NotFound(_)) => return Err(missing()),
            read => read?,
        };
        let belongs = text(&comment, "pull_request_url").ends_with(&format!("/pulls/{number}"))
            || text(&comment, "issue_url").ends_with(&format!("/issues/{number}"));
        if belongs {
            Ok(text(&comment, "body"))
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
        let current = self.fresh_text(repo, number, subject).await?;
        check_text("the comment", edit, &current)?;
        if edit.after == edit.before {
            return Ok(ForgePrWritten::done(false));
        }
        let id = comment_number(subject)?.unwrap_or_default();
        let url = format!("{}/issues/comments/{id}", self.repo_url(repo));
        let saved = self
            .http
            .patch_json(&url, &json!({"body": edit.after}))
            .await?;
        // A server that cannot edit this kind answers 204 and changes nothing.
        if saved["body"].is_string() {
            Ok(ForgePrWritten::done(true))
        } else {
            Err(ForgeError::Unsupported(format!(
                "this {} server cannot edit a review comment; do it on its website",
                self.kind().display_name()
            )))
        }
    }

    async fn set_reviewers(
        &self,
        url: &str,
        add: &[ForgeReviewer],
        remove: &[ForgeReviewer],
    ) -> Result<ForgePrWritten> {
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
            match self.send(verb, url, Some(&body)).await {
                Ok(_) => done.changed = true,
                Err(error) if !done.changed => return Err(error),
                Err(error) => {
                    done.problem = Some(format!(
                        "the new requests were sent, but the others were not removed: {error}"
                    ));
                }
            }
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
        let url = format!("{}/issues/{number}/labels", self.repo_url(repo));
        let ids =
            crate::issues::gitea::label_ids(&self.http, &self.api, repo, Some(number), add).await?;
        let mut done = ForgePrWritten::done(false);
        if !ids.is_empty() {
            self.http.post_json(&url, &json!({"labels": ids})).await?;
            done.changed = true;
        }
        if remove.is_empty() {
            return Ok(done);
        }
        let applied = self.http.get_json_fresh(&url).await?;
        // One that is no longer applied was removed by someone else.
        for label in rows(&applied) {
            let name = text(label, "name");
            if !remove.iter().any(|gone| gone.eq_ignore_ascii_case(&name)) {
                continue;
            }
            let answer = match label["id"].as_u64() {
                Some(id) => {
                    self.send(Method::DELETE, &format!("{url}/{id}"), None)
                        .await
                }
                None => Err(ForgeError::Parse("the label has no id".into())),
            };
            match answer {
                Ok(_) => done.changed = true,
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

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn map_user(user: &Value) -> ForgeReviewer {
    ForgeReviewer {
        kind: ForgeReviewerKind::User,
        id: text(user, "login"),
        name: optional_text(user, "full_name").filter(|name| !name.is_empty()),
    }
}

fn map_team(team: &Value) -> ForgeReviewer {
    ForgeReviewer {
        kind: ForgeReviewerKind::Team,
        id: text(team, "name"),
        name: None,
    }
}

fn reaction_name(reaction: ForgeReaction) -> &'static str {
    match reaction {
        ForgeReaction::ThumbsUp => "+1",
        ForgeReaction::ThumbsDown => "-1",
        ForgeReaction::Laugh => "laugh",
        ForgeReaction::Hooray => "hooray",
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
