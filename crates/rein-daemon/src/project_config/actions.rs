//! Running `rein.json` actions in terminals (ADR-147).
//!
//! Every run opens its own daemon terminal in the thread's workspace, so its
//! output is viewable from any client like any other terminal. Three things
//! start one:
//!
//! - a person, from the actions menu ([`ProjectActions::run_manual`]);
//! - a new worktree for a thread a person started (`runOnWorktreeCreate`),
//!   before its first turn for the steps that ask for it (ADR-280);
//! - that thread settling in its worktree (`runOnSettle`), one at a time
//!   across the daemon, each bounded by [`SETTLE_ACTION_TIMEOUT`].
//!
//! Nothing runs unless this computer approved the file's exact content, and
//! that is checked again right before each command starts
//! ([`ProjectActions::launch_approved`]): a file edited, or an approval
//! withdrawn, while an earlier command runs or a settle waits its turn stops
//! every later command. An automatic run that is refused is still recorded,
//! as skipped, so a client can say what did not happen and offer the review.
//! A failed or stopped run's terminal is kept as long as a running one, so
//! its output stays reachable; the settle itself never waits for any of it.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use chrono::Utc;
use rein_protocol::{
    DeviceId, DeviceInfo, HostId, ProjectAction, ProjectActionEvent, ProjectActionRun,
    ProjectActionSkip, ProjectActionTrigger, ProjectConfigView, ProtoError, ProtoErrorCode,
    TerminalExit, TerminalId, ThreadId,
};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::store::{FolderConfig, ProjectConfigStore, RunRefusal, read_folder};
use crate::terminal::{OpenSpec, TerminalManager};
use crate::threads::ThreadManager;

/// How many finished or skipped runs the daemon remembers for clients that
/// reconnect. Runs still going are kept apart and never dropped.
const KEEP_RUNS: usize = 200;
/// How long a settle action may run before rein stops it.
pub const SETTLE_ACTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The terminal size an automatic run starts at; the first viewer resizes it.
const AUTO_COLS: u16 = 120;
const AUTO_ROWS: u16 = 32;
/// The variable `cmd.exe` reads an action's command from.
pub const ACTION_ENV: &str = "REIN_ACTION";

struct Entry {
    run: ProjectActionRun,
    stop_on_settle: bool,
}

/// Recent runs: the ones whose command may still be going, and a bounded
/// history of the rest. A long-running dev server stays tracked (for
/// `stopOnSettle` and its exit) however many runs come after it.
#[derive(Default)]
struct RunBook {
    /// Started and not yet exited, oldest first.
    active: Vec<Entry>,
    /// Exited or skipped, oldest first, at most [`KEEP_RUNS`].
    done: VecDeque<ProjectActionRun>,
    /// How many times each thread settled. A worktree setup started before a
    /// settle registers nothing after it.
    settles: HashMap<ThreadId, u64>,
}

/// The settle count a worktree setup batch started under: a later settle of
/// the same thread cancels the batch's pending steps.
#[derive(Clone, Debug)]
struct SetupGuard {
    thread_id: ThreadId,
    settles: u64,
    stop: Option<crate::threads::SetupStop>,
}

impl RunBook {
    /// How many times `thread_id` settled.
    fn settles(&self, thread_id: &ThreadId) -> u64 {
        self.settles.get(thread_id).copied().unwrap_or(0)
    }

    /// Whether `guard`'s thread settled since its batch started.
    fn settled_since(&self, guard: Option<&SetupGuard>) -> bool {
        guard.is_some_and(|guard| {
            self.settles(&guard.thread_id) != guard.settles
                || guard.stop.as_ref().is_some_and(|s| s.stopped())
        })
    }

    /// Records that `thread_id` settled and returns the terminals of its
    /// running actions that stop on settle, each marked
    /// [`ProjectActionSkip::Stopped`] before anything ends it, so the exit
    /// the stop causes is never read as a failure. One step under the book's
    /// lock, so a setup step registered after it sees the settle and one
    /// registered before it is in the list.
    fn settle(&mut self, thread_id: &ThreadId) -> Vec<TerminalId> {
        *self.settles.entry(thread_id.clone()).or_default() += 1;
        let stop = self.stop_on_settle(thread_id);
        for entry in &mut self.active {
            if entry
                .run
                .terminal_id
                .as_ref()
                .is_some_and(|terminal| stop.contains(terminal))
            {
                entry.run.skipped.get_or_insert(ProjectActionSkip::Stopped);
            }
        }
        stop
    }

    /// Adds a started run unless `guard`'s thread settled since its batch
    /// started. Returns whether it was added.
    fn add_unless_settled(
        &mut self,
        run: ProjectActionRun,
        stop_on_settle: bool,
        guard: Option<&SetupGuard>,
    ) -> bool {
        if self.settled_since(guard) {
            return false;
        }
        self.add(run, stop_on_settle);
        true
    }

    fn add(&mut self, run: ProjectActionRun, stop_on_settle: bool) {
        if run.terminal_id.is_some() && run.exit.is_none() {
            self.active.push(Entry {
                run,
                stop_on_settle,
            });
        } else {
            self.keep(run);
        }
    }

    fn keep(&mut self, run: ProjectActionRun) {
        self.done.push_back(run);
        while self.done.len() > KEEP_RUNS {
            self.done.pop_front();
        }
    }

    /// Records an exit or a skip reason; a run that exited moves to the
    /// history. Returns the run's new state.
    fn update(
        &mut self,
        run_id: &str,
        exit: Option<TerminalExit>,
        skipped: Option<ProjectActionSkip>,
    ) -> Option<ProjectActionRun> {
        let apply = |run: &mut ProjectActionRun| {
            if run.exit.is_none() {
                run.exit = exit.clone();
            }
            // The first reason stands: a run marked stopped or timed out
            // before rein ended it keeps that reason.
            if run.skipped.is_none() {
                run.skipped = skipped;
            }
        };
        if let Some(index) = self
            .active
            .iter()
            .position(|entry| entry.run.run_id == run_id)
        {
            apply(&mut self.active[index].run);
            let run = self.active[index].run.clone();
            if run.exit.is_some() {
                self.active.remove(index);
                self.keep(run.clone());
            }
            return Some(run);
        }
        let run = self.done.iter_mut().find(|run| run.run_id == run_id)?;
        apply(run);
        Some(run.clone())
    }

    /// The terminals of `thread_id`'s running actions that stop on settle.
    fn stop_on_settle(&self, thread_id: &ThreadId) -> Vec<TerminalId> {
        self.active
            .iter()
            .filter(|entry| entry.stop_on_settle && entry.run.thread_id.as_ref() == Some(thread_id))
            .filter_map(|entry| entry.run.terminal_id.clone())
            .collect()
    }

    /// Forgets the terminal of `run_id`, which is no longer open.
    fn forget_terminal(&mut self, run_id: &str) {
        let runs = self
            .done
            .iter_mut()
            .chain(self.active.iter_mut().map(|entry| &mut entry.run));
        for run in runs.filter(|run| run.run_id == run_id) {
            run.terminal_id = None;
        }
    }

    /// Every run, oldest first, optionally only one thread's.
    fn list(&self, thread_id: Option<&ThreadId>) -> Vec<ProjectActionRun> {
        let mut runs: Vec<ProjectActionRun> = self
            .done
            .iter()
            .chain(self.active.iter().map(|entry| &entry.run))
            .filter(|run| thread_id.is_none_or(|id| run.thread_id.as_ref() == Some(id)))
            .cloned()
            .collect();
        // Run ids are UUIDv7, so they order by start as well.
        runs.sort_by(|left, right| {
            (left.started_at, &left.run_id).cmp(&(right.started_at, &right.run_id))
        });
        runs
    }
}

/// What an automatic batch or a manual run was approved as: the project and
/// the exact file content. Every command in the batch must still match it
/// when it starts.
#[derive(Clone, Debug)]
struct Approval {
    project: PathBuf,
    hash: String,
}

