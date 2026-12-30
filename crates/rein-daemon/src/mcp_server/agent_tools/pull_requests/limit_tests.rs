//! Large pull requests and logs against the hub's cap on a built-in tool's
//! result. The hub drops the structured copy of a result over the cap and then
//! cuts its text, which once lost the head commit and the job ids.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_harness::FakeHarness;
use rein_mcp::hub::McpHub;
use rein_mcp::provider::{ToolCallContext, ToolProvider};
use rein_protocol::{
    ForgeAccount, ForgeCheck, ForgeChecksState, ForgeComment, ForgeCommit, ForgeCredentialSource,
    ForgeFileStatus, ForgeLabel, ForgeMergeable, ForgePrState, ForgePrSummary, ForgeReview,
    ForgeReviewComment, HarnessKind, HostId,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::auth::TokenStore;
use crate::forge::ForgeService;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp_server::{AgentToolSettingsStore, OAuthStore};
use crate::pr_links::{ForgePrSource, PrLinkService, ThreadWakeSink};
use crate::threads::{ThreadManager, ThreadManagerOptions};

const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";

/// A credential known by its prefix: once cut, its second half is not.
const FORGE_TOKEN: &str = "ghp_s3cr3tV4lu3s3cr3tV4lu3s3cr3tV4lu3Qz";

/// Text that costs one to four bytes a character, and text JSON has to escape.
const SAMPLES: &[&str] = &["x", "é", "界", "🦀", "\"\\\n", "\u{1}", "a é 界 🦀 \"q\"\n"];

fn now() -> DateTime<Utc> {
    DateTime::UNIX_EPOCH
}

fn widget(base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: base_url.into(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn pull(body: String) -> ForgePullRequest {
    ForgePullRequest {
        summary: ForgePrSummary {
            reviews_incomplete: None,
            repo: widget("https://github.com"),
            number: 42,
            title: "Fix the widget".into(),
            state: ForgePrState::Open,
            author: "alice".into(),
            head_branch: "fix".into(),
            base_branch: "main".into(),
            head_sha: Some(HEAD.into()),
            updated_at: now(),
            merged_at: None,
            closed_at: None,
            web_url: "https://github.com/acme/widget/pull/42".into(),
            checks: ForgeChecksState::Failing,
            review: ForgeReviewState::Pending,
            draft: false,
        },
        body,
        labels: Vec::new(),
        mergeable: ForgeMergeable::Mergeable,
        base_sha: Some("0a1b2c3d4e5f60718293a4b5c6d7e8f901a2b3c4".into()),
        additions: 1,
        deletions: 1,
        changed_files: 1,
        changed_files_known: true,
        line_counts_known: true,
        commits: 1,
        created_at: now(),
        reviewers: Vec::new(),
        merge_commit_sha: None,
    }
}

fn file(name: &str, patch: String) -> ForgeFileDiff {
    ForgeFileDiff {
        path: name.into(),
        previous_path: None,
        status: ForgeFileStatus::Modified,
        additions: 1,
        deletions: 1,
        patch: Some(patch),
        binary: false,
        truncated: false,
    }
}

fn diff(files: Vec<ForgeFileDiff>, has_more: bool) -> ForgeDiffPage {
    ForgeDiffPage {
        repo: widget("https://github.com"),
        number: 42,
        files,
        page: 1,
        per_page: 100,
        has_more,
    }
}

fn check(name: String, status: ForgeCheckStatus, detail: &str) -> ForgeCheck {
    ForgeCheck {
        details_url: Some(format!("https://ci.example/{name}")),
        name,
        status,
        description: Some(detail.into()),
        started_at: None,
        completed_at: None,
        duration_ms: None,
        required: None,
        expected: None,
    }
}

fn checks(checks: Vec<ForgeCheck>) -> ForgeChecks {
    ForgeChecks {
        repo: widget("https://github.com"),
        number: 42,
        head_sha: HEAD.into(),
        state: ForgeChecksState::Failing,
        total: checks.len() as u32,
        passed: 0,
        failed: checks.len() as u32,
        pending: 0,
        checks,
        rerun: rein_forge::rerun_support(ForgeKind::GitHub),
        updated_at: now(),
    }
}

fn commits(count: usize, title: &str) -> ForgeCommits {
    ForgeCommits {
        repo: widget("https://github.com"),
        number: 42,
        commits: (0..count)
            .map(|index| ForgeCommit {
                sha: format!("{index:040x}"),
                title: title.into(),
                body: None,
                author: "alice".into(),
                author_login: None,
                authored_at: None,
                web_url: None,
            })
            .collect(),
        truncated: false,
    }
}

fn comment(id: usize, body: &str) -> ForgeComment {
    ForgeComment {
        comment_id: format!("c{id}"),
        author: "bob".into(),
        body: body.into(),
        created_at: now(),
        updated_at: None,
        web_url: None,
    }
}

fn thread(id: &str, comments: usize, body: &str) -> ForgeReviewThread {
    ForgeReviewThread {
        thread_id: id.into(),
        path: "src/lib.rs".into(),
        line: Some(3),
        side: ForgeDiffSide::Right,
        resolved: false,
        outdated: false,
        comments: (0..comments)
            .map(|index| ForgeReviewComment {
                comment_id: format!("{id}-{index}"),
                thread_id: Some(id.into()),
                author: "bob".into(),
                body: body.into(),
                created_at: now(),
                updated_at: None,
                web_url: None,
                path: "src/lib.rs".into(),
                line: Some(3),
                side: ForgeDiffSide::Right,
                in_reply_to: None,
            })
            .collect(),
    }
}

fn discussion(
    threads: Vec<ForgeReviewThread>,
    comments: Vec<ForgeComment>,
    reviews: Vec<ForgeReview>,
) -> ForgeCommentPage {
    ForgeCommentPage {
        repo: widget("https://github.com"),
        number: 42,
        comments,
        threads,
        reviews,
        has_more: false,
    }
}

fn request(arguments: Value) -> ReadRequest {
    ReadRequest::parse(&arguments).expect("arguments")
}

/// `result` stays whole: the hub's own measure and the stricter size on the
/// wire, where the text is escaped again, are both under the cap.
fn assert_fits(result: &CallToolResult) {
    let structured = serde_json::to_vec(&result.structured_content)
        .unwrap()
        .len();
    let measured = structured + result.text_bytes();
    assert!(measured <= PROVIDER_MAX_OUTPUT_BYTES, "hub: {measured}");
    let wire = serde_json::to_vec(result).unwrap().len();
    assert!(wire <= PROVIDER_MAX_OUTPUT_BYTES, "wire: {wire}");
}

fn read(pr: &ForgePullRequest, arguments: Value, found: &Found) -> Value {
    let result = read_result(pr, false, &request(arguments), found);
    assert_fits(&result);
    result.structured_content.expect("structured")
}

/// Hands out one prepared result, so that the real hub applies its cap.
struct Canned(CallToolResult);

#[async_trait]
impl ToolProvider for Canned {
    fn namespace(&self) -> &str {
        rein_mcp::HUB_SERVER_NAME
    }

    async fn list_tools(&self, _scope: &McpScope) -> Vec<ToolDefinition> {
        vec![ToolDefinition::new(
            "canned",
            None,
            json!({"type": "object"}),
        )]
    }

    async fn call_tool(
        &self,
        _tool: &str,
        _arguments: Value,
        _context: &ToolCallContext,
    ) -> Result<CallToolResult, ToolError> {
        Ok(self.0.clone())
    }
}

async fn through_the_hub(result: &CallToolResult) -> CallToolResult {
    let host = HostId::new("host_box");
    let hub = Arc::new(
        McpHub::open(
            host.clone(),
            Arc::new(rein_mcp::registry::MemoryRegistry::new()),
            Arc::new(rein_mcp::secrets::MemorySecretStore::new()),
            rein_mcp::upstream::UpstreamLimits::default(),
        )
        .await
        .expect("hub"),
    );
    hub.register_provider(Arc::new(Canned(result.clone())));
    let scope = McpScope::harness(HarnessKind::ClaudeCode, host, Some(ThreadId::new("th_1")));
    let context = ToolCallContext::new(scope.clone(), "rein", Duration::from_secs(30));
    hub.call_tool(&scope, "rein__canned", json!({}), &context)
        .await
        .expect("call")
}

// ---------------------------------------------------------------------------
// pull_request_read
// ---------------------------------------------------------------------------

/// Regression (R001): the head commit, `head_changed` and the warning were at
/// the end of the text and in the structured copy, and both were cut.
#[tokio::test]
async fn a_huge_pull_request_keeps_its_head_and_warning_through_the_hub() {
    for sample in SAMPLES {
        let long = sample.repeat(2_000);
        let mut pr = pull(sample.repeat(30_000));
        pr.summary.title = long.clone();
        pr.summary.head_branch = long.clone();
        pr.labels = (0..200)
            .map(|_| ForgeLabel {
                name: long.clone(),
                color: None,
            })
            .collect();
        let review = ForgeReview {
            author: "carol".into(),
            state: ForgeReviewState::ChangesRequested,
            submitted_at: None,
            body: Some(long.clone()),
        };
        let found = Found {
            discussion: Some(Ok(discussion(
                vec![thread("T1", 50, &long)],
                (0..50).map(|id| comment(id, &long)).collect(),
                vec![review],
            ))),
            checks: Some(Ok(checks(
                (0..300)
                    .map(|_| check(long.clone(), ForgeCheckStatus::Failure, &long))
                    .collect(),
            ))),
            changes: Some(Ok(diff(
                (0..20).map(|_| file(&long, long.clone())).collect(),
                true,
            ))),
            commits: Some(Ok(commits(500, &long))),
        };
        let asked = request(json!({
            "include": ["discussion", "checks", "changes", "diff", "commits"]
        }));
        let result = read_result(&pr, true, &asked, &found);
        assert_fits(&result);
        let passed = through_the_hub(&result).await;
        assert_eq!(passed, result, "the hub cut a read of {sample:?}");

        let text = passed.text_output();
        let start = format!(
            r#"{{"repository":"acme/widget","number":42,"head_sha":"{HEAD}","head_changed":true,"note":"Someone pushed"#
        );
        assert!(text.starts_with(&start), "{}", &text[..200]);
        let value = passed.structured_content.expect("structured");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
        assert_eq!(value["pull_request"]["head_sha"], HEAD);
        // Every part has something to read, and says how to read the rest.
        for (part, rows) in [
            ("discussion", "items"),
            ("checks", "checks"),
            ("changes", "files"),
            ("commits", "commits"),
        ] {
            assert!(
                !value[part][rows].as_array().unwrap().is_empty(),
                "{part} is empty for {sample:?}"
            );
        }
        for argument in [
            "body_offset",
            "discussion_page",
            "checks_offset",
            "commits_offset",
            "files_page",
        ] {
            assert!(
                value["next"][argument].is_u64(),
                "no {argument}: {sample:?}"
            );
        }
    }
}

#[test]
fn a_part_that_fails_with_a_long_message_does_not_push_out_the_rest() {
    let message = "é".repeat(200_000);
    let found = Found {
        discussion: Some(Err(message.clone())),
        checks: Some(Err(message.clone())),
        changes: Some(Err(message.clone())),
        commits: Some(Err(message)),
    };
    let value = read(&pull(String::new()), json!({}), &found);
    assert_eq!(value["head_sha"], HEAD);
    for part in ["discussion", "checks", "changes", "commits"] {
        assert!(value[part]["error"].as_str().unwrap().starts_with("éé"));
    }
}

#[test]
fn the_pages_of_one_files_patch_add_up_to_the_patch() {
    for sample in SAMPLES {
        let patch = format!("@@ -1 +1 @@\n{}end", sample.repeat(60_000));
        let found = Found {
            changes: Some(Ok(diff(vec![file("big.lock", patch.clone())], false))),
            ..Found::default()
        };
        let mut seen = String::new();
        let mut offset = json!(0);
        for _ in 0..100 {
            let value = read(
                &pull(sample.repeat(30_000)),
                json!({"path": "big.lock", "patch_offset": offset}),
                &found,
            );
            assert_eq!(value["head_sha"], HEAD);
            let row = &value["changes"]["files"][0];
            let page = row["patch"].as_str().unwrap();
            assert!(!page.is_empty(), "a page always gets on");
            seen.push_str(page);
            let next = value["next"]["patch_offset"].clone();
            assert_eq!(next.is_null(), row["patch_truncated"].is_null());
            if next.is_null() {
                break;
            }
            assert_eq!(next, json!(seen.len()));
            offset = next;
        }
        assert!(seen == patch, "the pages of {sample:?} lost something");
    }
}

#[test]
fn every_file_of_a_page_is_reached_and_a_big_one_does_not_hide_the_next() {
    let files: Vec<ForgeFileDiff> = (0..20)
        .map(|index| {
            let size = if index == 3 { 100_000 } else { 1_500 };
            file(
                &format!("src/{index}.rs"),
                format!("@@ {index} @@\n{}", "界".repeat(size)),
            )
        })
        .collect();
    let found = Found {
        changes: Some(Ok(diff(files.clone(), true))),
        ..Found::default()
    };
    let mut seen = Vec::new();
    let mut offset = json!(0);
    for _ in 0..50 {
        let value = read(
            &pull(String::new()),
            json!({"include": ["diff"], "files_offset": offset}),
            &found,
        );
        assert_eq!(value["changes"]["has_more"], true);
        for row in value["changes"]["files"].as_array().unwrap() {
            let whole = files[seen.len()].patch.as_deref().unwrap();
            let shown = row["patch"].as_str().unwrap();
            assert!(!shown.is_empty() && whole.starts_with(shown));
            if shown.len() < whole.len() {
                assert_eq!(row["patch_truncated"], true);
                assert_eq!(row["patch_next_offset"], json!(shown.len()));
            }
            seen.push(row["path"].as_str().unwrap().to_owned());
        }
        if value["next"]["files_page"] == 2 {
            assert!(value["next"]["files_offset"].is_null());
            break;
        }
        assert_eq!(value["next"]["files_page"], 1);
        offset = value["next"]["files_offset"].clone();
        assert_eq!(offset, json!(seen.len()));
    }
    let expected: Vec<String> = files.into_iter().map(|file| file.path).collect();
    assert_eq!(seen, expected);
}

#[test]
fn checks_commits_and_the_description_continue_where_they_stopped() {
    let body = "Ünïcode 界\n".repeat(20_000);
    let pr = pull(body.clone());
    let found = Found {
        checks: Some(Ok(checks(
            (0..400)
                .map(|index| {
                    let status = if index == 399 {
                        ForgeCheckStatus::Failure
                    } else {
                        ForgeCheckStatus::Success
                    };
                    check(format!("検査-{index}"), status, "説明")
                })
                .collect(),
        ))),
        commits: Some(Ok(commits(400, "修正"))),
        ..Found::default()
    };
    for (part, key, argument) in [
        ("checks", "name", "checks_offset"),
        ("commits", "sha", "commits_offset"),
    ] {
        let mut seen = Vec::new();
        let mut offset = json!(0);
        for _ in 0..400 {
            let mut arguments = json!({"include": ["checks", "commits"]});
            arguments[argument] = offset;
            let value = read(&pr, arguments, &found);
            for row in value[part][part].as_array().unwrap() {
                seen.push(row[key].as_str().unwrap().to_owned());
            }
            offset = value["next"][argument].clone();
            if offset.is_null() {
                break;
            }
        }
        if part == "checks" {
            assert_eq!(seen[0], "検査-399", "the failure is on the first page");
        }
        assert_eq!(seen.len(), 400, "{part}");
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 400, "{part} repeated a row");
    }

    let mut seen = String::new();
    for _ in 0..100 {
        let value = read(
            &pr,
            json!({"include": [], "body_offset": seen.len()}),
            &Found::default(),
        );
        seen.push_str(value["pull_request"]["body"].as_str().unwrap());
        if value["next"]["body_offset"].is_null() {
            break;
        }
    }
    assert!(seen == body, "the description lost something");
}

#[test]
fn every_comment_of_a_long_discussion_is_on_some_page() {
    let body = "界".repeat(3_000);
    let page = discussion(
        vec![thread("T1", 60, &body), thread("T2", 1, "short")],
        (0..30).map(|id| comment(id, &body)).collect(),
        Vec::new(),
    );
    let found = Found {
        discussion: Some(Ok(page)),
        ..Found::default()
    };
    let mut seen = Vec::new();
    let mut number = json!(1);
    for _ in 0..200 {
        // The boundaries stay put when later pages ask for less.
        let value = read(
            &pull(String::new()),
            json!({"include": ["discussion"], "discussion_page": number}),
            &found,
        );
        for item in value["discussion"]["items"].as_array().unwrap() {
            match item["comments"].as_array() {
                Some(comments) => {
                    assert!(item["thread_id"].is_string(), "a split thread keeps its id");
                    seen.extend(comments.iter().map(|comment| comment["comment_id"].clone()));
                }
                None => seen.push(item["comment_id"].clone()),
            }
        }
        number = value["next"]["discussion_page"].clone();
        if number.is_null() {
            break;
        }
    }
    let mut seen: Vec<String> = seen
        .into_iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(seen.len(), 91);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 91);
}

#[test]
fn a_small_pull_request_is_whole_and_names_no_next_page() {
    let found = Found {
        discussion: Some(Ok(discussion(
            vec![thread("T1", 2, "Why?")],
            Vec::new(),
            Vec::new(),
        ))),
        checks: Some(Ok(checks(Vec::new()))),
        changes: Some(Ok(diff(vec![file("a.rs", "@@".into())], false))),
        commits: None,
    };
    let value = read(&pull("Fixes it.".into()), json!({}), &found);
    assert!(value["next"].is_null());
    assert!(value["note"].is_null());
    assert_eq!(value["head_changed"], false);
    assert_eq!(value["pull_request"]["body"], "Fixes it.");
    assert_eq!(value["changes"]["has_more"], false);
}

#[test]
fn a_draft_the_forge_did_not_make_is_a_partial_success() {
    let mut pr = pull("Fixes it.".into());
    pr.summary.repo.forge = ForgeKind::GitCafe;

    let missed = created_result(&pr, true, None);
    assert!(!missed.is_error, "the pull request exists");
    let value = missed.structured_content.as_ref().unwrap();
    assert_eq!(value["pull_request"]["number"], 42);
    assert_eq!(value["pull_request"]["url"], pr.summary.web_url);
    assert_eq!(value["pull_request"]["state"], "open");
    assert_eq!(value["linked"], true);
    let error = value["draft_error"].as_str().expect("a draft error");
    assert!(error.contains("do not create it again"), "{error}");
    assert!(error.contains("GitCafe"), "{error}");
    // A client that reads only the text learns the same.
    let text = serde_json::to_value(&missed.content).unwrap().to_string();
    assert!(text.contains(error), "{text}");
    assert!(text.contains(&pr.summary.web_url), "{text}");

    // Both later steps can fail, and neither hides the other.
    let both = created_result(&pr, true, Some("no such thread".into()));
    let value = both.structured_content.unwrap();
    assert!(value["draft_error"].is_string());
    assert_eq!(value["link_error"], "no such thread");

    let ready = created_result(&pr, false, None).structured_content.unwrap();
    assert!(ready["draft_error"].is_null(), "no draft was asked for");
    pr.summary.state = ForgePrState::Draft;
    pr.summary.draft = true;
    let drafted = created_result(&pr, true, None).structured_content.unwrap();
    assert!(drafted["draft_error"].is_null());
    assert_eq!(drafted["pull_request"]["state"], "draft");
}

#[test]
fn one_file_is_read_alone_unless_more_is_asked_for() {
    assert_eq!(request(json!({"path": "a.rs"})).parts, Parts::default());
    assert!(
        request(json!({"path": "a.rs", "include": ["checks"]}))
            .parts
            .checks
    );
    assert!(request(json!({})).parts.discussion);
    for bad in [
        json!({"patch_offset": 5}),
        json!({"path": "a.rs", "patch_offset": -1}),
        json!({"checks_offset": "3"}),
    ] {
        assert!(ReadRequest::parse(&bad).is_err(), "{bad}");
    }
}

/// ASCII text whose character `at` is in the middle of `secret`.
fn straddling(at: usize, secret: &str) -> String {
    let before = "x".repeat(at - secret.len() / 2 - 1);
    format!("{before} {secret} {}", "y".repeat(60_000))
}

/// No piece of `secret` is in `value`, not even half of it.
fn assert_hidden(value: &Value, secret: &str) {
    let text = value.to_string();
    for start in 0..=secret.len() - 8 {
        let piece = &secret[start..start + 8];
        assert!(!text.contains(piece), "{piece} of a secret was shown");
    }
}

/// Reads a text to its end by following `next`, checking every page.
fn read_all(
    pr: &ForgePullRequest,
    found: &Found,
    arguments: &Value,
    cursor: &str,
    text: &str,
    secret: &str,
) -> String {
    let mut seen = String::new();
    let mut arguments = arguments.clone();
    for _ in 0..100 {
        let value = read(pr, arguments.clone(), found);
        assert_hidden(&value, secret);
        seen.push_str(value.pointer(text).and_then(Value::as_str).expect("a page"));
        let next = value["next"][cursor].clone();
        if next.is_null() {
            return seen;
        }
        assert_eq!(next, json!(seen.len()));
        arguments[cursor] = next;
    }
    panic!("the pages of {text} do not end");
}

/// Regression (P0 R2): pages were cut from the raw text and redacted after, so
/// a secret across a boundary was shown in two halves that no rule matches.
#[test]
fn a_secret_across_a_page_boundary_stays_masked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tokens = TokenStore::new(dir.path());
    // The owner's token has no prefix, so neither half of it is recognised.
    let owner = tokens.load_or_create().expect("owner token");
    let redactor = Redactor::new();
    redactor.set_owner_token(&tokens);

    let plain = "x".repeat(100_000);
    let body_arguments = json!({"include": []});
    let patch_arguments = json!({"path": "big.lock"});
    let patched = |patch: String| Found {
        changes: Some(Ok(diff(vec![file("big.lock", patch)], false))),
        ..Found::default()
    };
    for secret in [owner.as_str(), FORGE_TOKEN] {
        // The description.
        let first = read(
            &pull(plain.clone()),
            body_arguments.clone(),
            &Found::default(),
        );
        let cut = first["next"]["body_offset"].as_u64().expect("a cut") as usize;
        let raw = straddling(cut, secret);
        let at = raw.find(secret).unwrap();
        assert!((at + 1..at + secret.len()).contains(&cut));
        let shown = raw.replace(secret, "[redacted]");
        let pr = redacted_pull(&redactor, pull(raw));
        let seen = read_all(
            &pr,
            &Found::default(),
            &body_arguments,
            "body_offset",
            "/pull_request/body",
            secret,
        );
        assert!(seen == shown, "the description lost something");
        // An offset into the middle of the raw secret does not reach it.
        let value = read(
            &pr,
            json!({"include": [], "body_offset": cut}),
            &Found::default(),
        );
        assert_hidden(&value, secret);

        // One file's patch.
        let pr = pull(String::new());
        let first = read(&pr, patch_arguments.clone(), &patched(plain.clone()));
        let cut = first["next"]["patch_offset"].as_u64().expect("a cut") as usize;
        let raw = straddling(cut, secret);
        let shown = raw.replace(secret, "[redacted]");
        let found = patched(raw).redacted(&redactor);
        let seen = read_all(
            &pr,
            &found,
            &patch_arguments,
            "patch_offset",
            "/changes/files/0/patch",
            secret,
        );
        assert!(seen == shown, "the patch lost something");
        let value = read(
            &pr,
            json!({"path": "big.lock", "patch_offset": cut}),
            &found,
        );
        assert_hidden(&value, secret);

        // The same patch in the list of files, which has its own limit.
        let found = patched(straddling(PATCH_WEIGHT / 2, secret)).redacted(&redactor);
        let value = read(&pr, json!({"include": ["diff"]}), &found);
        assert_eq!(value["changes"]["files"][0]["patch_truncated"], true);
        assert_hidden(&value, secret);
    }
}

