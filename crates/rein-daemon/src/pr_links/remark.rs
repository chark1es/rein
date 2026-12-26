//! What a pull-request comment says, for a watch wake: the words a person
//! sees of it, whether an edit changed them, and which review-bot messages
//! only say that a review is under way.
//!
//! Review bots write for a web page: hidden HTML comments, tables, badges and
//! collapsed sections. A wake quotes one line, so the markup is removed
//! first. Bots also say "I am working on it" in a comment they later fill in
//! with their findings: the first is no news, the edit is.
//!
//! The bot rules are deliberately narrow. A message counts as progress only
//! when it has the shape the bot uses for it; anything else wakes the agent,
//! because a missed finding costs more than one extra wake.

use serde_json::Value;

/// Longest quote, in characters.
const EXCERPT_CHARS: usize = 160;
/// Characters kept before the first change when an edit is quoted.
const EDIT_LEAD_CHARS: usize = 40;

const CODEX: &str = "chatgpt-codex-connector";
const CODERABBIT: &str = "coderabbitai";

/// HTML that GitHub, GitLab and Gitea render in a comment. Any other `<word>`
/// is text, such as a type argument.
const TAGS: &[&str] = &[
    "a",
    "b",
    "blockquote",
    "br",
    "center",
    "code",
    "dd",
    "del",
    "details",
    "div",
    "dl",
    "dt",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "ol",
    "p",
    "picture",
    "pre",
    "s",
    "samp",
    "small",
    "source",
    "span",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

/// The comment's first words, as a person reads them on the page.
pub(super) fn excerpt(body: &str) -> String {
    let text = readable(body);
    if text.is_empty() {
        return "(no text)".into();
    }
    shorten(&text, 0)
}

/// The part of an edited comment that starts at the change. Both texts are
/// [`meaningful_text`].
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

/// The text two versions of a comment are compared by. Hidden markup, layout
/// and ticking a task box do not make an edit news.
pub(super) fn meaningful_text(body: &str) -> String {
    readable(body)
        .replace("[x] ", "[ ] ")
        .replace("[X] ", "[ ] ")
}

/// Whether an edit only corrects slips: the same words, some of them one
/// letter off or with two letters swapped. Both texts are
/// [`meaningful_text`].
pub(super) fn is_typo_fix(before: &str, after: &str) -> bool {
    let before: Vec<&str> = before.split(' ').collect();
    let after: Vec<&str> = after.split(' ').collect();
    before.len() == after.len()
        && before
            .iter()
            .zip(&after)
            .all(|(before, after)| before == after || is_one_slip(before, after))
}

fn is_one_slip(before: &str, after: &str) -> bool {
    let before: Vec<char> = before.chars().collect();
    let after: Vec<char> = after.chars().collect();
    // One character of a short word, a number or a piece of code can change
    // what the comment asks for.
    let word = |chars: &[char]| {
        chars.len() >= 4
            && chars
                .iter()
                .all(|ch| ch.is_alphabetic() || ".,;:!?'’".contains(*ch))
    };
    if !word(&before) || !word(&after) {
        return false;
    }
    let shorter = before.len().min(after.len());
    let start = before
        .iter()
        .zip(&after)
        .take_while(|(before, after)| before == after)
        .count();
    let end = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take(shorter - start)
        .take_while(|(before, after)| before == after)
        .count();
    match (
        &before[start..before.len() - end],
        &after[start..after.len() - end],
    ) {
        ([], [_]) | ([_], []) | ([_], [_]) => true,
        ([a, b], [c, d]) => a == d && b == c,
        _ => false,
    }
}

/// The comment on one line, without HTML, images, alert markers and table
/// rules. Code spans and blocks keep their text as written.
pub(super) fn readable(body: &str) -> String {
    let text = without_markup(body);
    let mut words: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim_start_matches([' ', '\t', '>']);
        let line = alert_marker(line).unwrap_or(line);
        let heading = line.trim_start_matches('#');
        let line = if heading.starts_with(' ') {
            heading
        } else {
            line
        };
        let rule = line.contains("--") && line.chars().all(|ch| "|-: \t\r".contains(ch));
        if rule {
            continue;
        }
        if line.starts_with('|') {
            words.extend(line.split('|').flat_map(str::split_whitespace));
        } else {
            words.extend(line.split_whitespace());
        }
    }
    words.join(" ")
}

