//! A project's own commands for making and removing a worktree (ADR-280).
//!
//! `rein.json` can name `worktree.create` and `worktree.remove`. They replace
//! one step each: the `git worktree add` (with its checkout) of a new thread
//! worktree, and the removal of a worktree rein made for a thread. Everything
//! around that step stays rein's: which folder and branch it is, the ownership
//! records, the checks before a removal, and the check afterwards that the
//! command did what it was asked.
//!
//! - **Approval.** A command runs only when this computer approved the file's
//!   exact content *with its worktree commands*
//!   ([`ProjectConfigStore::worktree_commands_approved`]), read again right
//!   before it starts. One that is not approved is never replaced by git
//!   quietly: the create or removal stops and says why.
//! - **Whose file.** The project folder's, never the worktree's own copy: an
//!   agent can edit that one.
//! - **No interpolation.** The command text is run exactly as approved. The
//!   folder, branch and commit travel in `REIN_*` variables, so a branch name
//!   can never become shell.
//! - It runs without a terminal, as the leader of its own process tree, and
//!   ends with a cancel, the time limit or the daemon.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use super::actions::{launch, write_script};
use super::store::{ProjectConfigStore, read_folder};
use crate::process_tree::{Cancel, RunError, run_cancellable};

/// How long a remove command may run: as long as the app waits for a clear.
pub const REMOVE_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How much of a failed command's output its error quotes.
const ERROR_TAIL_CHARS: usize = 600;

/// The skip reason for a removal whose command is not approved. The app
/// offers **Remove anyway** for it, which uses rein's own removal.
pub const REMOVE_NOT_APPROVED: &str =
    "rein.json sets its own worktree remove command, which is not approved on this computer";
/// How the skip reason of a remove command that failed starts; the app
/// offers **Remove anyway** for it too.
pub const REMOVE_FAILED: &str = "the project's worktree remove command";

/// Which step a command replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeStep {
    /// `worktree.create`.
    Create,
    /// `worktree.remove`.
    Remove,
}

/// What one run is about, handed to the command as variables.
#[derive(Clone, Copy, Debug)]
pub struct WorktreeTarget<'a> {
    /// The repository's checkout the command runs in (`REIN_REPO_PATH`).
    pub repo: &'a Path,
    /// The worktree's folder (`REIN_WORKTREE_PATH`).
    pub path: &'a Path,
    /// Its branch, when it has one (`REIN_WORKTREE_BRANCH`).
    pub branch: Option<&'a str>,
    /// Create only: the commit a new branch starts at (`REIN_WORKTREE_BASE`).
    pub base: Option<&'a str>,
    /// Create only: the branch does not exist yet and the command makes it
    /// (`REIN_WORKTREE_NEW_BRANCH`, `1` or `0`).
    pub new_branch: bool,
    /// Remove only: the person chose to remove it with the work it holds
    /// (`REIN_WORKTREE_FORCE`, `1` or `0`).
    pub force: bool,
}

/// The command is declared, but this computer did not approve it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotApproved;

/// One approved command and the approval it runs under.
#[derive(Clone)]
pub struct WorktreeCommand {
    step: WorktreeStep,
    command: String,
    folder: PathBuf,
    project: PathBuf,
    hash: String,
    store: Arc<ProjectConfigStore>,
}

impl std::fmt::Debug for WorktreeCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorktreeCommand")
            .field("step", &self.step)
            .field("command", &self.command)
            .field("hash", &self.hash)
            .finish_non_exhaustive()
    }
}

impl PartialEq for WorktreeCommand {
    fn eq(&self, other: &Self) -> bool {
        (self.step, &self.command, &self.project, &self.hash)
            == (other.step, &other.command, &other.project, &other.hash)
    }
}

impl Eq for WorktreeCommand {}

/// The command `folder`'s `rein.json` declares for `step`: `None` without
/// one, or [`NotApproved`]. Blocking.
pub fn resolve(
    store: &Arc<ProjectConfigStore>,
    folder: &Path,
    step: WorktreeStep,
) -> Result<Option<WorktreeCommand>, NotApproved> {
    let config = read_folder(folder);
    let (Some(hash), Some(Ok(parsed))) = (&config.hash, &config.parsed) else {
        return Ok(None);
    };
    let declared = match step {
        WorktreeStep::Create => &parsed.config.worktree_create,
        WorktreeStep::Remove => &parsed.config.worktree_remove,
    };
    let Some(command) = declared else {
        return Ok(None);
    };
    if !store.worktree_commands_approved(&config.project, hash) {
        return Err(NotApproved);
    }
    Ok(Some(WorktreeCommand {
        step,
        command: command.clone(),
        folder: folder.to_path_buf(),
        project: config.project.clone(),
        hash: hash.clone(),
        store: Arc::clone(store),
    }))
}