#[test]
fn a_secret_where_a_field_is_clipped_stays_masked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tokens = TokenStore::new(dir.path());
    let owner = tokens.load_or_create().expect("owner token");
    let redactor = Redactor::new();
    redactor.set_owner_token(&tokens);
    // Where `clip` stops in ASCII text of a field with this weight.
    let clipped = |weight: usize| (weight - 100) / 2;

    for secret in [owner.as_str(), FORGE_TOKEN] {
        let body = straddling(COMMENT_CHARS, secret);
        let review = ForgeReview {
            author: "carol".into(),
            state: ForgeReviewState::ChangesRequested,
            submitted_at: None,
            body: Some(body.clone()),
        };
        let name = straddling(clipped(NAME_WEIGHT), secret);
        let mut failed = check(name.clone(), ForgeCheckStatus::Failure, "");
        failed.description = Some(straddling(300, secret));
        failed.details_url = Some(straddling(clipped(URL_WEIGHT), secret));
        let mut changed = file(&straddling(clipped(PATH_WEIGHT), secret), String::new());
        changed.previous_path = Some(changed.path.clone());
        let found = Found {
            discussion: Some(Ok(discussion(
                vec![thread("T1", 1, &body)],
                vec![comment(1, &body)],
                vec![review],
            ))),
            checks: Some(Ok(checks(vec![failed]))),
            changes: Some(Ok(diff(vec![changed], false))),
            commits: Some(Ok(commits(1, &name))),
        }
        .redacted(&redactor);

        let Some(Ok(page)) = &found.discussion else {
            unreachable!("the discussion was given");
        };
        let items = discussion_items(page);
        assert_eq!(items.len(), 3);
        for item in &items {
            assert_hidden(item, secret);
            assert!(item.to_string().contains("[redacted]"));
        }

        let mut pr = pull(String::new());
        pr.summary.title = straddling(clipped(2 * NAME_WEIGHT), secret);
        pr.summary.head_branch = name;
        pr.labels = vec![ForgeLabel {
            name: straddling(clipped(200), secret),
            color: None,
        }];
        let pr = redacted_pull(&redactor, pr);
        let value = read(
            &pr,
            json!({"include": ["checks", "changes", "commits"]}),
            &found,
        );
        assert_hidden(&value, secret);

        let message = straddling(clipped(MESSAGE_WEIGHT), secret);
        let found = Found {
            discussion: Some(Err(message.clone())),
            checks: Some(Err(message.clone())),
            changes: Some(Err(message.clone())),
            commits: Some(Err(message)),
        }
        .redacted(&redactor);
        assert_hidden(&read(&pr, json!({}), &found), secret);
    }
}