/// What follows a `[!NOTE]` style marker that starts a line.
fn alert_marker(line: &str) -> Option<&str> {
    let (kind, rest) = line.strip_prefix("[!")?.split_once(']')?;
    kind.chars()
        .all(|ch| ch.is_ascii_uppercase())
        .then_some(rest)
}

/// Replaces hidden comments, tags and images with a space.
///
/// One pass: each search stops at the next possible opener or is made once
/// per kind of opener, so a hostile body cannot make it slow.
fn without_markup(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    // Runs of backticks known to have no closing run ahead.
    let mut unclosed: Vec<usize> = Vec::new();
    while let Some(ch) = rest.chars().next() {
        let removed = match ch {
            '<' if rest.starts_with("<!--") => {
                Some(rest.find("-->").map_or(rest.len(), |end| end + 3))
            }
            '<' => tag_len(rest),
            '[' => linked_image_len(rest),
            '!' => image_len(rest),
            _ => None,
        };
        if let Some(len) = removed {
            out.push(' ');
            rest = &rest[len..];
            continue;
        }
        let kept = if ch == '`' {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            if unclosed.contains(&ticks) {
                ticks
            } else if let Some(len) = code_len(rest, ticks) {
                len
            } else {
                unclosed.push(ticks);
                ticks
            }
        } else {
            ch.len_utf8()
        };
        out.push_str(&rest[..kept]);
        rest = &rest[kept..];
    }
    out
}

/// The length of the code span or block that starts `text`, up to and with
/// the run of `ticks` backticks that closes it.
fn code_len(text: &str, ticks: usize) -> Option<usize> {
    let mut at = ticks;
    while let Some(start) = text[at..].find('`') {
        let start = at + start;
        let run = text.len() - start - text[start..].trim_start_matches('`').len();
        at = start + run;
        if run == ticks {
            return Some(at);
        }
    }
    None
}

/// The length of the HTML tag that starts `text`.
fn tag_len(text: &str) -> Option<usize> {
    let inner = &text[1..];
    let end = inner.find(['<', '>'])?;
    if !inner[end..].starts_with('>') {
        return None;
    }
    let tag = &inner[..end];
    let name = tag
        .strip_prefix('/')
        .unwrap_or(tag)
        .split(|ch: char| ch.is_whitespace() || ch == '/')
        .next()?;
    TAGS.contains(&name).then_some(end + 2)
}

/// The length of the `![alt](url)` that starts `text`.
fn image_len(text: &str) -> Option<usize> {
    let alt = text.strip_prefix("![")?;
    let alt_end = alt.find(['[', ']', '\n'])?;
    let target = alt[alt_end..].strip_prefix("](")?;
    let end = target.find(['(', ')', '\n'])?;
    target[end..]
        .starts_with(')')
        .then(|| text.len() - target.len() + end + 1)
}

/// The length of the `[![alt](url)](link)` that starts `text`.
fn linked_image_len(text: &str) -> Option<usize> {
    let image = image_len(text.strip_prefix('[')?)? + 1;
    let target = text[image..].strip_prefix("](")?;
    let end = target.find(['(', ')', '\n'])?;
    target[end..]
        .starts_with(')')
        .then(|| text.len() - target.len() + end + 1)
}

/// A login without the `[bot]` suffix GitHub's REST API adds and its GraphQL
/// API leaves out, in lower case.
pub(super) fn bare_login(login: &str) -> String {
    let login = login.to_ascii_lowercase();
    login.strip_suffix("[bot]").unwrap_or(&login).to_owned()
}

/// Whether this is a review bot rein knows. They are ordinary accounts on
/// forges that mark no bots.
fn is_review_bot(login: &str) -> bool {
    matches!(bare_login(login).as_str(), CODEX | CODERABBIT)
}

/// Whether a bot wrote this.
pub(super) fn is_bot(login: &str) -> bool {
    login.to_ascii_lowercase().ends_with("[bot]") || is_review_bot(login)
}

