//! "Allow for this session" on a Claude permission prompt (ADR-253).
//!
//! The CLI remembers a permission when the answer carries
//! `updatedPermissions`. rein builds those from the rules the CLI suggests
//! for the call, always for the session only, and never lets one change the
//! permission mode: that is the thread's own setting, with its own caps. The
//! option's label names what is remembered, as a suggested rule can cover
//! more than the one call on the card.

use rein_protocol::ApprovalOption;
use serde_json::{Value, json};

use crate::tool_summary::one_line;

/// The id of the option that allows a tool call and remembers it for the rest
/// of the Claude session.
pub const ALLOW_SESSION_OPTION: &str = "allow_session";

/// The longest description of the remembered rules on the option. A longer
/// one is not offered: the person would allow a rule they cannot read.
const MAX_LABEL_CHARS: usize = 80;

/// What choosing [`ALLOW_SESSION_OPTION`] on one prompt remembers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionGrant {
    /// The `updatedPermissions` the answer carries.
    pub(crate) updates: Vec<Value>,
    /// The rules in words.
    covers: String,
}

impl SessionGrant {
    /// The card's option for this grant.
    pub(super) fn option(&self) -> ApprovalOption {
        ApprovalOption {
            id: ALLOW_SESSION_OPTION.to_owned(),
            label: format!("Allow for this session: {}", self.covers),
            decision: Some(rein_protocol::ApprovalDecision::Approve),
        }
    }

    fn new(updates: Vec<Value>) -> Option<Self> {
        let covers: Vec<String> = updates.iter().flat_map(describe).collect();
        let covers = covers.join(", ");
        let readable = !covers.is_empty()
            && covers.chars().count() <= MAX_LABEL_CHARS
            // Whatever the label would leave out or fold (a line break, a run
            // of spaces) is a part of the rule the person does not see.
            && one_line(&covers) == covers;
        readable.then_some(Self { covers, updates })
    }
}

