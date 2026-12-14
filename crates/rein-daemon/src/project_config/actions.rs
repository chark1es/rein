//! Running `rein.json` actions in terminals (ADR-147).
//!
//! Every run opens its own daemon terminal in the thread's workspace, so its
//! output is viewable from any client like any other terminal. Three things
//! start one:
//!
//! - a person, from the actions menu ([`ProjectActions::run_manual`]);
//! - a new worktree for a thread a person started (`runOnWorktreeCreate`);
//! - a thread settling in its own worktree (`runOnSettle`), one at a time
//!   across the daemon, each bounded by [`SETTLE_ACTION_TIMEOUT`].
//!
//! Nothing runs unless this computer approved the file's exact content. An
//! automatic run that is refused is still recorded, as skipped, so a client
//! can say what did not happen and offer the review. A failed run's terminal
//! is kept as long as a running one, so its output stays reachable; the
//! settle itself never waits for any of it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use chrono::Utc;
use rein_protocol::{
    DeviceId, DeviceInfo, HostId, ProjectAction, ProjectActionEvent, ProjectActionRun,
    ProjectActionSkip, ProjectActionTrigger, ProjectConfigView, ProtoError, ProtoErrorCode,
    TerminalExit, ThreadId,
};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::store::{FolderConfig, ProjectConfigStore, RunRefusal, read_folder};
use crate::terminal::{OpenSpec, TerminalManager};
use crate::threads::ThreadManager;

/// How many runs the daemon remembers for clients that reconnect.
const KEEP_RUNS: usize = 200;
/// How long a settle action may run before rein stops it.
pub const SETTLE_ACTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The terminal size an automatic run starts at; the first viewer resizes it.
const AUTO_COLS: u16 = 120;
const AUTO_ROWS: u16 = 32;

struct Entry {
    run: ProjectActionRun,
    stop_on_settle: bool,
}

/// Runs project actions and remembers recent runs.
pub struct ProjectActions {
    host: HostId,
    store: Arc<ProjectConfigStore>,
    terminals: Arc<TerminalManager>,
    manager: OnceLock<Weak<ThreadManager>>,
    runs: Mutex<VecDeque<Entry>>,
    events: broadcast::Sender<ProjectActionEvent>,
    /// Settle actions run one at a time across the daemon, as in T3 Code.
    settle_queue: Arc<tokio::sync::Mutex<()>>,
    settle_timeout: Duration,
}

impl std::fmt::Debug for ProjectActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectActions")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// The device an automatic run is recorded under in the terminal audit.
fn automatic_device() -> DeviceInfo {
    DeviceInfo {
        device_id: DeviceId::new("rein-project-config"),
        name: "rein.json".to_owned(),
        platform: "daemon".to_owned(),
        app_version: crate::version().to_owned(),
    }
}

/// The arguments that make `shell` run `command` once and exit.
///
/// POSIX shells get a login shell (`-l -c`) so the person's profile sets
/// `PATH` the way their own terminal does; `cmd.exe` and PowerShell get their
/// own forms. The command is one argument, never split or re-quoted.
pub fn command_args(shell: &str, command: &str) -> Vec<String> {
    let name = Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(shell)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let mut args: Vec<String> = match name {
        "cmd" => vec!["/d".into(), "/s".into(), "/c".into()],
        "pwsh" | "powershell" => vec!["-NoLogo".into(), "-Command".into()],
        "bash" | "zsh" | "sh" | "dash" | "ksh" | "fish" => vec!["-l".into(), "-c".into()],
        _ => vec!["-c".into()],
    };
    args.push(command.to_owned());
    args
}

fn refusal_error(refusal: RunRefusal) -> ProtoError {
    match refusal {
        RunRefusal::NoFile => ProtoError::new(
            ProtoErrorCode::NotFound,
            "this folder has no usable rein.json",
            "Check the file in Settings → Projects",
        ),
        RunRefusal::Untrusted => ProtoError::new(
            ProtoErrorCode::Forbidden,
            "rein.json is not approved on this computer",
            "Review its commands and approve the file first",
        ),
        RunRefusal::Changed => ProtoError::new(
            ProtoErrorCode::Conflict,
            "rein.json changed since you last saw it",
            "Review the file again",
        ),
    }
}

impl ProjectActions {
    /// A runner for `host` that opens terminals through `terminals`.
    pub fn new(
        host: HostId,
        store: Arc<ProjectConfigStore>,
        terminals: Arc<TerminalManager>,
    ) -> Self {
        let (events, _) = broadcast::channel(64);
        Self {
            host,
            store,
            terminals,
            manager: OnceLock::new(),
            runs: Mutex::new(VecDeque::new()),
            events,
            settle_queue: Arc::new(tokio::sync::Mutex::new(())),
            settle_timeout: SETTLE_ACTION_TIMEOUT,
        }
    }

