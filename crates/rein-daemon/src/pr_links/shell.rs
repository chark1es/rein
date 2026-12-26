//! Pull requests an agent opens from its shell.
//!
//! Agents run `gh pr create`, `glab mr create` or `tea pr create` rather than
//! rein's own button. Each prints the new page's URL on a line of its own.
//! The command decides whether the output may name a new pull request: only a
//! create that really runs counts, not one inside quotes, a comment or a
//! heredoc body.

use std::collections::VecDeque;
use std::iter::Peekable;
use std::str::Chars;

use rein_protocol::{ForgeRepoRef, ToolCall, ToolCallStatus};
use serde_json::Value;

/// Nested shells and substitutions read before giving up.
const MAX_DEPTH: u8 = 8;

/// The pull requests this finished call opened, as `find` reads their URLs.
///
/// Nothing when the output names more pull requests than the command creates,
/// since it is then unclear which are new, and none the command itself names.
pub(super) fn opened(
    call: &ToolCall,
    find: impl Fn(&str) -> Option<(ForgeRepoRef, u32)>,
) -> Vec<(ForgeRepoRef, u32)> {
    if call.status != ToolCallStatus::Completed || !crate::compaction::checkpoint::is_command(call)
    {
        return Vec::new();
    }
    let commands = commands_of(call);
    let creates = commands.iter().filter(|words| creates(words)).count();
    if creates == 0 {
        return Vec::new();
    }
    let mut found: Vec<(ForgeRepoRef, u32)> = Vec::new();
    for pull in call
        .output
        .as_deref()
        .unwrap_or_default()
        .lines()
        .filter_map(|line| find(line.trim()))
    {
        if !found.contains(&pull) {
            found.push(pull);
        }
    }
    if found.len() > creates {
        return Vec::new();
    }
    found.retain(|(_, number)| {
        let number = number.to_string();
        !commands.iter().flatten().any(|word| {
            word.trim_start_matches(['#', '!']) == number
                || word
                    .strip_suffix(&number)
                    .is_some_and(|rest| rest.ends_with('/'))
        })
    });
    found
}

/// Every simple command the call ran, as its words.
fn commands_of(call: &ToolCall) -> Vec<Vec<String>> {
    let input = call
        .input
        .as_ref()
        .and_then(|input| input.get("command").or_else(|| input.get("cmd")));
    let mut commands = Vec::new();
    match input {
        // A list is the program and its arguments, already split.
        Some(Value::Array(words)) => push_command(
            &mut commands,
            words
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect(),
            0,
        ),
        Some(Value::String(script)) => parse(script, 0, &mut commands),
        // An agent that sends no input shows the command as its summary.
        _ => parse(&call.summary, 0, &mut commands),
    }
    commands
}

/// Whether the words run a command that opens a pull or merge request.
fn creates(words: &[String]) -> bool {
    let mut words = words.iter().map(String::as_str);
    let nouns: &[&str] = match words.next().map(program) {
        Some("gh") => &["pr"],
        Some("glab") => &["mr"],
        Some("tea") => &["pr", "pull", "pulls"],
        _ => return false,
    };
    // The noun and the verb, past any global flag. `-R` takes a value.
    let mut path = Vec::new();
    let mut only_shows = false;
    while let Some(word) = words.next() {
        match word {
            "-h" | "--help" | "--dry-run" | "-w" | "--web" => only_shows = true,
            "-R" | "--repo" | "--hostname" if path.len() < 2 => {
                words.next();
            }
            _ if word.starts_with('-') => {}
            _ => path.push(word),
        }
    }
    !only_shows
        && path.first().is_some_and(|noun| nouns.contains(noun))
        && path
            .get(1)
            .is_some_and(|verb| matches!(*verb, "create" | "new"))
}

