//! Shared helpers for the forge clients.
//!
//! These functions keep provider modules free of duplicated date parsing,
//! repository validation and check aggregation.

use chrono::{DateTime, Utc};
use rein_protocol::{
    ForgeCheckStatus, ForgeChecks, ForgeChecksState, ForgeKind, ForgePrState, ForgeRepoRef,
    ForgeReview, ForgeReviewState,
};
use serde_json::Value;

use crate::error::{ForgeError, Result};

/// Adds a forge's draft-title prefix unless the title already has one.
///
/// Gitea and Forgejo have no draft field on the create request: a pull request
/// is a draft when its title starts with `WIP:` or `[WIP]`, compared without
/// case as Gitea does. GitLab marks a merge request a draft the same way, with
/// `Draft:`. A title that already carries a recognised prefix is sent as it is,
/// so `Draft: fix` never becomes `Draft: Draft: fix`.
pub fn draft_title(title: &str, prefix: &str, recognized: &[&str]) -> String {
    let already = recognized.iter().any(|known| {
        title
            .get(..known.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(known))
    });
    if already {
        title.to_owned()
    } else {
        format!("{prefix}{title}")
    }
}

/// Validates a repository reference before it is used in a URL.
///
/// Owners are single path segments everywhere except GitLab, where a namespace
/// may contain `/`. Each segment must be non-empty and must not be `.` or `..`,
/// or contain a character that would end or redirect the path. A literal `%`
/// is allowed: names come decoded from the forge (`release%20notes` is a
/// repository name, not an escaped space), and every segment is percent-encoded
/// before it enters a URL, so `%` becomes `%25` rather than an escape.
pub fn validate_repo(repo: &ForgeRepoRef) -> Result<()> {
    if repo.base_url.trim().is_empty() {
        return Err(ForgeError::InvalidRequest(
            "the repository has no base URL".into(),
        ));
    }
    let owner_segments = repo.owner.split('/').collect::<Vec<_>>();
    if repo.forge != ForgeKind::GitLab && owner_segments.len() != 1 {
        return Err(ForgeError::InvalidRequest(format!(
            "{} does not support nested owners",
            repo.forge.display_name()
        )));
    }
    if owner_segments.is_empty() {
        return Err(ForgeError::InvalidRequest("the owner is empty".into()));
    }
    for segment in owner_segments
        .iter()
        .chain(std::iter::once(&repo.repo.as_str()))
    {
        validate_segment(segment)?;
    }
    Ok(())
}

fn validate_segment(segment: &str) -> Result<()> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains('?')
        || segment.contains('#')
    {
        return Err(ForgeError::InvalidRequest(format!(
            "invalid repository path segment {segment:?}"
        )));
    }
    Ok(())
}

/// Whether `head_repo` names a repository other than `repo`, the one the
/// request opens on.
fn is_other_repo(repo: &ForgeRepoRef, head_repo: Option<&ForgeRepoRef>) -> bool {
    head_repo.is_some_and(|head| head != repo)
}

/// The `head` a create request sends on GitHub, Gitea and Forgejo: the branch,
/// or `owner:branch` when it lives in another repository on the same forge (a
/// fork). A head repository on another forge or host is refused: no forge
/// opens a request across instances.
pub fn fork_head(
    repo: &ForgeRepoRef,
    branch: &str,
    head_repo: Option<&ForgeRepoRef>,
) -> Result<String> {
    let Some(head) = head_repo.filter(|head| is_other_repo(repo, Some(head))) else {
        return Ok(branch.to_owned());
    };
    if head.forge != repo.forge
        || head.base_url.trim_end_matches('/') != repo.base_url.trim_end_matches('/')
    {
        return Err(ForgeError::InvalidRequest(format!(
            "{} is on another forge than {}; a pull request opens only within one forge",
            head.full_name(),
            repo.full_name()
        )));
    }
    validate_repo(head)?;
    if head.owner.contains(':') {
        return Err(ForgeError::InvalidRequest(format!(
            "invalid owner {:?}",
            head.owner
        )));
    }
    Ok(format!("{}:{branch}", head.owner))
}

/// Reads a GitHub- or Gitea-shaped repository object: `default_branch`, and
/// `parent` (`owner.login`, `name`, `default_branch`) when `fork` is true.
/// The parent is on the same forge instance as `repo`.
pub fn repo_info_from(repo: &ForgeRepoRef, value: &Value) -> rein_protocol::ForgeRepoInfo {
    let parent = value["fork"]
        .as_bool()
        .unwrap_or(false)
        .then(|| &value["parent"])
        .and_then(|parent| {
            let owner = text(&parent["owner"], "login");
            let name = text(parent, "name");
            (!owner.is_empty() && !name.is_empty()).then(|| rein_protocol::ForgeRepoParent {
                repo: ForgeRepoRef {
                    forge: repo.forge,
                    base_url: repo.base_url.clone(),
                    owner,
                    repo: name,
                },
                default_branch: optional_text(parent, "default_branch"),
            })
        });
    rein_protocol::ForgeRepoInfo {
        repo: repo.clone(),
        default_branch: optional_text(value, "default_branch"),
        parent,
    }
}