/// Runs project actions and remembers recent runs.
pub struct ProjectActions {
    host: HostId,
    store: Arc<ProjectConfigStore>,
    terminals: Arc<TerminalManager>,
    manager: OnceLock<Weak<ThreadManager>>,
    runs: Mutex<RunBook>,
    events: broadcast::Sender<ProjectActionEvent>,
    /// Settle actions run one at a time across the daemon, as in T3 Code.
    settle_queue: Arc<tokio::sync::Mutex<()>>,
    settle_timeout: Duration,
    /// Holds settle work at its first await, so a test can prove the settle
    /// itself never waits for it.
    #[cfg(test)]
    settle_hold: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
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

/// How `shell` runs one command and exits: its arguments and any variables
/// the command travels in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// The shell's arguments.
    pub args: Vec<String>,
    /// Variables to set for the shell.
    pub env: Vec<(String, String)>,
    /// A batch file to write first, for a command of several lines under
    /// `cmd.exe`; [`Launch::with_script`] names it in [`ACTION_ENV`].
    pub script: Option<String>,
}

impl Launch {
    /// Points [`ACTION_ENV`] at the batch file written for [`Launch::script`].
    fn with_script(mut self, path: &Path) -> Self {
        self.env = vec![(ACTION_ENV.to_owned(), format!("\"{}\"", path.display()))];
        self
    }
}

/// Writes a launch's batch file, when it has one. The file is removed when
/// the returned path is dropped, once the command has ended.
pub(super) fn write_script(
    launch: Launch,
) -> std::io::Result<(Launch, Option<tempfile::TempPath>)> {
    let Some(script) = launch.script.as_deref() else {
        return Ok((launch, None));
    };
    let mut file = tempfile::Builder::new()
        .prefix("rein-action-")
        .suffix(".cmd")
        .tempfile()?;
    std::io::Write::write_all(&mut file, script.as_bytes())?;
    let path = file.into_temp_path();
    let launch = launch.with_script(&path);
    Ok((launch, Some(path)))
}

/// How `shell` runs `command` once and exits.
///
/// POSIX shells get a login shell (`-l -c`) so the person's profile sets
/// `PATH` the way their own terminal does, and PowerShell gets `-Command`;
/// each takes the command as one argument, never split or re-quoted.
///
/// `cmd.exe` is different: Windows passes one command line, and the PTY
/// quotes each argument with backslash escapes that `cmd.exe` does not read,
/// so `node "a b.js"` would reach it as `node \"a b.js\"`. The command goes in
/// [`ACTION_ENV`] instead, and `cmd /d /v:off /s /c %REIN_ACTION%` (no space or
/// quote, so never re-quoted) expands it once and parses the result exactly
/// as typed. `cmd.exe` expands variables only once, so a `%NAME%` inside the
/// command stays as written.
///
/// `cmd.exe` also ends a command at the first line break, so a command of
/// several lines would run only its first. Those go in a temporary batch
/// file instead; see [`batch_script`] for how each line runs there.
pub fn launch(shell: &str, command: &str) -> Launch {
    // Either separator, so a Windows path reads the same on every host.
    let name = shell
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(shell)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let one = |flags: &[&str]| Launch {
        args: flags
            .iter()
            .map(|flag| (*flag).to_owned())
            .chain([command.to_owned()])
            .collect(),
        env: Vec::new(),
        script: None,
    };
    match name {
        "cmd" if command.contains(['\n', '\r']) => Launch {
            args: ["/d", "/v:off", "/s", "/c"]
                .iter()
                .map(|flag| (*flag).to_owned())
                .chain([format!("%{ACTION_ENV}%")])
                .collect(),
            env: Vec::new(),
            script: Some(batch_script(command)),
        },
        "cmd" => Launch {
            args: ["/d", "/v:off", "/s", "/c"]
                .iter()
                .map(|flag| (*flag).to_owned())
                .chain([format!("%{ACTION_ENV}%")])
                .collect(),
            env: vec![(ACTION_ENV.to_owned(), command.to_owned())],
            script: None,
        },
        "pwsh" | "powershell" => one(&["-NoLogo", "-Command"]),
        "bash" | "zsh" | "sh" | "dash" | "ksh" | "fish" => one(&["-l", "-c"]),
        _ => one(&["-c"]),
    }
}

/// Words that start a batch line `call` must not wrap: `call` cannot run
/// `if`, `for` or `rem`, and would scope `goto`, `exit /b`, `setlocal` and
/// `endlocal` to itself instead of the batch file.
const UNCALLED: &[&str] = &[
    "if", "for", "rem", "goto", "exit", "setlocal", "endlocal", "call",
];

/// A batch file that runs `command`'s lines in order, without echoing them.
///
/// - It is UTF-8 and switches the console to code page 65001 before the
///   first line, so a path or argument outside ASCII reaches the program as
///   typed (`cmd.exe` decodes each batch line in the console's code page).
/// - Each line starts with `call`: a batch file runs another batch file
///   without it and never comes back, and `npm`, `npx`, `yarn` and `pnpm`
///   are `.cmd` files on Windows. Lines `call` cannot run (blank lines,
///   comments, labels, blocks and [`UNCALLED`] words) stay as written.
/// - As in any batch file, `%NAME%` expands; `call` expands the line once
///   more, so a literal `%` is written `%%%%`.
fn batch_script(command: &str) -> String {
    let mut script = String::from("@echo off\r\nchcp 65001 >nul\r\n");
    for line in command.lines() {
        script.push_str(&batch_line(line.trim_end_matches('\r')));
        script.push_str("\r\n");
    }
    script
}

/// One line of [`batch_script`], with `call` in front where it can go.
fn batch_line(line: &str) -> String {
    let body = line.trim_start();
    let (at, body) = match body.strip_prefix('@') {
        Some(rest) => ("@", rest.trim_start()),
        None => ("", body),
    };
    let word = body
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | '/' | '&' | '|' | '<' | '>'))
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let as_written =
        body.is_empty() || body.starts_with([':', '(', ')']) || UNCALLED.contains(&word.as_str());
    if as_written {
        line.to_owned()
    } else {
        format!("{at}call {body}")
    }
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

/// Why [`ProjectActions::start`] started nothing.
enum NotStarted {
    /// The approval no longer holds.
    Refused(RunRefusal),
    /// The terminal could not be opened (recorded as skipped).
    SpawnFailed,
    /// The thread settled while a setup step waited its turn.
    Settled,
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
            runs: Mutex::new(RunBook::default()),
            events,
            settle_queue: Arc::new(tokio::sync::Mutex::new(())),
            settle_timeout: SETTLE_ACTION_TIMEOUT,
            #[cfg(test)]
            settle_hold: Mutex::new(None),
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

    /// Recent runs, oldest first, optionally only one thread's. A run whose
    /// terminal was closed or reaped since names none, so a client offers its
    /// output only when it can attach.
    pub fn runs(&self, thread_id: Option<&ThreadId>) -> Vec<ProjectActionRun> {
        let mut runs = lock(&self.runs).list(thread_id);
        for run in &mut runs {
            if run
                .terminal_id
                .as_ref()
                .is_some_and(|terminal| !self.terminals.contains(terminal))
            {
                run.terminal_id = None;
            }
        }
        runs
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
        lock(&self.runs).add(run.clone(), stop_on_settle);
        self.publish(&run);
    }

    /// Records a run's exit or skip reason and publishes its new state.
    fn finish(&self, run_id: &str, exit: Option<TerminalExit>, skipped: Option<ProjectActionSkip>) {
        let updated = lock(&self.runs).update(run_id, exit, skipped);
        let Some(mut run) = updated else {
            return;
        };
        if let Some(terminal) = run.terminal_id.clone() {
            // A failure's output must stay reachable after the exit; a
            // terminal already closed names nothing a client can attach to.
            let open = if run.failed() {
                self.terminals.keep_after_exit(&terminal)
            } else {
                self.terminals.contains(&terminal)
            };
            if !open {
                lock(&self.runs).forget_terminal(run_id);
                run.terminal_id = None;
            }
        }
        self.publish(&run);
    }

    /// The command of `run_id` exited. A terminal that was closed before its
    /// command ended (a person closed it, or nobody viewed it for its grace
    /// period) means rein ended the command on purpose: the terminal is
    /// removed before its shell is signalled, so that order is reliable.
    fn exited(&self, run_id: &str, terminal: &TerminalId, exit: Option<TerminalExit>) {
        let closed = exit.is_some() && !self.terminals.contains(terminal);
        self.finish(run_id, exit, closed.then_some(ProjectActionSkip::Stopped));
    }

