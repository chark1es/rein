//! Folders a session may use besides its workspace (ADR-278).
//!
//! A project can span several repositories. The daemon decides which folders a
//! thread gets and whether each may be changed, and hands the list to the
//! adapter in [`ENV_EXTRA_DIRS`], a rein-only entry of
//! [`crate::SessionSpec::env_overrides`] that never reaches the harness's own
//! environment. Each adapter turns it into what its harness enforces:
//!
//! | Harness | Read and write | Read only |
//! |---|---|---|
//! | Claude Code | `--add-dir` | `--add-dir`, and a deny rule for its edit tools |
//! | Codex | `writableRoots` of the workspace sandbox | nothing: the sandbox already reads and refuses writes |
//! | OpenCode | an `external_directory` allow rule | nothing: OpenCode keeps asking |
//! | ACP | `additionalDirectories` when advertised, and rein's own `fs/*` | rein's `fs/read_text_file` only |
//!
//! None of these widens a thread's permission mode: a mode that asks before
//! an edit asks in these folders too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The rein-only entry that carries the list, as JSON.
pub const ENV_EXTRA_DIRS: &str = "REIN_EXTRA_DIRS";

/// One folder a session may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraDir {
    /// Absolute path.
    pub path: PathBuf,
    /// The agent may read it and must not change it.
    pub read_only: bool,
}

/// Puts `dirs` in a session's overrides; an empty list leaves no entry.
pub fn put(env: &mut BTreeMap<String, String>, dirs: &[ExtraDir]) {
    env.remove(ENV_EXTRA_DIRS);
    if !dirs.is_empty()
        && let Ok(list) = serde_json::to_string(dirs)
    {
        env.insert(ENV_EXTRA_DIRS.to_owned(), list);
    }
}

/// The folders in a session's overrides. A relative path is dropped: it would
/// name a different folder in every process.
pub fn read(env: &BTreeMap<String, String>) -> Vec<ExtraDir> {
    env.get(ENV_EXTRA_DIRS)
        .and_then(|list| serde_json::from_str::<Vec<ExtraDir>>(list).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|dir| dir.path.is_absolute())
        .collect()
}

/// The folders the session may change.
pub(crate) fn writable(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    read(env)
        .into_iter()
        .filter(|dir| !dir.read_only)
        .map(|dir| dir.path)
        .collect()
}

/// Claude Code's arguments: every folder added, and its edit tools denied in
/// the read-only ones. A deny rule holds in every permission mode.
pub(crate) fn claude_args(env: &BTreeMap<String, String>) -> Vec<String> {
    let dirs = read(env);
    let mut args = Vec::new();
    for dir in &dirs {
        args.push("--add-dir".to_owned());
        args.push(dir.path.display().to_string());
    }
    let denied: Vec<String> = dirs
        .iter()
        .filter(|dir| dir.read_only)
        .map(|dir| format!("Edit({}/**)", claude_rule_path(&dir.path)))
        .collect();
    if !denied.is_empty() {
        args.push("--settings".to_owned());
        args.push(json!({ "permissions": { "deny": denied } }).to_string());
    }
    args
}

/// An absolute path as a Claude Code permission rule writes it: two leading
/// slashes, and `//c/...` for a Windows drive.
fn claude_rule_path(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    let text = text.trim_end_matches('/');
    match text.split_once(":/") {
        Some((drive, rest)) if drive.len() == 1 => {
            format!("//{}/{rest}", drive.to_ascii_lowercase())
        }
        _ => format!("/{text}"),
    }
}

/// OpenCode's rules for the folders the session may change. A read-only one
/// gets none, so OpenCode asks before it goes there.
pub(crate) fn opencode_rules(dirs: &[PathBuf]) -> Vec<Value> {
    dirs.iter()
        .map(|dir| {
            json!({
                "action": "external_directory",
                "resource": format!("{}/*", dir.display()),
                "effect": "allow",
            })
        })
        .collect()
}

/// The `session/new`, `session/load` and `session/resume` parameters for an
/// ACP agent that advertises `sessionCapabilities.additionalDirectories`.
///
/// ACP has no read-only form, so only folders the session may change go.
pub(crate) fn acp_params(
    env: &BTreeMap<String, String>,
    agent_capabilities: &Value,
) -> Map<String, Value> {
    let mut params = Map::new();
    let dirs = writable(env);
    let advertised = agent_capabilities
        .get("sessionCapabilities")
        .or_else(|| agent_capabilities.get("session_capabilities"))
        .and_then(|session| session.get("additionalDirectories"))
        .is_some_and(|capability| !matches!(capability, Value::Null | Value::Bool(false)));
    if advertised && !dirs.is_empty() {
        params.insert(
            "additionalDirectories".to_owned(),
            dirs.iter()
                .map(|dir| Value::String(dir.display().to_string()))
                .collect(),
        );
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        put(
            &mut env,
            &[
                ExtraDir {
                    path: "/work/web".into(),
                    read_only: false,
                },
                ExtraDir {
                    path: "/work/my designs".into(),
                    read_only: true,
                },
            ],
        );
        env
    }

    #[cfg(unix)]
    #[test]
    fn claude_gets_every_folder_and_may_not_edit_a_read_only_one() {
        let args = claude_args(&env());
        assert_eq!(
            args[..5],
            [
                "--add-dir",
                "/work/web",
                "--add-dir",
                "/work/my designs",
                "--settings"
            ]
        );
        let settings: Value = serde_json::from_str(&args[5]).expect("settings");
        assert_eq!(
            settings["permissions"]["deny"],
            json!(["Edit(//work/my designs/**)"])
        );
        assert!(claude_args(&BTreeMap::new()).is_empty());
    }

    #[test]
    fn a_windows_path_becomes_a_rule_path() {
        assert_eq!(claude_rule_path(Path::new(r"C:\work\web")), "//c/work/web");
    }

    #[cfg(unix)]
    #[test]
    fn only_writable_folders_reach_a_harness_with_no_read_only_form() {
        assert_eq!(writable(&env()), [PathBuf::from("/work/web")]);
        assert_eq!(
            opencode_rules(&writable(&env())),
            [json!({
                "action": "external_directory",
                "resource": "/work/web/*",
                "effect": "allow",
            })]
        );
        let able = json!({"sessionCapabilities": {"additionalDirectories": {}}});
        assert_eq!(
            Value::Object(acp_params(&env(), &able)),
            json!({"additionalDirectories": ["/work/web"]})
        );
        let unable = json!({"sessionCapabilities": {"resume": {}}});
        assert!(acp_params(&env(), &unable).is_empty());
    }

    #[test]
    fn an_empty_list_leaves_nothing_and_a_relative_path_is_dropped() {
        let mut env = env();
        put(&mut env, &[]);
        assert!(!env.contains_key(ENV_EXTRA_DIRS));
        put(
            &mut env,
            &[ExtraDir {
                path: "web".into(),
                read_only: false,
            }],
        );
        assert!(read(&env).is_empty());
    }
}