/// `[redacted]` can be longer than what it replaces, so a page that was filled
/// first and redacted after could outgrow the hub's cap.
#[test]
fn redaction_that_makes_a_text_longer_keeps_the_budget_and_the_cursors() {
    let redactor = Redactor::new();
    let raw = "ATBB ".repeat(40_000);
    let shown = "[redacted] ".repeat(40_000);
    let pr = redacted_pull(&redactor, pull(raw.clone()));
    // `read` checks the size of every page.
    let body = read_all(
        &pr,
        &Found::default(),
        &json!({"include": []}),
        "body_offset",
        "/pull_request/body",
        FORGE_TOKEN,
    );
    assert!(body == shown, "the description lost something");
    let found = Found {
        changes: Some(Ok(diff(vec![file("big.lock", raw)], false))),
        ..Found::default()
    }
    .redacted(&redactor);
    let patch = read_all(
        &pr,
        &found,
        &json!({"path": "big.lock"}),
        "patch_offset",
        "/changes/files/0/patch",
        FORGE_TOKEN,
    );
    assert!(patch == shown, "the patch lost something");
}

#[test]
fn the_merge_tool_says_that_optional_checks_block_too() {
    let tools = definitions();
    let merge = tools
        .iter()
        .find(|tool| tool.name == "pull_request_merge")
        .unwrap();
    let description = merge.description.as_deref().unwrap();
    assert!(description.contains("any failing or unfinished check, even an optional one"));
}