/// A program's name without its folder or Windows suffix.
fn program(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// Adds one simple command, or the commands of the script it hands a shell.
fn push_command(commands: &mut Vec<Vec<String>>, mut words: Vec<String>, depth: u8) {
    let lead = words
        .iter()
        .take_while(|word| {
            is_assignment(word)
                || matches!(
                    word.as_str(),
                    "if" | "then"
                        | "elif"
                        | "else"
                        | "while"
                        | "until"
                        | "do"
                        | "!"
                        | "{"
                        | "time"
                        | "env"
                        | "exec"
                        | "command"
                        | "nohup"
                )
        })
        .count();
    words.drain(..lead);
    let Some(first) = words.first() else {
        return;
    };
    if matches!(program(first), "sh" | "bash" | "zsh" | "dash") {
        // `bash -lc '…'`: the word after the flags with a `c` is a script.
        let script = words
            .iter()
            .position(|word| {
                word.starts_with('-') && !word.starts_with("--") && word.ends_with('c')
            })
            .and_then(|flag| words.get(flag + 1));
        if let Some(script) = script {
            parse(script, depth + 1, commands);
            return;
        }
    }
    commands.push(words);
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

/// Reads a shell script's simple commands, substitutions included.
fn parse(script: &str, depth: u8, commands: &mut Vec<Vec<String>>) {
    if depth <= MAX_DEPTH {
        Parser {
            rest: script.chars().peekable(),
            heredocs: VecDeque::new(),
            commands,
        }
        .list(None, depth);
    }
}

struct Parser<'a> {
    rest: Peekable<Chars<'a>>,
    /// Heredocs whose bodies start after this line: the closing word, and
    /// whether tabs before it are ignored.
    heredocs: VecDeque<(String, bool)>,
    commands: &'a mut Vec<Vec<String>>,
}

impl Parser<'_> {
    /// Reads commands up to `end`, which closes the group or substitution
    /// this list is in.
    fn list(&mut self, end: Option<char>, depth: u8) {
        let mut words: Vec<String> = Vec::new();
        let mut word: Option<String> = None;
        while let Some(ch) = self.rest.next() {
            if Some(ch) == end {
                break;
            }
            match ch {
                '\\' => match self.rest.next() {
                    Some('\n') | None => {}
                    Some(escaped) => word.get_or_insert_default().push(escaped),
                },
                '\'' => {
                    let text = word.get_or_insert_default();
                    text.extend(self.rest.by_ref().take_while(|ch| *ch != '\''));
                }
                '"' => {
                    let quoted = self.double_quoted(depth);
                    word.get_or_insert_default().push_str(&quoted);
                }
                '`' => {
                    self.nested('`', depth);
                    word.get_or_insert_default();
                }
                '$' if self.rest.peek() == Some(&'(') => {
                    self.rest.next();
                    self.nested(')', depth);
                    word.get_or_insert_default();
                }
                '#' if word.is_none() => while self.rest.next_if(|ch| *ch != '\n').is_some() {},
                '<' if self.rest.peek() == Some(&'<') => {
                    self.rest.next();
                    words.extend(word.take());
                    // `<<<` hands over one word, which reads as an argument.
                    if self.rest.next_if_eq(&'<').is_none() {
                        self.heredoc();
                    }
                }
                // `2>&1` and `&>file` redirect; they end nothing.
                '&' if word.as_ref().is_some_and(|word| word.ends_with(['>', '<'])) => {
                    word.get_or_insert_default().push('&');
                }
                '&' if self.rest.peek() == Some(&'>') => word.get_or_insert_default().push('&'),
                ';' | '&' | '|' | '\n' | '(' | ')' => {
                    words.extend(word.take());
                    push_command(self.commands, std::mem::take(&mut words), depth);
                    match ch {
                        '\n' => self.skip_heredocs(),
                        '(' => self.nested(')', depth),
                        _ => {}
                    }
                }
                ch if ch.is_whitespace() => words.extend(word.take()),
                ch => word.get_or_insert_default().push(ch),
            }
        }
        words.extend(word.take());
        push_command(self.commands, words, depth);
    }

    /// A group or substitution, whose commands run too.
    fn nested(&mut self, end: char, depth: u8) {
        if depth < MAX_DEPTH {
            self.list(Some(end), depth + 1);
        } else {
            // Deeper than anything a person writes: read no further.
            self.rest = "".chars().peekable();
        }
    }

    /// The text of a double-quoted string, after its opening quote.
    fn double_quoted(&mut self, depth: u8) -> String {
        let mut text = String::new();
        while let Some(ch) = self.rest.next() {
            match ch {
                '"' => break,
                '\\' => text.extend(self.rest.next()),
                '`' => self.nested('`', depth),
                '$' if self.rest.peek() == Some(&'(') => {
                    self.rest.next();
                    self.nested(')', depth);
                }
                ch => text.push(ch),
            }
        }
        text
    }

    /// Reads a heredoc's closing word, after its `<<`.
    fn heredoc(&mut self) {
        let tabs = self.rest.next_if_eq(&'-').is_some();
        while self.rest.next_if(|ch| matches!(ch, ' ' | '\t')).is_some() {}
        let mut close = String::new();
        while let Some(ch) = self
            .rest
            .next_if(|ch| !ch.is_whitespace() && !matches!(ch, ';' | '&' | '|' | '<' | '>' | ')'))
        {
            if !matches!(ch, '\'' | '"' | '\\') {
                close.push(ch);
            }
        }
        if !close.is_empty() {
            self.heredocs.push_back((close, tabs));
        }
    }

    /// Skips the bodies of the heredocs the line just ended opened.
    fn skip_heredocs(&mut self) {
        while let Some((close, tabs)) = self.heredocs.pop_front() {
            loop {
                let line: String = self.rest.by_ref().take_while(|ch| *ch != '\n').collect();
                let end = if tabs {
                    line.trim_start_matches('\t')
                } else {
                    &line
                };
                if end == close || self.rest.peek().is_none() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rein_forge::{ForgeHosts, parse_pr_url};
    use serde_json::json;

    use super::*;

    const URL: &str = "https://github.com/rein/api/pull/7";

    fn call(input: Value, output: &str) -> ToolCall {
        ToolCall {
            tool_call_id: "call_1".into(),
            name: "Bash".into(),
            status: ToolCallStatus::Completed,
            summary: String::new(),
            input: Some(json!({ "command": input })),
            is_command: None,
            output: Some(output.into()),
            started_at: chrono::Utc::now(),
            completed_at: Some(chrono::Utc::now()),
            stats: None,
            mcp_app: None,
        }
    }

    fn numbers(call: &ToolCall) -> Vec<u32> {
        opened(call, |line| parse_pr_url(line, &ForgeHosts::default()))
            .into_iter()
            .map(|(_, number)| number)
            .collect()
    }

    #[test]
    fn a_create_that_ran_names_its_pull_request() {
        for command in [
            "gh pr create --fill",
            "gh pr new --title 'Fix 7 bugs' --body x",
            "gh -R rein/api pr create --fill",
            "cd api && git push -u origin fix && gh pr create --fill 2>&1 | tail -3",
            "GH_TOKEN=x /usr/bin/gh pr create --fill; echo done",
            "zsh -lc 'gh pr create --fill'",
            "bash -lc \"cd api && gh pr create --title \\\"A\\\"\"",
            "URL=$(gh pr create --fill)\necho \"$URL\"",
            "echo \"$(gh pr create --fill)\"",
            "if git push; then gh pr create --fill; fi",
            "(cd api; gh pr create --fill)",
            // The usual way an agent writes a body: quotes, code and a
            // closing bracket inside the heredoc end nothing.
            "gh pr create --title \"Fix\" --body \"$(cat <<'EOF'\n## Summary\nIt's (almost) `done`\nEOF\n)\"",
            "cat > body.md <<-EOF\n\tdon't \"stop\n\tEOF\ngh pr create --body-file body.md",
            "cat <<EOF >body.md && git push\nbody\nEOF\ngh pr create -F body.md",
            "tr a b <<< 'x' && gh pr create --fill",
            "# opens it\ngh pr create \\\n  --fill",
        ] {
            let call = call(json!(command), &format!("Creating pull request\n\n{URL}\n"));
            assert_eq!(numbers(&call), [7], "{command}");
        }
    }

    #[test]
    fn a_create_that_did_not_run_names_none() {
        for command in [
            "echo \"gh pr create\"",
            "echo 'gh pr create --fill'",
            "echo gh pr create",
            "git commit -m 'Teach gh pr create'",
            "cat <<'EOF'\ngh pr create --fill\nEOF",
            "cat <<A <<B\ngh pr create\nA\ngh pr create\nB",
            "# gh pr create --fill\nls",
            "gh pr create --help",
            "gh pr create --web",
            "gh pr create --dry-run",
            "gh pr list && gh pr view",
            "gh issue create --title x",
            "grep -rn 'gh pr create' docs",
        ] {
            assert!(numbers(&call(json!(command), URL)).is_empty(), "{command}");
        }
        let mut failed = call(json!("gh pr create --fill"), URL);
        failed.status = ToolCallStatus::Failed;
        assert!(numbers(&failed).is_empty(), "a failed call opened nothing");
        let mut edit = call(json!("gh pr create --fill"), URL);
        edit.is_command = Some(false);
        assert!(numbers(&edit).is_empty(), "not a shell");
    }

    #[test]
    fn only_a_new_pull_request_counts() {
        let create = |command: &str, output: &str| numbers(&call(json!(command), output));
        // The command names 5 itself, so 5 is an older one.
        assert!(
            create(
                "gh pr view 5 && gh pr create --fill",
                "https://github.com/rein/api/pull/5"
            )
            .is_empty()
        );
        assert!(
            create(
                "gh pr create --body https://github.com/rein/api/pull/5",
                "https://github.com/rein/api/pull/5"
            )
            .is_empty()
        );
        // One create cannot have opened two.
        let two = format!("{URL}\nhttps://github.com/rein/api/pull/8");
        assert!(create("gh pr list --json url && gh pr create --fill", &two).is_empty());
        assert_eq!(create("gh pr create -B a; gh pr create -B b", &two), [7, 8]);
        // A URL inside a sentence is not the line the command prints.
        assert!(create("gh pr create --fill", &format!("see {URL}")).is_empty());
        assert!(create("gh pr create --fill", "https://example.org/a/b/pull/7").is_empty());
    }

    #[test]
    fn other_command_lines_and_agents() {
        let merge = "https://gitlab.com/team/api/-/merge_requests/3";
        assert_eq!(numbers(&call(json!("glab mr create --fill"), merge)), [3]);
        assert_eq!(numbers(&call(json!("glab mr new -f"), merge)), [3]);
        let pull = "https://codeberg.org/team/api/pulls/9";
        assert_eq!(numbers(&call(json!("tea pulls create -t x"), pull)), [9]);
        // Already split into words, as some agents send it.
        let split = json!(["bash", "-lc", "git push && gh pr create --fill"]);
        assert_eq!(numbers(&call(split, URL)), [7]);
        assert!(numbers(&call(json!(["echo", "gh pr create"]), URL)).is_empty());
        // Only a summary.
        let mut summary = call(Value::Null, URL);
        summary.input = None;
        summary.summary = "gh pr create --fill".into();
        assert_eq!(numbers(&summary), [7]);
    }

    #[test]
    fn a_broken_script_ends() {
        for script in ["\"", "'", "$(", "<<", "<<EOF", "<<EOF\nx", "`", "((", "\\"] {
            let _ = numbers(&call(json!(script), URL));
        }
        let deep = format!("{}gh pr create", "$(".repeat(10_000));
        assert!(numbers(&call(json!(deep), URL)).is_empty());
    }
}
