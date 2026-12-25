//! What a pull-request comment says, for a watch wake.
//!
//! Review bots write for a web page: hidden HTML comments, tables, badges and
//! collapsed sections. A wake quotes one line, so the markup is removed
//! first. Bots also say "I am working on it" in a comment they later fill in
//! with their findings: the first is no news, the edit is.

/// Longest quote, in characters.
const EXCERPT_CHARS: usize = 160;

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
    match text.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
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

/// The bot's name without the suffix GitHub gives an app's login.
fn bot_name(login: &str) -> String {
    let login = login.to_ascii_lowercase();
    login.strip_suffix("[bot]").unwrap_or(&login).to_owned()
}

/// Whether a bot wrote this. Only a bot reports by editing its own comment.
pub(super) fn is_bot(login: &str) -> bool {
    login.to_ascii_lowercase().ends_with("[bot]")
        || matches!(
            bot_name(login).as_str(),
            // Ordinary accounts on forges that mark no bots.
            "coderabbitai" | "chatgpt-codex-connector"
        )
}

/// Whether a review bot only says that it started, or that it cannot review
/// now. There is nothing to act on until it edits the comment.
///
/// `previous` is the same comment as the watch last saw it.
pub(super) fn is_acknowledgement(login: &str, body: &str, previous: Option<&str>) -> bool {
    match bot_name(login).as_str() {
        "coderabbitai" => {
            if body.contains("<!-- This is an auto-generated reply by CodeRabbit -->")
                && review_triggered(&readable(body))
            {
                return true;
            }
            // The rate-limit marker also carries notices to act on, such as
            // too many files.
            let waiting = body.contains(
                "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->",
            ) || (body.contains(
                "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->",
            ) && body.contains("## Review limit reached"));
            // The notice sits above the last walkthrough, whose failed checks
            // may be new.
            waiting
                && failed_checks(body)
                    .is_none_or(|failed| previous.and_then(failed_checks) == Some(failed))
        }
        "chatgpt-codex-connector" => {
            body.starts_with("<!-- codex-pull-request-review-summary -->")
                && body.contains("<strong>Codex Review Summary</strong>: 🔄 Running")
                && !body.contains(r#""has_any_findings":true"#)
        }
        _ => false,
    }
}

/// CodeRabbit's answer to a review command: "Actions performed", then
/// "Review triggered."
fn review_triggered(text: &str) -> bool {
    ["Actions performed", "Action performed"]
        .iter()
        .filter_map(|done| text.split_once(done))
        .any(|(_, rest)| {
            let rest = rest.trim_start();
            rest.starts_with("Review triggered.") || rest.starts_with("Full review triggered.")
        })
}

/// The failed pre-merge checks a CodeRabbit walkthrough lists.
fn failed_checks(body: &str) -> Option<&str> {
    let section = &body[body.find("Failed checks")?..];
    Some(
        section
            .split_once("<!-- pre_merge_checks_walkthrough_end -->")
            .map_or(section, |(section, _)| section),
    )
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

    #[test]
    fn only_a_start_notice_is_an_acknowledgement() {
        let coderabbit = "coderabbitai[bot]";
        let progress = "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->\n> [!NOTE]\n> Currently processing new changes in this PR.";
        let limit = "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n> [!WARNING]\n> ## Review limit reached\n> Wait 5 minutes.";
        let triggered = "<!-- This is an auto-generated reply by CodeRabbit -->\n<details>\n<summary>✅ Actions performed</summary>\n\nReview triggered.\n</details>";
        let codex = "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {\"code_review\":{\"status\":\"running\"}} -->\n<details><summary><strong>Codex Review Summary</strong>: 🔄 Running</summary></details>";
        for (login, body) in [
            (coderabbit, progress),
            ("CodeRabbitAI", progress),
            (coderabbit, limit),
            (coderabbit, triggered),
            ("chatgpt-codex-connector[bot]", codex),
        ] {
            assert!(is_acknowledgement(login, body, None), "{login}: {body}");
        }
        for (login, body) in [
            ("alice", progress),
            (coderabbit, "**Actionable comments posted: 2**"),
            (
                coderabbit,
                "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n> [!WARNING]\n> ## Too many files!",
            ),
            (
                "chatgpt-codex-connector[bot]",
                "<!-- codex-pull-request-review-summary -->\n<summary><strong>Codex Review Summary</strong>: 2 findings</summary>",
            ),
        ] {
            assert!(!is_acknowledgement(login, body, None), "{login}: {body}");
        }
    }

    #[test]
    fn a_notice_above_failed_checks_the_watch_has_not_seen_is_news() {
        let notice = |checks: &str| {
            format!(
                "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->\nFailed checks (1 warning)\n{checks}\n<!-- pre_merge_checks_walkthrough_end -->\nTips"
            )
        };
        let body = notice("Docstring coverage");
        let login = "coderabbitai[bot]";
        assert!(!is_acknowledgement(login, &body, None));
        assert!(!is_acknowledgement(login, &body, Some(&notice("Title"))));
        assert!(is_acknowledgement(login, &body, Some(&body)));
    }
}