// ---------------------------------------------------------------------------
// ci_logs and ci_rerun
// ---------------------------------------------------------------------------

fn job(id: usize, name: String, status: ForgeCheckStatus) -> CiJob {
    CiJob {
        job_id: Some(id.to_string()),
        details_url: Some(format!("https://ci.example/{id}")),
        name,
        status,
    }
}

fn log_request(job_id: Option<&str>, skip_bytes: usize, jobs_offset: usize) -> LogRequest {
    LogRequest {
        job_id: job_id.map(Into::into),
        lines: MAX_LOG_LINES as usize,
        skip_bytes,
        jobs_offset,
    }
}

/// Regression (R008): the job ids, the errors and `truncated` were only in the
/// structured copy, which the hub drops from a large result.
#[tokio::test]
async fn huge_logs_keep_job_ids_errors_and_flags_through_the_hub() {
    for sample in SAMPLES {
        let long = sample.repeat(3_000);
        // The failed jobs come last from the forge.
        let mut all: Vec<CiJob> = (0..400)
            .map(|id| job(id, format!("ok-{id}-{long}"), ForgeCheckStatus::Success))
            .collect();
        all.extend((9_001..=9_003).map(|id| {
            let name = format!("failed-{id}-{long}");
            job(id, name, ForgeCheckStatus::Failure)
        }));
        let jobs = CiJobs {
            head_sha: HEAD.into(),
            jobs: all,
        };
        let line = sample.replace('\n', " ").repeat(20);
        let log = format!(
            "{}##[error]boom {line}\n{}",
            format!("{line}\n").repeat(3_000),
            format!("clean up {line}\n").repeat(3_000)
        );
        let picked = pick_jobs(&jobs, None, None).unwrap();
        assert_eq!(picked.len(), 3);
        let logs: Vec<ReadLog<'_>> = picked
            .into_iter()
            .map(|job| ReadLog {
                job,
                log: Ok(CiLog {
                    text: log.clone(),
                    truncated: false,
                }),
            })
            .collect();
        let result = logs_result("acme/widget#42", &jobs, &logs, &log_request(None, 0, 0));
        assert_fits(&result);
        let passed = through_the_hub(&result).await;
        assert_eq!(passed, result, "the hub cut a log of {sample:?}");

        let text = passed.text_output();
        assert!(text.starts_with(&format!("acme/widget#42 at head {HEAD}")));
        let first_log = text.find("== log of ").expect("a log");
        let value = passed.structured_content.expect("structured");
        assert_eq!(value["head_sha"], HEAD);
        assert_eq!(value["jobs_total"], 403);
        assert!(value["next"]["jobs_offset"].is_u64());
        for (index, id) in ["9001", "9002", "9003"].into_iter().enumerate() {
            let row = &value["logs"][index];
            assert_eq!(row["job_id"], id);
            assert_eq!(value["jobs"][index]["job_id"], id, "failures are first");
            assert_eq!(row["truncated"], true);
            assert!(row["errors"][0].as_str().unwrap().starts_with("boom"));
            assert!(!row["log"].as_str().unwrap().is_empty());
            // The text says the same, before any log.
            let skip = row["next_skip_bytes"].as_u64().expect("where to go on");
            for said in [
                format!("(job {id}, failure)"),
                format!("job_id {id} and skip_bytes {skip}"),
            ] {
                let at = text.find(&said).unwrap_or_else(|| panic!("no {said}"));
                assert!(at < first_log, "{said} is behind a log");
            }
        }
        assert!(text.find("error: boom").unwrap() < first_log);
    }
}

