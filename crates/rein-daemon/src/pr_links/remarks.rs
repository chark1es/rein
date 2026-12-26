//! Reading comment and review text for the watch: what a person sees of it,
//! whether an edit changed that, and which review-bot messages only say that
//! a review is under way.
//!
//! The bot rules are deliberately narrow. A message counts as progress only
//! when it has the exact shape the bot uses for it; anything else wakes the
//! agent, because a missed finding costs more than one extra wake.

use serde_json::Value;

/// Characters of a comment a wake message quotes.
const EXCERPT_CHARS: usize = 160;
/// Characters kept before the first change when an edit is quoted.
const EDIT_LEAD_CHARS: usize = 40;

const CODEX: &str = "chatgpt-codex-connector";
const CODERABBIT: &str = "coderabbitai";

/// A login without the `[bot]` suffix GitHub's REST API adds and its GraphQL
/// API leaves out, in lower case.
pub(super) fn bare_login(author: &str) -> String {
    let login = author.to_ascii_lowercase();
    login
        .strip_suffix("[bot]")
        .map(ToOwned::to_owned)
        .unwrap_or(login)
}

/// Whether edits to this author's general comments are a status display (a
/// deploy or coverage table rewritten on every build) rather than review.
pub(super) fn rewrites_status(author: &str) -> bool {
    author.to_ascii_lowercase().ends_with("[bot]")
        && !matches!(bare_login(author).as_str(), CODEX | CODERABBIT)
}

/// The text a reader sees: no HTML comments, one space between words.
pub(super) fn visible_text(body: &str) -> String {
    let mut shown = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<!--") {
        shown.push_str(&rest[..start]);
        shown.push(' ');
        // An unclosed comment hides everything after it.
        rest = match rest[start..].find("-->") {
            Some(end) => &rest[start + end + 3..],
            None => "",
        };
    }
    shown.push_str(rest);
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text two versions of a comment are compared by. Hidden markup, layout
/// and ticking a task box do not make an edit news.
pub(super) fn meaningful_text(body: &str) -> String {
    visible_text(body)
        .replace("[x] ", "[ ] ")
        .replace("[X] ", "[ ] ")
}

/// The start of a comment, for a wake message.
pub(super) fn excerpt(body: &str) -> String {
    shorten(&visible_text(body), 0)
}

/// The part of an edited comment that starts at the change.
pub(super) fn edit_excerpt(before: &str, after: &str) -> String {
    let same = before
        .chars()
        .zip(after.chars())
        .take_while(|(before, after)| before == after)
        .count();
    let length = after.chars().count();
    if length <= EXCERPT_CHARS || same + EDIT_LEAD_CHARS <= EXCERPT_CHARS {
        return shorten(after, 0);
    }
    // Text cut from the end leaves nothing at the change; show the new end.
    let from = same
        .min(length - 1)
        .saturating_sub(EDIT_LEAD_CHARS)
        .min(length - EXCERPT_CHARS);
    shorten(after, from)
}

fn shorten(text: &str, from: usize) -> String {
    let mut quoted = String::new();
    if from > 0 {
        quoted.push('…');
    }
    let mut left = text.chars().skip(from);
    quoted.extend(left.by_ref().take(EXCERPT_CHARS));
    if left.next().is_some() {
        quoted.push('…');
    }
    quoted
}

/// The failed pre-merge checks a CodeRabbit comment lists, or `None`.
///
/// CodeRabbit puts its progress notices above the last walkthrough, so a
/// notice can be the first message that carries these findings.
pub(super) fn pre_merge_failures(author: &str, body: &str) -> Option<String> {
    if bare_login(author) != CODERABBIT {
        return None;
    }
    let start = body.find("<!-- pre_merge_checks_walkthrough_start -->")?;
    let section = &body[start..];
    let section = section
        .find("<!-- pre_merge_checks_walkthrough_end -->")
        .map_or(section, |end| &section[..end]);
    // The heading carries a count; a passed check can quote the bare words.
    section
        .match_indices("Failed checks")
        .find(|(at, heading)| {
            let after = &section[at + heading.len()..];
            after
                .strip_prefix(": ")
                .or_else(|| after.strip_prefix(" ("))
                .is_some_and(|count| count.starts_with(|c: char| c.is_ascii_digit()))
        })
        .map(|(at, _)| visible_text(&section[at..]))
}

