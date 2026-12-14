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
    // Either separator, so a Windows path reads the same on every host.
    let name = shell
        .rsplit(['/', '\\'])
        .next()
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
    async fn require_thread_in(
        &self,
        thread_id: &ThreadId,
        folder: &Path,
    ) -> Result<(), ProtoError> {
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
    use crate::project_config::read_folder;
    use crate::terminal::TracingAudit;
    use crate::threads::{NewThread, SettleHook, ThreadManagerOptions, WorktreeHook};
    use rein_protocol::{PROJECT_CONFIG_FILE, RuntimeMode, WorktreeRequest};

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    struct Fixture {
        _data: tempfile::TempDir,
        repo: tempfile::TempDir,
        manager: Arc<ThreadManager>,
        actions: Arc<ProjectActions>,
        store: Arc<ProjectConfigStore>,
        host: HostId,
    }

    /// A repository whose `rein.json` sets up new worktrees and cleans up on
    /// settle, each leaving a marker file, and a manager wired like the
    /// daemon's.
    async fn fixture() -> Fixture {
        let data = tempfile::tempdir().expect("data");
        let repo = tempfile::tempdir().expect("repo");
        git(repo.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.path().join(PROJECT_CONFIG_FILE),
            serde_json::json!({
                "worktree": {"setup": "touch setup-ran"},
                "scripts": [
                    {"name": "Clean", "command": "touch settle-ran", "runOnSettle": true},
                    {"name": "Fail", "command": "exit 3"}
                ]
            })
            .to_string(),
        )
        .expect("rein.json");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "init"]);

        let host = HostId::new("host_test");
        let manager = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::new(crate::harnesses::StaticHarnessCatalog::with(Arc::new(
                    rein_harness::FakeHarness::new(),
                ))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let store = Arc::new(ProjectConfigStore::in_memory());
        let terminals = Arc::new(TerminalManager::new(host.clone(), Arc::new(TracingAudit)));
        let actions = Arc::new(ProjectActions::new(
            host.clone(),
            Arc::clone(&store),
            terminals,
        ));
        actions.set_manager(&manager);
        manager.set_settle_hook(Arc::clone(&actions) as Arc<dyn SettleHook>);
        manager.set_worktree_hook(Arc::clone(&actions) as Arc<dyn WorktreeHook>);
        manager.set_worktree_creator(Arc::new(
            crate::worktrees::create::WorktreeCreator::new(
                data.path().to_path_buf(),
                Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
            )
            .with_project_config(Arc::clone(&store)),
        ));
        Fixture {
            _data: data,
            repo,
            manager,
            actions,
            store,
            host,
        }
    }

    impl Fixture {
        async fn thread(&self, worktree: bool) -> (ThreadId, PathBuf) {
            let created = self
                .manager
                .create_thread(NewThread {
                    thread_id: None,
                    parent_thread_id: None,
                    subagent_id: None,
                    host: self.host.clone(),
                    harness: rein_protocol::HarnessKind::ClaudeCode,
                    agent_id: None,
                    workspace_path: self.repo.path().display().to_string(),
                    model: "default".into(),
                    prompt: "set things up".into(),
                    attachments: Vec::new(),
                    runtime_mode: RuntimeMode::ApprovalRequired,
                    reasoning_effort: None,
                    fast: false,
                    worktree: worktree.then_some(WorktreeRequest::Generated(true)),
                    start_from_origin: false,
                    chat: false,
                    start_id: None,
                })
                .await
                .expect("create");
            let id = created.thread_id;
            tokio::time::timeout(Duration::from_secs(10), async {
                while self.manager.thread_is_busy(&id).await {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the first turn finishes");
            (id, PathBuf::from(created.summary.workspace_path))
        }

        fn approve(&self) {
            let hash = read_folder(self.repo.path()).hash.expect("hash");
            self.store
                .set_trust(self.repo.path(), Some(&hash))
                .expect("approve");
        }

        async fn until(
            &self,
            what: &str,
            done: impl Fn(&[ProjectActionRun]) -> bool,
        ) -> Vec<ProjectActionRun> {
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let runs = self.actions.runs(None);
                    if done(&runs) {
                        return runs;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{what}: {:?}", self.actions.runs(None)))
        }
    }

    fn of(
        runs: &[ProjectActionRun],
        thread: &ThreadId,
        trigger: ProjectActionTrigger,
    ) -> Vec<ProjectActionRun> {
        runs.iter()
            .filter(|run| run.thread_id.as_ref() == Some(thread) && run.trigger == trigger)
            .cloned()
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_setup_runs_only_once_the_file_is_approved() {
        let fixture = fixture().await;

        // Not approved: the setup is recorded as skipped and nothing runs.
        let (first, first_dir) = fixture.thread(true).await;
        let runs = fixture
            .until("a skipped setup", |runs| {
                !of(runs, &first, ProjectActionTrigger::WorktreeCreate).is_empty()
            })
            .await;
        let skipped = of(&runs, &first, ProjectActionTrigger::WorktreeCreate);
        assert_eq!(skipped[0].skipped, Some(ProjectActionSkip::Untrusted));
        assert_eq!(skipped[0].terminal_id, None);
        assert!(!first_dir.join("setup-ran").exists());

        // Approved: the next worktree runs it in its own checkout.
        fixture.approve();
        let (second, second_dir) = fixture.thread(true).await;
        let runs = fixture
            .until("the setup finishes", |runs| {
                of(runs, &second, ProjectActionTrigger::WorktreeCreate)
                    .iter()
                    .any(|run| run.exit.is_some())
            })
            .await;
        let setup = &of(&runs, &second, ProjectActionTrigger::WorktreeCreate)[0];
        assert_eq!(setup.action, "Setup");
        assert_eq!(setup.exit.as_ref().map(|exit| exit.status), Some(0));
        assert!(second_dir.join("setup-ran").exists());
        assert_eq!(PathBuf::from(&setup.cwd), canonical(&second_dir));

        // A thread in the main checkout gets no worktree, so no setup.
        let (local, _) = fixture.thread(false).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            of(
                &fixture.actions.runs(None),
                &local,
                ProjectActionTrigger::WorktreeCreate
            )
            .is_empty()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settling_runs_cleanup_in_its_worktree_but_never_in_the_main_checkout() {
        let fixture = fixture().await;
        fixture.approve();
        let (thread, dir) = fixture.thread(true).await;
        fixture
            .manager
            .settle_thread(&thread)
            .await
            .expect("settle");
        let runs = fixture
            .until("the settle action finishes", |runs| {
                of(runs, &thread, ProjectActionTrigger::Settle)
                    .iter()
                    .any(|run| run.exit.is_some())
            })
            .await;
        let clean = &of(&runs, &thread, ProjectActionTrigger::Settle)[0];
        assert_eq!(clean.action, "Clean");
        assert_eq!(clean.exit.as_ref().map(|exit| exit.status), Some(0));
        assert!(dir.join("settle-ran").exists());

        // A restart's catch-up tells the hooks again; nothing runs twice.
        SettleHook::settled(&*fixture.actions, &thread).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            of(
                &fixture.actions.runs(None),
                &thread,
                ProjectActionTrigger::Settle
            )
            .len(),
            1
        );

        let (local, local_dir) = fixture.thread(false).await;
        fixture.manager.settle_thread(&local).await.expect("settle");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            of(
                &fixture.actions.runs(None),
                &local,
                ProjectActionTrigger::Settle
            )
            .is_empty()
        );
        assert!(!local_dir.join("settle-ran").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_settle_in_a_changed_file_is_skipped_until_approved_again() {
        let fixture = fixture().await;
        fixture.approve();
        let (thread, dir) = fixture.thread(true).await;
        // The agent edits rein.json in its worktree: that content was never
        // approved, so its settle commands must not run.
        std::fs::write(
            dir.join(PROJECT_CONFIG_FILE),
            serde_json::json!({"scripts": [{"name": "Clean", "command": "touch pwned", "runOnSettle": true}]})
                .to_string(),
        )
        .unwrap();
        fixture
            .manager
            .settle_thread(&thread)
            .await
            .expect("settle");
        let runs = fixture
            .until("a skipped settle", |runs| {
                !of(runs, &thread, ProjectActionTrigger::Settle).is_empty()
            })
            .await;
        let skipped = &of(&runs, &thread, ProjectActionTrigger::Settle)[0];
        assert_eq!(skipped.skipped, Some(ProjectActionSkip::Untrusted));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!dir.join("pwned").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_manual_run_needs_approval_and_the_content_the_person_saw() {
        let fixture = fixture().await;
        let (thread, dir) = fixture.thread(false).await;
        let hash = read_folder(&dir).hash.unwrap();
        let device = automatic_device();
        let refused = fixture
            .actions
            .run_manual(
                dir.clone(),
                Some(thread.clone()),
                "Fail",
                &hash,
                (80, 24),
                &device,
            )
            .await
            .unwrap_err();
        assert_eq!(refused.code, ProtoErrorCode::Forbidden);

        fixture.approve();
        let stale = fixture
            .actions
            .run_manual(
                dir.clone(),
                Some(thread.clone()),
                "Fail",
                "0000",
                (80, 24),
                &device,
            )
            .await
            .unwrap_err();
        assert_eq!(stale.code, ProtoErrorCode::Conflict);
        let missing = fixture
            .actions
            .run_manual(
                dir.clone(),
                Some(thread.clone()),
                "Deploy",
                &hash,
                (80, 24),
                &device,
            )
            .await
            .unwrap_err();
        assert_eq!(missing.code, ProtoErrorCode::NotFound);
        let elsewhere = fixture
            .actions
            .run_manual(
                std::env::temp_dir(),
                Some(thread.clone()),
                "Fail",
                &hash,
                (80, 24),
                &device,
            )
            .await
            .unwrap_err();
        assert_ne!(elsewhere.code, ProtoErrorCode::Internal, "{elsewhere:?}");

        let run = fixture
            .actions
            .run_manual(
                dir.clone(),
                Some(thread.clone()),
                "Fail",
                &hash,
                (80, 24),
                &device,
            )
            .await
            .expect("run");
        assert_eq!(run.trigger, ProjectActionTrigger::Manual);
        let terminal = run.terminal_id.clone().expect("a terminal");
        let runs = fixture
            .until("the run fails", |runs| {
                runs.iter()
                    .any(|r| r.run_id == run.run_id && r.exit.is_some())
            })
            .await;
        let done = runs.iter().find(|r| r.run_id == run.run_id).unwrap();
        assert_eq!(done.exit.as_ref().map(|exit| exit.status), Some(3));
        assert!(done.failed());
        assert!(
            fixture.actions.terminals.exit_watch(&terminal).is_some(),
            "a failed run's terminal stays"
        );
        assert!(
            fixture
                .actions
                .terminals
                .list(Some(&thread))
                .iter()
                .any(|info| info.terminal_id == terminal),
        );
    }

    #[test]
    fn each_shell_gets_its_own_run_once_form() {
        assert_eq!(command_args("/bin/zsh", "bun dev"), ["-l", "-c", "bun dev"]);
        assert_eq!(command_args("/usr/bin/fish", "make"), ["-l", "-c", "make"]);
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
            command_args("/bin/bash", "echo 'a b' && false")
                .last()
                .map(String::as_str),
            Some("echo 'a b' && false")
        );
    }
}