#[test]
fn the_pages_of_a_log_add_up_from_its_end() {
    let jobs = CiJobs {
        head_sha: HEAD.into(),
        jobs: vec![job(7, "test".into(), ForgeCheckStatus::Failure)],
    };
    for text in [
        "a é 界 🦀 \"quoted\"\n".repeat(9_000),
        // One line far longer than an answer.
        "界".repeat(80_000),
        "\n".repeat(50_000),
    ] {
        let logs = [ReadLog {
            job: &jobs.jobs[0],
            log: Ok(CiLog {
                text: text.clone(),
                truncated: false,
            }),
        }];
        let mut seen = String::new();
        for _ in 0..100 {
            let asked = log_request(Some("7"), seen.len(), 0);
            let result = logs_result("acme/widget#42", &jobs, &logs, &asked);
            assert_fits(&result);
            let value = result.structured_content.unwrap();
            let row = &value["logs"][0];
            let page = row["log"].as_str().unwrap();
            assert!(!page.is_empty(), "a page always gets on");
            seen.insert_str(0, page);
            assert_eq!(row["truncated"], !row["next_skip_bytes"].is_null());
            if row["next_skip_bytes"].is_null() {
                break;
            }
            assert_eq!(row["next_skip_bytes"], json!(seen.len()));
        }
        assert!(seen == text, "the pages of a log lost something");
    }
}