impl WorktreeCommand {
    /// Whether the file still holds the approved content, and the approval
    /// still stands. Fetching the base branch can take minutes, and the file
    /// or the approval may change meanwhile.
    fn still_approved(&self) -> bool {
        let config = read_folder(&self.folder);
        config.project == self.project
            && config.hash.as_deref() == Some(self.hash.as_str())
            && self
                .store
                .worktree_commands_approved(&self.project, &self.hash)
    }

    /// Runs the command for `target` and waits for it. Blocking.
    pub(crate) fn run(
        &self,
        target: &WorktreeTarget<'_>,
        cancel: &Cancel,
        limit: Duration,
    ) -> Result<(), String> {
        if !self.still_approved() {
            return Err(
                "rein.json or its approval changed before its worktree command started; review the file and try again"
                    .to_owned(),
            );
        }
        let shell = crate::terminal::default_shell();
        // `cmd.exe` only expands `%REIN_WORKTREE_PATH%` in a batch file, which
        // is how a command of several lines runs there.
        let text = if cfg!(windows) {
            format!("{}\n", self.command)
        } else {
            self.command.clone()
        };
        let (launch, _script) = write_script(launch(&shell, &text))
            .map_err(|error| format!("could not write the command's batch file: {error}"))?;
        let mut command = Command::new(&shell);
        command.args(&launch.args).current_dir(target.repo);
        clean_env(&mut command);
        command.envs(launch.env.iter().map(|(key, value)| (key, value)));
        command.envs(self.variables(target));
        tracing::info!(
            step = ?self.step,
            path = %target.path.display(),
            "running the project's worktree command"
        );
        let finished = run_cancellable(&mut command, None, limit, cancel, Command::spawn);
        match finished {
            Ok(finished) if finished.status.success() => Ok(()),
            Ok(finished) => {
                let said = tail(&finished.stderr)
                    .or_else(|| tail(&finished.stdout))
                    .map(|said| format!(": {said}"))
                    .unwrap_or_default();
                Err(format!("it ended with {}{said}", finished.status))
            }
            // The command is done; something it started still holds its output.
            Err(RunError::OutputHeld(status)) if status.success() => Ok(()),
            Err(RunError::OutputHeld(status)) => Err(format!("it ended with {status}")),
            Err(RunError::Spawn(error) | RunError::Wait(error)) => {
                Err(format!("it could not run: {error}"))
            }
            Err(RunError::TimedOut) => Err(format!(
                "it was still running after {} minutes and was stopped",
                limit.as_secs() / 60
            )),
            Err(RunError::Cancelled) => Err("it was cancelled".to_owned()),
        }
    }

    fn variables(&self, target: &WorktreeTarget<'_>) -> Vec<(&'static str, std::ffi::OsString)> {
        let flag = |on: bool| std::ffi::OsString::from(if on { "1" } else { "0" });
        let mut vars = vec![
            ("REIN_REPO_PATH", target.repo.as_os_str().to_owned()),
            ("REIN_WORKTREE_PATH", target.path.as_os_str().to_owned()),
            (
                "REIN_WORKTREE_BRANCH",
                target.branch.unwrap_or_default().into(),
            ),
        ];
        match self.step {
            WorktreeStep::Create => {
                vars.push(("REIN_WORKTREE_BASE", target.base.unwrap_or_default().into()));
                vars.push(("REIN_WORKTREE_NEW_BRANCH", flag(target.new_branch)));
            }
            WorktreeStep::Remove => vars.push(("REIN_WORKTREE_FORCE", flag(target.force))),
        }
        vars
    }
}

/// Keeps rein's own secrets, the multiplexer of whoever started the daemon
/// and any inherited git location out of the command, as for a terminal.
fn clean_env(command: &mut Command) {
    let inherited = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)));
    for key in crate::terminal::env::terminal_env(inherited, None).remove {
        command.env_remove(key);
    }
    for key in crate::worktrees::git::LOCATION_VARS {
        command.env_remove(key);
    }
    // Nobody can answer a prompt here.
    command.env("GIT_TERMINAL_PROMPT", "0");
}