    /// Bounds settle actions differently (tests).
    #[must_use]
    pub fn with_settle_timeout(mut self, timeout: Duration) -> Self {
        self.settle_timeout = timeout;
        self
    }

    /// Lets the settle hook find a thread's workspace.
    pub fn set_manager(&self, manager: &Arc<ThreadManager>) {
        let _ = self.manager.set(Arc::downgrade(manager));
    }

    /// The approvals and overrides store.
    pub fn store(&self) -> &Arc<ProjectConfigStore> {
        &self.store
    }

    /// The host this runner answers for.
    pub fn host(&self) -> &HostId {
        &self.host
    }

    /// Every run's changes, for connections.
    pub fn subscribe(&self) -> broadcast::Receiver<ProjectActionEvent> {
        self.events.subscribe()
    }

    /// Recent runs, oldest first, optionally only one thread's.
    pub fn runs(&self, thread_id: Option<&ThreadId>) -> Vec<ProjectActionRun> {
        lock(&self.runs)
            .iter()
            .filter(|entry| thread_id.is_none_or(|id| entry.run.thread_id.as_ref() == Some(id)))
            .map(|entry| entry.run.clone())
            .collect()
    }

    /// Reads `folder`'s `rein.json` off the runtime.
    pub async fn read(folder: PathBuf) -> FolderConfig {
        tokio::task::spawn_blocking(move || read_folder(&folder))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "reading rein.json failed");
                FolderConfig {
                    folder: PathBuf::new(),
                    project: PathBuf::new(),
                    config_path: PathBuf::new(),
                    hash: None,
                    parsed: Some(Err("rein.json could not be read".to_owned())),
                }
            })
    }

    /// Everything a client shows about `folder`.
    pub async fn view(&self, folder: PathBuf) -> Result<ProjectConfigView, ProtoError> {
        let store = Arc::clone(&self.store);
        let host = self.host.clone();
        tokio::task::spawn_blocking(move || store.view(&host, &read_folder(&folder)))
            .await
            .map_err(|error| {
                ProtoError::plain(
                    ProtoErrorCode::Internal,
                    format!("could not read rein.json: {error}"),
                )
            })
    }

    fn publish(&self, run: &ProjectActionRun) {
        let _ = self.events.send(ProjectActionEvent { run: run.clone() });
    }

    fn record(&self, run: ProjectActionRun, stop_on_settle: bool) {
        let mut runs = lock(&self.runs);
        runs.push_back(Entry {
            run: run.clone(),
            stop_on_settle,
        });
        while runs.len() > KEEP_RUNS {
            runs.pop_front();
        }
        drop(runs);
        self.publish(&run);
    }

    fn finish(&self, run_id: &str, exit: Option<TerminalExit>, skipped: Option<ProjectActionSkip>) {
        let updated = {
            let mut runs = lock(&self.runs);
            runs.iter_mut()
                .find(|entry| entry.run.run_id == run_id)
                .map(|entry| {
                    if entry.run.exit.is_none() {
                        entry.run.exit = exit;
                    }
                    if skipped.is_some() {
                        entry.run.skipped = skipped;
                    }
                    entry.run.clone()
                })
        };
        if let Some(run) = updated {
            if run.failed()
                && let Some(terminal) = &run.terminal_id
            {
                // A failure's output must stay reachable after the exit.
                self.terminals.keep_after_exit(terminal);
            }
            self.publish(&run);
        }
    }

    fn new_run(
        &self,
        action: &ProjectAction,
        cwd: &Path,
        thread_id: Option<ThreadId>,
        trigger: ProjectActionTrigger,
    ) -> ProjectActionRun {
        ProjectActionRun {
            run_id: uuid::Uuid::now_v7().to_string(),
            host: self.host.clone(),
            thread_id,
            action: action.name.clone(),
            command: action.command.clone(),
            trigger,
            cwd: cwd.to_string_lossy().into_owned(),
            terminal_id: None,
            started_at: Utc::now(),
            exit: None,
            skipped: None,
            preview_url: action.preview_url.clone(),
        }
    }

    /// Records an automatic run that did not start.
    fn skip(
        &self,
        action: &ProjectAction,
        cwd: &Path,
        thread_id: Option<ThreadId>,
        trigger: ProjectActionTrigger,
        reason: ProjectActionSkip,
    ) {
        let mut run = self.new_run(action, cwd, thread_id, trigger);
        run.skipped = Some(reason);
        self.record(run, false);
    }

    /// Opens the action's terminal and records the run. The returned task
    /// resolves with the exit once the command ends.
    async fn start(
        self: &Arc<Self>,
        action: &ProjectAction,
        cwd: &Path,
        thread_id: Option<ThreadId>,
        trigger: ProjectActionTrigger,
        size: (u16, u16),
        device: &DeviceInfo,
    ) -> (ProjectActionRun, Option<JoinHandle<Option<TerminalExit>>>) {
        let mut run = self.new_run(action, cwd, thread_id.clone(), trigger);
        let shell = crate::terminal::default_shell();
        let spec = OpenSpec {
            thread_id,
            host: self.host.clone(),
            cwd: run.cwd.clone(),
            args: command_args(&shell, &action.command),
            shell: Some(shell),
            cols: size.0,
            rows: size.1,
        };
        let opened = self.terminals.open(spec, device).await;
        let terminal = match opened {
            Ok(terminal) => terminal,
            Err(error) => {
                tracing::warn!(%error, action = %action.name, "could not start a project action");
                run.skipped = Some(ProjectActionSkip::SpawnFailed);
                self.record(run.clone(), false);
                return (run, None);
            }
        };
        run.terminal_id = Some(terminal.terminal_id.clone());
        let watch = self.terminals.exit_watch(&terminal.terminal_id);
        self.record(run.clone(), action.stop_on_settle);
        let this = Arc::clone(self);
        let run_id = run.run_id.clone();
        let waiter = tokio::spawn(async move {
            let exit = match watch {
                Some(mut watch) => watch
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|exit| exit.clone()),
                None => None,
            };
            this.finish(&run_id, exit.clone(), None);
            exit
        });
        (run, Some(waiter))
    }

    /// Runs `name` from `folder`'s approved `rein.json`, which must still be
    /// the content `seen` names.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_manual(
        self: &Arc<Self>,
        folder: PathBuf,
        thread_id: Option<ThreadId>,
        name: &str,
        seen: &str,
        size: (u16, u16),
        device: &DeviceInfo,
    ) -> Result<ProjectActionRun, ProtoError> {
        let config = Self::read(folder).await;
        if let Some(thread_id) = &thread_id {
            self.require_thread_in(thread_id, &config.folder).await?;
        }
        let actions = self
            .store
            .approved(&config, Some(seen))
            .map_err(refusal_error)?;
        let Some(action) = actions.iter().find(|action| action.name == name) else {
            return Err(ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("rein.json has no action named {name}"),
                "Open the actions menu again to see the current list",
            ));
        };
        let (run, _) = self
            .start(
                action,
                &config.folder,
                thread_id,
                ProjectActionTrigger::Manual,
                size,
                device,
            )
            .await;
        if run.skipped.is_some() {
            return Err(ProtoError::new(
                ProtoErrorCode::Internal,
                format!("the terminal for {name} could not be started"),
                "Check that the computer's default shell works, then try again",
            ));
        }
        Ok(run)
    }

    fn manager(&self) -> Option<Arc<ThreadManager>> {
        self.manager.get().and_then(Weak::upgrade)
    }

    /// A run for a thread must be in that thread's own workspace, so a
    /// terminal never appears under a thread it does not belong to.
    async fn require_thread_in(&self, thread_id: &ThreadId, folder: &Path) -> Result<(), ProtoError> {
        let workspace = match self.manager() {
            Some(manager) => manager
                .thread_summary(thread_id)
                .await
                .map(|summary| summary.workspace_path),
            None => None,
        };
        let Some(workspace) = workspace else {
            return Err(ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("thread {thread_id} does not exist on this computer"),
                "Open the thread again",
            ));
        };
        let workspace = PathBuf::from(workspace);
        let same = tokio::task::spawn_blocking({
            let folder = folder.to_path_buf();
            move || canonical(&workspace) == canonical(&folder)
        })
        .await
        .unwrap_or(false);
        if same {
            Ok(())
        } else {
            Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "the action's folder is not that thread's workspace",
                "Run the action from the thread it belongs to",
            ))
        }
    }

    /// A thread a person started now runs in a new worktree: run the file's
    /// `runOnWorktreeCreate` actions there, in file order, each after the
    /// previous one ends.
    pub async fn worktree_created(self: &Arc<Self>, thread_id: ThreadId, worktree: PathBuf) {
        let config = Self::read(worktree).await;
        let setup: Vec<ProjectAction> = config
            .actions()
            .iter()
            .filter(|action| action.run_on_worktree_create)
            .cloned()
            .collect();
        if setup.is_empty() {
            return;
        }
        let approved = self.store.approved(&config, None);
        let device = automatic_device();
        for action in &setup {
            if approved.is_err() {
                self.skip(
                    action,
                    &config.folder,
                    Some(thread_id.clone()),
                    ProjectActionTrigger::WorktreeCreate,
                    ProjectActionSkip::Untrusted,
                );
                continue;
            }
            let (_, waiter) = self
                .start(
                    action,
                    &config.folder,
                    Some(thread_id.clone()),
                    ProjectActionTrigger::WorktreeCreate,
                    (AUTO_COLS, AUTO_ROWS),
                    &device,
                )
                .await;
            if let Some(waiter) = waiter {
                let _ = waiter.await;
            }
        }
    }

    /// `thread_id` settled just now: close the terminals of its actions that
    /// stop on settle, then (in its own worktree only) run the file's
    /// `runOnSettle` actions in the background.
    pub async fn thread_settled(self: &Arc<Self>, thread_id: ThreadId) {
        let stop: Vec<_> = lock(&self.runs)
            .iter()
            .filter(|entry| {
                entry.stop_on_settle
                    && entry.run.exit.is_none()
                    && entry.run.thread_id.as_ref() == Some(&thread_id)
            })
            .filter_map(|entry| entry.run.terminal_id.clone())
            .collect();
        for terminal in stop {
            let _ = self.terminals.close(&terminal).await;
        }

        let Some(workspace) = (match self.manager() {
            Some(manager) => manager
                .thread_summary(&thread_id)
                .await
                .filter(|summary| !summary.chat)
                .map(|summary| PathBuf::from(summary.workspace_path)),
            None => None,
        }) else {
            return;
        };
        let linked = tokio::task::spawn_blocking({
            let workspace = workspace.clone();
            move || crate::worktrees::git::is_linked_worktree(&workspace)
        })
        .await
        .unwrap_or(false);
        // Never in a main checkout (T3 Code): cleanup there could touch the
        // person's own working tree.
        if !linked {
            return;
        }
        let config = Self::read(workspace).await;
        let actions: Vec<ProjectAction> = config
            .actions()
            .iter()
            .filter(|action| action.run_on_settle)
            .cloned()
            .collect();
        if actions.is_empty() {
            return;
        }
        if self.store.approved(&config, None).is_err() {
            for action in &actions {
                self.skip(
                    action,
                    &config.folder,
                    Some(thread_id.clone()),
                    ProjectActionTrigger::Settle,
                    ProjectActionSkip::Untrusted,
                );
            }
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let queue = Arc::clone(&this.settle_queue);
            let _turn = queue.lock().await;
            let device = automatic_device();
            for action in &actions {
                let (run, waiter) = this
                    .start(
                        action,
                        &config.folder,
                        Some(thread_id.clone()),
                        ProjectActionTrigger::Settle,
                        (AUTO_COLS, AUTO_ROWS),
                        &device,
                    )
                    .await;
                let Some(waiter) = waiter else {
                    continue;
                };
                if tokio::time::timeout(this.settle_timeout, waiter)
                    .await
                    .is_err()
                {
                    // Recorded as timed out before the close, so the close's
                    // own exit cannot make it look like an ordinary failure.
                    this.finish(&run.run_id, None, Some(ProjectActionSkip::TimedOut));
                    if let Some(terminal) = &run.terminal_id {
                        let _ = this.terminals.close(terminal).await;
                    }
                }
            }
        });
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .map(crate::service::strip_verbatim_prefix)
        .unwrap_or_else(|_| path.to_path_buf())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Tells the runner about fresh settles.