/// The head repository's full name when it is not `repo` (a fork). A deleted
/// fork has no name left and counts as one.
pub fn fork_name(repo: &ForgeRepoRef, head_repo: &Value) -> Option<String> {
    match optional_text(head_repo, "full_name") {
        Some(name) if name.eq_ignore_ascii_case(&repo.full_name()) => None,
        Some(name) => Some(name),
        None => Some("unknown".to_owned()),
    }
}

/// Refuses a request from another repository on a forge rein does not open
/// cross-repository requests on (GitLab, Bitbucket Cloud, Azure DevOps). The
/// daemon never resolves a fork base there, so this only stops a client that
/// asks anyway from silently opening the request on the wrong repository.
pub fn refuse_fork_head(
    repo: &ForgeRepoRef,
    head_repo: Option<&ForgeRepoRef>,
    head_owner: Option<&str>,
) -> Result<()> {
    let other_owner = head_owner.is_some_and(|owner| owner != repo.owner);
    if is_other_repo(repo, head_repo) || other_owner {
        return Err(ForgeError::InvalidRequest(format!(
            "{} does not open pull requests from another repository here; open it on the forge",
            repo.forge.display_name()
        )));
    }
    Ok(())
}

/// Percent-encodes one GitLab project path segment (`owner/repo` becomes
/// `owner%2Frepo`).
pub fn encode_project_path(repo: &ForgeRepoRef) -> String {
    repo.full_name().replace('%', "%25").replace('/', "%2F")
}

/// Parses an RFC 3339 timestamp from a JSON string.
pub fn parse_datetime(value: &Value, field: &str) -> Result<DateTime<Utc>> {
    let text = value
        .as_str()
        .ok_or_else(|| ForgeError::Parse(format!("{field} is not a string")))?;
    DateTime::parse_from_rfc3339(text)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| ForgeError::Parse(format!("{field} is not RFC 3339: {error}")))
}

/// Parses an optional RFC 3339 timestamp.
pub fn parse_optional_datetime(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<DateTime<Utc>>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => parse_datetime(value, field).map(Some),
    }
}

/// When a pull request merged and closed, as `ForgePrSummary` reports them.
///
/// `merged_at` is kept only while the state is merged, and `closed_at` while
/// it is closed or merged, so a reopened PR never carries an old end time.
/// A merged or closed PR whose forge gave no time for it falls back to
/// `updated_at`, the last change the forge saw, which for an ended PR is at
/// or after the end.
pub fn end_times(
    state: ForgePrState,
    merged_at: Option<DateTime<Utc>>,
    closed_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    match state {
        ForgePrState::Merged => (Some(merged_at.unwrap_or(updated_at)), closed_at),
        ForgePrState::Closed => (None, Some(closed_at.unwrap_or(updated_at))),
        ForgePrState::Open | ForgePrState::Draft => (None, None),
    }
}

/// Parses an optional RFC 3339 field, treating a malformed value as absent.
pub fn lenient_datetime(value: &Value, key: &str) -> Option<DateTime<Utc>> {
    parse_optional_datetime(value.get(key), key).ok().flatten()
}

/// Returns the string at `key`, or an empty string.
pub fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Returns an optional string at `key`.
pub fn optional_text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