    fn new_run(
        &self,
        action: &ProjectAction,
        folder: &FolderConfig,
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
            cwd: folder.display_folder(),
            terminal_id: None,
            started_at: Utc::now(),
            exit: None,
            skipped: None,
            preview_url: action.preview_url.clone(),
            open_preview: action.auto_open_preview,
            project_path: Some(super::store::display(&folder.project)),
            config_hash: folder.hash.clone(),
        }
    }

    /// Records an automatic run that did not start.
    fn skip(
        &self,
        action: &ProjectAction,
        folder: &FolderConfig,
        thread_id: Option<ThreadId>,
        trigger: ProjectActionTrigger,
        reason: ProjectActionSkip,
    ) {
        let mut run = self.new_run(action, folder, thread_id, trigger);
        run.skipped = Some(reason);
        self.record(run, false);
    }

    /// The one gate every command passes right before it starts: `folder`'s
    /// `rein.json`, read again now, must still be the content `approval`
    /// names, for the same project, and that content must still be approved
    /// on this computer. Returns the action as the file holds it now.
    async fn launch_approved(
        &self,
        folder: &Path,
        approval: &Approval,
        action: &ProjectAction,
    ) -> Result<(FolderConfig, ProjectAction), RunRefusal> {
        let config = Self::read(folder.to_path_buf()).await;
        if config.project != approval.project {
            return Err(RunRefusal::Untrusted);
        }
        let current = self.store.approved(&config, Some(&approval.hash))?;
        // The same content, so the same action; looked up by name and command
        // all the same, so nothing but what was read can start.
        let action = current
            .into_iter()
            .find(|current| current.name == action.name && current.command == action.command)
            .ok_or(RunRefusal::Changed)?;
        Ok((config, action))
    }

    /// Checks the approval once more, then opens the action's terminal and
    /// records the run. The returned task resolves with the exit once the
    /// command ends. A refusal records nothing: the caller decides how to say
    /// it.
    #[allow(clippy::too_many_arguments)]
    async fn start(
        self: &Arc<Self>,
        folder: &Path,
        approval: &Approval,
        action: &ProjectAction,
        thread_id: Option<ThreadId>,
        trigger: ProjectActionTrigger,
        size: (u16, u16),
        device: &DeviceInfo,
        guard: Option<&SetupGuard>,
    ) -> Result<(ProjectActionRun, JoinHandle<Option<TerminalExit>>), NotStarted> {
        let (config, action) = self
            .launch_approved(folder, approval, action)
            .await
            .map_err(NotStarted::Refused)?;
        if lock(&self.runs).settled_since(guard) {
            return Err(NotStarted::Settled);
        }
        let mut run = self.new_run(&action, &config, thread_id.clone(), trigger);
        let shell = crate::terminal::default_shell();
        let (launch, script) = match write_script(launch(&shell, &action.command)) {
            Ok(written) => written,
            Err(error) => {
                tracing::warn!(%error, action = %action.name, "could not write a project action's batch file");
                run.skipped = Some(ProjectActionSkip::SpawnFailed);
                self.record(run, false);
                return Err(NotStarted::SpawnFailed);
            }
        };
        let spec = OpenSpec {
            thread_id,
            host: self.host.clone(),
            cwd: run.cwd.clone(),
            args: launch.args,
            env: launch.env,
            shell: Some(shell),
            cols: size.0,
            rows: size.1,
        };
        let terminal = match self.terminals.open_command(spec, device).await {
            Ok(terminal) => terminal,
            Err(error) => {
                tracing::warn!(%error, action = %action.name, "could not start a project action");
                run.skipped = Some(ProjectActionSkip::SpawnFailed);
                self.record(run, false);
                return Err(NotStarted::SpawnFailed);
            }
        };
        run.terminal_id = Some(terminal.terminal_id.clone());
        let watch = self.terminals.exit_watch(&terminal.terminal_id);
        // A settle that came while the terminal opened has already looked for
        // the thread's terminals, so this one closes itself.
        let added = lock(&self.runs).add_unless_settled(run.clone(), action.stop_on_settle, guard);
        if !added {
            let _ = self.terminals.close(&terminal.terminal_id).await;
            return Err(NotStarted::Settled);
        }
        self.publish(&run);
        let this = Arc::clone(self);
        let run_id = run.run_id.clone();
        let terminal_id = terminal.terminal_id.clone();
        let waiter = tokio::spawn(async move {
            // The batch file stays until the command ends.
            let _script = script;
            let exit = match watch {
                Some(mut watch) => watch
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|exit| exit.clone()),
                None => None,
            };
            this.exited(&run_id, &terminal_id, exit.clone());
            exit
        });
        Ok((run, waiter))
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
        let approval = Approval {
            project: config.project.clone(),
            hash: seen.to_owned(),
        };
        match self
            .start(
                &config.folder,
                &approval,
                action,
                thread_id,
                ProjectActionTrigger::Manual,
                size,
                device,
                None,
            )
            .await
        {
            Ok((run, _)) => Ok(run),
            Err(NotStarted::Refused(refusal)) => Err(refusal_error(refusal)),
            // A manual run has no setup guard, so only a spawn failure is left.
            Err(NotStarted::Settled | NotStarted::SpawnFailed) => Err(ProtoError::new(
                ProtoErrorCode::Internal,
                format!("the terminal for {name} could not be started"),
                "Check that the computer's default shell works, then try again",
            )),
        }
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

    /// Runs `actions` from `config` in order, each after the previous one
    /// ends (or, with `timeout`, is stopped), each through the approval gate.
    /// With `guard`, none starts once its thread settled.
    async fn run_batch(
        self: &Arc<Self>,
        config: &FolderConfig,
        actions: &[ProjectAction],
        thread_id: &ThreadId,
        trigger: ProjectActionTrigger,
        timeout: Option<Duration>,
        guard: Option<&SetupGuard>,
    ) {
        let approval = match (self.store.approved(config, None), &config.hash) {
            (Ok(_), Some(hash)) => Some(Approval {
                project: config.project.clone(),
                hash: hash.clone(),
            }),
            _ => None,
        };
        let device = automatic_device();
        for action in actions {
            if lock(&self.runs).settled_since(guard) {
                tracing::info!(%thread_id, "the thread settled; its remaining setup steps do not start");
                return;
            }
            let started = match &approval {
                Some(approval) => {
                    self.start(
                        &config.folder,
                        approval,
                        action,
                        Some(thread_id.clone()),
                        trigger,
                        (AUTO_COLS, AUTO_ROWS),
                        &device,
                        guard,
                    )
                    .await
                }
                None => Err(NotStarted::Refused(RunRefusal::Untrusted)),
            };
            let (run, waiter) = match started {
                Ok(started) => started,
                Err(NotStarted::Refused(_)) => {
                    self.skip(
                        action,
                        config,
                        Some(thread_id.clone()),
                        trigger,
                        ProjectActionSkip::Untrusted,
                    );
                    continue;
                }
                Err(NotStarted::SpawnFailed) => continue,
                Err(NotStarted::Settled) => return,
            };
            let Some(timeout) = timeout else {
                if let Some(stop) = guard.and_then(|guard| guard.stop.as_ref()) {
                    tokio::select! {
                        _ = waiter => {},
                        () = stop.wait() => {
                            self.finish(&run.run_id, None, Some(ProjectActionSkip::Stopped));
                            if let Some(terminal) = &run.terminal_id {
                                self.terminals.stop(terminal).await;
                            }
                            return;
                        }
                    }
                } else {
                    let _ = waiter.await;
                }
                continue;
            };
            if tokio::time::timeout(timeout, waiter).await.is_err() {
                // Recorded as timed out before the stop, so the stop's own
                // exit cannot make it look like an ordinary failure. The
                // terminal stays, so its output can still be read.
                self.finish(&run.run_id, None, Some(ProjectActionSkip::TimedOut));
                if let Some(terminal) = &run.terminal_id {
                    self.terminals.stop(terminal).await;
                }
            }
        }
    }

    /// A thread a person started now runs in a new worktree: run the file's
    /// `runOnWorktreeCreate` actions there, one after the other.
    pub async fn worktree_created(self: &Arc<Self>, thread_id: ThreadId, worktree: PathBuf) {
        self.worktrees_created(thread_id, vec![worktree], || {})
            .await;
    }

    /// [`Self::worktree_created`] for every worktree a thread got.
    ///
    /// The actions its first turn waits for (`"async": false`) run first, in
    /// every worktree, in file order; `first_turn` is then called, and the
    /// others follow. A blocking step that failed, or that is not approved,
    /// is recorded like any other and does not hold the turn back for good.
    pub async fn worktrees_created(
        self: &Arc<Self>,
        thread_id: ThreadId,
        worktrees: Vec<PathBuf>,
        first_turn: impl FnOnce() + Send,
    ) {
        self.setup_batch(thread_id, worktrees, first_turn, None)
            .await;
    }

    async fn setup_batch(
        self: &Arc<Self>,
        thread_id: ThreadId,
        worktrees: Vec<PathBuf>,
        first_turn: impl FnOnce() + Send,
        stop: Option<crate::threads::SetupStop>,
    ) {
        // Setup belongs to a thread that is still working: once it settles,
        // the steps still waiting their turn never start (a dev server that
        // stops on settle must not outlive the settle).
        let mut guard = SetupGuard {
            settles: lock(&self.runs).settles(&thread_id),
            stop,
            thread_id: thread_id.clone(),
        };
        let mut setups = Vec::with_capacity(worktrees.len());
        for worktree in worktrees {
            let config = Self::read(worktree).await;
            let (blocking, others): (Vec<ProjectAction>, Vec<ProjectAction>) = config
                .actions()
                .iter()
                .filter(|action| action.run_on_worktree_create)
                .cloned()
                .partition(|action| action.blocks_first_turn);
            setups.push((config, blocking, others));
        }
        for (config, blocking, _) in &setups {
            self.run_setup(config, blocking, &thread_id, &guard).await;
        }
        let stopped = guard.stop.as_ref().is_some_and(|stop| stop.stopped());
        first_turn();
        if stopped {
            return;
        }
        // Nothing waits for these any more. A Stop is now for the agent, and
        // neither an install nor a dev server beside it goes with that.
        guard.stop = None;
        for (config, _, others) in &setups {
            self.run_setup(config, others, &thread_id, &guard).await;
        }
    }

    async fn run_setup(
        self: &Arc<Self>,
        config: &FolderConfig,
        actions: &[ProjectAction],
        thread_id: &ThreadId,
        guard: &SetupGuard,
    ) {
        if actions.is_empty() {
            return;
        }
        self.run_batch(
            config,
            actions,
            thread_id,
            ProjectActionTrigger::WorktreeCreate,
            None,
            Some(guard),
        )
        .await;
    }

    /// `thread_id` settled just now. Returns at once: the work runs in its
    /// own task, so no terminal, file or git check delays the settle.
    pub fn dispatch_settled(self: &Arc<Self>, thread_id: ThreadId) {
        let this = Arc::clone(self);
        tokio::spawn(async move { this.thread_settled(thread_id).await });
    }

    /// `thread_id` settled: close the terminals of its actions that stop on
    /// settle, then (for a person's thread in the worktree rein made for it)
    /// run the file's `runOnSettle` actions, after every earlier settle's.
    async fn thread_settled(self: &Arc<Self>, thread_id: ThreadId) {
        #[cfg(test)]
        self.wait_for_settle_hold().await;
        // Marked stopped under the lock before any of them ends.
        let stop = lock(&self.runs).settle(&thread_id);
        for terminal in stop {
            let _ = self.terminals.close(&terminal).await;
        }

        // The same threads as worktree setup: a subagent shares or discards
        // its parent's checkout, and an outside agent's thread never got one.
        let Some(manager) = self.manager() else {
            return;
        };
        let Some(workspace) = manager.settle_actions_workspace(&thread_id).await else {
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
            // Said at once, not after the queue: nothing will run.
            for action in &actions {
                self.skip(
                    action,
                    &config,
                    Some(thread_id.clone()),
                    ProjectActionTrigger::Settle,
                    ProjectActionSkip::Untrusted,
                );
            }
            return;
        }
        let queue = Arc::clone(&self.settle_queue);
        let _turn = queue.lock().await;
        self.run_batch(
            &config,
            &actions,
            &thread_id,
            ProjectActionTrigger::Settle,
            Some(self.settle_timeout),
            None,
        )
        .await;
    }

    #[cfg(test)]
    async fn wait_for_settle_hold(&self) {
        let hold = lock(&self.settle_hold).clone();
        if let Some(hold) = hold {
            let _ = hold.acquire().await;
        }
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
        self.dispatch_settled(thread_id.clone());
    }
}

