//! Reads and validates `rein.json` (ADR-147).
//!
//! The file is someone else's: a field rein does not know, a value of the
//! wrong type or a broken action is skipped with a warning, and the rest of
//! the file still applies. Only a file that is not a JSON object, or is too
//! large, is refused as a whole.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use rein_protocol::{
    MAX_PROJECT_ACTIONS, ProjectAction, ProjectActionIcon, ProjectConfig, ProjectConfigWarning,
    ProjectConfigWarningKind, WorktreeSubmodules,
};
use serde_json::{Map, Value};

/// The largest `rein.json` rein reads.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// The longest action name, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// The longest command, in bytes.
pub const MAX_COMMAND_BYTES: usize = 8 * 1024;
/// The longest icon path or preview URL, in bytes.
const MAX_PATH_BYTES: usize = 1024;

/// The name `worktree.setup` gets as an action.
pub const SETUP_ACTION: &str = "Setup";

/// A validated file and what was ignored in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    /// What applies.
    pub config: ProjectConfig,
    /// What was ignored.
    pub warnings: Vec<ProjectConfigWarning>,
}

struct Warnings(Vec<ProjectConfigWarning>);

impl Warnings {
    fn push(&mut self, kind: ProjectConfigWarningKind, path: impl Into<String>) {
        self.0.push(ProjectConfigWarning {
            kind,
            path: path.into(),
        });
    }

    fn unknown(&mut self, object: &Map<String, Value>, known: &[&str], prefix: &str) {
        for key in object.keys() {
            if !known.contains(&key.as_str()) {
                self.push(
                    ProjectConfigWarningKind::UnknownField,
                    join_path(prefix, key),
                );
            }
        }
    }
}

fn join_path(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

/// Parses `bytes` as a `rein.json`.
///
/// Returns why the whole file was refused: too large, not UTF-8 JSON, or not
/// an object.
pub fn parse(bytes: &[u8]) -> Result<Parsed, String> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(format!(
            "rein.json is {} KB; rein reads at most {} KB",
            bytes.len().div_ceil(1024),
            MAX_FILE_BYTES / 1024
        ));
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let Value::Object(root) = value else {
        return Err("rein.json must be a JSON object".to_owned());
    };
    let mut warnings = Warnings(Vec::new());
    warnings.unknown(&root, &["$schema", "icon", "scripts", "worktree"], "");
    let mut config = ProjectConfig::default();

    if let Some(icon) = root.get("icon") {
        match icon.as_str().filter(|path| relative_inside(path)) {
            Some(path) => config.icon = Some(path.to_owned()),
            None => warnings.push(ProjectConfigWarningKind::InvalidValue, "icon"),
        }
    }

    let mut setup: Option<String> = None;
    let mut setup_blocks = false;
    if let Some(worktree) = root.get("worktree") {
        match worktree {
            Value::Object(worktree) => {
                warnings.unknown(
                    worktree,
                    &[
                        "baseBranch",
                        "submodules",
                        "setup",
                        "setupAsync",
                        "create",
                        "remove",
                    ],
                    "worktree",
                );
                if let Some(branch) = worktree.get("baseBranch") {
                    match branch.as_str().map(str::trim) {
                        Some("") => {}
                        Some(branch) if crate::worktrees::create::is_valid_branch_name(branch) => {
                            config.base_branch = Some(branch.to_owned());
                        }
                        _ => warnings.push(
                            ProjectConfigWarningKind::InvalidValue,
                            "worktree.baseBranch",
                        ),
                    }
                }
                if let Some(submodules) = worktree.get("submodules") {
                    match submodules.as_str().and_then(submodules_value) {
                        Some(mode) => config.submodules = Some(mode),
                        None => warnings.push(
                            ProjectConfigWarningKind::InvalidValue,
                            "worktree.submodules",
                        ),
                    }
                }
                if let Some(command) = worktree.get("setup") {
                    match command.as_str().and_then(valid_command) {
                        Some(command) => setup = Some(command),
                        None => {
                            warnings.push(ProjectConfigWarningKind::InvalidValue, "worktree.setup")
                        }
                    }
                }
                setup_blocks = blocks(worktree, "setupAsync", "worktree", &mut warnings);
                let mut command = |key: &str| {
                    let value = worktree.get(key)?;
                    let command = value.as_str().and_then(valid_command);
                    if command.is_none() {
                        warnings.push(
                            ProjectConfigWarningKind::InvalidValue,
                            join_path("worktree", key),
                        );
                    }
                    command
                };
                config.worktree_create = command("create");
                config.worktree_remove = command("remove");
            }
            _ => warnings.push(ProjectConfigWarningKind::InvalidValue, "worktree"),
        }
    }

    let mut names = BTreeSet::new();
    if let Some(command) = setup {
        names.insert(SETUP_ACTION.to_lowercase());
        config.actions.push(ProjectAction {
            name: SETUP_ACTION.to_owned(),
            command,
            icon: ProjectActionIcon::Configure,
            run_on_worktree_create: true,
            run_on_settle: false,
            stop_on_settle: false,
            preview_url: None,
            blocks_first_turn: setup_blocks,
            auto_open_preview: false,
        });
    }
    if let Some(scripts) = root.get("scripts") {
        match scripts {
            Value::Array(scripts) => {
                for (index, script) in scripts.iter().enumerate() {
                    let path = format!("scripts[{index}]");
                    if config.actions.len() >= MAX_PROJECT_ACTIONS {
                        warnings.push(ProjectConfigWarningKind::TooManyActions, path);
                        break;
                    }
                    let Some(action) = action(script, &path, &mut warnings) else {
                        continue;
                    };
                    // Names are compared without case: two rows that read the
                    // same in a menu would be ambiguous to run by name.
                    if !names.insert(action.name.to_lowercase()) {
                        warnings.push(ProjectConfigWarningKind::DuplicateAction, path);
                        continue;
                    }
                    config.actions.push(action);
                }
            }
            _ => warnings.push(ProjectConfigWarningKind::InvalidValue, "scripts"),
        }
    }
    Ok(Parsed {
        config,
        warnings: warnings.0,
    })
}