/// Whether a general comment only says that a Codex or CodeRabbit review is
/// queued, running, or paused by a limit.
pub(super) fn is_progress_only(author: &str, body: &str) -> bool {
    match bare_login(author).as_str() {
        CODEX => codex_is_running(body),
        CODERABBIT => {
            coderabbit_acknowledges(body)
                || coderabbit_notice(
                    body,
                    "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->",
                    &["[!NOTE] Currently processing"],
                )
                // Other notices share this marker, such as "Too many files!",
                // which the agent can act on.
                || coderabbit_notice(
                    body,
                    "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->",
                    &[
                        "[!WARNING] ## Review limit reached",
                        "[!WARNING] ## Rate limit exceeded",
                    ],
                )
        }
        _ => false,
    }
}

/// Codex keeps one summary comment and states its progress in it as JSON.
fn codex_is_running(body: &str) -> bool {
    let state = body
        .trim_start()
        .strip_prefix("<!-- codex-pull-request-review-summary -->")
        .and_then(|rest| {
            rest.trim_start()
                .strip_prefix("<!-- codex-review-state:v1 ")
        })
        .and_then(|rest| rest.split_once(" -->"))
        .and_then(|(state, _)| serde_json::from_str::<Value>(state).ok());
    let Some(state) = state else {
        return false;
    };
    let running = |review: &Value| {
        review["status"] == "running"
            && ["has_any_findings", "has_unresolved_findings"]
                .iter()
                .all(|field| {
                    review
                        .get(*field)
                        .is_some_and(|found| found.is_null() || *found == false)
                })
    };
    // A review that was not asked for is null, or an object of nulls.
    let inactive = |review: &Value| match review {
        Value::Null => true,
        Value::Object(fields) => fields.values().all(Value::is_null),
        _ => false,
    };
    let security = &state["security_review"];
    running(&state["code_review"]) && (inactive(security) || running(security))
}

/// "Actions performed: Review triggered.", CodeRabbit's answer to a command.
/// Any words before it are an answer to someone and count as a comment.
fn coderabbit_acknowledges(body: &str) -> bool {
    if !body.contains("<!-- This is an auto-generated reply by CodeRabbit -->") {
        return false;
    }
    let text = without_tags(&visible_text(body));
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    ["Actions performed ", "Action performed "]
        .iter()
        .filter_map(|heading| text.split_once(heading))
        .any(|(before, after)| {
            !before.chars().any(char::is_alphabetic)
                && (after.starts_with("Review triggered.")
                    || after.starts_with("Full review triggered."))
        })
}

/// Whether the comment opens the marked notice with one of `openings`.
fn coderabbit_notice(body: &str, marker: &str, openings: &[&str]) -> bool {
    let Some((_, notice)) = body.split_once(marker) else {
        return false;
    };
    let notice: String = notice.chars().take(300).filter(|c| *c != '>').collect();
    let notice = notice.split_whitespace().collect::<Vec<_>>().join(" ");
    openings.iter().any(|opening| notice.starts_with(opening))
}

