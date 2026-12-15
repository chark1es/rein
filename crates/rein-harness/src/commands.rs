//! The commands and skills a harness offers, for the composer's `/` menu.
//!
//! Every entry comes from the harness itself, never from a table in rein:
//!
//! - Claude Code answers its SDK `initialize` control request with its
//!   built-in commands (read with `--safe-mode`, so no hook runs), and reads
//!   skills from `skills/<name>/SKILL.md` and custom commands from
//!   `commands/**/*.md` under its config folder and the project's `.claude`.
//!   Both run as `/name`.
//! - Codex reads skills from `$CODEX_HOME/skills` (and its `.system` folder)
//!   and the project's `.agents/skills`; a prompt mentions one as `$name`.
//!   Its own slash commands belong to its terminal UI, not to the app-server
//!   rein drives, so none are listed.
//! - An ACP agent advertises `available_commands` in its session; the daemon
//!   keeps the last list each session sent.
//!
//! A harness without any of these (OpenCode runs commands through a separate
//! API rein does not call) lists nothing.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use rein_protocol::{HarnessCommand, HarnessCommandKind};
use serde_json::Value;

/// What a harness lists for the `/` menu, and whether its own CLI has the
/// `/goal` command (ADR-144).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandSet {
    /// Every command and skill, without duplicates by invocation.
    pub commands: Vec<HarnessCommand>,
    /// Whether the CLI's built-in commands (not a project or personal
    /// command file) include `/goal`.
    pub native_goal: bool,
}

/// Whether a CLI's built-in command list has its own `/goal`.
fn has_native_goal(builtin: &[HarnessCommand]) -> bool {
    builtin
        .iter()
        .any(|command| command.invocation == "/goal" && command.kind == HarnessCommandKind::Command)
}

/// The menu for a CLI with built-in commands and command files: the files
/// first (project, then personal), then the built-ins, one entry per
/// invocation. Whether the CLI has `/goal` is read from `builtin` alone.
pub fn command_set(files: Vec<Vec<HarnessCommand>>, builtin: Vec<HarnessCommand>) -> CommandSet {
    let native_goal = has_native_goal(&builtin);
    let mut lists = files;
    lists.push(builtin);
    CommandSet {
        commands: merge(lists),
        native_goal,
    }
}

/// Most entries read from one folder, so a huge tree cannot stall a read.
const MAX_ENTRIES_PER_ROOT: usize = 400;
/// How much of a `SKILL.md` or command file is read for its frontmatter.
const MAX_HEAD_BYTES: u64 = 32 * 1024;
/// How deep a command folder is walked (`commands/a/b/name.md`).
const MAX_COMMAND_DEPTH: usize = 3;
/// Longest description kept; the menu shows one line.
const MAX_DESCRIPTION_CHARS: usize = 240;

/// The commands Claude Code's `initialize` reply lists.
///
/// The SDK control reply nests them as `response.response.commands`, each with
/// `name`, `description` and an optional `menuDescription`; a real CLI's reply
/// was checked against this shape in the ADR-119 review.
///
/// Internal entries (named with a leading `__`) are left out. The short
/// `menuDescription` is preferred to the long description when there is one.
pub fn parse_claude_commands(reply: &Value) -> Vec<HarnessCommand> {
    let Some(commands) = reply
        .get("response")
        .and_then(|response| response.get("response"))
        .and_then(|inner| inner.get("commands"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    commands
        .iter()
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?.trim();
            if name.is_empty() || name.starts_with("__") || name.contains(char::is_whitespace) {
                return None;
            }
            let description = text(entry, "menuDescription").or_else(|| {
                let full = text(entry, "description")?;
                // `descriptionEnding` is a tag (" (user)") appended to the
                // description; the menu groups entries itself.
                let ending = text(entry, "descriptionEnding").unwrap_or_default();
                Some(
                    full.strip_suffix(ending.as_str())
                        .unwrap_or(&full)
                        .trim()
                        .to_owned(),
                )
            });
            Some(HarnessCommand {
                name: name.to_owned(),
                kind: HarnessCommandKind::Command,
                invocation: format!("/{name}"),
                description: description.map(|value| clip(&value)),
                argument_hint: text(entry, "argumentHint"),
            })
        })
        .collect()
}

