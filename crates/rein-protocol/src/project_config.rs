//! The project config file, `rein.json`, checked into a repository (ADR-147).
//!
//! A repository can carry a `rein.json` at its root that names project
//! actions (setup, dev, test and cleanup commands), worktree defaults and a
//! project icon, like T3 Code's `t3.json`. The daemon that owns the folder
//! reads and validates it; clients only show what it reports.
//!
//! Commands from a checked-in file are someone else's code. None of them
//! runs, by hand or automatically, until the person approves that exact file
//! content for that project on that computer: the daemon stores the file's
//! SHA-256 and asks again when it changes.
//!
//! Settings the file can declare resolve per setting, first set wins:
//! project override (this computer), computer setting, `rein.json`, built-in
//! default.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{HostId, TerminalId, ThreadId};
use crate::terminal::TerminalExit;

/// The file name the daemon reads at a project's root.
pub const PROJECT_CONFIG_FILE: &str = "rein.json";

/// The most actions one file may declare; later ones are ignored.
pub const MAX_PROJECT_ACTIONS: usize = 50;

/// The glyph an action shows in the actions menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectActionIcon {
    /// Start something (the default).
    #[default]
    Play,
    /// Run tests.
    Test,
    /// Lint or check.
    Lint,
    /// Install or configure.
    Configure,
    /// Build.
    Build,
    /// Debug.
    Debug,
}

/// One named command from `rein.json`'s `scripts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectAction {
    /// Display name, unique within the file.
    pub name: String,
    /// Shell command, run by the host's default shell in the thread's
    /// workspace.
    pub command: String,
    /// Glyph in the actions menu.
    #[serde(default)]
    pub icon: ProjectActionIcon,
    /// Runs when rein creates a new worktree for a thread a person started.
    #[serde(default)]
    pub run_on_worktree_create: bool,
    /// Runs in the thread's worktree each time the thread settles; never in
    /// a main checkout.
    #[serde(default)]
    pub run_on_settle: bool,
    /// Closes this action's terminals for a thread when that thread settles.
    #[serde(default)]
    pub stop_on_settle: bool,
    /// A page the action serves, such as `http://localhost:3000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview_url: Option<String>,
    /// With `run_on_worktree_create`: the thread's first turn waits for this
    /// action to end (`"async": false` in the file, ADR-262).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub blocks_first_turn: bool,
    /// Launching the action opens `preview_url` (ADR-262).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub auto_open_preview: bool,
}

/// How a new worktree checks out submodules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeSubmodules {
    /// Every submodule, recursively (the default).
    #[default]
    Recursive,
    /// Only the repository's own submodules, not theirs.
    TopLevel,
    /// No submodules.
    None,
}

/// What a valid `rein.json` declares, after validation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectConfig {
    /// Repository-relative path of the project's icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub icon: Option<String>,
    /// Named actions, in file order. `worktree.setup` appears here as an
    /// action named `Setup` that runs when a worktree is created.
    #[serde(default)]
    pub actions: Vec<ProjectAction>,
    /// `worktree.baseBranch`: the branch new worktrees start from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub base_branch: Option<String>,
    /// `worktree.submodules`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub submodules: Option<WorktreeSubmodules>,
    /// `worktree.create`: the command that makes a thread's worktree instead
    /// of rein's `git worktree add` (ADR-262). Runs only with its own
    /// approval ([`ProjectConfigView::worktree_commands_approved`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub worktree_create: Option<String>,
    /// `worktree.remove`: the command that removes a worktree rein made for a
    /// thread. The same approval covers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub worktree_remove: Option<String>,
}

impl ProjectConfig {
    /// Whether the file replaces how worktrees are made or removed.
    pub fn has_worktree_commands(&self) -> bool {
        self.worktree_create.is_some() || self.worktree_remove.is_some()
    }
}

/// Why part of `rein.json` was ignored. The file still applies without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectConfigWarningKind {
    /// A field rein does not know.
    UnknownField,
    /// A value of the wrong type or outside what rein accepts.
    InvalidValue,
    /// An action without a usable name or command.
    InvalidAction,
    /// An action whose name an earlier action already uses.
    DuplicateAction,
    /// More than [`MAX_PROJECT_ACTIONS`] actions; the rest are ignored.
    TooManyActions,
}

