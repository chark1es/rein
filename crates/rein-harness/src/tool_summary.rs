//! The one-line summary a collapsed tool row shows after the tool's name.
//!
//! Every harness has its own rules for the tools it knows (a shell call shows
//! its command, a read its path). For the rest (MCP tools, harness extras such
//! as `ScheduleWakeup`) the row still reads as words: the most telling string
//! field of the input, on one line and cut short. It is never the input's raw
//! JSON, which the row cannot show legibly; the full input is in the row's
//! details.

use serde_json::Value;

/// How many characters a summary keeps.
pub(crate) const SUMMARY_CHARS: usize = 140;

/// Fields that usually say what a call is for, most telling first.
const TELLING_KEYS: &[&str] = &[
    "description",
    "prompt",
    "query",
    "command",
    "cmd",
    "file_path",
    "filePath",
    "notebook_path",
    "path",
    "url",
    "pattern",
    "subject",
    "title",
    "name",
    "message",
    "text",
];

/// The most telling text of a tool's input, as one short line.
///
/// A string input is used as it is. An object gives its first non-blank
/// [`TELLING_KEYS`] field, else its first non-blank string field. Anything
/// else, or an object with no string to show, gives an empty summary.
pub(crate) fn input_summary(input: &Value) -> String {
    match input {
        Value::String(text) => one_line(text),
        Value::Object(object) => {
            let telling = TELLING_KEYS
                .iter()
                .filter_map(|key| object.get(*key).and_then(Value::as_str));
            let any = object.values().filter_map(Value::as_str);
            telling
                .chain(any)
                .map(one_line)
                .find(|text| !text.is_empty())
                .unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// `text` with every run of whitespace (newlines included) as one space,
/// trimmed and cut to [`SUMMARY_CHARS`] with an ellipsis.
pub(crate) fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= SUMMARY_CHARS {
        return joined;
    }
    let mut cut: String = joined.chars().take(SUMMARY_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schedule_wakeup_reads_as_its_prompt_not_json() {
        let input = json!({
            "delaySeconds": 1200,
            "noop": true,
            "prompt": "Check CI for the open PR",
            "reason": "watching CI",
        });
        assert_eq!(input_summary(&input), "Check CI for the open PR");
    }

    #[test]
    fn a_telling_key_wins_over_field_order() {
        let input = json!({ "alpha": "first", "query": "the query" });
        assert_eq!(input_summary(&input), "the query");
    }

    #[test]
    fn an_unknown_shape_falls_back_to_its_first_string() {
        let input = json!({ "count": 3, "owner": "  rein  ", "repo": "app" });
        assert_eq!(input_summary(&input), "rein");
    }

    #[test]
    fn nothing_to_say_is_empty_never_json() {
        assert_eq!(input_summary(&json!({ "n": 1, "flag": true })), "");
        assert_eq!(input_summary(&json!({ "blank": "   " })), "");
        assert_eq!(input_summary(&json!([1, 2])), "");
        assert_eq!(input_summary(&Value::Null), "");
    }

    #[test]
    fn a_summary_is_one_short_line() {
        assert_eq!(one_line("echo a\n  && echo b"), "echo a && echo b");
        let long = "x".repeat(SUMMARY_CHARS + 20);
        let cut = one_line(&long);
        assert_eq!(cut.chars().count(), SUMMARY_CHARS);
        assert!(cut.ends_with('…'));
    }
}