fn text(entry: &Value, key: &str) -> Option<String> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The skills in `root`: every folder with a `SKILL.md`, one level down and
/// inside dot-folders one more level (Codex keeps its own under `.system`).
///
/// The skill's name is its frontmatter `name`, else its folder name; it runs
/// as `{sigil}{name}`.
pub fn skills_in(root: &Path, sigil: char) -> Vec<HarnessCommand> {
    let mut found = Vec::new();
    collect_skills(root, sigil, 0, &mut found);
    found.sort_by(|left, right| left.name.cmp(&right.name));
    found
}

fn collect_skills(dir: &Path, sigil: char, depth: usize, found: &mut Vec<HarnessCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if found.len() >= MAX_ENTRIES_PER_ROOT {
            return;
        }
        // Symlinked skill folders are common (a skill shared between
        // harnesses), so follow the link for the type check.
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().into_owned();
        let skill_file = path.join("SKILL.md");
        if skill_file.is_file() {
            let head = read_head(&skill_file).unwrap_or_default();
            let meta = frontmatter(&head);
            let name = meta
                .name
                .filter(|name| is_command_name(name))
                .unwrap_or(folder);
            if !is_command_name(&name) {
                continue;
            }
            found.push(HarnessCommand {
                invocation: format!("{sigil}{name}"),
                name,
                kind: HarnessCommandKind::Skill,
                description: meta.description.map(|value| clip(&value)),
                argument_hint: None,
            });
        } else if depth == 0 && folder.starts_with('.') {
            collect_skills(&path, sigil, depth + 1, found);
        }
    }
}

/// Claude Code's custom commands in `root`: `name.md` runs as `/name`, and a
/// file in a subfolder as `/folder:name`.
pub fn command_files_in(root: &Path) -> Vec<HarnessCommand> {
    let mut found = Vec::new();
    collect_command_files(root, &[], &mut found);
    found.sort_by(|left, right| left.name.cmp(&right.name));
    found
}

fn collect_command_files(dir: &Path, prefix: &[String], found: &mut Vec<HarnessCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if found.len() >= MAX_ENTRIES_PER_ROOT {
            return;
        }
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            if prefix.len() + 1 < MAX_COMMAND_DEPTH {
                let mut next = prefix.to_vec();
                next.push(file_name);
                collect_command_files(&path, &next, found);
            }
            continue;
        }
        let Some(stem) = file_name.strip_suffix(".md") else {
            continue;
        };
        let mut parts = prefix.to_vec();
        parts.push(stem.to_owned());
        let name = parts.join(":");
        if !is_command_name(&name) {
            continue;
        }
        let head = read_head(&path).unwrap_or_default();
        let meta = frontmatter(&head);
        found.push(HarnessCommand {
            invocation: format!("/{name}"),
            name,
            kind: HarnessCommandKind::Command,
            description: meta
                .description
                .or_else(|| first_line(&meta.body))
                .map(|value| clip(&value)),
            argument_hint: meta.argument_hint,
        });
    }
}

/// A name a prompt can carry after its sigil: no spaces, no control
/// characters, not empty.
fn is_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn read_head(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_HEAD_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Default)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
    argument_hint: Option<String>,
    body: String,
}

/// The few flat keys the menu shows, from a leading `---` YAML block.
///
/// Only top-level `key: value` lines are read; a folded or literal block
/// (`description: >`) is joined into one line.
fn frontmatter(source: &str) -> Frontmatter {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut lines = source.lines();
    let mut meta = Frontmatter::default();
    if lines.next().map(str::trim_end) != Some("---") {
        meta.body = source.to_owned();
        return meta;
    }
    let mut current: Option<(String, Vec<String>)> = None;
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut closed = false;
    let mut body = Vec::new();
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if indented {
            if let Some((_, parts)) = current.as_mut() {
                parts.push(line.trim().to_owned());
            }
            continue;
        }
        if let Some((key, parts)) = current.take() {
            fields.push((key, parts.join(" ")));
        }
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim();
            let value = if matches!(value, ">" | "|" | ">-" | "|-") {
                ""
            } else {
                value
            };
            current = Some((key.trim().to_owned(), vec![value.to_owned()]));
        }
    }
    if let Some((key, parts)) = current.take() {
        fields.push((key, parts.join(" ")));
    }
    if !closed {
        meta.body = source.to_owned();
        return meta;
    }
    for line in lines {
        body.push(line);
    }
    meta.body = body.join("\n");
    for (key, value) in fields {
        let value = unquote(value.trim());
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "name" => meta.name = Some(value),
            "description" => meta.description = Some(value),
            "argument-hint" | "argument_hint" => meta.argument_hint = Some(value),
            _ => {}
        }
    }
    meta
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = trimmed
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner.trim().to_owned();
        }
    }
    trimmed.to_owned()
}