/// One ignored part of `rein.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectConfigWarning {
    /// What was wrong.
    pub kind: ProjectConfigWarningKind,
    /// Where, as a JSON path such as `scripts[2].async`.
    pub path: String,
}

/// Whether this computer allows the file's commands to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectConfigTrust {
    /// Never approved for this project on this computer.
    Untrusted,
    /// An earlier version was approved; this one differs and needs approval.
    Changed,
    /// This exact content is approved.
    Trusted,
}

/// A project's own choices on this computer, above the computer's settings
/// and the file. `None` inherits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectConfigOverrides {
    /// Branch new worktrees start from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub base_branch: Option<String>,
    /// Submodule checkout for new worktrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub submodules: Option<WorktreeSubmodules>,
}

/// This computer's choices for every project, above the file. `None`
/// inherits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectConfigDefaults {
    /// Submodule checkout for new worktrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub submodules: Option<WorktreeSubmodules>,
}

/// Which tier a resolved setting came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSettingSource {
    /// The project's override on this computer.
    Project,
    /// This computer's setting.
    Computer,
    /// The repository's `rein.json`.
    File,
    /// rein's built-in default.
    Default,
}

/// The settings a new worktree of this project uses, and where each came
/// from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ResolvedProjectSettings {
    /// Branch new worktrees start from; `None` is the remote's default
    /// branch (From origin) or the main checkout's `HEAD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub base_branch: Option<String>,
    /// Where `base_branch` came from.
    pub base_branch_source: ProjectSettingSource,
    /// Submodule checkout.
    pub submodules: WorktreeSubmodules,
    /// Where `submodules` came from.
    pub submodules_source: ProjectSettingSource,
}

/// Everything a client shows about one folder's `rein.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectConfigView {
    /// Host that owns the folder.
    pub host: HostId,
    /// The folder that was asked about (a project or a thread's workspace).
    pub path: String,
    /// The main checkout approval and overrides are kept for. A worktree
    /// shares its repository's.
    pub project_path: String,
    /// The file that was read.
    pub config_path: String,
    /// Whether the folder has a `rein.json`.
    pub present: bool,
    /// SHA-256 of the file's bytes, hex, when present. Approval names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub hash: Option<String>,
    /// The validated content, when the file is present and readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub config: Option<ProjectConfig>,
    /// Why the file could not be used (not JSON, too large, unreadable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    /// Parts of the file that were ignored.
    #[serde(default)]
    pub warnings: Vec<ProjectConfigWarning>,
    /// Whether the file's commands may run; absent without a usable file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub trust: Option<ProjectConfigTrust>,
    /// Whether this computer keeps any approval for the project, whatever the
    /// file holds now: an older approved content still runs in a worktree
    /// that has it, so it can be withdrawn even when the file changed or is
    /// gone. Older daemons leave it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub has_approvals: bool,
    /// Whether the file's `worktree.create` and `worktree.remove` may run.
    /// Kept apart from `trust`: an app that does not know these commands can
    /// approve the file without ever showing them (ADR-262).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub worktree_commands_approved: bool,
    /// The project's overrides on this computer.
    pub overrides: ProjectConfigOverrides,
    /// This computer's settings.
    pub defaults: ProjectConfigDefaults,
    /// What a new worktree uses.
    pub resolved: ResolvedProjectSettings,
    /// The icon the file names, as a `data:` URL, when it is a small image
    /// inside the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub icon: Option<String>,
}

/// What started an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectActionTrigger {
    /// A person chose it from the actions menu.
    Manual,
    /// A new worktree was created.
    WorktreeCreate,
    /// The thread settled.
    Settle,
}

/// Why an automatic action did not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectActionSkip {
    /// The file is not approved on this computer, or changed since.
    Untrusted,
    /// The terminal could not be started.
    SpawnFailed,
    /// It ran longer than rein waits for a settle action and was stopped.
    TimedOut,
    /// rein ended it on purpose before it finished: its thread settled
    /// (`stopOnSettle`), or its terminal was closed. Not a failure.
    Stopped,
}