/// The answer of an optional read, or `None` when this token cannot see it
/// (403) or the server has no such thing (404).
///
/// Both answers are stable. Any other failure stays an error: a list that
/// comes back empty for one read makes everything on it look new on the next.
pub fn if_readable<T>(read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(ForgeError::Forbidden { .. } | ForgeError::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The longest the reads that only add detail may hold back an answer that is
/// already known. The app gives up on a request after ten seconds.
pub const OPTIONAL_READS: std::time::Duration = std::time::Duration::from_secs(3);

/// When the optional reads of one answer, which starts them now, are over.
pub fn optional_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + OPTIONAL_READS
}

/// An optional read, or `None` when it is not done by `deadline`. A read can
/// otherwise wait a minute for the forge's rate limit alone.
pub async fn optional_read<T>(
    deadline: tokio::time::Instant,
    read: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::time::timeout_at(deadline, read).await.ok()
}

/// Each reviewer's current word, from a forge that lists every review ever
/// submitted.
///
/// An approval, a change request or a dismissal replaces what the same person
/// said before. A later comment or a new review request does not take a
/// verdict back, and someone who only commented keeps one row.
pub fn latest_verdicts(mut history: Vec<ForgeReview>) -> Vec<ForgeReview> {
    let is_verdict = |state| {
        matches!(
            state,
            ForgeReviewState::Approved
                | ForgeReviewState::ChangesRequested
                | ForgeReviewState::Dismissed
        )
    };
    history.sort_by_key(|review| review.submitted_at);
    let mut latest: Vec<ForgeReview> = Vec::new();
    for review in history {
        match latest.iter_mut().find(|kept| kept.author == review.author) {
            Some(kept) => {
                if is_verdict(review.state)
                    || (!is_verdict(kept.state) && review.state != ForgeReviewState::Pending)
                {
                    *kept = review;
                }
            }
            None => latest.push(review),
        }
    }
    latest
}

/// The review state of a PR whose reviewers each have one current word.
pub fn aggregate_review(reviews: &[ForgeReview]) -> ForgeReviewState {
    [
        ForgeReviewState::ChangesRequested,
        ForgeReviewState::Approved,
        ForgeReviewState::Commented,
    ]
    .into_iter()
    .find(|state| reviews.iter().any(|review| review.state == *state))
    .unwrap_or(ForgeReviewState::Pending)
}

/// Fills the aggregate counters and state from a list of checks.
pub fn finish_checks(
    repo: &ForgeRepoRef,
    number: u32,
    head_sha: String,
    checks: Vec<rein_protocol::ForgeCheck>,
) -> ForgeChecks {
    let total = checks.len() as u32;
    let passed = checks
        .iter()
        .filter(|check| check.status.is_success())
        .count() as u32;
    let failed = checks
        .iter()
        .filter(|check| check.status.is_failure())
        .count() as u32;
    let pending = checks
        .iter()
        .filter(|check| check.status.is_pending())
        .count() as u32;
    let state = if total == 0 {
        ForgeChecksState::Unknown
    } else if failed > 0 {
        ForgeChecksState::Failing
    } else if pending > 0 {
        ForgeChecksState::Pending
    } else if passed == total {
        ForgeChecksState::Passing
    } else {
        ForgeChecksState::Unknown
    };
    ForgeChecks {
        repo: repo.clone(),
        number,
        head_sha,
        state,
        total,
        passed,
        failed,
        pending,
        checks,
        rerun: crate::rerun_support(repo.forge),
        updated_at: Utc::now(),
    }
}

/// Splits a commit message into its title and the rest.
pub fn split_message(message: &str) -> (String, Option<String>) {
    let message = message.trim_end();
    match message.split_once('\n') {
        Some((title, rest)) => {
            let rest = rein_protocol::trim_message(rest);
            (
                title.trim().to_owned(),
                (!rest.is_empty()).then(|| rest.to_owned()),
            )
        }
        None => (message.trim().to_owned(), None),
    }
}

/// Maps a commit in the GitHub/Gitea/Forgejo shape
/// (`{sha, html_url, commit: {message, author: {name, date}}, author: {login}}`).
pub fn map_commit_gh_like(value: &Value) -> Option<rein_protocol::ForgeCommit> {
    let sha = optional_text(value, "sha")?;
    let (title, body) = split_message(&text(&value["commit"], "message"));
    let author = optional_text(&value["commit"]["author"], "name")
        .or_else(|| optional_text(&value["author"], "login"))
        .unwrap_or_default();
    Some(rein_protocol::ForgeCommit {
        sha,
        title,
        body,
        author,
        author_login: optional_text(&value["author"], "login"),
        authored_at: parse_optional_datetime(value["commit"]["author"].get("date"), "date")
            .ok()
            .flatten(),
        web_url: optional_text(value, "html_url"),
    })
}

/// Whether `name` matches a Gitea/Forgejo required-check pattern.
///
/// An invalid or unsupported pattern matches nothing here;
/// [`mark_required`] decides what such a rule means for the whole list.
#[cfg(test)]
fn context_matches(pattern: &str, name: &str) -> bool {
    RequiredPattern::glob(pattern).matches(name)
}

/// How the forge names required checks in its branch rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequiredSyntax {
    /// Exact check names (GitHub branch protection and rulesets).
    Exact,
    /// Glob patterns, compiled as Gitea and Forgejo compile them (gobwas/glob
    /// with no separator).
    Glob,
}