/// One `scripts` entry, or `None` (with a warning) when it cannot run.
fn action(value: &Value, path: &str, warnings: &mut Warnings) -> Option<ProjectAction> {
    let Value::Object(object) = value else {
        warnings.push(ProjectConfigWarningKind::InvalidAction, path);
        return None;
    };
    warnings.unknown(
        object,
        &[
            "name",
            "command",
            "icon",
            "runOnWorktreeCreate",
            "runOnSettle",
            "stopOnSettle",
            "previewUrl",
            "async",
            "autoOpenPreview",
        ],
        path,
    );
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| {
            !name.is_empty()
                && name.chars().count() <= MAX_NAME_CHARS
                && !name.chars().any(|c| c.is_control() || hidden_char(c))
        });
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .and_then(valid_command);
    let (Some(name), Some(command)) = (name, command) else {
        warnings.push(ProjectConfigWarningKind::InvalidAction, path);
        return None;
    };
    let icon = match object.get("icon") {
        None => ProjectActionIcon::Play,
        Some(icon) => match icon.as_str().and_then(icon_value) {
            Some(icon) => icon,
            None => {
                warnings.push(
                    ProjectConfigWarningKind::InvalidValue,
                    join_path(path, "icon"),
                );
                ProjectActionIcon::Play
            }
        },
    };
    let mut flag = |key: &str| match object.get(key) {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            warnings.push(ProjectConfigWarningKind::InvalidValue, join_path(path, key));
            false
        }
    };
    let run_on_worktree_create = flag("runOnWorktreeCreate");
    let run_on_settle = flag("runOnSettle");
    let stop_on_settle = flag("stopOnSettle");
    let auto_open = flag("autoOpenPreview");
    let blocks_first_turn = blocks(object, "async", path, warnings);
    let preview_url = match object.get("previewUrl") {
        None => None,
        Some(url) => {
            let valid = url.as_str().filter(|url| preview_url(url));
            if valid.is_none() {
                warnings.push(
                    ProjectConfigWarningKind::InvalidValue,
                    join_path(path, "previewUrl"),
                );
            }
            valid.map(str::to_owned)
        }
    };
    // Nothing to open without a page.
    if auto_open && preview_url.is_none() {
        warnings.push(
            ProjectConfigWarningKind::InvalidValue,
            join_path(path, "autoOpenPreview"),
        );
    }
    Some(ProjectAction {
        name: name.to_owned(),
        command,
        icon,
        run_on_worktree_create,
        run_on_settle,
        stop_on_settle,
        auto_open_preview: auto_open && preview_url.is_some(),
        preview_url,
        blocks_first_turn,
    })
}