fn first_line(body: &str) -> Option<String> {
    body.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_owned())
        .filter(|line| !line.is_empty())
}

fn clip(value: &str) -> String {
    let single: String = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= MAX_DESCRIPTION_CHARS {
        return single;
    }
    let mut clipped: String = single.chars().take(MAX_DESCRIPTION_CHARS - 1).collect();
    clipped.push('…');
    clipped
}

/// Joins lists in order, keeping the first entry for each invocation, with
/// commands before skills.
pub fn merge(lists: impl IntoIterator<Item = Vec<HarnessCommand>>) -> Vec<HarnessCommand> {
    let mut seen = HashSet::new();
    let mut commands = Vec::new();
    let mut skills = Vec::new();
    for list in lists {
        for entry in list {
            if !seen.insert(entry.invocation.clone()) {
                continue;
            }
            match entry.kind {
                HarnessCommandKind::Command => commands.push(entry),
                HarnessCommandKind::Skill => skills.push(entry),
            }
        }
    }
    commands.extend(skills);
    commands
}

/// Where Claude Code reads skills and custom commands: its config folder
/// (`$CLAUDE_CONFIG_DIR`, else `~/.claude`) and the project's `.claude`.
pub fn claude_roots(config: Option<&Path>, workspace: Option<&Path>) -> Vec<(PathBuf, RootKind)> {
    let mut roots = Vec::new();
    if let Some(workspace) = workspace {
        let project = workspace.join(".claude");
        roots.push((project.join("commands"), RootKind::Commands));
        roots.push((project.join("skills"), RootKind::Skills));
    }
    if let Some(config) = config {
        roots.push((config.join("commands"), RootKind::Commands));
        roots.push((config.join("skills"), RootKind::Skills));
    }
    roots
}

/// Where Codex reads skills: the project's `.agents/skills` and
/// `$CODEX_HOME/skills`.
pub fn codex_roots(codex_home: Option<&Path>, workspace: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(workspace) = workspace {
        roots.push(workspace.join(".agents").join("skills"));
    }
    if let Some(home) = codex_home {
        roots.push(home.join("skills"));
    }
    roots
}

/// The person's home folder, where harness config folders live.
pub(crate) fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

/// What a folder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
    /// `commands/**/*.md`.
    Commands,
    /// `skills/<name>/SKILL.md`.
    Skills,
}

/// Reads Claude Code's custom commands and skills from `roots`.
pub fn claude_files(roots: &[(PathBuf, RootKind)]) -> Vec<Vec<HarnessCommand>> {
    roots
        .iter()
        .map(|(root, kind)| match kind {
            RootKind::Commands => command_files_in(root),
            RootKind::Skills => skills_in(root, '/'),
        })
        .collect()
}