/// Whether edits to this author's general comments are a status display (a
/// deploy or coverage table rewritten on every build) rather than review.
pub(super) fn rewrites_status(login: &str) -> bool {
    is_bot(login) && !is_review_bot(login)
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
        .map(|(at, _)| readable(&section[at..]))
}

/// Whether a general comment only says that a Codex or CodeRabbit review is
/// queued, running, or paused by a limit. There is nothing to act on until
/// the bot edits the comment, unless it also lists [`pre_merge_failures`].
pub(super) fn is_progress_only(author: &str, body: &str) -> bool {
    match bare_login(author).as_str() {
        CODEX => codex_is_running(body),
        CODERABBIT => {
            coderabbit_acknowledges(body)
                || body.contains(
                    "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->",
                )
                || coderabbit_waits_for_its_limit(body)
        }
        _ => false,
    }
}

/// Codex keeps one summary comment and states its progress in it as JSON.
fn codex_is_running(body: &str) -> bool {
    let Some(summary) = body
        .trim_start()
        .strip_prefix("<!-- codex-pull-request-review-summary -->")
    else {
        return false;
    };
    let state = summary
        .trim_start()
        .strip_prefix("<!-- codex-review-state:v1 ")
        .and_then(|rest| rest.split_once(" -->"))
        .and_then(|(state, _)| serde_json::from_str::<Value>(state).ok());
    let Some(state) = state else {
        return summary.contains("<strong>Codex Review Summary</strong>: 🔄 Running")
            && !summary.contains(r#""has_any_findings":true"#);
    };
    let running = |review: &Value| {
        review["status"] == "running"
            && ["has_any_findings", "has_unresolved_findings"]
                .iter()
                .all(|field| review[*field].is_null() || review[*field] == false)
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
    let text = readable(body);
    ["Actions performed ", "Action performed "]
        .iter()
        .filter_map(|heading| text.split_once(heading))
        .any(|(before, after)| {
            !before.chars().any(char::is_alphabetic)
                && (after.starts_with("Review triggered.")
                    || after.starts_with("Full review triggered."))
        })
}

/// Whether CodeRabbit only says that it may not review yet. Other notices
/// share the marker, such as "Too many files!", which the agent can act on.
fn coderabbit_waits_for_its_limit(body: &str) -> bool {
    let Some((_, notice)) = body
        .split_once("<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->")
    else {
        return false;
    };
    let notice: String = notice.chars().take(300).filter(|c| *c != '>').collect();
    let notice = notice.split_whitespace().collect::<Vec<_>>().join(" ");
    [
        "[!WARNING] ## Review limit reached",
        "[!WARNING] ## Rate limit exceeded",
    ]
    .iter()
    .any(|opening| notice.starts_with(opening))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bot_comment_reads_as_its_words() {
        for (body, expected) in [
            ("Looks good", "Looks good"),
            (
                "<!-- This is an auto-generated comment: summarize -->\n## Walkthrough\n\nAdds a cache.",
                "Walkthrough Adds a cache.",
            ),
            (
                "> [!WARNING]\n> ## Review failed\n>\n> The head commit changed.",
                "Review failed The head commit changed.",
            ),
            (
                "[![Coverage](https://img.example/b.svg)](https://cov.example) ![x](y.png)\n**81%** covered",
                "**81%** covered",
            ),
            (
                "| File | Change |\n|:-----|------:|\n| `a.rs` | New |",
                "File Change `a.rs` New",
            ),
            (
                "<details>\n<summary>2 issues</summary>\n\n<a href=\"https://x.example\">One</a><br/>Two\n</details>",
                "2 issues One Two",
            ),
            // Text that only looks like markup stays.
            (
                "Return `Vec<code>` or Promise<T>, 1 < 2",
                "Return `Vec<code>` or Promise<T>, 1 < 2",
            ),
            (
                "```html\n<details>kept</details>\n```",
                "```html <details>kept</details> ```",
            ),
            ("Fixes #7 and [docs](a.md)", "Fixes #7 and [docs](a.md)"),
            ("unclosed `tick <b>bold</b>", "unclosed `tick bold"),
        ] {
            assert_eq!(readable(body), expected, "{body}");
        }
    }

    #[test]
    fn an_excerpt_is_cut_on_a_character_and_never_empty() {
        assert_eq!(excerpt("<!-- hidden -->\n<img src=\"a.png\">"), "(no text)");
        assert_eq!(excerpt("<!-- never closed"), "(no text)");
        let long = excerpt(&"ü".repeat(200));
        assert_eq!(long.chars().count(), EXCERPT_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_hostile_body_is_read_in_one_pass() {
        let started = std::time::Instant::now();
        for piece in ["<", "<!-", "![", "[![", "` `` ", "![a](", "[![a](b)]("] {
            let _ = readable(&piece.repeat(65_536 / piece.len()));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    const RABBIT: &str = "coderabbitai[bot]";
    const CODEX_BOT: &str = "chatgpt-codex-connector[bot]";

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
        let cut = edit_excerpt(&"é".repeat(400), &"é".repeat(300));
        assert_eq!(cut.chars().count(), EXCERPT_CHARS + 1);
    }

    #[test]
    fn only_a_slip_in_a_word_is_a_typo() {
        for (before, after) in [
            ("Lokos good", "Looks good"),
            ("Pleas add a test.", "Please add a test."),
            ("Rename thiss, please", "Rename this, please"),
        ] {
            assert!(is_typo_fix(before, after), "{before} / {after}");
        }
        for (before, after) in [
            ("Rename this.", "Rename this to `load`."),
            ("Fix the lock.", "Fix the leak."),
            ("Do it now", "Do it not"),
            ("Wait 5000 ms", "Wait 6000 ms"),
            ("Call `load1`", "Call `load2`"),
            ("Remove the cache", "Keep the cache"),
        ] {
            assert!(!is_typo_fix(before, after), "{before} / {after}");
        }
    }

    #[test]
    fn only_a_start_notice_is_progress() {
        let progress = "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->\n> [!NOTE]\n> Currently processing new changes in this PR.";
        let limit = |heading: &str| {
            format!(
                "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n\n> [!WARNING]\n> ## {heading}\n>\n> Wait 5 minutes."
            )
        };
        let triggered = "<!-- This is an auto-generated reply by CodeRabbit -->\n<details>\n<summary>✅ Actions performed</summary>\n\nReview triggered.\n\n> Note: CodeRabbit is an incremental review system.\n\n</details>";
        let short = "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {\"code_review\":{\"status\":\"running\"}} -->\n<details><summary><strong>Codex Review Summary</strong>: 🔄 Running</summary></details>";
        let stateless = "<!-- codex-pull-request-review-summary -->\n<details><summary><strong>Codex Review Summary</strong>: 🔄 Running</summary></details>";
        for (login, body) in [
            (RABBIT, progress),
            ("CodeRabbitAI", progress),
            (RABBIT, limit("Review limit reached").as_str()),
            (RABBIT, limit("Rate limit exceeded").as_str()),
            (RABBIT, triggered),
            (CODEX_BOT, short),
            (CODEX_BOT, stateless),
        ] {
            assert!(is_progress_only(login, body), "{login}: {body}");
        }
        for (login, body) in [
            // Someone quoting the bot is not the bot.
            ("alice", progress),
            (RABBIT, "**Actionable comments posted: 2**"),
            (
                RABBIT,
                "_⚠️ Potential issue_ | _🟠 Major_\n\n**Handle the error.**",
            ),
            (RABBIT, limit("Too many files!").as_str()),
            (
                RABBIT,
                "<!-- This is an auto-generated reply by CodeRabbit -->\n`@me` the lock is still held here.\n<details><summary>✅ Actions performed</summary>\n\nReview triggered.</details>",
            ),
            (
                RABBIT,
                "<!-- This is an auto-generated reply by CodeRabbit -->\nThat fixes it, thanks.",
            ),
            (
                CODEX_BOT,
                "<!-- codex-pull-request-review-summary -->\n<summary><strong>Codex Review Summary</strong>: 2 findings</summary>",
            ),
            (CODEX_BOT, "Running into a nil here."),
        ] {
            assert!(!is_progress_only(login, body), "{login}: {body}");
        }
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
        assert!(!is_progress_only("alice", &codex(running, "null")));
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
        assert!(is_bot("vercel[bot]") && is_bot("coderabbitai") && !is_bot("alice"));
        assert_eq!(bare_login("CodeRabbitAI[bot]"), "coderabbitai");
    }
}