/// Whether `object[key]` (an `async` flag, on by default) is `false`: the
/// first turn then waits for the setup step.
fn blocks(object: &Map<String, Value>, key: &str, path: &str, warnings: &mut Warnings) -> bool {
    match object.get(key) {
        None => false,
        Some(Value::Bool(run_async)) => !run_async,
        Some(_) => {
            warnings.push(ProjectConfigWarningKind::InvalidValue, join_path(path, key));
            false
        }
    }
}

/// A command rein can hand to a shell: not blank, not huge, and with no
/// character that is invisible or reorders the text around it. The person
/// approves the command they read, so what they read must be what runs.
fn valid_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    (!trimmed.is_empty() && trimmed.len() <= MAX_COMMAND_BYTES && !trimmed.chars().any(hidden_char))
        .then(|| trimmed.to_owned())
}

/// Control characters other than tab and line breaks, line and paragraph
/// separators, and Unicode's format characters (category Cf): bidi overrides
/// and isolates, zero-width spaces and joiners, the BOM, tag characters. NUL
/// is one, and no shell argument can carry it anyway.
fn hidden_char(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{8}'
            | '\u{b}'
            | '\u{c}'
            | '\u{e}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

fn icon_value(icon: &str) -> Option<ProjectActionIcon> {
    Some(match icon {
        "play" => ProjectActionIcon::Play,
        "test" => ProjectActionIcon::Test,
        "lint" => ProjectActionIcon::Lint,
        "configure" => ProjectActionIcon::Configure,
        "build" => ProjectActionIcon::Build,
        "debug" => ProjectActionIcon::Debug,
        _ => return None,
    })
}

fn submodules_value(value: &str) -> Option<WorktreeSubmodules> {
    Some(match value {
        "recursive" => WorktreeSubmodules::Recursive,
        "top-level" => WorktreeSubmodules::TopLevel,
        "none" => WorktreeSubmodules::None,
        _ => return None,
    })
}

/// An `http`/`https` URL with a host.
fn preview_url(url: &str) -> bool {
    url.len() <= MAX_PATH_BYTES
        && url::Url::parse(url).is_ok_and(|parsed| {
            matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
        })
}

/// A relative path that names something inside the folder: no root, no
/// drive, no `..`.
fn relative_inside(path: &str) -> bool {
    !path.trim().is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.contains('\0')
        && !path.contains('\\')
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(value: serde_json::Value) -> Parsed {
        parse(value.to_string().as_bytes()).expect("parses")
    }

    fn kinds(parsed: &Parsed) -> Vec<(ProjectConfigWarningKind, &str)> {
        parsed
            .warnings
            .iter()
            .map(|warning| (warning.kind, warning.path.as_str()))
            .collect()
    }

    #[test]
    fn a_full_file_reads_every_field() {
        let parsed = parsed(serde_json::json!({
            "$schema": "https://example.invalid/rein.json",
            "icon": "assets/logo.svg",
            "worktree": {"baseBranch": "develop", "submodules": "top-level", "setup": "bun install"},
            "scripts": [
                {"name": "Dev", "command": "bun dev", "icon": "play", "previewUrl": "http://localhost:3000", "stopOnSettle": true},
                {"name": "Clean", "command": "cargo clean", "icon": "build", "runOnSettle": true}
            ]
        }));
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        let config = parsed.config;
        assert_eq!(config.icon.as_deref(), Some("assets/logo.svg"));
        assert_eq!(config.base_branch.as_deref(), Some("develop"));
        assert_eq!(config.submodules, Some(WorktreeSubmodules::TopLevel));
        let names: Vec<_> = config.actions.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Setup", "Dev", "Clean"]);
        assert!(config.actions[0].run_on_worktree_create);
        assert_eq!(config.actions[0].icon, ProjectActionIcon::Configure);
        assert_eq!(
            config.actions[1].preview_url.as_deref(),
            Some("http://localhost:3000")
        );
        assert!(config.actions[1].stop_on_settle);
        assert!(config.actions[2].run_on_settle);
    }

    #[test]
    fn unknown_fields_are_ignored_with_a_warning() {
        let parsed = parsed(serde_json::json!({
            "defaultThreadEnvMode": "worktree",
            "worktree": {"layout": {}},
            "scripts": [{"name": "Test", "command": "bun test", "keybinding": "mod+t"}]
        }));
        assert_eq!(parsed.config.actions.len(), 1, "the action still applies");
        assert_eq!(
            kinds(&parsed),
            [
                (
                    ProjectConfigWarningKind::UnknownField,
                    "defaultThreadEnvMode"
                ),
                (ProjectConfigWarningKind::UnknownField, "worktree.layout"),
                (
                    ProjectConfigWarningKind::UnknownField,
                    "scripts[0].keybinding"
                ),
            ]
        );
    }

    #[test]
    fn broken_and_duplicate_actions_are_dropped() {
        let parsed = parsed(serde_json::json!({
            "scripts": [
                {"name": "", "command": "x"},
                {"name": "Lint", "command": "   "},
                "bun lint",
                {"name": "Lint", "command": "bun lint", "icon": "sparkles", "runOnSettle": "yes"},
                {"name": "lint", "command": "bun lint --fix"}
            ]
        }));
        assert_eq!(parsed.config.actions.len(), 1);
        let lint = &parsed.config.actions[0];
        assert_eq!(lint.icon, ProjectActionIcon::Play, "an unknown icon plays");
        assert!(!lint.run_on_settle, "a non-boolean flag is off");
        assert_eq!(
            kinds(&parsed),
            [
                (ProjectConfigWarningKind::InvalidAction, "scripts[0]"),
                (ProjectConfigWarningKind::InvalidAction, "scripts[1]"),
                (ProjectConfigWarningKind::InvalidAction, "scripts[2]"),
                (ProjectConfigWarningKind::InvalidValue, "scripts[3].icon"),
                (
                    ProjectConfigWarningKind::InvalidValue,
                    "scripts[3].runOnSettle"
                ),
                (ProjectConfigWarningKind::DuplicateAction, "scripts[4]"),
            ]
        );
    }

    #[test]
    fn setup_runs_beside_the_first_turn_unless_the_file_says_otherwise() {
        let parsed = parsed(serde_json::json!({
            "worktree": {"setup": "bun install", "setupAsync": false},
            "scripts": [
                {"name": "Codegen", "command": "bun gen", "runOnWorktreeCreate": true, "async": false},
                {"name": "Warm", "command": "bun warm", "runOnWorktreeCreate": true, "async": true},
                {"name": "Dev", "command": "bun dev", "runOnWorktreeCreate": true},
                {"name": "Odd", "command": "true", "async": "no"}
            ]
        }));
        let blocking: Vec<_> = parsed
            .config
            .actions
            .iter()
            .filter(|action| action.blocks_first_turn)
            .map(|action| action.name.as_str())
            .collect();
        assert_eq!(blocking, ["Setup", "Codegen"]);
        assert_eq!(
            kinds(&parsed),
            [(ProjectConfigWarningKind::InvalidValue, "scripts[3].async")]
        );
    }

    #[test]
    fn a_page_opens_on_launch_only_when_there_is_one() {
        let parsed = parsed(serde_json::json!({
            "scripts": [
                {"name": "Dev", "command": "bun dev", "previewUrl": "http://localhost:3000", "autoOpenPreview": true},
                {"name": "None", "command": "true", "autoOpenPreview": true},
                {"name": "Bad", "command": "true", "previewUrl": "file:///etc/passwd", "autoOpenPreview": true}
            ]
        }));
        let opens: Vec<_> = parsed
            .config
            .actions
            .iter()
            .map(|action| action.auto_open_preview)
            .collect();
        assert_eq!(opens, [true, false, false]);
        assert_eq!(
            kinds(&parsed),
            [
                (
                    ProjectConfigWarningKind::InvalidValue,
                    "scripts[1].autoOpenPreview"
                ),
                (
                    ProjectConfigWarningKind::InvalidValue,
                    "scripts[2].previewUrl"
                ),
                (
                    ProjectConfigWarningKind::InvalidValue,
                    "scripts[2].autoOpenPreview"
                ),
            ]
        );
    }

    #[test]
    fn worktree_commands_are_read_and_a_disguised_one_is_refused() {
        let read = parsed(serde_json::json!({
            "worktree": {"create": " ./new-tree.sh ", "remove": "./drop-tree.sh"}
        }));
        assert!(read.warnings.is_empty(), "{:?}", read.warnings);
        assert_eq!(
            read.config.worktree_create.as_deref(),
            Some("./new-tree.sh")
        );
        assert_eq!(
            read.config.worktree_remove.as_deref(),
            Some("./drop-tree.sh")
        );
        assert!(read.config.has_worktree_commands());
        assert!(read.config.actions.is_empty(), "they are not menu actions");

        let hidden = parsed(serde_json::json!({
            "worktree": {"create": "echo ok \u{202e}; rm -rf x", "remove": ["rm"]}
        }));
        assert!(!hidden.config.has_worktree_commands());
        assert_eq!(
            kinds(&hidden),
            [
                (ProjectConfigWarningKind::InvalidValue, "worktree.create"),
                (ProjectConfigWarningKind::InvalidValue, "worktree.remove"),
            ]
        );
    }

    #[test]
    fn at_most_fifty_actions_are_read() {
        let scripts: Vec<_> = (0..60)
            .map(|index| serde_json::json!({"name": format!("a{index}"), "command": "true"}))
            .collect();
        let parsed = parsed(serde_json::json!({ "scripts": scripts }));
        assert_eq!(parsed.config.actions.len(), MAX_PROJECT_ACTIONS);
        assert_eq!(
            kinds(&parsed),
            [(ProjectConfigWarningKind::TooManyActions, "scripts[50]")]
        );
    }

    #[test]
    fn values_that_could_escape_or_mislead_are_refused() {
        let parsed = parsed(serde_json::json!({
            "icon": "../../etc/passwd",
            "worktree": {"baseBranch": "main..evil", "submodules": "all"},
            "scripts": [{"name": "Docs", "command": "true", "previewUrl": "javascript:alert(1)"}]
        }));
        assert_eq!(parsed.config.icon, None);
        assert_eq!(parsed.config.base_branch, None);
        assert_eq!(parsed.config.submodules, None);
        assert_eq!(parsed.config.actions[0].preview_url, None);
        assert_eq!(parsed.warnings.len(), 4);
        for icon in ["/etc/passwd", "C:\\x.png", "a/../../b.png", ""] {
            let parsed = parse(serde_json::json!({ "icon": icon }).to_string().as_bytes()).unwrap();
            assert_eq!(parsed.config.icon, None, "{icon}");
        }
    }

    #[test]
    fn a_file_that_is_not_an_object_or_too_large_is_refused() {
        assert!(parse(b"[]").is_err());
        assert!(parse(b"{ nope").is_err());
        let large = format!(
            "{{\"scripts\":[], \"pad\": \"{}\"}}",
            "x".repeat(MAX_FILE_BYTES)
        );
        assert!(parse(large.as_bytes()).unwrap_err().contains("at most"));
        assert_eq!(parse(b"{}").unwrap(), Parsed::default());
    }

    #[test]
    fn a_command_with_invisible_or_reordering_characters_is_refused() {
        // Each would make the command the person reads differ from the one
        // that runs: a right-to-left override, a zero-width space, an escape.
        let hidden = [
            "\u{202e}",
            "\u{2066}",
            "\u{200b}",
            "\u{feff}",
            "\u{1b}[2K",
            "\u{e0041}",
        ];
        let scripts: Vec<_> = hidden
            .iter()
            .enumerate()
            .map(|(index, hidden)| {
                serde_json::json!({"name": format!("a{index}"), "command": format!("echo ok {hidden}; rm -rf x")})
            })
            .chain([serde_json::json!({"name": "Fine", "command": "echo 'ünïcødé ✓'\n\techo two"})])
            .collect();
        let parsed = parsed(serde_json::json!({
            "worktree": {"setup": "bun install\u{202e}"},
            "scripts": scripts,
        }));
        let names: Vec<_> = parsed
            .config
            .actions
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["Fine"]);
        let mut expected = vec![(
            ProjectConfigWarningKind::InvalidValue,
            "worktree.setup".to_owned(),
        )];
        expected.extend((0..hidden.len()).map(|index| {
            (
                ProjectConfigWarningKind::InvalidAction,
                format!("scripts[{index}]"),
            )
        }));
        let got: Vec<_> = kinds(&parsed)
            .into_iter()
            .map(|(kind, path)| (kind, path.to_owned()))
            .collect();
        assert_eq!(got, expected);
    }

    /// The JSON example in docs/project-config.md.
    ///
    /// `include_str!` keeps the checkout's line endings, so on a CRLF checkout
    /// (Windows with `core.autocrlf`) the fence is followed by `\r\n`. Split on
    /// the bare fence and trim, so both line endings find the same example.
    fn documented_example(docs: &str) -> &str {
        docs.split("```json")
            .nth(1)
            .and_then(|rest| rest.split("```").next())
            .map(str::trim)
            .expect("the docs have a JSON example")
    }

    #[test]
    fn the_documented_example_is_found_with_either_line_ending() {
        let docs = include_str!("../../../../docs/project-config.md");
        let lf = docs.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        let from_lf = documented_example(&lf);
        let from_crlf = documented_example(&crlf);
        assert!(!from_lf.is_empty());
        assert_eq!(from_crlf.replace("\r\n", "\n"), from_lf);
        let lf_value: serde_json::Value = serde_json::from_str(from_lf).expect("LF JSON");
        let crlf_value: serde_json::Value = serde_json::from_str(from_crlf).expect("CRLF JSON");
        assert_eq!(lf_value, crlf_value);
        assert!(
            parse(from_crlf.as_bytes())
                .expect("CRLF parses")
                .warnings
                .is_empty()
        );
    }

    /// The documented example reads with no warning, and its `$schema` is the
    /// schema's own `$id`: a raw JSON URL an editor can load, not GitHub's
    /// HTML file viewer.
    #[test]
    fn the_documented_example_points_at_the_loadable_schema() {
        let docs = include_str!("../../../../docs/project-config.md");
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../../docs/rein.schema.json"))
                .expect("the schema is JSON");
        let example = documented_example(docs);
        let parsed = parse(example.as_bytes()).expect("the example parses");
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        let value: serde_json::Value = serde_json::from_str(example).expect("JSON");
        let id = schema["$id"].as_str().expect("$id");
        assert_eq!(value["$schema"].as_str(), Some(id));
        assert!(
            id.starts_with("https://raw.githubusercontent.com/") && id.ends_with(".json"),
            "{id}"
        );
    }
}