/// One compiled required-check rule.
enum RequiredPattern {
    Exact(String),
    /// Every alternative after brace expansion.
    Glob(Vec<Vec<GlobToken>>),
    /// The forge would not compile it either, so it gates nothing.
    Invalid,
    /// Valid on the forge, but this matcher cannot evaluate it faithfully.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
enum GlobToken {
    Literal(char),
    AnyChar,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl GlobToken {
    fn matches_char(&self, value: char) -> bool {
        match self {
            Self::Literal(expected) => *expected == value,
            Self::AnyChar => true,
            Self::Star => false,
            Self::Class { negated, ranges } => {
                ranges
                    .iter()
                    .any(|(low, high)| (*low..=*high).contains(&value))
                    != *negated
            }
        }
    }
}

/// Brace expansion is capped so a pattern like `{a,b}{c,d}…` cannot grow
/// without bound; a larger pattern is treated as unsupported.
const MAX_GLOB_ALTERNATIVES: usize = 64;

impl RequiredPattern {
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Exact(exact) => exact == name,
            Self::Glob(alternatives) => {
                let text: Vec<char> = name.chars().collect();
                alternatives
                    .iter()
                    .any(|tokens| glob_matches(tokens, &text))
            }
            Self::Invalid | Self::Unsupported => false,
        }
    }

    /// Compiles a Gitea/Forgejo status-check pattern.
    ///
    /// `*` and `**` match any run of characters, `/` included, `?` matches one
    /// character, `[abc]`, `[a-z]` and `[!…]` match one character of (or not
    /// of) the class, `{a,b}` matches any alternative, and `\` escapes the
    /// next character. `,` and `}` are literal outside braces, and a brace
    /// left open at the end is closed, as gobwas does. Nested braces, an empty
    /// alternative and an alternative with `*` are mis-evaluated by the
    /// gobwas version Gitea ships, so they are reported as unsupported rather
    /// than guessed.
    fn glob(pattern: &str) -> Self {
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = GlobParser {
            chars: &chars,
            at: 0,
            unsupported: false,
        };
        match parser.sequence(false) {
            None => Self::Invalid,
            Some(_) if parser.unsupported => Self::Unsupported,
            Some(alternatives) => Self::Glob(alternatives),
        }
    }
}

struct GlobParser<'a> {
    chars: &'a [char],
    at: usize,
    unsupported: bool,
}

impl GlobParser<'_> {
    fn next(&mut self) -> Option<char> {
        let value = self.chars.get(self.at).copied();
        self.at += 1;
        value
    }

    /// Parses up to the end (or, inside braces, up to `,` or `}`), returning
    /// every expanded alternative. `None` when the pattern is invalid.
    fn sequence(&mut self, in_braces: bool) -> Option<Vec<Vec<GlobToken>>> {
        let mut alternatives: Vec<Vec<GlobToken>> = vec![Vec::new()];
        while let Some(&value) = self.chars.get(self.at) {
            if in_braces && (value == ',' || value == '}') {
                break;
            }
            self.at += 1;
            let token = match value {
                '*' => GlobToken::Star,
                '?' => GlobToken::AnyChar,
                '[' => self.class()?,
                '\\' => match self.next() {
                    Some(escaped) => GlobToken::Literal(escaped),
                    None => continue,
                },
                '{' => {
                    if in_braces {
                        self.unsupported = true;
                        return Some(alternatives);
                    }
                    let options = self.braces()?;
                    let mut expanded = Vec::new();
                    for prefix in &alternatives {
                        for option in &options {
                            let mut joined = prefix.clone();
                            joined.extend(option.iter().cloned());
                            expanded.push(joined);
                        }
                    }
                    if expanded.len() > MAX_GLOB_ALTERNATIVES {
                        self.unsupported = true;
                        return Some(alternatives);
                    }
                    alternatives = expanded;
                    continue;
                }
                other => GlobToken::Literal(other),
            };
            for alternative in &mut alternatives {
                alternative.push(token.clone());
            }
        }
        Some(alternatives)
    }

    /// The options of a `{…}` group, after its opening brace.
    fn braces(&mut self) -> Option<Vec<Vec<GlobToken>>> {
        let mut options = Vec::new();
        loop {
            let option = self.sequence(true)?;
            if self.unsupported {
                return Some(options);
            }
            for alternative in option {
                if alternative.is_empty() || alternative.contains(&GlobToken::Star) {
                    self.unsupported = true;
                }
                options.push(alternative);
            }
            // A brace still open at the end of the pattern is closed.
            if self.next() != Some(',') {
                break;
            }
        }
        Some(options)
    }

    /// A `[…]` class, after its opening bracket.
    fn class(&mut self) -> Option<GlobToken> {
        let negated = self.chars.get(self.at) == Some(&'!');
        if negated {
            self.at += 1;
        }
        let low = *self.chars.get(self.at)?;
        if self.chars.get(self.at + 1) == Some(&'-') {
            let high = *self.chars.get(self.at + 2)?;
            if self.chars.get(self.at + 3) != Some(&']') || high < low {
                return None;
            }
            self.at += 4;
            return Some(GlobToken::Class {
                negated,
                ranges: vec![(low, high)],
            });
        }
        let mut ranges = Vec::new();
        loop {
            let mut value = self.next()?;
            if value == '\\' {
                value = self.next()?;
            } else if value == ']' {
                break;
            }
            ranges.push((value, value));
        }
        (!ranges.is_empty()).then_some(GlobToken::Class { negated, ranges })
    }
}

