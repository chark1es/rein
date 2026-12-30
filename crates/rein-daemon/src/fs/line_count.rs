//! The one rule for counting a file's added and removed lines.
//!
//! The review pane draws a diff with `apps/ui/src/features/ide/diff.ts`; every
//! count the daemon reports beside a file (a turn's change set, a branch or
//! commit list, an untracked file) must say what that diff will show. This is a
//! port of the same algorithm, and `tests/fixtures/line_counts.json` is checked
//! by both implementations so they cannot drift:
//!
//! - lines are split on `\n`, and a `\r` right before a `\n` is the line's
//!   ending, not its text: a CRLF conversion changes no line;
//! - a last line with no newline after it differs from the same text with one,
//!   as in git: adding or removing the final newline changes that line;
//! - shared lines at both ends are matched first. Lines unique to one side
//!   cost no search budget. If aligning the remaining lines still exceeds
//!   the budget, every middle line counts as removed and added.

use std::collections::HashSet;

/// The most added plus removed lines the aligner looks for in the middle.
const MAX_EDITS: usize = 2_000;
/// Line comparisons the aligner may spend, about (old + new lines) × edits.
const MAX_WORK: usize = 50_000_000;
/// Try a small edit before building sets for a long, mostly unchanged file.
const QUICK_EDITS: usize = 16;

/// Whether `edits` (added plus removed lines, from git) is certain to be within
/// the pane's edit budget for sides of at most `before_bytes` and `after_bytes`.
///
/// This is conservative. Without reading the file we cannot tell how many
/// lines can be skipped before alignment. A side has at most one line more
/// than it has bytes, which bounds the line count.
pub fn within_budget(edits: u64, before_bytes: u64, after_bytes: u64) -> bool {
    let lines = before_bytes.saturating_add(after_bytes).saturating_add(2);
    let budget = (MAX_EDITS as u64).min((MAX_WORK as u64 / lines).max(1));
    edits <= budget
}

/// The lines of one side as the pane compares them.
fn keys(source: Option<&str>) -> Vec<String> {
    let Some(source) = source.filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    let mut lines: Vec<&str> = source.split('\n').collect();
    let open = lines.last().is_some_and(|last| !last.is_empty());
    if !open {
        lines.pop();
    }
    let terminated = if open { lines.len() - 1 } else { lines.len() };
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            if index < terminated {
                line.strip_suffix('\r').unwrap_or(line).to_owned()
            } else {
                // An unterminated last line keeps any CR as text and never
                // equals a terminated line: "\n" cannot occur inside a line.
                format!("{line}\n")
            }
        })
        .collect()
}

/// Added and removed lines between two sides; `None` is a side that does not
/// exist (a new or deleted file).
pub fn count_lines(before: Option<&str>, after: Option<&str>) -> (u32, u32) {
    let left = keys(before);
    let right = keys(after);
    let mut head = 0;
    while head < left.len() && head < right.len() && left[head] == right[head] {
        head += 1;
    }
    let mut left_end = left.len();
    let mut right_end = right.len();
    while left_end > head && right_end > head && left[left_end - 1] == right[right_end - 1] {
        left_end -= 1;
        right_end -= 1;
    }
    let a = &left[head..left_end];
    let b = &right[head..right_end];
    let (n, m) = (a.len(), b.len());
    let clamp = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    match edit_distance(a, b) {
        // A shortest script of `d` edits removes (d + n − m) / 2 lines and
        // adds (d + m − n) / 2.
        Some(d) => (
            clamp((d + m).saturating_sub(n) / 2),
            clamp((d + n).saturating_sub(m) / 2),
        ),
        None => (clamp(m), clamp(n)),
    }
}

fn budget(size: usize) -> usize {
    size.min(MAX_EDITS).min((MAX_WORK / size).max(1))
}

fn candidates<'a>(lines: &'a [String], other: &[String]) -> Vec<&'a String> {
    let possible: HashSet<_> = other.iter().collect();
    lines.iter().filter(|key| possible.contains(*key)).collect()
}

