//! What a tool row keeps of a command's output.
//!
//! A long output is cut to its start and its end: tests print their verdict
//! last. The daemon also reads the row for the page of a pull request a
//! command just opened (`gh pr create` prints its URL), so a line that is
//! such a URL is kept wherever it stands.

/// The most characters a row keeps, besides kept URLs.
const PREVIEW_CHARS: usize = 2_000;
/// How many of them come from the end.
const TAIL_CHARS: usize = 512;
/// How many URLs are kept from what is cut out.
const PAGES: usize = 8;
const PAGE_CHARS: usize = 300;

/// Bounds a command's output for its row. `full` is the same output where the
/// agent sends it besides a `shown` it shortened itself.
///
/// Redacted before the cut: a token whose prefix falls outside must not leave
/// its suffix behind. The daemon also applies its live-value redactor.
pub(crate) fn preview(shown: &str, full: Option<&str>) -> String {
    let text = rein_forge::redact(shown.trim());
    let mut preview = String::new();
    let mut tail = "";
    if text.chars().nth(PREVIEW_CHARS).is_none() {
        preview.push_str(&text);
    } else {
        let at = |found: Option<(usize, char)>| found.map_or(text.len(), |(at, _)| at);
        let head_end = at(text.char_indices().nth(PREVIEW_CHARS - TAIL_CHARS - 1));
        let tail_start = at(text.char_indices().rev().nth(TAIL_CHARS - 1));
        preview.push_str(&text[..head_end]);
        preview.push('…');
        // A line that ends the head or starts the tail stands beside an
        // ellipsis, so it is not whole there either.
        let mut start = 0;
        let pages = text.split_inclusive('\n').filter(|line| {
            let end = start + line.len();
            let whole = end < head_end || start > tail_start;
            start = end;
            !whole
        });
        let pages: Vec<&str> = pull_request_pages(pages).collect();
        for page in &pages {
            preview.push('\n');
            preview.push_str(page);
        }
        if !pages.is_empty() {
            preview.push_str("\n…");
        }
        tail = &text[tail_start..];
    }
    preview.push_str(tail);
    if let Some(full) = full {
        for page in pull_request_pages(full.lines()) {
            let page = rein_forge::redact(page);
            if !preview.lines().any(|line| line.trim() == page) {
                preview.push('\n');
                preview.push_str(&page);
            }
        }
    }
    preview
}

/// The lines that are nothing but the URL of a pull or merge request.
fn pull_request_pages<'a>(lines: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    lines
        .map(str::trim)
        .filter(|line| {
            (line.starts_with("https://") || line.starts_with("http://"))
                && line.len() <= PAGE_CHARS
                && !line.contains(char::is_whitespace)
                && ["/pull/", "/pulls/", "/merge_requests/"]
                    .iter()
                    .any(|part| line.contains(part))
        })
        .take(PAGES)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://github.com/rein/api/pull/7";

    fn noise(lines: usize) -> String {
        "running a test with a long name ... ok\n".repeat(lines)
    }

    fn has_page(preview: &str) -> bool {
        preview.lines().any(|line| line == URL)
    }

    #[test]
    fn a_short_output_stays_as_it_is() {
        assert_eq!(preview(" done\n", None), "done");
        assert_eq!(preview(URL, Some(URL)), URL);
    }

    #[test]
    fn a_pull_request_url_is_kept_wherever_it_stands() {
        for (before, after) in [(0, 200), (200, 0), (200, 200), (200, 8), (30, 200)] {
            let output = format!("{}{URL}\n{}", noise(before), noise(after));
            let row = preview(&output, None);
            assert!(
                has_page(&row),
                "{before} lines before, {after} after: {row}"
            );
            assert!(row.chars().count() <= PREVIEW_CHARS + 2 * URL.len());
        }
        // At every offset around both cuts, the URL is whole once.
        for shift in 0..80 {
            for lines in [35, 180] {
                let output = format!(
                    "{}{1}\n{URL}\n{2}{1}",
                    noise(lines),
                    "x".repeat(shift),
                    noise(11)
                );
                assert!(has_page(&preview(&output, None)), "{lines} + {shift}");
            }
        }
    }

    #[test]
    fn a_url_the_agent_cut_out_itself_is_kept() {
        let full = format!("{}{URL}\n{}", noise(200), noise(200));
        let row = preview("Output too large. Preview (first 2KB): ...", Some(&full));
        assert!(row.starts_with("Output too large."), "{row}");
        assert!(has_page(&row), "{row}");
    }

    #[test]
    fn a_long_output_keeps_its_verdict_and_no_part_of_a_token() {
        let token = format!("{}{}", "ghp", "_") + &"x".repeat(36);
        let output = format!("{}{token}\n{}test result: ok", noise(100), noise(12));
        for cut in 0..60 {
            let row = preview(&format!("{}{output}", "y".repeat(cut)), None);
            assert!(row.ends_with("test result: ok"));
            assert!(!row.contains("xxxx"), "{row}");
        }
    }
}