/// Matches tokens against a name in linear passes: a regex built from the
/// pattern would backtrack per `*`.
fn glob_matches(tokens: &[GlobToken], text: &[char]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut resume = 0usize;
    while t < text.len() {
        match tokens.get(p) {
            Some(GlobToken::Star) => {
                star = Some(p);
                p += 1;
                resume = t;
            }
            Some(token) if token.matches_char(text[t]) => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some(at) => {
                    p = at + 1;
                    resume += 1;
                    t = resume;
                }
                None => return false,
            },
        }
    }
    while tokens.get(p) == Some(&GlobToken::Star) {
        p += 1;
    }
    p == tokens.len()
}

/// Marks each check required or optional by the branch rules, and lists
/// every required rule nothing has reported for yet as an expected, queued
/// check.
///
/// Branch rules name required checks before they exist: a workflow started by
/// another, a slow external CI or a later matrix leg can all be missing from
/// the first reads. Without the placeholder, "every required check passed"
/// would be true while one has not even started.
///
/// An unsupported glob keeps its own pending row even when every reported
/// check passes. A rule the forge itself would not compile gates nothing.
pub fn mark_required(
    checks: &mut Vec<rein_protocol::ForgeCheck>,
    rules: &[String],
    syntax: RequiredSyntax,
) {
    let mut compiled = Vec::new();
    let mut unsupported = false;
    for rule in rules {
        let pattern = match syntax {
            RequiredSyntax::Exact => RequiredPattern::Exact(rule.clone()),
            RequiredSyntax::Glob => RequiredPattern::glob(rule),
        };
        match pattern {
            RequiredPattern::Invalid => {}
            pattern => {
                unsupported |= matches!(pattern, RequiredPattern::Unsupported);
                compiled.push((rule, pattern));
            }
        }
    }
    for check in checks.iter_mut() {
        check.required = Some(
            unsupported
                || compiled
                    .iter()
                    .any(|(_, pattern)| pattern.matches(&check.name)),
        );
    }
    let mut placeholders = Vec::new();
    for (rule, pattern) in &compiled {
        let reported = checks.iter().any(|check| pattern.matches(&check.name));
        let listed = placeholders
            .iter()
            .any(|placeholder: &rein_protocol::ForgeCheck| &&placeholder.name == rule);
        if !reported && !listed {
            placeholders.push(expected_check(rule));
        }
    }
    checks.extend(placeholders);
}

/// A required check the forge has not reported for this commit yet.
fn expected_check(name: &str) -> rein_protocol::ForgeCheck {
    rein_protocol::ForgeCheck {
        name: name.to_owned(),
        status: ForgeCheckStatus::Queued,
        details_url: None,
        description: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
        required: Some(true),
        expected: Some(true),
    }
}

/// Maps one of GitHub's check-run conclusions or statuses.
pub fn github_check_status(status: &str, conclusion: Option<&str>) -> ForgeCheckStatus {
    match conclusion.unwrap_or_default() {
        "success" => return ForgeCheckStatus::Success,
        "failure" => return ForgeCheckStatus::Failure,
        "neutral" => return ForgeCheckStatus::Neutral,
        "cancelled" => return ForgeCheckStatus::Cancelled,
        "skipped" => return ForgeCheckStatus::Skipped,
        "timed_out" => return ForgeCheckStatus::TimedOut,
        "action_required" => return ForgeCheckStatus::ActionRequired,
        _ => {}
    }
    match status {
        "queued" | "requested" | "pending" => ForgeCheckStatus::Queued,
        "in_progress" => ForgeCheckStatus::InProgress,
        // Held by a deployment protection rule, usually until an
        // environment's reviewers approve the job.
        "waiting" => ForgeCheckStatus::ActionRequired,
        "completed" => ForgeCheckStatus::Unknown,
        "success" => ForgeCheckStatus::Success,
        "failure" | "error" => ForgeCheckStatus::Failure,
        _ => ForgeCheckStatus::Unknown,
    }
}

/// Maps a GitLab pipeline or job status.
pub fn gitlab_check_status(status: &str) -> ForgeCheckStatus {
    match status {
        "created" | "pending" | "preparing" | "scheduled" => ForgeCheckStatus::Queued,
        // A canceling job still runs after_script. Its completion time and
        // failure are only final once GitLab reports it canceled.
        "running" | "canceling" => ForgeCheckStatus::InProgress,
        "success" => ForgeCheckStatus::Success,
        "failed" => ForgeCheckStatus::Failure,
        "canceled" | "cancelled" => ForgeCheckStatus::Cancelled,
        "skipped" => ForgeCheckStatus::Skipped,
        "manual" => ForgeCheckStatus::ActionRequired,
        "waiting_for_resource" | "blocked" => ForgeCheckStatus::Queued,
        _ => ForgeCheckStatus::Unknown,
    }
}