/// Tells the runner about new worktrees.
#[async_trait::async_trait]
impl crate::threads::WorktreeHook for ProjectActions {
    async fn worktree_created(self: Arc<Self>, thread_id: &ThreadId, worktree: &Path) {
        ProjectActions::worktree_created(&self, thread_id.clone(), worktree.to_path_buf()).await;
    }

    async fn worktrees_created(
        self: Arc<Self>,
        thread_id: &ThreadId,
        worktrees: Vec<PathBuf>,
        first_turn: Option<crate::threads::SetupHold>,
        stop: crate::threads::SetupStop,
    ) {
        // After a restore no turn waits, and no later message runs the setup again.
        let stop = first_turn.is_some().then_some(stop);
        self.setup_batch(thread_id.clone(), worktrees, move || drop(first_turn), stop)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, terminal: Option<&str>, thread: &str) -> ProjectActionRun {
        ProjectActionRun {
            run_id: id.to_owned(),
            host: HostId::new("h"),
            thread_id: Some(ThreadId::new(thread)),
            action: "Dev".into(),
            command: "bun dev".into(),
            trigger: ProjectActionTrigger::Manual,
            cwd: "/w".into(),
            terminal_id: terminal.map(TerminalId::new),
            started_at: Utc::now(),
            exit: None,
            skipped: None,
            preview_url: None,
            open_preview: false,
            project_path: None,
            config_hash: None,
        }
    }

    #[test]
    fn a_running_action_is_tracked_however_many_runs_come_after_it() {
        let mut book = RunBook::default();
        let thread = ThreadId::new("t");
        book.add(run("dev", Some("term_dev"), "t"), true);
        // Far more finished and skipped runs than the history keeps.
        for n in 0..(KEEP_RUNS * 2) {
            let mut skipped = run(&format!("skip{n}"), None, "t");
            skipped.skipped = Some(ProjectActionSkip::Untrusted);
            book.add(skipped, false);
            book.add(run(&format!("quick{n}"), Some("term_q"), "t"), false);
            book.update(
                &format!("quick{n}"),
                Some(TerminalExit {
                    status: 0,
                    signal: None,
                    at: Utc::now(),
                }),
                None,
            );
        }
        assert_eq!(book.done.len(), KEEP_RUNS);
        // The dev server still stops on settle, and its exit still lands.
        assert_eq!(book.stop_on_settle(&thread), [TerminalId::new("term_dev")]);
        assert!(
            book.list(Some(&thread))
                .iter()
                .any(|run| run.run_id == "dev")
        );
        let ended = book
            .update(
                "dev",
                Some(TerminalExit {
                    status: 130,
                    signal: None,
                    at: Utc::now(),
                }),
                None,
            )
            .expect("the run is still known");
        assert_eq!(ended.exit.map(|exit| exit.status), Some(130));
        assert!(book.active.is_empty());
        assert!(book.stop_on_settle(&thread).is_empty());
        assert_eq!(book.done.len(), KEEP_RUNS);
        assert_eq!(book.done.back().map(|run| run.run_id.as_str()), Some("dev"));
    }

    /// A settle and a setup step registering its terminal are ordered under
    /// one lock: a step registered before the settle is in its stop list, and
    /// one registered after it is refused.
    #[test]
    fn a_setup_step_registered_after_a_settle_is_refused() {
        let thread = ThreadId::new("t");
        let mut book = RunBook::default();
        let guard = SetupGuard {
            thread_id: thread.clone(),
            settles: book.settles(&thread),
            stop: None,
        };
        assert!(book.add_unless_settled(run("a", Some("term_a"), "t"), true, Some(&guard)));
        assert_eq!(book.settle(&thread), vec![TerminalId::new("term_a")]);
        assert!(book.settled_since(Some(&guard)));
        assert!(!book.add_unless_settled(run("b", Some("term_b"), "t"), true, Some(&guard)));
        assert!(book.list(None).iter().all(|run| run.run_id != "b"));
        // Another thread's settle and unguarded runs are unaffected.
        assert!(!book.settled_since(None));
        assert!(book.add_unless_settled(run("c", Some("term_c"), "t"), true, None));
        let other = SetupGuard {
            thread_id: ThreadId::new("u"),
            settles: 0,
            stop: None,
        };
        assert!(!book.settled_since(Some(&other)));
    }