#[test]
fn every_job_id_is_on_some_page_of_the_list() {
    let jobs = CiJobs {
        head_sha: HEAD.into(),
        jobs: (0..1_000)
            .map(|id| job(id, format!("ビルド {id}"), ForgeCheckStatus::Success))
            .collect(),
    };
    let mut seen = Vec::new();
    let mut offset = 0;
    for _ in 0..200 {
        let result = logs_result("acme/widget#42", &jobs, &[], &log_request(None, 0, offset));
        assert_fits(&result);
        assert!(!result.is_error, "no failed job is not an error");
        let value = result.structured_content.unwrap();
        for row in value["jobs"].as_array().unwrap() {
            seen.push(row["job_id"].as_str().unwrap().parse::<usize>().unwrap());
        }
        match value["next"]["jobs_offset"].as_u64() {
            Some(next) => offset = next as usize,
            None => break,
        }
    }
    assert_eq!(seen, (0..1_000).collect::<Vec<_>>());
}

#[test]
fn a_log_the_forge_cut_and_one_it_refused_both_say_so() {
    let jobs = CiJobs {
        head_sha: HEAD.into(),
        jobs: vec![
            job(1, "cut".into(), ForgeCheckStatus::Failure),
            job(2, "gone".into(), ForgeCheckStatus::Failure),
        ],
    };
    let refused = ReadLog {
        job: &jobs.jobs[1],
        log: Err("é".repeat(100_000)),
    };
    let asked = log_request(None, 0, 0);
    let result = logs_result(
        "acme/widget#42",
        &jobs,
        std::slice::from_ref(&refused),
        &asked,
    );
    assert_fits(&result);
    assert!(result.is_error, "nothing could be read");

    let cut = ReadLog {
        job: &jobs.jobs[0],
        log: Ok(CiLog {
            text: "the end".into(),
            truncated: true,
        }),
    };
    let result = logs_result("acme/widget#42", &jobs, &[cut, refused], &asked);
    assert_fits(&result);
    assert!(!result.is_error);
    assert!(result.text_output().contains("longer than rein reads"));
    let value = result.structured_content.unwrap();
    assert_eq!(value["logs"][0]["truncated"], true);
    assert!(value["logs"][0]["next_skip_bytes"].is_null());
    assert_eq!(value["logs"][1]["job_id"], "2");
    assert!(value["logs"][1]["error"].as_str().unwrap().starts_with("é"));
}