/// Maps a Gitea/Forgejo commit status.
pub fn gitea_check_status(status: &str) -> ForgeCheckStatus {
    match status {
        "pending" | "running" => ForgeCheckStatus::InProgress,
        "success" => ForgeCheckStatus::Success,
        "failure" | "error" => ForgeCheckStatus::Failure,
        "warning" => ForgeCheckStatus::Neutral,
        "skipped" => ForgeCheckStatus::Skipped,
        _ => ForgeCheckStatus::Unknown,
    }
}

/// Maps a Bitbucket Cloud build status.
pub fn bitbucket_check_status(status: &str) -> ForgeCheckStatus {
    match status.to_ascii_uppercase().as_str() {
        "SUCCESSFUL" => ForgeCheckStatus::Success,
        "FAILED" => ForgeCheckStatus::Failure,
        "INPROGRESS" => ForgeCheckStatus::InProgress,
        "STOPPED" => ForgeCheckStatus::Cancelled,
        "PENDING" => ForgeCheckStatus::Queued,
        _ => ForgeCheckStatus::Unknown,
    }
}

/// Maps an Azure DevOps PR status.
pub fn azure_check_status(status: &str) -> ForgeCheckStatus {
    match status {
        "succeeded" => ForgeCheckStatus::Success,
        "failed" | "error" => ForgeCheckStatus::Failure,
        "pending" | "queued" => ForgeCheckStatus::Queued,
        "inProgress" | "running" => ForgeCheckStatus::InProgress,
        "notApplicable" => ForgeCheckStatus::Skipped,
        _ => ForgeCheckStatus::Unknown,
    }
}

/// Maps an Azure DevOps policy evaluation status.
pub fn azure_policy_status(status: &str) -> ForgeCheckStatus {
    match status {
        "approved" => ForgeCheckStatus::Success,
        "rejected" | "broken" => ForgeCheckStatus::Failure,
        "queued" => ForgeCheckStatus::Queued,
        "running" => ForgeCheckStatus::InProgress,
        _ => ForgeCheckStatus::Unknown,
    }
}

/// Whether an Azure DevOps thread status means the conversation is resolved.
pub fn azure_thread_resolved(status: &str) -> bool {
    matches!(status, "fixed" | "closed" | "wontFix" | "byDesign")
}