/// One run of a project action, in its own terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectActionRun {
    /// Identifies this run.
    pub run_id: String,
    /// Host that ran it.
    pub host: HostId,
    /// The thread it ran for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thread_id: Option<ThreadId>,
    /// The action's name.
    pub action: String,
    /// The command it ran.
    pub command: String,
    /// What started it.
    pub trigger: ProjectActionTrigger,
    /// Working directory.
    pub cwd: String,
    /// The terminal its output is in, while the daemon keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub terminal_id: Option<TerminalId>,
    /// When it started (or was skipped).
    pub started_at: DateTime<Utc>,
    /// How it ended, once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub exit: Option<TerminalExit>,
    /// Why it did not run, or did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub skipped: Option<ProjectActionSkip>,
    /// The action's page, to open once it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview_url: Option<String>,
    /// The action asks for `preview_url` to open when it launches.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub open_preview: bool,
    /// The project whose approval the run needed (its main checkout), so a
    /// client can say once for many threads that one file is not approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_path: Option<String>,
    /// The SHA-256 of the `rein.json` content the run came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub config_hash: Option<String>,
}

impl ProjectActionRun {
    /// Whether the run failed: it could not start, ran too long, or exited
    /// with a non-zero status. A run rein stopped on purpose
    /// ([`ProjectActionSkip::Stopped`]) did not fail, whatever its exit.
    pub fn failed(&self) -> bool {
        match self.skipped {
            Some(ProjectActionSkip::Stopped) => false,
            Some(_) => true,
            None => self.exit.as_ref().is_some_and(|exit| exit.status != 0),
        }
    }
}

/// A transient frame: a project action started, ended or was skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectActionEvent {
    /// The run's latest state.
    pub run: ProjectActionRun,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_action_from_an_older_daemon_fills_its_flags() {
        let action: ProjectAction =
            serde_json::from_value(serde_json::json!({"name": "Dev", "command": "bun dev"}))
                .unwrap();
        assert_eq!(action.icon, ProjectActionIcon::Play);
        assert!(!action.run_on_settle && !action.run_on_worktree_create);
        assert!(action.preview_url.is_none());
        assert!(!action.blocks_first_turn && !action.auto_open_preview);
        // Unset, the new fields stay off the wire for older apps.
        let sent = serde_json::to_value(&action).unwrap();
        assert!(sent.get("blocks_first_turn").is_none());
        assert!(sent.get("auto_open_preview").is_none());
    }

    #[test]
    fn enums_use_snake_case() {
        assert_eq!(
            serde_json::to_value(WorktreeSubmodules::TopLevel).unwrap(),
            "top_level"
        );
        assert_eq!(
            serde_json::to_value(ProjectActionTrigger::WorktreeCreate).unwrap(),
            "worktree_create"
        );
    }

    #[test]
    fn a_run_fails_when_skipped_or_non_zero() {
        let mut run = ProjectActionRun {
            run_id: "r".into(),
            host: HostId::new("h"),
            thread_id: None,
            action: "Test".into(),
            command: "true".into(),
            trigger: ProjectActionTrigger::Manual,
            cwd: "/".into(),
            terminal_id: None,
            started_at: Utc::now(),
            exit: None,
            skipped: None,
            preview_url: None,
            open_preview: false,
            project_path: None,
            config_hash: None,
        };
        assert!(!run.failed());
        run.exit = Some(TerminalExit {
            status: 2,
            signal: None,
            at: Utc::now(),
        });
        assert!(run.failed());
        run.exit = None;
        run.skipped = Some(ProjectActionSkip::Untrusted);
        assert!(run.failed());
        // Stopped on purpose (its thread settled): killed, but not a failure.
        run.exit = Some(TerminalExit {
            status: -1,
            signal: Some("SIGHUP".into()),
            at: Utc::now(),
        });
        run.skipped = Some(ProjectActionSkip::Stopped);
        assert!(!run.failed());
    }
}