#[test]
fn only_the_newest_errors_are_kept_and_the_rest_are_counted() {
    let text: String = (0..50)
        .map(|index| format!("##[error]e{index}\n"))
        .collect();
    let (errors, omitted) = error_lines(&text, 10_000);
    assert_eq!((errors.len(), omitted), (20, 30));
    assert_eq!((errors[0].as_str(), errors[19].as_str()), ("e30", "e49"));
    let (errors, omitted) = error_lines(&text, 60);
    assert_eq!(
        (errors, omitted),
        (vec!["e48".to_owned(), "e49".to_owned()], 48)
    );
}

#[test]
fn a_rerun_says_that_github_repeats_whole_suites() {
    assert!(rerun_scope(ForgeKind::GitHub).contains("every check suite"));
    assert!(rerun_scope(ForgeKind::GitLab).contains("failed jobs"));
    let tools = definitions();
    let rerun = tools.iter().find(|tool| tool.name == "ci_rerun").unwrap();
    let description = rerun.description.as_deref().unwrap();
    assert!(description.contains("GitHub re-runs every check suite"));
    assert!(description.contains("that passed run again"));
}

#[test]
fn the_checks_of_a_rerun_fit_with_their_head() {
    let many = (0..1_000)
        .map(|index| check(format!("検査-{index}"), ForgeCheckStatus::Failure, "説明"))
        .collect();
    let value = checks_value(&checks(many), 0, RESULT_WEIGHT);
    assert_eq!(value["head_sha"], HEAD);
    assert!(value["next_offset"].is_u64());
    assert_fits(&structured("Asked GitHub", json!({"checks": value})));
}

// ---------------------------------------------------------------------------
// Whole calls
// ---------------------------------------------------------------------------

const BASE: &str = "/api/v3/repos/acme/widget";

async fn mount(server: &MockServer, at: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("{BASE}{at}")))
        .respond_with(response)
        .mount(server)
        .await;
}