/// The pane restores each skipped line at its original position. For the
/// distance we only need their number, regardless of how Myers breaks ties.
fn edit_distance(a: &[String], b: &[String]) -> Option<usize> {
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return Some(n + m);
    }
    let max = budget(n + m);
    if let Some(d) = myers(a, b, max.min(QUICK_EDITS)) {
        return Some(d);
    }
    let left = candidates(a, b);
    if left.is_empty() {
        return Some(n + m);
    }
    let right = candidates(b, a);
    let size = left.len() + right.len();
    let forced = n + m - size;
    if forced == 0 && max <= QUICK_EDITS {
        return None;
    }
    myers(&left, &right, budget(size)).map(|d| d + forced)
}

/// The length of the shortest edit script (Myers, 1986), or `None` past the budget.
fn myers<T: Eq>(a: &[T], b: &[T], max: usize) -> Option<usize> {
    let (n, m) = (a.len(), b.len());
    if n.abs_diff(m) > max {
        return None;
    }
    let offset = max + 1;
    let mut v = vec![0usize; 2 * max + 3];
    for d in 0..=max {
        let d_signed = d as isize;
        let mut k = -d_signed;
        while k <= d_signed {
            let index = (offset as isize + k) as usize;
            let mut x = if k == -d_signed || (k != d_signed && v[index - 1] < v[index + 1]) {
                v[index + 1]
            } else {
                v[index - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n && y >= m {
                return Some(d);
            }
            k += 2;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::count_lines;

    #[test]
    fn counts_follow_the_review_pane() {
        assert_eq!(count_lines(Some("a\nb\n"), Some("a\nb\n")), (0, 0));
        assert_eq!(count_lines(Some("a\nb\n"), Some("a\nc\n")), (1, 1));
        assert_eq!(count_lines(Some("a\n"), Some("a\nb\n")), (1, 0));
        assert_eq!(count_lines(Some("a\nb\n"), Some("a\n")), (0, 1));
        assert_eq!(count_lines(None, Some("one\ntwo\n")), (2, 0));
        assert_eq!(count_lines(Some("one\ntwo"), None), (0, 2));
        // A CRLF conversion changes no line; the final newline does.
        assert_eq!(count_lines(Some("a\nb\n"), Some("a\r\nb\r\n")), (0, 0));
        assert_eq!(count_lines(Some("a\nb\n"), Some("a\nb")), (1, 1));
    }
}

#[cfg(test)]
mod shared_fixture {
    use super::count_lines;

    fn side(value: &serde_json::Value) -> Option<String> {
        match value {
            serde_json::Value::Null => None,
            serde_json::Value::String(text) => Some(text.clone()),
            _ => {
                let runs: Vec<(String, usize)> =
                    serde_json::from_value(value.clone()).expect("text runs");
                Some(runs.into_iter().map(|(text, n)| text.repeat(n)).collect())
            }
        }
    }

    /// The same cases `diff.test.ts` checks against the pane's diff.
    #[test]
    fn agrees_with_the_review_pane_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/line_counts.json"))
                .expect("fixture parses");
        let cases = fixture["cases"].as_array().expect("cases");
        assert!(!cases.is_empty());
        for case in cases {
            let before = side(&case["before"]);
            let after = side(&case["after"]);
            let expected = (
                case["added"].as_u64().expect("added") as u32,
                case["removed"].as_u64().expect("removed") as u32,
            );
            assert_eq!(
                count_lines(before.as_deref(), after.as_deref()),
                expected,
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn no_lines_in_common_counts_every_middle_line() {
        let before: String = (0..3_000).map(|index| format!("old {index}\n")).collect();
        let after: String = (0..3_000).map(|index| format!("new {index}\n")).collect();
        assert_eq!(count_lines(Some(&before), Some(&after)), (3_000, 3_000));
    }
}