    /// `cmd.exe` stops at a line break, so a command of several lines runs
    /// from a batch file that holds every line; other shells take it as is.
    #[test]
    fn a_multi_line_command_runs_every_line_under_cmd() {
        let command = "bun install\nbun run build\r\n";
        let plain = launch("C:\\Windows\\System32\\cmd.exe", command);
        assert_eq!(plain.args, ["/d", "/v:off", "/s", "/c", "%REIN_ACTION%"]);
        let script = "@echo off\r\nchcp 65001 >nul\r\ncall bun install\r\ncall bun run build\r\n";
        assert_eq!(plain.script.as_deref(), Some(script));
        let (written, path) = write_script(plain).expect("batch file");
        let path = path.expect("a batch file was written");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), script);
        assert_eq!(
            written.env,
            [(ACTION_ENV.to_owned(), format!("\"{}\"", path.display()))]
        );
        let kept = path.to_path_buf();
        drop(path);
        assert!(!kept.exists(), "the batch file goes with the run");

        assert_eq!(launch("/bin/bash", command).script, None);
        assert_eq!(launch("pwsh", command).script, None);
        assert_eq!(launch("cmd.exe", "bun install").script, None);
    }

    /// `npm`, `npx`, `yarn` and `pnpm` are `.cmd` files on Windows: a batch
    /// line runs them with `call`, or the rest of the file never runs. Lines
    /// `call` cannot run stay as written.
    #[test]
    fn each_batch_line_calls_its_program() {
        let lines = [
            ("npm ci", "call npm ci"),
            ("  @npm run build", "@call npm run build"),
            ("\"C:\\a b\\tool.cmd\" x", "call \"C:\\a b\\tool.cmd\" x"),
            ("", ""),
            ("rem a note", "rem a note"),
            (":: a note", ":: a note"),
            (":done", ":done"),
            ("if exist x (", "if exist x ("),
            ("IF ERRORLEVEL 1 exit /b 1", "IF ERRORLEVEL 1 exit /b 1"),
            ("  npm test", "call npm test"),
            (")", ")"),
            ("for %%f in (*) do echo %%f", "for %%f in (*) do echo %%f"),
            ("exit /b 0", "exit /b 0"),
            ("goto :done", "goto :done"),
            ("setlocal", "setlocal"),
            ("call x.cmd", "call x.cmd"),
            ("echo é日本", "call echo é日本"),
        ];
        for (line, expected) in lines {
            assert_eq!(batch_line(line), expected, "{line:?}");
        }
    }

    #[test]
    fn each_shell_gets_its_own_run_once_form() {
        let args = |shell: &str, command: &str| launch(shell, command).args;
        assert_eq!(args("/bin/zsh", "bun dev"), ["-l", "-c", "bun dev"]);
        assert_eq!(args("/usr/bin/fish", "make"), ["-l", "-c", "make"]);
        assert_eq!(
            args("pwsh", "npm test"),
            ["-NoLogo", "-Command", "npm test"]
        );
        assert_eq!(args("/opt/bin/xonsh", "ls"), ["-c", "ls"]);
        // The command stays one argument, quotes and all.
        assert_eq!(
            args("/bin/bash", "echo 'a b' && false")
                .last()
                .map(String::as_str),
            Some("echo 'a b' && false")
        );
        assert!(launch("/bin/bash", "true").env.is_empty());

        // cmd.exe never gets the command as an argument the PTY would
        // re-quote: it reads it from a variable, exactly as written.
        let command =
            r#""C:\Program Files\nodejs\node.exe" "scripts/setup.js" && git commit -m "a b""#;
        let cmd = launch("C:\\Windows\\System32\\cmd.exe", command);
        assert_eq!(cmd.args, ["/d", "/v:off", "/s", "/c", "%REIN_ACTION%"]);
        assert!(
            cmd.args.iter().all(|arg| !arg.contains([' ', '"', '\t'])),
            "no argument is quoted on the command line"
        );
        assert_eq!(cmd.env, [(ACTION_ENV.to_owned(), command.to_owned())]);
        assert_eq!(
            launch("CMD.EXE", "dir").args.last().map(String::as_str),
            Some("%REIN_ACTION%")
        );
    }

    /// The command line `cmd.exe` really receives, through a real PTY: a
    /// quoted executable path with a space, and quoted arguments.
    #[cfg(windows)]
    #[tokio::test]
    async fn cmd_runs_a_quoted_command_exactly_as_written() {
        use crate::terminal::TracingAudit;
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("with space");
        std::fs::create_dir(&spaced).unwrap();
        std::fs::write(
            spaced.join("hello.cmd"),
            "@echo off\r\n>\"%~dp0hello.txt\" echo hi %~1\r\n",
        )
        .unwrap();
        let hello = spaced.join("hello.cmd");
        let echoed = spaced.join("echo.txt");
        // The batch file goes last: one started without `call` need not
        // hand control back to the rest of the line.
        let command = format!(
            r#"echo "a b">"{}" & "{}" "x y""#,
            echoed.display(),
            hello.display()
        );
        let shell = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        let launch = launch(&shell, &command);
        let host = HostId::new("h");
        let terminals = TerminalManager::new(host.clone(), Arc::new(TracingAudit));
        let opened = terminals
            .open(
                OpenSpec {
                    thread_id: None,
                    host,
                    cwd: dir.path().display().to_string(),
                    shell: Some(shell),
                    args: launch.args,
                    env: launch.env,
                    cols: 80,
                    rows: 24,
                },
                &automatic_device(),
            )
            .await
            .expect("open");
        let mut exit = terminals.exit_watch(&opened.terminal_id).unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(30), exit.wait_for(Option::is_some))
            .await
            .expect("cmd exits")
            .unwrap()
            .clone();
        assert_eq!(exit.map(|exit| exit.status), Some(0));
        let hello = std::fs::read_to_string(spaced.join("hello.txt")).unwrap();
        assert_eq!(hello.trim_end(), "hi x y");
        let echoed = std::fs::read_to_string(echoed).unwrap();
        assert_eq!(echoed.trim_end(), r#""a b""#);
    }

    /// Every line of a multi-line command runs under a real `cmd.exe`: one
    /// that starts with a `.cmd` file (as `npm` is) hands control back to the
    /// next line, and a name outside ASCII arrives as typed.
    #[cfg(windows)]
    #[tokio::test]
    async fn cmd_runs_every_line_of_a_multi_line_command() {
        use crate::terminal::TracingAudit;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("helper.cmd"),
            "@echo off\r\necho helper>\"%~dp0helper.txt\"\r\n",
        )
        .unwrap();
        let shell = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        let (launch, _script) = write_script(launch(
            &shell,
            "helper.cmd\necho one>one.txt\necho two>\"två-日本.txt\"",
        ))
        .unwrap();
        let host = HostId::new("h");
        let terminals = TerminalManager::new(host.clone(), Arc::new(TracingAudit));
        let opened = terminals
            .open(
                OpenSpec {
                    thread_id: None,
                    host,
                    cwd: dir.path().display().to_string(),
                    shell: Some(shell),
                    args: launch.args,
                    env: launch.env,
                    cols: 80,
                    rows: 24,
                },
                &automatic_device(),
            )
            .await
            .expect("open");
        let mut exit = terminals.exit_watch(&opened.terminal_id).unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(30), exit.wait_for(Option::is_some))
            .await
            .expect("cmd exits")
            .unwrap()
            .clone();
        assert_eq!(exit.map(|exit| exit.status), Some(0));
        assert!(dir.path().join("helper.txt").exists());
        assert!(
            dir.path().join("one.txt").exists(),
            "the line after the .cmd ran"
        );
        assert!(
            dir.path().join("två-日本.txt").exists(),
            "{:?}",
            std::fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>()
        );
    }

    /// Worktree setup runs its steps one after the other with no viewer
    /// attached, on every platform: the first step's exit must be published
    /// by itself (on Windows the console never closes its output on its own),
    /// or the second step never starts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_setup_step_starts_after_the_first_with_no_viewer() {
        use crate::terminal::TracingAudit;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(rein_protocol::PROJECT_CONFIG_FILE),
            serde_json::json!({"scripts": [
                {"name": "One", "command": "echo one>one.txt", "runOnWorktreeCreate": true},
                {"name": "Two", "command": "echo two>two.txt", "runOnWorktreeCreate": true}
            ]})
            .to_string(),
        )
        .unwrap();
        let host = HostId::new("h");
        let store = Arc::new(ProjectConfigStore::in_memory());
        let hash = read_folder(dir.path()).hash.expect("hash");
        store.set_trust(dir.path(), Some(&hash)).expect("approve");
        let terminals = Arc::new(TerminalManager::new(host.clone(), Arc::new(TracingAudit)));
        let actions = Arc::new(ProjectActions::new(host, store, terminals));
        let thread = ThreadId::new("thr_setup");
        tokio::time::timeout(
            Duration::from_secs(60),
            actions.worktree_created(thread.clone(), dir.path().to_path_buf()),
        )
        .await
        .unwrap_or_else(|_| panic!("both setup steps finish: {:?}", actions.runs(None)));
        let runs = actions.runs(Some(&thread));
        let step = |name: &str| {
            runs.iter()
                .find(|run| run.action == name)
                .unwrap_or_else(|| panic!("{name} ran: {runs:?}"))
                .clone()
        };
        let (one, two) = (step("One"), step("Two"));
        assert_eq!(one.exit.as_ref().map(|exit| exit.status), Some(0));
        assert_eq!(two.exit.as_ref().map(|exit| exit.status), Some(0));
        assert!(two.started_at >= one.exit.as_ref().unwrap().at);
        assert!(dir.path().join("one.txt").exists());
        assert!(dir.path().join("two.txt").exists());
    }

    /// Everything that runs real commands through a POSIX shell: a git
    /// repository, a thread manager wired like the daemon's, and its hooks.
    #[cfg(unix)]
    mod unix {
        use super::*;
        use crate::project_config::read_folder;
        use crate::terminal::TracingAudit;
        use crate::threads::{NewThread, SettleHook, ThreadManagerOptions, WorktreeHook};
        use rein_protocol::{PROJECT_CONFIG_FILE, RuntimeMode, SubagentId, WorktreeRequest};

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
            data: tempfile::TempDir,
            repo: tempfile::TempDir,
            /// A folder outside the repository for files the commands wait on.
            outside: tempfile::TempDir,
            manager: Arc<ThreadManager>,
            actions: Arc<ProjectActions>,
            store: Arc<ProjectConfigStore>,
            host: HostId,
        }

        /// The default file: setup and a cleanup that each leave a marker.
        fn default_config(_outside: &Path) -> serde_json::Value {
            serde_json::json!({
                "worktree": {"setup": "touch setup-ran"},
                "scripts": [
                    {"name": "Clean", "command": "touch settle-ran", "runOnSettle": true},
                    {"name": "Fail", "command": "exit 3"}
                ]
            })
        }

        async fn fixture() -> Fixture {
            fixture_with(default_config, SETTLE_ACTION_TIMEOUT).await
        }

        async fn open_manager(
            data: &Path,
            host: &HostId,
            store: &Arc<ProjectConfigStore>,
            timeout: Duration,
        ) -> (Arc<ThreadManager>, Arc<ProjectActions>) {
            let manager = Arc::new(
                ThreadManager::open(
                    Arc::new(
                        crate::journal::SqliteJournal::open(data.join("journal.db"))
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
            let terminals = Arc::new(TerminalManager::new(host.clone(), Arc::new(TracingAudit)));
            let actions = Arc::new(
                ProjectActions::new(host.clone(), Arc::clone(store), terminals)
                    .with_settle_timeout(timeout),
            );
            actions.set_manager(&manager);
            manager.set_settle_hook(Arc::clone(&actions) as Arc<dyn SettleHook>);
            manager.set_worktree_hook(Arc::clone(&actions) as Arc<dyn WorktreeHook>);
            manager.set_worktree_creator(Arc::new(
                crate::worktrees::create::WorktreeCreator::new(
                    data.to_path_buf(),
                    Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
                )
                .with_project_config(Arc::clone(store)),
            ));
            (manager, actions)
        }

        /// A repository whose `rein.json` is `config(outside)`, and a manager
        /// wired like the daemon's.
        async fn fixture_with(
            config: impl Fn(&Path) -> serde_json::Value,
            timeout: Duration,
        ) -> Fixture {
            let data = tempfile::tempdir().expect("data");
            let repo = tempfile::tempdir().expect("repo");
            let outside = tempfile::tempdir().expect("outside");
            git(repo.path(), &["init", "-q", "-b", "main"]);
            std::fs::write(
                repo.path().join(PROJECT_CONFIG_FILE),
                config(outside.path()).to_string(),
            )
            .expect("rein.json");
            git(repo.path(), &["add", "."]);
            git(repo.path(), &["commit", "-q", "-m", "init"]);

            let host = HostId::new("host_test");
            let store = Arc::new(ProjectConfigStore::in_memory());
            let (manager, actions) = open_manager(data.path(), &host, &store, timeout).await;
            Fixture {
                data,
                repo,
                outside,
                manager,
                actions,
                store,
                host,
            }
        }

        impl Fixture {
            async fn thread(&self, worktree: bool) -> (ThreadId, PathBuf) {
                self.thread_in(worktree, self.repo.path(), None).await
            }

            async fn thread_in(
                &self,
                worktree: bool,
                workspace: &Path,
                parent: Option<&ThreadId>,
            ) -> (ThreadId, PathBuf) {
                let created = self
                    .manager
                    .create_thread(NewThread {
                        thread_id: None,
                        parent_thread_id: parent.cloned(),
                        subagent_id: parent.map(|_| SubagentId::new("sub_shared")),
                        host: self.host.clone(),
                        harness: rein_protocol::HarnessKind::ClaudeCode,
                        agent_id: None,
                        workspace_path: workspace.display().to_string(),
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

            fn go(&self) {
                std::fs::write(self.outside.path().join("go"), "").unwrap();
            }

            async fn until(
                &self,
                what: &str,
                done: impl Fn(&[ProjectActionRun]) -> bool,
            ) -> Vec<ProjectActionRun> {
                until(&self.actions, what, done).await
            }
        }

        async fn until(
            actions: &ProjectActions,
            what: &str,
            done: impl Fn(&[ProjectActionRun]) -> bool,
        ) -> Vec<ProjectActionRun> {
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let runs = actions.runs(None);
                    if done(&runs) {
                        return runs;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{what}: {:?}", actions.runs(None)))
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

        fn named<'a>(runs: &'a [ProjectActionRun], name: &str) -> Option<&'a ProjectActionRun> {
            runs.iter().find(|run| run.action == name)
        }

        /// A command that waits until the test says go.
        fn wait_for_go(outside: &Path) -> String {
            format!(
                "while [ ! -e '{}' ]; do sleep 0.05; done",
                outside.join("go").display()
            )
        }

        /// A step with `"async": false` ends before the agent starts, and runs
        /// before the steps nobody waits for, wherever it is in the file.
        #[tokio::test]
        async fn a_blocking_setup_step_ends_before_the_first_turn_starts() {
            let fixture = fixture_with(
                |outside| {
                    let done = outside.join("installed");
                    serde_json::json!({"scripts": [
                        {"name": "Later", "command": "true", "runOnWorktreeCreate": true},
                        {
                            "name": "Install",
                            "command": format!("sleep 0.5; touch '{}'", done.display()),
                            "runOnWorktreeCreate": true,
                            "async": false
                        }
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            // Answers once the fake agent finished its first turn.
            let (thread, _) = fixture.thread(true).await;
            assert!(
                fixture.outside.path().join("installed").exists(),
                "the turn waited for the install"
            );
            let runs = fixture
                .until("both steps", |runs| {
                    runs.len() == 2 && runs.iter().all(|run| run.exit.is_some())
                })
                .await;
            let runs = of(&runs, &thread, ProjectActionTrigger::WorktreeCreate);
            let order: Vec<_> = runs.iter().map(|run| run.action.as_str()).collect();
            assert_eq!(order, ["Install", "Later"]);
        }

        #[tokio::test]
        async fn stopping_the_first_turn_ends_its_setup_and_skips_the_next_step() {
            let fixture = fixture_with(
                |outside| serde_json::json!({"scripts": [
                    {"name": "Install", "command": wait_for_go(outside), "runOnWorktreeCreate": true, "async": false},
                    {"name": "Later", "command": "touch later", "runOnWorktreeCreate": true}
                ]}),
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let start = fixture.thread(true);
            let stop = async {
                let runs = fixture
                    .until("install starts", |runs| {
                        named(runs, "Install").is_some_and(|run| run.terminal_id.is_some())
                    })
                    .await;
                let thread = named(&runs, "Install").unwrap().thread_id.as_ref().unwrap();
                fixture.manager.interrupt(thread).await.unwrap();
            };
            let ((thread, path), ()) = tokio::join!(start, stop);
            let runs = fixture
                .until("install exits", |runs| {
                    named(runs, "Install").is_some_and(|run| run.exit.is_some())
                })
                .await;
            let install = named(&runs, "Install").unwrap();
            assert_eq!(install.thread_id.as_ref(), Some(&thread));
            assert_eq!(install.skipped, Some(ProjectActionSkip::Stopped));
            assert!(named(&runs, "Later").is_none());
            assert!(path.join(PROJECT_CONFIG_FILE).exists());
        }

        /// A Stop is for the agent once it works: what runs beside it goes on.
        #[tokio::test]
        async fn stopping_the_agent_leaves_a_step_that_nothing_waits_for() {
            let fixture = fixture_with(
                |outside| serde_json::json!({"scripts": [
                    {"name": "Server", "command": wait_for_go(outside), "runOnWorktreeCreate": true},
                    {"name": "Later", "command": "touch later", "runOnWorktreeCreate": true}
                ]}),
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let (thread, path) = fixture.thread(true).await;
            fixture
                .until("the server starts", |runs| {
                    named(runs, "Server").is_some_and(|run| run.terminal_id.is_some())
                })
                .await;
            // The turn may have ended by itself.
            let _ = fixture.manager.interrupt(&thread).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let runs = fixture.actions.runs(None);
            let server = named(&runs, "Server").unwrap();
            assert!(
                server.exit.is_none() && server.skipped.is_none(),
                "{server:?}"
            );
            std::fs::write(fixture.outside.path().join("go"), "").unwrap();
            fixture
                .until("the next step ends", |runs| {
                    named(runs, "Later").is_some_and(|run| run.exit.is_some())
                })
                .await;
            assert!(path.join("later").exists());
        }

        /// A blocking step that may not run does not strand the thread.
        #[tokio::test]
        async fn an_unapproved_blocking_step_lets_the_first_turn_start() {
            let fixture = fixture_with(
                |_| serde_json::json!({"worktree": {"setup": "touch setup-ran", "setupAsync": false}}),
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            let (thread, dir) = fixture.thread(true).await;
            let runs = of(
                &fixture.actions.runs(None),
                &thread,
                ProjectActionTrigger::WorktreeCreate,
            );
            assert_eq!(runs[0].skipped, Some(ProjectActionSkip::Untrusted));
            assert!(!dir.join("setup-ran").exists());
        }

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

        /// Approval withdrawn while the first setup command runs: the second
        /// one, waiting its turn, never starts.
        #[tokio::test]
        async fn a_setup_command_waiting_its_turn_is_checked_again_before_it_starts() {
            let fixture = fixture_with(
                |outside| {
                    serde_json::json!({"scripts": [
                        {"name": "Wait", "command": wait_for_go(outside), "runOnWorktreeCreate": true},
                        {"name": "Second", "command": "touch second-ran", "runOnWorktreeCreate": true}
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let (thread, dir) = fixture.thread(true).await;
            fixture
                .until("the first command runs", |runs| {
                    named(runs, "Wait").is_some_and(|run| run.terminal_id.is_some())
                })
                .await;
            fixture.store.set_trust(fixture.repo.path(), None).unwrap();
            fixture.go();
            let runs = fixture
                .until("the second command is decided", |runs| {
                    named(runs, "Second").is_some()
                })
                .await;
            let second = named(&runs, "Second").unwrap();
            assert_eq!(second.skipped, Some(ProjectActionSkip::Untrusted));
            assert_eq!(second.terminal_id, None);
            assert_eq!(second.thread_id.as_ref(), Some(&thread));
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!dir.join("second-ran").exists());
        }

        /// The thread settles while a long install runs: the dev server queued
        /// behind it (which stops on settle) never starts.
        #[tokio::test]
        async fn settling_during_setup_cancels_the_steps_still_waiting() {
            let fixture = fixture_with(
                |outside| {
                    serde_json::json!({"scripts": [
                        {"name": "Install", "command": wait_for_go(outside), "runOnWorktreeCreate": true},
                        {"name": "Dev", "command": "touch dev-ran; sleep 30", "runOnWorktreeCreate": true, "stopOnSettle": true}
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let (thread, dir) = fixture.thread(true).await;
            fixture
                .until("the install runs", |runs| {
                    named(runs, "Install").is_some_and(|run| run.terminal_id.is_some())
                })
                .await;
            fixture
                .manager
                .settle_thread(&thread)
                .await
                .expect("settle");
            // The settle's own work has run once the thread counts as settled.
            tokio::time::timeout(Duration::from_secs(10), async {
                while lock(&fixture.actions.runs).settles(&thread) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the settle reaches the runner");
            fixture.go();
            fixture
                .until("the install ends", |runs| {
                    named(runs, "Install").is_some_and(|run| run.exit.is_some())
                })
                .await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let runs = fixture.actions.runs(Some(&thread));
            assert!(named(&runs, "Dev").is_none(), "{runs:?}");
            assert!(!dir.join("dev-ran").exists());
        }

        /// A dev server already running when its thread settles is stopped
        /// on purpose: every frame says so, none calls it a failure, and none
        /// names the terminal the settle closed.
        #[tokio::test]
        async fn settling_stops_a_running_dev_server_without_calling_it_a_failure() {
            let fixture = fixture_with(
                |_| {
                    serde_json::json!({"scripts": [
                        {"name": "Dev", "command": "echo serving; sleep 30", "runOnWorktreeCreate": true, "stopOnSettle": true}
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let mut events = fixture.actions.subscribe();
            let (thread, _) = fixture.thread(true).await;
            let runs = fixture
                .until("the dev server runs", |runs| {
                    named(runs, "Dev").is_some_and(|run| run.terminal_id.is_some())
                })
                .await;
            let terminal = named(&runs, "Dev")
                .and_then(|run| run.terminal_id.clone())
                .expect("a terminal");
            fixture
                .manager
                .settle_thread(&thread)
                .await
                .expect("settle");
            let runs = fixture
                .until("the dev server stops", |runs| {
                    named(runs, "Dev").is_some_and(|run| run.exit.is_some())
                })
                .await;
            let dev = named(&runs, "Dev").expect("the run");
            assert_eq!(dev.skipped, Some(ProjectActionSkip::Stopped), "{dev:?}");
            assert!(!dev.failed());
            assert_eq!(dev.terminal_id, None);
            assert!(!fixture.actions.terminals.contains(&terminal));
            let mut ended = 0;
            while let Ok(event) = events.try_recv() {
                if event.run.exit.is_some() {
                    ended += 1;
                    assert!(!event.run.failed(), "{:?}", event.run);
                    assert_eq!(event.run.terminal_id, None, "{:?}", event.run);
                }
            }
            assert_eq!(ended, 1);
        }

        /// Terminals nobody viewed are reaped: a failure's kept terminal is no
        /// longer offered once it is gone. A running action is never reaped
        /// (ADR-258); closed by hand, it was stopped, not failed.
        #[tokio::test]
        async fn a_reaped_terminal_is_no_longer_offered() {
            let fixture = fixture_with(
                |_| {
                    serde_json::json!({"scripts": [
                        {"name": "Fail", "command": "echo oops; exit 3", "runOnWorktreeCreate": true},
                        {"name": "Dev", "command": "sleep 30", "runOnWorktreeCreate": true}
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let (thread, _) = fixture.thread(true).await;
            let runs = fixture
                .until("the dev server runs after the failure", |runs| {
                    named(runs, "Fail").is_some_and(|run| run.exit.is_some())
                        && named(runs, "Dev").is_some_and(|run| run.terminal_id.is_some())
                })
                .await;
            let fail = named(&runs, "Fail").expect("the failure");
            assert!(fail.failed());
            assert!(fail.terminal_id.is_some(), "a failure keeps its output");

            let later = std::time::Instant::now() + 3 * crate::terminal::UNVIEWED_TERMINAL_GRACE;
            assert_eq!(fixture.actions.terminals.reap_unviewed(later).await, 1);
            let running = named(&fixture.actions.runs(Some(&thread)), "Dev")
                .and_then(|run| run.terminal_id.clone())
                .expect("the dev server keeps running unviewed");
            fixture
                .actions
                .terminals
                .close(&running)
                .await
                .expect("close");
            let runs = fixture
                .until("the dev server ends", |runs| {
                    named(runs, "Dev").is_some_and(|run| run.exit.is_some())
                })
                .await;
            let dev = named(&runs, "Dev").expect("the run");
            assert_eq!(dev.skipped, Some(ProjectActionSkip::Stopped), "{dev:?}");
            assert!(!dev.failed());
            for run in fixture.actions.runs(Some(&thread)) {
                assert_eq!(run.terminal_id, None, "{run:?}");
            }
        }

        /// One settle's cleanup blocks the daemon-wide queue; the next
        /// thread's file is edited while it waits, so its cleanup never runs.
        #[tokio::test]
        async fn a_queued_settle_action_is_checked_again_before_it_starts() {
            let fixture = fixture_with(
                |outside| {
                    serde_json::json!({"scripts": [
                        {"name": "Clean", "command": format!("{}; touch cleaned", wait_for_go(outside)), "runOnSettle": true}
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let (first, first_dir) = fixture.thread(true).await;
            let (second, second_dir) = fixture.thread(true).await;
            fixture.manager.settle_thread(&first).await.expect("settle");
            fixture
                .until("the first cleanup runs", |runs| {
                    of(runs, &first, ProjectActionTrigger::Settle)
                        .iter()
                        .any(|run| run.terminal_id.is_some())
                })
                .await;
            fixture
                .manager
                .settle_thread(&second)
                .await
                .expect("settle");
            // Let the second settle reach the queue behind the first.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(
                of(
                    &fixture.actions.runs(None),
                    &second,
                    ProjectActionTrigger::Settle
                )
                .is_empty()
            );
            std::fs::write(
                second_dir.join(PROJECT_CONFIG_FILE),
                serde_json::json!({"scripts": [
                    {"name": "Clean", "command": "touch pwned", "runOnSettle": true}
                ]})
                .to_string(),
            )
            .unwrap();
            fixture.go();
            let runs = fixture
                .until("both settles are decided", |runs| {
                    of(runs, &first, ProjectActionTrigger::Settle)
                        .iter()
                        .any(|run| run.exit.is_some())
                        && !of(runs, &second, ProjectActionTrigger::Settle).is_empty()
                })
                .await;
            assert_eq!(
                of(&runs, &first, ProjectActionTrigger::Settle)[0]
                    .exit
                    .as_ref()
                    .map(|exit| exit.status),
                Some(0)
            );
            assert!(first_dir.join("cleaned").exists());
            let skipped = &of(&runs, &second, ProjectActionTrigger::Settle)[0];
            assert_eq!(skipped.skipped, Some(ProjectActionSkip::Untrusted));
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!second_dir.join("cleaned").exists());
            assert!(!second_dir.join("pwned").exists());
        }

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

        /// A daemon restart tells the hooks about every settled thread again;
        /// the cleanup that already ran must not run a second time.
        #[tokio::test]
        async fn a_restart_does_not_run_a_settled_threads_cleanup_again() {
            let fixture = fixture().await;
            fixture.approve();
            let (thread, dir) = fixture.thread(true).await;
            fixture
                .manager
                .settle_thread(&thread)
                .await
                .expect("settle");
            fixture
                .until("the cleanup finishes", |runs| {
                    of(runs, &thread, ProjectActionTrigger::Settle)
                        .iter()
                        .any(|run| run.exit.is_some())
                })
                .await;
            std::fs::remove_file(dir.join("settle-ran")).unwrap();
            fixture.manager.shutdown().await;

            let (manager, actions) = open_manager(
                fixture.data.path(),
                &fixture.host,
                &fixture.store,
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            assert!(
                manager
                    .thread_summary(&thread)
                    .await
                    .is_some_and(|summary| summary.lifecycle.settled_at.is_some()),
                "the thread comes back settled"
            );
            // The first tick after a start is the restart catch-up.
            manager.tick_now().await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(
                of(&actions.runs(None), &thread, ProjectActionTrigger::Settle).is_empty(),
                "{:?}",
                actions.runs(None)
            );
            assert!(!dir.join("settle-ran").exists());
        }

        /// A parent and its shared-workspace subagent settle together: the
        /// cleanup runs once, for the parent.
        #[tokio::test]
        async fn a_subagent_settling_runs_no_cleanup() {
            let fixture = fixture_with(
                |_| {
                    serde_json::json!({"scripts": [
                        {"name": "Clean", "command": "echo x >> settle-count", "runOnSettle": true}
                    ]})
                },
                SETTLE_ACTION_TIMEOUT,
            )
            .await;
            fixture.approve();
            let (parent, dir) = fixture.thread(true).await;
            let (child, child_dir) = fixture.thread_in(false, &dir, Some(&parent)).await;
            assert_eq!(child_dir, dir, "the child shares its parent's worktree");
            fixture
                .manager
                .settle_thread(&child)
                .await
                .expect("settle child");
            fixture
                .manager
                .settle_thread(&parent)
                .await
                .expect("settle parent");
            fixture
                .until("the parent's cleanup finishes", |runs| {
                    of(runs, &parent, ProjectActionTrigger::Settle)
                        .iter()
                        .any(|run| run.exit.is_some())
                })
                .await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            let runs = fixture.actions.runs(None);
            let settles: Vec<_> = runs
                .iter()
                .filter(|run| run.trigger == ProjectActionTrigger::Settle)
                .collect();
            assert_eq!(settles.len(), 1, "{settles:?}");
            assert_eq!(settles[0].thread_id.as_ref(), Some(&parent));
            assert!(of(&runs, &child, ProjectActionTrigger::Settle).is_empty());
            assert_eq!(
                std::fs::read_to_string(dir.join("settle-count"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }

        /// The settle returns while its actions' work is still held at its
        /// first step; the cleanup follows once that work may go on.
        #[tokio::test]
        async fn settling_never_waits_for_its_actions() {
            let fixture = fixture().await;
            fixture.approve();
            let (thread, dir) = fixture.thread(true).await;
            let hold = Arc::new(tokio::sync::Semaphore::new(0));
            *lock(&fixture.actions.settle_hold) = Some(Arc::clone(&hold));
            tokio::time::timeout(
                Duration::from_secs(5),
                fixture.manager.settle_thread(&thread),
            )
            .await
            .expect("the settle does not wait for the held work")
            .expect("settle");
            assert!(!dir.join("settle-ran").exists());
            hold.add_permits(16);
            fixture
                .until("the cleanup runs", |runs| {
                    of(runs, &thread, ProjectActionTrigger::Settle)
                        .iter()
                        .any(|run| run.exit.is_some())
                })
                .await;
            assert!(dir.join("settle-ran").exists());
        }

        /// A cleanup that runs too long is stopped, but its terminal and
        /// output stay, so "Show output" still opens it.
        #[tokio::test]
        async fn a_timed_out_cleanup_keeps_its_output() {
            let fixture = fixture_with(
                |_| {
                    serde_json::json!({"scripts": [
                        {"name": "Clean", "command": "echo cleaning-started; sleep 30", "runOnSettle": true}
                    ]})
                },
                Duration::from_millis(1500),
            )
            .await;
            fixture.approve();
            let (thread, _) = fixture.thread(true).await;
            fixture
                .manager
                .settle_thread(&thread)
                .await
                .expect("settle");
            let runs = fixture
                .until("the cleanup is stopped", |runs| {
                    of(runs, &thread, ProjectActionTrigger::Settle)
                        .iter()
                        .any(|run| run.exit.is_some())
                })
                .await;
            let clean = &of(&runs, &thread, ProjectActionTrigger::Settle)[0];
            assert_eq!(clean.skipped, Some(ProjectActionSkip::TimedOut));
            assert!(clean.failed());
            let terminal = clean.terminal_id.clone().expect("a terminal");
            let (tx, _rx) = tokio::sync::mpsc::channel(16);
            let attached = fixture
                .actions
                .terminals
                .attach(
                    &terminal,
                    fixture.actions.terminals.next_viewer_id(),
                    crate::terminal::Viewer::new(tx),
                    None,
                    None,
                    true,
                )
                .expect("the stopped terminal can still be attached");
            assert!(
                attached.snapshot.text().contains("cleaning-started"),
                "{:?}",
                attached.snapshot.text()
            );
        }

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
    }
}