/// The end of a command's output, where the error usually is, without any
/// credentials a remote URL carries.
fn tail(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
    let text = crate::git_actions::redact_url_credentials(text.trim());
    let skip = text.chars().count().saturating_sub(ERROR_TAIL_CHARS);
    let text: String = text.chars().skip(skip).collect();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::PROJECT_CONFIG_FILE;

    fn project(worktree: serde_json::Value) -> (tempfile::TempDir, Arc<ProjectConfigStore>) {
        let dir = tempfile::tempdir().expect("project");
        std::fs::write(
            dir.path().join(PROJECT_CONFIG_FILE),
            serde_json::json!({ "worktree": worktree }).to_string(),
        )
        .expect("rein.json");
        (dir, Arc::new(ProjectConfigStore::in_memory()))
    }

    fn hash(dir: &Path) -> String {
        read_folder(dir).hash.expect("hash")
    }

    #[test]
    fn a_file_without_the_command_needs_no_approval() {
        let (dir, store) = project(serde_json::json!({"create": "true"}));
        assert_eq!(resolve(&store, dir.path(), WorktreeStep::Remove), Ok(None));
        assert_eq!(
            resolve(&store, dir.path(), WorktreeStep::Create),
            Err(NotApproved)
        );
    }

    /// Approving the file is not approving its worktree commands: an app that
    /// never showed them, or an approval older than rein knowing them, must
    /// not start them.
    #[test]
    fn approving_the_file_alone_does_not_cover_its_worktree_commands() {
        let (dir, store) = project(serde_json::json!({"create": "true", "remove": "true"}));
        let hash = hash(dir.path());
        store.set_trust(dir.path(), Some(&hash)).expect("approve");
        for step in [WorktreeStep::Create, WorktreeStep::Remove] {
            assert_eq!(resolve(&store, dir.path(), step), Err(NotApproved));
        }
        store
            .set_trust_covering(dir.path(), Some(&hash), true)
            .expect("approve with commands");
        for step in [WorktreeStep::Create, WorktreeStep::Remove] {
            assert!(resolve(&store, dir.path(), step).unwrap().is_some());
        }
        // Approving the same content again from an older app keeps it.
        store.set_trust(dir.path(), Some(&hash)).expect("approve");
        assert!(
            resolve(&store, dir.path(), WorktreeStep::Create)
                .unwrap()
                .is_some()
        );
        store.set_trust(dir.path(), None).expect("withdraw");
        assert_eq!(
            resolve(&store, dir.path(), WorktreeStep::Create),
            Err(NotApproved)
        );
    }

    #[cfg(unix)]
    mod unix {
        use super::*;

        fn approved(dir: &Path, store: &Arc<ProjectConfigStore>) -> WorktreeCommand {
            store
                .set_trust_covering(dir, Some(&hash(dir)), true)
                .expect("approve");
            resolve(store, dir, WorktreeStep::Create)
                .expect("approved")
                .expect("declared")
        }

        fn target<'a>(dir: &'a Path, branch: &'a str) -> WorktreeTarget<'a> {
            WorktreeTarget {
                repo: dir,
                path: dir,
                branch: Some(branch),
                base: None,
                new_branch: true,
                force: false,
            }
        }

        /// A branch name is data: what it spells never runs.
        #[test]
        fn the_branch_reaches_the_command_as_a_value() {
            let (dir, store) = project(serde_json::json!({
                "create": "printf %s \"$REIN_WORKTREE_BRANCH\" > seen"
            }));
            let command = approved(dir.path(), &store);
            let branch = "x$(touch${IFS}pwned)";
            command
                .run(
                    &target(dir.path(), branch),
                    &Cancel::new(),
                    Duration::from_secs(30),
                )
                .expect("runs");
            assert_eq!(
                std::fs::read_to_string(dir.path().join("seen")).unwrap(),
                branch
            );
            assert!(!dir.path().join("pwned").exists());
        }

        #[test]
        fn a_file_changed_after_it_was_read_does_not_run() {
            let (dir, store) = project(serde_json::json!({"create": "touch ran"}));
            let command = approved(dir.path(), &store);
            std::fs::write(
                dir.path().join(PROJECT_CONFIG_FILE),
                serde_json::json!({"worktree": {"create": "touch other"}}).to_string(),
            )
            .unwrap();
            let refused = command
                .run(
                    &target(dir.path(), "b"),
                    &Cancel::new(),
                    Duration::from_secs(30),
                )
                .expect_err("changed");
            assert!(refused.contains("changed"), "{refused}");
            assert!(!dir.path().join("ran").exists());
            assert!(!dir.path().join("other").exists());
        }

        #[test]
        fn a_failure_quotes_the_end_of_what_the_command_said() {
            let (dir, store) = project(serde_json::json!({
                "create": "echo no space left >&2; exit 7"
            }));
            let failed = approved(dir.path(), &store)
                .run(
                    &target(dir.path(), "b"),
                    &Cancel::new(),
                    Duration::from_secs(30),
                )
                .expect_err("fails");
            assert!(failed.contains("no space left"), "{failed}");
            assert!(failed.contains('7'), "{failed}");
        }
    }
}