#[async_trait::async_trait]
impl crate::threads::SettleHook for ProjectActions {
    async fn settled(&self, _thread_id: &ThreadId) {}

    async fn settled_now(self: Arc<Self>, thread_id: &ThreadId) {
        self.thread_settled(thread_id.clone()).await;
    }
}

/// Tells the runner about new worktrees.
#[async_trait::async_trait]
impl crate::threads::WorktreeHook for ProjectActions {
    async fn worktree_created(self: Arc<Self>, thread_id: &ThreadId, worktree: &Path) {
        ProjectActions::worktree_created(&self, thread_id.clone(), worktree.to_path_buf()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shell_gets_its_own_run_once_form() {
        assert_eq!(
            command_args("/bin/zsh", "bun dev"),
            ["-l", "-c", "bun dev"]
        );
        assert_eq!(
            command_args("/usr/bin/fish", "make"),
            ["-l", "-c", "make"]
        );
        assert_eq!(
            command_args("C:\\Windows\\System32\\cmd.exe", "npm test"),
            ["/d", "/s", "/c", "npm test"]
        );
        assert_eq!(
            command_args("pwsh", "npm test"),
            ["-NoLogo", "-Command", "npm test"]
        );
        assert_eq!(command_args("/opt/bin/xonsh", "ls"), ["-c", "ls"]);
        // The command stays one argument, quotes and all.
        assert_eq!(
            command_args("/bin/bash", "echo 'a b' && false").last().map(String::as_str),
            Some("echo 'a b' && false")
        );
    }
}