/// The grant a `can_use_tool` request can offer, or `None` when nothing
/// narrow enough can be remembered for it.
pub(super) fn offer(tool: &str, input: &Value, request: &Value) -> Option<SessionGrant> {
    if request["requires_user_interaction"] == true {
        return None;
    }
    // For an edit the CLI suggests the accept-edits mode. rein remembers the
    // file's folder instead, which leaves the thread's mode as it reads, or
    // the file alone where the folder holds the person's whole home.
    if is_edit_tool(tool) {
        let path = input["file_path"]
            .as_str()
            .or_else(|| input["notebook_path"].as_str())?;
        return SessionGrant::new(vec![allow_rule(json!({
            "toolName": "Edit",
            "ruleContent": edit_pattern(path, &home_folders())?,
        }))]);
    }
    let suggested: Vec<Value> = request["permission_suggestions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(for_session)
        .collect();
    if !suggested.is_empty() {
        return SessionGrant::new(suggested);
    }
    let rule = if matches!(tool, "Bash" | "PowerShell") {
        // The CLI suggests nothing for a command it cannot reduce to a
        // pattern, so only that exact command is remembered.
        let command = input["command"].as_str()?;
        if command.trim().is_empty() || command.contains(['*', '\n', '\r']) {
            return None;
        }
        json!({ "toolName": tool, "ruleContent": command })
    } else {
        json!({ "toolName": tool })
    };
    SessionGrant::new(vec![allow_rule(rule)])
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

fn allow_rule(rule: Value) -> Value {
    json!({
        "type": "addRules",
        "rules": [rule],
        "behavior": "allow",
        "destination": "session",
    })
}

/// A suggestion as rein passes it on: an allow rule or a readable folder, for
/// this session. Anything else (a mode change, a removed rule) is dropped.
fn for_session(suggestion: &Value) -> Option<Value> {
    let kept = match suggestion["type"].as_str()? {
        "addRules" => suggestion["behavior"] == "allow",
        "addDirectories" => true,
        _ => false,
    };
    if !kept || describe(suggestion).is_empty() {
        return None;
    }
    let mut suggestion = suggestion.clone();
    suggestion["destination"] = json!("session");
    Some(suggestion)
}

/// Each rule or folder of an update, as the option's label names it.
fn describe(update: &Value) -> Vec<String> {
    let rules = update["rules"].as_array().into_iter().flatten();
    let folders = update["directories"].as_array().into_iter().flatten();
    rules
        .filter_map(|rule| {
            let tool = rule["toolName"].as_str()?;
            Some(match rule["ruleContent"].as_str() {
                Some(content) => format!("{tool}({content})"),
                None => format!("every {tool} call"),
            })
        })
        .chain(
            folders
                .filter_map(Value::as_str)
                .map(|folder| format!("access to {folder}")),
        )
        .collect()
}

/// The person's home folder, as written and with its links followed, in the
/// form of [`absolute`].
fn home_folders() -> Vec<String> {
    let Some(home) = crate::commands::user_home() else {
        return Vec::new();
    };
    let real = std::fs::canonicalize(&home).ok();
    std::iter::once(home)
        .chain(real)
        .filter_map(|folder| absolute(folder.to_str()?))
        .collect()
}

/// A plain absolute path with `/` between its parts; a Windows drive is
/// written `/c/`.
fn absolute(path: &str) -> Option<String> {
    let mut chars = path.chars();
    match (chars.next()?, chars.next(), chars.next()) {
        (drive, Some(':'), Some('/' | '\\')) if drive.is_ascii_alphabetic() => {
            let rest = path[2..].replace('\\', "/");
            // A drive's root is as wide as the disk's.
            (rest.rfind('/') != Some(0)).then(|| format!("/{}{rest}", drive.to_ascii_lowercase()))
        }
        ('/', ..) => Some(path.to_owned()),
        _ => None,
    }
}

/// The rule pattern an edit of `path` is remembered by: everything in its
/// folder, or only the file when that folder is one of `homes` or holds one.
/// `//` starts at the root of the disk. `None` for a path that is not absolute
/// or plain, and for a file at the root.
fn edit_pattern(path: &str, homes: &[String]) -> Option<String> {
    let path = absolute(path)?;
    let (folder, _) = path.rsplit_once('/')?;
    let mut parts = folder.split('/').skip(1).peekable();
    if parts.peek().is_none() || parts.any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    // Without case: a disk that ignores it has one folder for both.
    let inside = format!("{folder}/").to_ascii_lowercase();
    let holds_home = homes.iter().any(|home| {
        format!("{}/", home.trim_end_matches('/'))
            .to_ascii_lowercase()
            .starts_with(&inside)
    });
    let remembered = if holds_home { path.as_str() } else { folder };
    let mut pattern = String::from("/");
    for character in remembered.chars() {
        // A folder such as `[id]` is a name here, not a pattern.
        if matches!(character, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    if !holds_home {
        pattern.push_str("/**");
    }
    Some(pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(grant: &SessionGrant) -> Vec<Value> {
        grant
            .updates
            .iter()
            .map(|update| {
                assert_eq!(update["destination"], "session");
                update["rules"].clone()
            })
            .collect()
    }

    #[test]
    fn a_suggested_rule_is_kept_for_the_session_only() {
        let grant = offer(
            "Bash",
            &json!({ "command": "cargo test -p rein" }),
            &json!({ "permission_suggestions": [
                { "type": "addRules", "behavior": "allow", "destination": "localSettings",
                  "rules": [{ "toolName": "Bash", "ruleContent": "cargo test:*" }] },
                { "type": "setMode", "mode": "acceptEdits", "destination": "session" },
                { "type": "addRules", "behavior": "deny", "destination": "session",
                  "rules": [{ "toolName": "Read" }] }
            ]}),
        )
        .expect("a grant");
        assert_eq!(
            rules(&grant),
            [json!([{ "toolName": "Bash", "ruleContent": "cargo test:*" }])]
        );
        let option = grant.option();
        assert_eq!(option.id, ALLOW_SESSION_OPTION);
        assert_eq!(option.label, "Allow for this session: Bash(cargo test:*)");
    }

    #[test]
    fn an_edit_is_remembered_for_its_folder_and_never_as_a_mode() {
        let request = json!({ "permission_suggestions": [
            { "type": "setMode", "mode": "acceptEdits", "destination": "session" }
        ]});
        for (tool, path, pattern) in [
            ("Write", "/w/src/a.rs", "//w/src/**"),
            ("Edit", "/w/app/[id]/page.tsx", "//w/app/\\[id\\]/**"),
            ("Edit", "C:\\w\\src\\a.rs", "//c/w/src/**"),
        ] {
            let grant = offer(tool, &json!({ "file_path": path }), &request).expect("a grant");
            assert_eq!(
                rules(&grant),
                [json!([{ "toolName": "Edit", "ruleContent": pattern }])],
                "{path}"
            );
        }
        for path in [
            "/passwd",
            "C:\\a.txt",
            "a.rs",
            "/w/../etc/passwd",
            "/w//a.rs",
        ] {
            assert_eq!(
                offer("Write", &json!({ "file_path": path }), &request),
                None,
                "{path}"
            );
        }
    }

    /// The folder of a file in the home folder is everything the person has.
    #[test]
    fn a_file_directly_in_the_home_folder_is_remembered_alone() {
        let homes = ["/home/me".to_owned(), "/c/Users/me".to_owned()];
        for (path, pattern) in [
            ("/home/me/.zshrc", "//home/me/.zshrc"),
            ("/home/me/a[1].txt", "//home/me/a\\[1\\].txt"),
            ("/home/shared.txt", "//home/shared.txt"),
            ("C:\\users\\me\\a.txt", "//c/users/me/a.txt"),
            ("/home/me/code/a.rs", "//home/me/code/**"),
            ("/home/me2/a.rs", "//home/me2/**"),
        ] {
            assert_eq!(edit_pattern(path, &homes).as_deref(), Some(pattern));
        }
    }

    /// What the label cannot show in full is not offered.
    #[test]
    fn a_rule_that_does_not_fit_the_label_is_not_offered() {
        let long = format!("make {}", "x".repeat(MAX_LABEL_CHARS));
        let bash = |command: &str| offer("Bash", &json!({ "command": command }), &json!({}));
        assert_eq!(bash(&long), None);
        assert_eq!(bash("echo 'a  b'"), None, "the label would fold the spaces");
        let grant = bash("make all").expect("a grant");
        assert_eq!(
            grant.option().label,
            "Allow for this session: Bash(make all)"
        );
        // One long rule among readable ones hides as much.
        let suggested = json!({ "permission_suggestions": [
            { "type": "addRules", "behavior": "allow", "rules": [
                { "toolName": "Bash", "ruleContent": "cd:*" },
                { "toolName": "Bash", "ruleContent": long }
            ]}
        ]});
        assert_eq!(
            offer("Bash", &json!({ "command": "cd a" }), &suggested),
            None
        );
    }

    #[test]
    fn a_call_with_no_suggestion_is_remembered_narrowly() {
        let none = json!({});
        let grant = offer("Bash", &json!({ "command": "make all" }), &none).expect("a grant");
        assert_eq!(
            rules(&grant),
            [json!([{ "toolName": "Bash", "ruleContent": "make all" }])]
        );
        // A star would be a pattern, and a script has no one-line rule.
        for command in ["rm *.o", "a\nb", " "] {
            assert_eq!(offer("Bash", &json!({ "command": command }), &none), None);
        }
        let grant = offer("mcp__files__write", &json!({}), &none).expect("a grant");
        assert_eq!(
            rules(&grant),
            [json!([{ "toolName": "mcp__files__write" }])]
        );
        assert_eq!(
            offer(
                "Custom",
                &json!({}),
                &json!({ "requires_user_interaction": true })
            ),
            None
        );
    }
}