/// Drops HTML tags; a `<` that opens no tag stays.
fn without_tags(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        plain.push_str(before);
        let opens = tag[1..].starts_with(|c: char| c == '/' || c.is_ascii_alphabetic());
        match tag.find('>').filter(|_| opens) {
            Some(end) => {
                plain.push(' ');
                rest = &tag[end + 1..];
            }
            None => {
                plain.push('<');
                rest = &tag[1..];
            }
        }
    }
    plain.push_str(rest);
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    const RABBIT: &str = "coderabbitai[bot]";
    const CODEX_BOT: &str = "chatgpt-codex-connector[bot]";
    const IN_PROGRESS: &str = "<!-- This is an auto-generated comment: summarize by coderabbit.ai -->\n\
        <!-- This is an auto-generated comment: review in progress by coderabbit.ai -->\n\n\
        > [!NOTE]\n> Currently processing new changes in this PR. This may take a few minutes, \
        please wait...\n\n\
        <!-- end of auto-generated comment: review in progress by coderabbit.ai -->";

    fn codex(code: &str, security: &str) -> String {
        format!(
            "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 \
             {{\"code_review\":{code},\"security_review\":{security}}} -->\n<details>\n\
             <summary><strong>Codex Review Summary</strong>: Running</summary>\n</details>"
        )
    }

    #[test]
    fn an_edit_that_changes_nothing_a_reader_sees_is_the_same_text() {
        let before = "Please add a test.\n\n- [ ] unit\n<!-- state: 1 -->";
        let after = "Please  add a test.\n- [x] unit\n<!-- state: 2 -->";
        assert_eq!(meaningful_text(before), meaningful_text(after));
        assert_ne!(
            meaningful_text(before),
            meaningful_text("Please add two tests.\n\n- [ ] unit")
        );
        assert_eq!(visible_text("shown <!-- never closed"), "shown");
    }

    #[test]
    fn an_edited_excerpt_shows_the_change() {
        let before = "word ".repeat(100);
        let after = format!("{before}and drop the retry");
        let quoted = edit_excerpt(before.trim(), &after);
        assert!(quoted.starts_with('…'), "{quoted}");
        assert!(quoted.ends_with("and drop the retry"), "{quoted}");
        assert_eq!(edit_excerpt("old", "new"), "new");
        // Text cut from the end still quotes something, on char boundaries.
        let long = "é".repeat(400);
        let cut = "é".repeat(300);
        assert_eq!(edit_excerpt(&long, &cut).chars().count(), 161);
        assert_eq!(excerpt(&long).chars().count(), 161);
    }

    #[test]
    fn codex_progress_is_only_a_running_review_without_findings() {
        let running =
            r#"{"status":"running","has_any_findings":null,"has_unresolved_findings":false}"#;
        let idle = r#"{"commit_sha":null,"status":null,"has_any_findings":null,"has_unresolved_findings":null}"#;
        for security in ["null", idle, running] {
            assert!(is_progress_only(CODEX_BOT, &codex(running, security)));
        }
        let found =
            r#"{"status":"running","has_any_findings":true,"has_unresolved_findings":true}"#;
        let done =
            r#"{"status":"completed","has_any_findings":false,"has_unresolved_findings":false}"#;
        assert!(!is_progress_only(CODEX_BOT, &codex(found, "null")));
        assert!(!is_progress_only(CODEX_BOT, &codex(done, "null")));
        assert!(!is_progress_only(CODEX_BOT, &codex(running, found)));
        assert!(!is_progress_only(CODEX_BOT, &codex(running, done)));
        assert!(!is_progress_only(CODEX_BOT, "Running into a nil here."));
        // Someone quoting the bot is not the bot.
        assert!(!is_progress_only("alice", &codex(running, "null")));
    }

    #[test]
    fn coderabbit_progress_notices_are_recognised() {
        assert!(is_progress_only(RABBIT, IN_PROGRESS));
        assert!(is_progress_only("coderabbitai", IN_PROGRESS));
        assert!(is_progress_only(
            RABBIT,
            "<!-- This is an auto-generated reply by CodeRabbit -->\n<details>\n<summary>✅ \
             Actions performed</summary>\n\nReview triggered.\n\n> Note: CodeRabbit is an \
             incremental review system.\n\n</details>"
        ));
        for heading in ["Review limit reached", "Rate limit exceeded"] {
            assert!(is_progress_only(
                RABBIT,
                &format!(
                    "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n\n\
                     > [!WARNING]\n> ## {heading}\n>\n> @me, wait 5 minutes."
                )
            ));
        }
    }

    #[test]
    fn coderabbit_findings_and_answers_are_not_progress() {
        for body in [
            "**Actionable comments posted: 2**",
            "_⚠️ Potential issue_ | _🟠 Major_\n\n**Handle the error.**",
            "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n\n\
             > [!WARNING]\n> ## Too many files!\n>\n> This PR contains 412 files.",
            "<!-- This is an auto-generated reply by CodeRabbit -->\n`@me` the lock is still \
             held here.\n<details><summary>✅ Actions performed</summary>\n\nReview \
             triggered.</details>",
            "<!-- This is an auto-generated reply by CodeRabbit -->\nThat fixes it, thanks.",
        ] {
            assert!(!is_progress_only(RABBIT, body), "{body}");
        }
    }

    #[test]
    fn failed_pre_merge_checks_need_a_counted_heading() {
        let section = |text: &str| {
            format!(
                "<!-- pre_merge_checks_walkthrough_start -->\n{text}\n\
                 <!-- pre_merge_checks_walkthrough_end -->\nafter"
            )
        };
        let failed = section("<summary>❌ Failed checks (1 warning)</summary> Docstrings");
        let found = pre_merge_failures(RABBIT, &failed).expect("failures");
        assert!(found.contains("Docstrings") && !found.contains("after"));
        assert!(pre_merge_failures(RABBIT, &section("Failed checks: 2")).is_some());
        assert!(pre_merge_failures(RABBIT, &section("No Failed checks here")).is_none());
        assert!(pre_merge_failures("alice", &failed).is_none());
        assert!(pre_merge_failures(RABBIT, "Failed checks (1)").is_none());
    }

    #[test]
    fn only_unknown_bots_rewrite_status_comments() {
        assert!(rewrites_status("vercel[bot]"));
        assert!(!rewrites_status(RABBIT));
        assert!(!rewrites_status(CODEX_BOT));
        assert!(!rewrites_status("alice"));
        assert_eq!(bare_login("CodeRabbitAI[bot]"), "coderabbitai");
    }
}