/// Milliseconds between two timestamps, when both exist.
pub fn duration_ms(start: Option<&DateTime<Utc>>, end: Option<&DateTime<Utc>>) -> Option<u64> {
    let start = start?;
    let end = end?;
    let millis = (*end - *start).num_milliseconds();
    (millis >= 0).then_some(millis as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_validation_rejects_traversal() {
        let mut repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "..".into(),
            repo: "api".into(),
        };
        assert!(validate_repo(&repo).is_err());
        repo.owner = "team".into();
        assert!(validate_repo(&repo).is_ok());

        let gitlab = ForgeRepoRef {
            forge: ForgeKind::GitLab,
            base_url: "https://gitlab.com".into(),
            owner: "team/platform".into(),
            repo: "api".into(),
        };
        assert!(validate_repo(&gitlab).is_ok());
        assert_eq!(encode_project_path(&gitlab), "team%2Fplatform%2Fapi");
    }

    #[test]
    fn a_literal_percent_is_a_name_not_an_escape() {
        // A decoded Azure project or repository name can hold `%`: the forge
        // returns `release%20notes` for a repository literally named that.
        // Every segment is percent-encoded before it enters a URL, so it is
        // safe, and validation must not reject it.
        let repo = ForgeRepoRef {
            forge: ForgeKind::AzureDevOps,
            base_url: "https://dev.azure.com/acme".into(),
            owner: "My Project".into(),
            repo: "release%20notes".into(),
        };
        assert!(validate_repo(&repo).is_ok());

        // The checks that keep a segment a single safe path step still hold.
        for segment in ["a/b", "a\\b", "a?b", "a#b", "..", ".", ""] {
            let mut repo = repo.clone();
            repo.repo = segment.into();
            assert!(
                validate_repo(&repo).is_err(),
                "{segment:?} must not be a single path segment"
            );
        }
    }

    #[test]
    fn commit_messages_split_into_title_and_body() {
        assert_eq!(
            split_message("Fix it\n\n    a\n    b\n"),
            ("Fix it".into(), Some("    a\n    b".into()))
        );
        assert_eq!(split_message("Fix it"), ("Fix it".into(), None));
        assert_eq!(
            split_message("Fix it\n\nBecause.\nReally.\n"),
            ("Fix it".into(), Some("Because.\nReally.".into()))
        );
    }

    #[test]
    fn required_patterns_match_exactly_or_by_wildcard() {
        assert!(context_matches("ci/test", "ci/test"));
        assert!(!context_matches("ci/test", "ci/test-2"));
        assert!(context_matches("ci/*", "ci/lint"));
        assert!(context_matches("*-build", "linux-build"));
        assert!(!context_matches("ci/*", "other/lint"));
    }

    #[test]
    fn required_globs_match_as_gitea_compiles_them() {
        // Any number of `*`, matching `/` too (no separator).
        assert!(context_matches("ci/*/build*", "ci/linux/build-x86"));
        assert!(context_matches("ci/*/build*", "ci/a/b/build"));
        assert!(!context_matches("ci/*/build*", "ci/linux/test"));
        assert!(context_matches("**/test", "workflow / job/test"));
        assert!(context_matches("*", "anything at all"));
        // `?` is exactly one character.
        assert!(context_matches("lint-?", "lint-a"));
        assert!(!context_matches("lint-?", "lint-ab"));
        assert!(!context_matches("lint-?", "lint-"));
        // Classes, ranges and negation.
        assert!(context_matches("node-[0-9]", "node-7"));
        assert!(!context_matches("node-[0-9]", "node-x"));
        assert!(context_matches("os-[lm]*", "os-macos"));
        assert!(context_matches("os-[!w]*", "os-linux"));
        assert!(!context_matches("os-[!w]*", "os-windows"));
        // Brace alternatives, and literal `,` and `}` outside braces.
        assert!(context_matches("ci/{lint,test}", "ci/test"));
        assert!(!context_matches("ci/{lint,test}", "ci/build"));
        assert!(context_matches("{a,b}-{x,y}", "b-x"));
        assert!(context_matches("a,b}", "a,b}"));
        // An escape makes a wildcard literal.
        assert!(context_matches(r"ci/\*", "ci/*"));
        assert!(!context_matches(r"ci/\*", "ci/lint"));
        // A pattern Gitea would not compile matches nothing.
        assert!(!context_matches("ci/[", "ci/["));
        // A literal `*` in a name never swallows the pattern's wildcard.
        assert!(context_matches("a*b", "a*b"));
    }

    fn reported(name: &str, status: ForgeCheckStatus) -> rein_protocol::ForgeCheck {
        rein_protocol::ForgeCheck {
            name: name.into(),
            status,
            details_url: None,
            description: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            required: None,
            expected: None,
        }
    }

    fn github_repo() -> ForgeRepoRef {
        ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "o".into(),
            repo: "r".into(),
        }
    }

    #[test]
    fn a_required_check_that_has_not_reported_is_expected_and_pending() {
        let mut checks = vec![reported("build", ForgeCheckStatus::Success)];
        mark_required(
            &mut checks,
            &["build".into(), "test".into()],
            RequiredSyntax::Exact,
        );
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].required, Some(true));
        let test = &checks[1];
        assert_eq!(test.name, "test");
        assert_eq!(test.status, ForgeCheckStatus::Queued);
        assert_eq!(test.required, Some(true));
        assert_eq!(test.expected, Some(true));
        let finished = finish_checks(&github_repo(), 1, "abc".into(), checks);
        assert_eq!(finished.state, ForgeChecksState::Pending);
        assert_eq!(finished.pending, 1);
    }

    #[test]
    fn a_glob_rule_is_expected_once_until_something_matches_it() {
        let mut checks = vec![reported("ci/lint", ForgeCheckStatus::Success)];
        let rules = vec!["deploy/*".to_owned(), "deploy/*".to_owned()];
        mark_required(&mut checks, &rules, RequiredSyntax::Glob);
        assert_eq!(checks.len(), 2, "one placeholder per distinct rule");
        assert_eq!(checks[0].required, Some(false));
        assert_eq!(checks[1].name, "deploy/*");

        let mut checks = vec![reported("deploy/prod", ForgeCheckStatus::Success)];
        mark_required(&mut checks, &rules, RequiredSyntax::Glob);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].required, Some(true));
    }

    #[test]
    fn an_unevaluable_rule_keeps_every_check_gating_and_an_invalid_one_gates_nothing() {
        let mut checks = vec![reported("docs", ForgeCheckStatus::Success)];
        let rules = ["{Lint*,Build}".into(), "{a,{b,c}}".into()];
        mark_required(&mut checks, &rules, RequiredSyntax::Glob);
        assert!(checks.iter().all(|check| check.required == Some(true)));
        for rule in rules {
            assert!(
                checks
                    .iter()
                    .any(|c| c.name == rule && c.expected == Some(true))
            );
        }
        let finished = finish_checks(&github_repo(), 1, "abc".into(), checks);
        assert_eq!(finished.state, ForgeChecksState::Pending);
        assert_eq!(finished.pending, 2);

        let mut checks = vec![reported("ci/lint", ForgeCheckStatus::Success)];
        mark_required(&mut checks, &["ci/[".into()], RequiredSyntax::Glob);
        assert_eq!(checks[0].required, Some(false));
        assert_eq!(checks.len(), 1);
    }

    #[test]
    fn bitbucket_and_azure_states_map_honestly() {
        assert_eq!(
            bitbucket_check_status("SUCCESSFUL"),
            ForgeCheckStatus::Success
        );
        assert_eq!(
            bitbucket_check_status("STOPPED"),
            ForgeCheckStatus::Cancelled
        );
        assert_eq!(
            azure_check_status("inProgress"),
            ForgeCheckStatus::InProgress
        );
        assert_eq!(azure_policy_status("rejected"), ForgeCheckStatus::Failure);
        assert!(azure_thread_resolved("fixed"));
        assert!(azure_thread_resolved("wontFix"));
        assert!(!azure_thread_resolved("active"));
    }

    #[test]
    fn aggregate_state_prefers_failures_then_pending() {
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "o".into(),
            repo: "r".into(),
        };
        let mut checks = finish_checks(&repo, 1, "abc".into(), vec![]);
        assert_eq!(checks.state, ForgeChecksState::Unknown);

        checks.checks.push(rein_protocol::ForgeCheck {
            name: "a".into(),
            status: ForgeCheckStatus::Success,
            details_url: None,
            description: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            required: None,
            expected: None,
        });
        checks.checks.push(rein_protocol::ForgeCheck {
            name: "b".into(),
            status: ForgeCheckStatus::InProgress,
            details_url: None,
            description: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            required: None,
            expected: None,
        });
        let finished = finish_checks(&repo, 1, "abc".into(), checks.checks.clone());
        assert_eq!(finished.state, ForgeChecksState::Pending);
        assert_eq!(finished.pending, 1);

        let mut failing = finished.clone();
        failing.checks[1].status = ForgeCheckStatus::Failure;
        let failed = finish_checks(&repo, 1, "abc".into(), failing.checks);
        assert_eq!(failed.state, ForgeChecksState::Failing);
    }

    #[test]
    fn a_held_or_requested_github_run_has_not_finished() {
        for (status, expected) in [
            ("waiting", ForgeCheckStatus::ActionRequired),
            ("requested", ForgeCheckStatus::Queued),
        ] {
            let mapped = github_check_status(status, None);
            assert_eq!(mapped, expected, "{status}");
            assert!(mapped.is_pending(), "{status}");
        }
    }

    fn review(author: &str, state: ForgeReviewState, day: u32) -> ForgeReview {
        ForgeReview {
            author: author.into(),
            state,
            submitted_at: format!("2026-01-{day:02}T00:00:00Z").parse().ok(),
            body: None,
        }
    }

    #[test]
    fn a_reviewers_newest_verdict_is_the_one_that_counts() {
        use ForgeReviewState::{Approved, ChangesRequested, Commented, Dismissed, Pending};
        for (history, current, aggregate) in [
            (vec![ChangesRequested, Approved], Approved, Approved),
            (
                vec![ChangesRequested, Commented, Approved],
                Approved,
                Approved,
            ),
            (vec![Approved, Commented], Approved, Approved),
            (
                vec![Approved, ChangesRequested],
                ChangesRequested,
                ChangesRequested,
            ),
            (
                vec![ChangesRequested, Pending],
                ChangesRequested,
                ChangesRequested,
            ),
            (vec![ChangesRequested, Dismissed], Dismissed, Pending),
            (vec![Commented, Commented], Commented, Commented),
            (vec![Pending, Commented], Commented, Commented),
        ] {
            let reviews = history
                .iter()
                .zip(1..)
                .map(|(state, day)| review("ana", *state, day))
                .collect();
            let latest = latest_verdicts(reviews);
            assert_eq!(latest.len(), 1, "{history:?}");
            assert_eq!(latest[0].state, current, "{history:?}");
            assert_eq!(aggregate_review(&latest), aggregate, "{history:?}");
        }
    }

    #[test]
    fn one_reviewers_approval_does_not_answer_anothers_request() {
        // Listed out of order: the submission time decides.
        let latest = latest_verdicts(vec![
            review("ana", ForgeReviewState::Approved, 3),
            review("ben", ForgeReviewState::ChangesRequested, 2),
            review("ana", ForgeReviewState::ChangesRequested, 1),
        ]);
        assert_eq!(latest.len(), 2);
        assert_eq!(
            aggregate_review(&latest),
            ForgeReviewState::ChangesRequested
        );
    }
}