/// The commands an ACP agent advertised, as the composer runs them.
pub fn acp_commands(
    advertised: &[(String, Option<String>, Option<String>)],
) -> Vec<HarnessCommand> {
    advertised
        .iter()
        .filter(|(name, _, _)| is_command_name(name.trim_start_matches('/')))
        .map(|(name, description, hint)| {
            let name = name.trim_start_matches('/').to_owned();
            HarnessCommand {
                invocation: format!("/{name}"),
                name,
                kind: HarnessCommandKind::Command,
                description: description
                    .as_deref()
                    .map(clip)
                    .filter(|text| !text.is_empty()),
                argument_hint: hint.clone().filter(|text| !text.trim().is_empty()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(invocation: &str) -> HarnessCommand {
        HarnessCommand {
            name: invocation[1..].to_owned(),
            kind: HarnessCommandKind::Command,
            invocation: invocation.to_owned(),
            description: None,
            argument_hint: None,
        }
    }

    /// GPT P1 (ADR-144): on an older Claude Code without `/goal`, a project
    /// command file named `goal` is listed but is not the CLI's goal feature.
    #[test]
    fn only_the_clis_own_list_says_it_has_goal() {
        let older = command_set(
            vec![vec![entry("/goal")]],
            vec![entry("/compact"), entry("/clear")],
        );
        assert!(!older.native_goal);
        assert!(older.commands.iter().any(|c| c.invocation == "/goal"));
        let newer = command_set(Vec::new(), vec![entry("/compact"), entry("/goal")]);
        assert!(newer.native_goal);
    }

    use serde_json::json;

    #[test]
    fn claude_reply_lists_commands_without_internal_ones() {
        let reply = json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": "x", "response": {"commands": [
                {"name": "compact", "description": "Free up context by summarizing", "argumentHint": "<optional instructions>", "builtin": true},
                {"name": "babysit-pr", "description": "Monitor a PR (user)", "descriptionEnding": " (user)", "argumentHint": ""},
                {"name": "code-review", "description": "Long text", "menuDescription": "Review the diff", "argumentHint": "[level]"},
                {"name": "__remote-workflow", "description": "internal"},
                {"name": "bad name", "description": "spaces"}
            ]}}
        });
        let commands = parse_claude_commands(&reply);
        let names: Vec<_> = commands.iter().map(|c| c.invocation.as_str()).collect();
        assert_eq!(names, ["/compact", "/babysit-pr", "/code-review"]);
        assert_eq!(
            commands[0].argument_hint.as_deref(),
            Some("<optional instructions>")
        );
        assert_eq!(commands[1].description.as_deref(), Some("Monitor a PR"));
        assert_eq!(commands[1].argument_hint, None);
        assert_eq!(commands[2].description.as_deref(), Some("Review the diff"));
    }

    #[test]
    fn a_reply_without_commands_lists_none() {
        assert!(parse_claude_commands(&json!({"response": {"response": {}}})).is_empty());
    }

    #[test]
    fn skills_are_read_from_their_frontmatter() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("skills");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(
            root.join("notes").join("SKILL.md"),
            "---\nname: release-notes\ndescription: >\n  Writes release\n  notes.\n---\n# Body\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".system").join("imagegen")).unwrap();
        std::fs::write(
            root.join(".system").join("imagegen").join("SKILL.md"),
            "---\ndescription: \"Makes images\"\n---\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        let skills = skills_in(&root, '$');
        let found: Vec<_> = skills
            .iter()
            .map(|s| (s.invocation.as_str(), s.description.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                ("$imagegen", Some("Makes images")),
                ("$release-notes", Some("Writes release notes.")),
            ]
        );
        assert!(skills.iter().all(|s| s.kind == HarnessCommandKind::Skill));
    }

    #[test]
    fn command_files_use_folders_as_namespaces() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("commands");
        std::fs::create_dir_all(root.join("git")).unwrap();
        std::fs::write(
            root.join("deploy.md"),
            "---\ndescription: Ship it\nargument-hint: <env>\n---\nDeploy to $1\n",
        )
        .unwrap();
        std::fs::write(root.join("git").join("tidy.md"), "Clean up the branch\n").unwrap();
        std::fs::write(root.join("notes.txt"), "not a command").unwrap();
        let commands = command_files_in(&root);
        let found: Vec<_> = commands
            .iter()
            .map(|c| {
                (
                    c.invocation.as_str(),
                    c.description.as_deref(),
                    c.argument_hint.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("/deploy", Some("Ship it"), Some("<env>")),
                ("/git:tidy", Some("Clean up the branch"), None),
            ]
        );
    }

    #[test]
    fn a_missing_folder_lists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(skills_in(&dir.path().join("nope"), '/').is_empty());
        assert!(command_files_in(&dir.path().join("nope")).is_empty());
    }

    #[test]
    fn merge_keeps_the_first_of_each_invocation_and_puts_skills_last() {
        let skill = HarnessCommand {
            name: "notes".into(),
            kind: HarnessCommandKind::Skill,
            invocation: "/notes".into(),
            description: None,
            argument_hint: None,
        };
        let command = |name: &str, description: &str| HarnessCommand {
            name: name.into(),
            kind: HarnessCommandKind::Command,
            invocation: format!("/{name}"),
            description: Some(description.into()),
            argument_hint: None,
        };
        let merged = merge([
            vec![skill.clone(), command("deploy", "project")],
            vec![command("deploy", "user"), command("compact", "builtin")],
        ]);
        let found: Vec<_> = merged
            .iter()
            .map(|c| (c.invocation.as_str(), c.description.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                ("/deploy", Some("project")),
                ("/compact", Some("builtin")),
                ("/notes", None),
            ]
        );
    }

    #[test]
    fn acp_commands_drop_a_leading_slash() {
        let commands = acp_commands(&[
            ("/plan".into(), Some("Make a plan".into()), None),
            ("web".into(), None, Some("<query>".into())),
            ("".into(), None, None),
        ]);
        let found: Vec<_> = commands.iter().map(|c| c.invocation.as_str()).collect();
        assert_eq!(found, ["/plan", "/web"]);
        assert_eq!(commands[1].argument_hint.as_deref(), Some("<query>"));
    }
}