/// The arguments of a second call reach the forge's data, and what comes back
/// over HTTP is paged like the values above.
#[tokio::test]
async fn a_patch_and_a_log_are_read_to_the_end_over_a_mock_github() {
    let raw_patch = format!(
        "@@ -1 +1 @@\n+ {FORGE_TOKEN}\n{}",
        "+ é 界 \"text\"\n".repeat(4_000)
    );
    let patch = raw_patch.replace(FORGE_TOKEN, "[redacted]");
    let log: Vec<String> = (0..4_000).map(|line| format!("line {line} é 界")).collect();
    let log = log.join("\n");

    let server = MockServer::start().await;
    let ok = |value: Value| ResponseTemplate::new(200).set_body_json(value);
    mount(
        &server,
        "/pulls/42",
        ok(json!({
            "number": 42,
            "title": "Fix the widget",
            "body": format!("Uses {FORGE_TOKEN} now."),
            "state": "open",
            "mergeable_state": "clean",
            "user": {"login": "alice"},
            "head": {"ref": "fix", "sha": HEAD},
            "base": {"ref": "main", "sha": "0a1b2c3d4e5f60718293a4b5c6d7e8f901a2b3c4"},
            "updated_at": "2026-11-12T10:00:00Z",
            "created_at": "2026-11-12T09:00:00Z",
        })),
    )
    .await;
    mount(
        &server,
        "/pulls/42/files",
        ok(json!([
            {"filename": "a.rs", "status": "modified", "additions": 1, "deletions": 1, "patch": "@@"},
            {"filename": "big.lock", "status": "modified", "additions": 1, "deletions": 1, "patch": raw_patch},
        ])),
    )
    .await;
    mount(
        &server,
        &format!("/commits/{HEAD}/check-runs"),
        ok(json!({"total_count": 1, "check_runs": [{
            "id": 1002, "name": "test", "status": "completed", "conclusion": "failure",
            "app": {"slug": "github-actions"},
            "details_url": "https://github.com/acme/widget/actions/runs/501/job/1002"
        }]})),
    )
    .await;
    mount(
        &server,
        &format!("/commits/{HEAD}/status"),
        ok(json!({"total_count": 0, "statuses": []})),
    )
    .await;
    mount(
        &server,
        "/actions/jobs/1002/logs",
        ResponseTemplate::new(200).set_body_string(log.clone()),
    )
    .await;

    let dir = tempfile::tempdir().expect("tempdir");
    let account = ForgeAccount {
        account_id: "acct_1".into(),
        forge: ForgeKind::GitHub,
        base_url: server.uri(),
        username: Some("alice".into()),
        display_name: None,
        scopes: Vec::new(),
        source: ForgeCredentialSource::Pat,
        created_at: now(),
    };
    std::fs::write(
        dir.path().join(crate::forge::ACCOUNTS_FILE),
        json!([account]).to_string(),
    )
    .expect("accounts");
    rein_transport::keys::write_secret_file(&dir.path().join("forge-token-acct_1"), b"test-token")
        .expect("token");
    let forge = ForgeService::open(dir.path()).expect("forge");
    forge.shutdown();
    let host = HostId::new("host_box");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = Arc::new(
        ThreadManager::open(
            Arc::clone(&journal),
            Arc::new(StaticHarnessCatalog::with(Arc::new(
                FakeHarness::with_events(Vec::new()),
            ))),
            host.clone(),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("manager"),
    );
    let grants = Arc::new(OAuthStore::open(dir.path()).expect("grants"));
    let provider = AgentToolsProvider::new(
        Arc::clone(&manager),
        PrLinkService::new(
            journal,
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
        ),
        forge,
        Arc::new(AgentToolSettingsStore::open(dir.path(), host.clone())),
        Arc::new(Redactor::new()),
        host,
    );
    let target = Target {
        account: None,
        repo: widget(&server.uri()),
        number: 42,
    };

    let mut seen = String::new();
    for _ in 0..20 {
        let arguments = json!({"path": "big.lock", "patch_offset": seen.len()});
        let result = provider.pr_read(&target, &arguments).await.expect("read");
        assert_fits(&result);
        let value = result.structured_content.unwrap();
        assert_eq!(value["head_sha"], HEAD);
        assert_eq!(value["pull_request"]["body"], "Uses [redacted] now.");
        assert_eq!(value["changes"]["files"].as_array().unwrap().len(), 1);
        seen.push_str(value["changes"]["files"][0]["patch"].as_str().unwrap());
        if value["next"]["patch_offset"].is_null() {
            break;
        }
    }
    assert!(seen == patch, "the patch lost something");

    // An offset into the middle of the raw token does not reach its end.
    let inside = raw_patch.find(FORGE_TOKEN).unwrap() + 6;
    let arguments = json!({"path": "big.lock", "patch_offset": inside});
    let result = provider.pr_read(&target, &arguments).await.expect("read");
    assert_hidden(&result.structured_content.unwrap(), FORGE_TOKEN);

    let mut seen = String::new();
    for _ in 0..20 {
        let arguments = json!({
            "job_id": "1002",
            "tail_lines": MAX_LOG_LINES,
            "skip_bytes": seen.len(),
            "expected_head_sha": HEAD,
        });
        let result = provider
            .pr_ci_logs(&target, &arguments)
            .await
            .expect("logs");
        assert_fits(&result);
        let value = result.structured_content.unwrap();
        assert_eq!(value["logs"][0]["job_id"], "1002");
        seen.insert_str(0, value["logs"][0]["log"].as_str().unwrap());
        if value["logs"][0]["next_skip_bytes"].is_null() {
            break;
        }
    }
    assert!(seen == log, "the log lost something");

    // A cut without its job would continue another log.
    let error = provider
        .pr_ci_logs(&target, &json!({"skip_bytes": 5}))
        .await
        .unwrap_err();
    assert!(error.message.contains("`job_id`"), "{error}");
    manager.shutdown().await;
}

#[test]
fn a_tiny_budget_always_advances_one_whole_character() {
    let page = text_page("🦊x", 0, 0);
    assert_eq!(page.text, "🦊");
    assert_eq!(page.next, Some(4));
    assert_eq!(log_page("x🦊", 1, 0, 0), ("🦊", Some(4)));
}
