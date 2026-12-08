//! Installing and signing in harness CLIs from the app (ADR-116).
//!
//! The Welcome page asks this service what each harness needs, then has it
//! run the vendor's installer or the CLI's own sign-in. One step runs per
//! harness at a time; different harnesses run side by side, which is what
//! **Set up all** does. Every step streams its output and ends in exactly one
//! `finished` event, whether it worked, failed or was cancelled. A cancel
//! stops the command and everything it started.
//!
//! The commands run behind an injectable [`SetupRunner`] so tests never touch
//! the network or a real CLI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use rein_harness::Detection;
use rein_harness::setup::{InstallCommand, Platform, SignInUpdate};
use rein_harness::versions::UpdateLine;
use rein_protocol::{
    HarnessKind, HarnessSetupEvent, HarnessSetupInfo, HarnessSetupOutcome, HarnessSetupStep,
    HarnessSignInMethod, HarnessSignInPrompt, ProtoError, ProtoErrorCode,
};
use tokio::sync::{broadcast, mpsc};

use crate::harnesses::{HarnessCatalog, all_harness_kinds};

/// Runs the setup commands. Production uses [`ProcessSetupRunner`].
#[async_trait]
pub trait SetupRunner: Send + Sync {
    /// The installer for `kind` on this platform.
    fn install_command(&self, kind: HarnessKind) -> Option<InstallCommand>;

    /// Runs an installer; returns its exit code. Dropping the future stops it.
    async fn install(
        &self,
        command: &InstallCommand,
        on_line: &(dyn Fn(UpdateLine) + Send + Sync),
    ) -> Result<i32, String>;

    /// Whether the CLI says it is signed in.
    async fn signed_in(&self, kind: HarnessKind, program: &Path) -> Option<bool>;

    /// Runs the CLI's own sign-in to the end.
    async fn sign_in(
        &self,
        kind: HarnessKind,
        program: &Path,
        same_machine: bool,
        updates: mpsc::UnboundedSender<SignInUpdate>,
        codes: mpsc::UnboundedReceiver<String>,
    ) -> Result<(), String>;
}

/// The real commands, from [`rein_harness::setup`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessSetupRunner;

#[async_trait]
impl SetupRunner for ProcessSetupRunner {
    fn install_command(&self, kind: HarnessKind) -> Option<InstallCommand> {
        rein_harness::setup::install_command(kind, Platform::current())
    }

    async fn install(
        &self,
        command: &InstallCommand,
        on_line: &(dyn Fn(UpdateLine) + Send + Sync),
    ) -> Result<i32, String> {
        match tokio::time::timeout(
            rein_harness::setup::INSTALL_TIMEOUT,
            rein_harness::setup::run_install(command, on_line),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err("The installer took too long and was stopped.".into()),
        }
    }

    async fn signed_in(&self, kind: HarnessKind, program: &Path) -> Option<bool> {
        rein_harness::setup::signed_in(kind, program).await
    }

    async fn sign_in(
        &self,
        kind: HarnessKind,
        program: &Path,
        same_machine: bool,
        updates: mpsc::UnboundedSender<SignInUpdate>,
        codes: mpsc::UnboundedReceiver<String>,
    ) -> Result<(), String> {
        rein_harness::setup::sign_in(kind, program, same_machine, updates, codes).await
    }
}

/// Told when a harness was installed, so the host list and version cache
/// see it without a restart.
#[async_trait]
pub trait SetupChanged: Send + Sync {
    /// `kind` was just installed or signed in.
    async fn changed(&self, kind: HarnessKind);
}

/// Re-reads the version cache (which updates the host list) and the new
/// harness's models.
pub struct DaemonSetupChanged {
    /// The version cache, which also feeds the host list.
    pub versions: Arc<crate::harness_versions::HarnessVersionService>,
    /// The model lists.
    pub models: Arc<crate::harness_models::HarnessModelService>,
    /// The host list.
    pub hosts: Arc<crate::hosts::HostInventory>,
}

#[async_trait]
impl SetupChanged for DaemonSetupChanged {
    async fn changed(&self, kind: HarnessKind) {
        self.versions.reread_into(&self.hosts).await;
        self.models.refresh(Some(kind), false);
    }
}

/// Nothing to tell.
pub struct NoSetupChanged;

#[async_trait]
impl SetupChanged for NoSetupChanged {
    async fn changed(&self, _kind: HarnessKind) {}
}

struct Running {
    id: u64,
    step: HarnessSetupStep,
    task: Option<tokio::task::AbortHandle>,
    codes: Option<mpsc::UnboundedSender<String>>,
    prompt: Option<HarnessSignInPrompt>,
}

/// One harness's install, sign-in, and their progress.
pub struct HarnessSetupService {
    catalog: Arc<dyn HarnessCatalog>,
    runner: Arc<dyn SetupRunner>,
    changed: Arc<dyn SetupChanged>,
    events: broadcast::Sender<HarnessSetupEvent>,
    running: std::sync::Mutex<HashMap<HarnessKind, Running>>,
    next_id: AtomicU64,
}

/// What detection found.
struct Found {
    installed: bool,
    version: Option<String>,
    path: Option<PathBuf>,
}

impl HarnessSetupService {
    /// A service over `catalog`, running commands through `runner`.
    pub fn new(
        catalog: Arc<dyn HarnessCatalog>,
        runner: Arc<dyn SetupRunner>,
        changed: Arc<dyn SetupChanged>,
    ) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            catalog,
            runner,
            changed,
            events,
            running: std::sync::Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Subscribes to setup progress.
    pub fn subscribe(&self) -> broadcast::Receiver<HarnessSetupEvent> {
        self.events.subscribe()
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<HarnessKind, Running>> {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Every harness this daemon can run, in stable order.
    pub async fn list(&self) -> Vec<HarnessSetupInfo> {
        let kinds: Vec<HarnessKind> = all_harness_kinds()
            .into_iter()
            .filter(|kind| self.catalog.get(*kind).is_some())
            .collect();
        futures::future::join_all(kinds.into_iter().map(|kind| self.info(kind))).await
    }

    async fn detect(&self, kind: HarnessKind) -> Found {
        let catalog = Arc::clone(&self.catalog);
        let detection = tokio::task::spawn_blocking(move || catalog.detect_install(kind))
            .await
            .unwrap_or(Detection::Missing);
        match detection {
            Detection::Installed(install) => Found {
                installed: true,
                version: Some(install.version),
                path: Some(install.path),
            },
            Detection::TimedOut => Found {
                installed: true,
                version: None,
                path: None,
            },
            Detection::Missing => Found {
                installed: false,
                version: None,
                path: None,
            },
        }
    }

    /// One harness as it is now.
    pub async fn info(&self, kind: HarnessKind) -> HarnessSetupInfo {
        let found = self.detect(kind).await;
        let (running, prompt) = {
            let running = self.running();
            running
                .get(&kind)
                .map_or((None, None), |run| (Some(run.step), run.prompt.clone()))
        };
        let signed_in = match (&found.path, running) {
            (Some(path), None) => self.runner.signed_in(kind, path).await,
            _ => None,
        };
        HarnessSetupInfo {
            harness: kind,
            installed: found.installed,
            version: found.version,
            signed_in,
            install_command: self
                .runner
                .install_command(kind)
                .map(|command| command.display),
            sign_in: rein_harness::setup::sign_in_method(kind),
            running,
            prompt,
        }
    }

    fn send(&self, event: HarnessSetupEvent) {
        let _ = self.events.send(event);
    }

    /// Claims `kind`'s one slot for `step`, or says what is running.
    fn reserve(&self, kind: HarnessKind, step: HarnessSetupStep) -> Result<u64, ProtoError> {
        let mut running = self.running();
        if let Some(run) = running.get(&kind) {
            let what = match run.step {
                HarnessSetupStep::Install => "installing",
                HarnessSetupStep::SignIn => "signing in",
            };
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                format!("{} is already {what}.", display_name(kind)),
                "Wait for it to finish, or cancel it.",
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        running.insert(
            kind,
            Running {
                id,
                step,
                task: None,
                codes: None,
                prompt: None,
            },
        );
        Ok(id)
    }

    fn release(&self, kind: HarnessKind, id: u64) {
        let mut running = self.running();
        if running.get(&kind).is_some_and(|run| run.id == id) {
            running.remove(&kind);
        }
    }

    /// Announces run `id` and starts its task, unless a cancel already
    /// ended the run while it was being checked; then nothing starts.
    ///
    /// The check, the event, the spawn and recording the task's abort handle
    /// happen under one lock, so a cancel lands either before (and nothing
    /// runs) or after (and aborts the task): there is no moment when the step
    /// is visible and cancellable but its command would still start.
    fn launch(
        &self,
        kind: HarnessKind,
        id: u64,
        started: HarnessSetupEvent,
        codes: Option<mpsc::UnboundedSender<String>>,
        task: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> bool {
        let mut running = self.running();
        let Some(run) = running.get_mut(&kind).filter(|run| run.id == id) else {
            return false;
        };
        self.send(started);
        run.codes = codes;
        run.task = Some(tokio::spawn(task).abort_handle());
        true
    }

    /// Ends run `id` with one `finished` event, unless a cancel already did.
    fn finish(
        &self,
        kind: HarnessKind,
        id: u64,
        step: HarnessSetupStep,
        outcome: HarnessSetupOutcome,
        message: String,
        info: Option<HarnessSetupInfo>,
    ) {
        // The check, the removal and the event happen under one lock, so a
        // cancel racing the end produces exactly one `finished`.
        let mut running = self.running();
        if !running.get(&kind).is_some_and(|run| run.id == id) {
            return;
        }
        running.remove(&kind);
        self.send(HarnessSetupEvent::Finished {
            harness: kind,
            step,
            outcome,
            message,
            info,
        });
    }

    /// Installs `kind` with its vendor's installer.
    pub async fn start_install(self: &Arc<Self>, kind: HarnessKind) -> Result<(), ProtoError> {
        if self.catalog.get(kind).is_none() {
            return Err(unknown(kind));
        }
        let command = self.runner.install_command(kind).ok_or_else(|| {
            ProtoError::new(
                ProtoErrorCode::Unsupported,
                format!(
                    "rein doesn't know how to install {} here.",
                    display_name(kind)
                ),
                "Install it with the vendor's instructions, then check again.",
            )
        })?;
        let id = self.reserve(kind, HarnessSetupStep::Install)?;
        if self.detect(kind).await.installed {
            self.release(kind, id);
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                format!("{} is already installed.", display_name(kind)),
                "Sign in to it, or update it in Settings → Harnesses.",
            ));
        }
        let started = HarnessSetupEvent::Started {
            harness: kind,
            step: HarnessSetupStep::Install,
            command: command.display.clone(),
        };
        let service = Arc::clone(self);
        let task = async move {
            let sender = service.events.clone();
            let result = service
                .runner
                .install(&command, &move |line: UpdateLine| {
                    let _ = sender.send(HarnessSetupEvent::Output {
                        harness: kind,
                        step: HarnessSetupStep::Install,
                        stream: line.stream,
                        line: line.text,
                    });
                })
                .await;
            service.changed.changed(kind).await;
            // The harness as it is once this step ends (`running: None`, and
            // its sign-in asked), not as "installing": the step is released
            // by `finish` below, which sends this.
            let info = {
                let found = service.detect(kind).await;
                let signed_in = match &found.path {
                    Some(path) => service.runner.signed_in(kind, path).await,
                    None => None,
                };
                HarnessSetupInfo {
                    harness: kind,
                    installed: found.installed,
                    version: found.version,
                    signed_in,
                    install_command: Some(command.display.clone()),
                    sign_in: rein_harness::setup::sign_in_method(kind),
                    running: None,
                    prompt: None,
                }
            };
            let name = display_name(kind);
            let (outcome, message) = match result {
                Ok(0) if info.installed => (
                    HarnessSetupOutcome::Done,
                    match &info.version {
                        Some(version) => format!("Installed {name} {version}."),
                        None => format!("Installed {name}."),
                    },
                ),
                Ok(0) => (
                    HarnessSetupOutcome::Failed,
                    format!(
                        "The installer finished, but rein can't find {name}. Check its output, or restart rein."
                    ),
                ),
                Ok(code) => (
                    HarnessSetupOutcome::Failed,
                    format!("The {name} installer stopped with exit code {code}."),
                ),
                Err(error) => (HarnessSetupOutcome::Failed, error),
            };
            service.finish(
                kind,
                id,
                HarnessSetupStep::Install,
                outcome,
                message,
                Some(info),
            );
        };
        // A cancel while detection ran already ended the step.
        self.launch(kind, id, started, None, task);
        Ok(())
    }

    /// Starts `kind`'s own sign-in.
    pub async fn start_sign_in(
        self: &Arc<Self>,
        kind: HarnessKind,
        same_machine: bool,
    ) -> Result<(), ProtoError> {
        if self.catalog.get(kind).is_none() {
            return Err(unknown(kind));
        }
        if let HarnessSignInMethod::Terminal { command } = rein_harness::setup::sign_in_method(kind)
        {
            return Err(ProtoError::new(
                ProtoErrorCode::Unsupported,
                format!("{} signs in from a terminal.", display_name(kind)),
                format!("Run `{command}` in a terminal on this computer."),
            ));
        }
        let id = self.reserve(kind, HarnessSetupStep::SignIn)?;
        let Some(program) = self.detect(kind).await.path else {
            self.release(kind, id);
            return Err(ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("{} is not installed on this computer.", display_name(kind)),
                "Install it first.",
            ));
        };
        let (codes, received) = mpsc::unbounded_channel();
        let started = HarnessSetupEvent::Started {
            harness: kind,
            step: HarnessSetupStep::SignIn,
            command: sign_in_display(kind).to_owned(),
        };
        let service = Arc::clone(self);
        let task = async move {
            let (updates, mut progress) = mpsc::unbounded_channel();
            let forward = async {
                while let Some(update) = progress.recv().await {
                    match update {
                        SignInUpdate::Output(line) => service.send(HarnessSetupEvent::Output {
                            harness: kind,
                            step: HarnessSetupStep::SignIn,
                            stream: line.stream,
                            line: line.text,
                        }),
                        SignInUpdate::Prompt(prompt) => {
                            {
                                let mut running = service.running();
                                if let Some(run) = running.get_mut(&kind).filter(|run| run.id == id)
                                {
                                    run.prompt = Some(prompt.clone());
                                }
                            }
                            service.send(HarnessSetupEvent::Prompt {
                                harness: kind,
                                prompt,
                            });
                        }
                    }
                }
            };
            let (result, ()) = tokio::join!(
                service
                    .runner
                    .sign_in(kind, &program, same_machine, updates, received),
                forward
            );
            service.changed.changed(kind).await;
            let found = service.detect(kind).await;
            let signed_in = match &found.path {
                Some(path) => service.runner.signed_in(kind, path).await,
                None => None,
            };
            let info = HarnessSetupInfo {
                harness: kind,
                installed: found.installed,
                version: found.version,
                signed_in: signed_in.or(result.as_ref().ok().map(|()| true)),
                install_command: service
                    .runner
                    .install_command(kind)
                    .map(|command| command.display),
                sign_in: rein_harness::setup::sign_in_method(kind),
                running: None,
                prompt: None,
            };
            let (outcome, message) = match result {
                Ok(()) => (
                    HarnessSetupOutcome::Done,
                    format!("Signed in to {}.", display_name(kind)),
                ),
                Err(error) => (HarnessSetupOutcome::Failed, error),
            };
            service.finish(
                kind,
                id,
                HarnessSetupStep::SignIn,
                outcome,
                message,
                Some(info),
            );
        };
        // A cancel while detection ran already ended the step.
        self.launch(kind, id, started, Some(codes), task);
        Ok(())
    }

    /// Passes the code the vendor's page showed to a running sign-in.
    pub fn submit_code(&self, kind: HarnessKind, code: String) -> Result<(), ProtoError> {
        let running = self.running();
        let waiting = running
            .get(&kind)
            .filter(|run| run.step == HarnessSetupStep::SignIn)
            .filter(|run| {
                run.prompt
                    .as_ref()
                    .is_some_and(|prompt| prompt.accepts_code)
            })
            .and_then(|run| run.codes.as_ref());
        match waiting {
            Some(codes) if codes.send(code).is_ok() => Ok(()),
            _ => Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                format!("{} isn't waiting for a code.", display_name(kind)),
                "Start sign-in again.",
            )),
        }
    }

    /// Stops `kind`'s running step.
    pub fn cancel(&self, kind: HarnessKind) -> Result<(), ProtoError> {
        let mut running = self.running();
        let Some(run) = running.remove(&kind) else {
            return Err(ProtoError::plain(
                ProtoErrorCode::NotFound,
                format!("Nothing is running for {}.", display_name(kind)),
            ));
        };
        if let Some(task) = run.task {
            task.abort();
        }
        let message = match run.step {
            HarnessSetupStep::Install => format!("Stopped installing {}.", display_name(kind)),
            HarnessSetupStep::SignIn => format!("Stopped signing in to {}.", display_name(kind)),
        };
        self.send(HarnessSetupEvent::Finished {
            harness: kind,
            step: run.step,
            outcome: HarnessSetupOutcome::Cancelled,
            message,
            info: None,
        });
        Ok(())
    }
}

/// What the person would type for the CLI's sign-in.
fn sign_in_display(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::ClaudeCode => "claude auth login",
        HarnessKind::Codex => "codex login",
        HarnessKind::Antigravity => "agy",
        HarnessKind::Opencode => "opencode auth login",
        HarnessKind::Acp => "",
    }
}

fn display_name(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::ClaudeCode => "Claude Code",
        HarnessKind::Codex => "Codex",
        HarnessKind::Opencode => "OpenCode",
        HarnessKind::Antigravity => "Antigravity",
        HarnessKind::Acp => "ACP agents",
    }
}

fn unknown(kind: HarnessKind) -> ProtoError {
    ProtoError::plain(
        ProtoErrorCode::NotFound,
        format!("This rein can't run {}.", display_name(kind)),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use async_trait::async_trait;
    use rein_harness::{Harness, HarnessError, HarnessInstall, HarnessSession, SessionSpec};
    use rein_protocol::HarnessOutputStream;

    use super::*;
    use crate::harnesses::StaticHarnessCatalog;

    /// A harness whose CLI appears once `installed` is set.
    struct Switchable {
        kind: HarnessKind,
        installed: Arc<AtomicBool>,
        gate: Option<Arc<Gate>>,
    }

    /// Holds the first detection until the test lets it go.
    struct Gate {
        entered: StdMutex<Option<std::sync::mpsc::Sender<()>>>,
        release: StdMutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl Gate {
        fn pass(&self) {
            let entered = self.entered.lock().expect("gate").take();
            let release = self.release.lock().expect("gate").take();
            if let (Some(entered), Some(release)) = (entered, release) {
                let _ = entered.send(());
                let _ = release.recv();
            }
        }
    }

    #[async_trait]
    impl Harness for Switchable {
        fn kind(&self) -> HarnessKind {
            self.kind
        }

        fn detect(&self) -> Option<HarnessInstall> {
            if let Some(gate) = &self.gate {
                gate.pass();
            }
            self.installed
                .load(Ordering::SeqCst)
                .then(|| HarnessInstall {
                    path: PathBuf::from("/home/me/.local/bin/cli"),
                    version: "1.0.0".into(),
                })
        }

        async fn start_session(
            &self,
            _spec: SessionSpec,
        ) -> Result<Box<dyn HarnessSession>, HarnessError> {
            Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "sessions".into(),
            })
        }
    }

    /// A runner whose install "installs" the CLI, and whose sign-in shows a
    /// prompt and waits for a code (or never ends, with `hang`).
    struct FakeRunner {
        installed: Arc<AtomicBool>,
        exit: i32,
        hang: bool,
        signed_in: Arc<AtomicBool>,
        commands: StdMutex<Vec<String>>,
    }

    #[async_trait]
    impl SetupRunner for FakeRunner {
        fn install_command(&self, kind: HarnessKind) -> Option<InstallCommand> {
            rein_harness::setup::install_command(kind, Platform::Posix)
        }

        async fn install(
            &self,
            command: &InstallCommand,
            on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            self.commands
                .lock()
                .expect("commands")
                .push(command.display.clone());
            on_line(UpdateLine {
                stream: HarnessOutputStream::Stdout,
                text: "Downloading…".into(),
            });
            if self.hang {
                std::future::pending::<()>().await;
            }
            if self.exit == 0 {
                self.installed.store(true, Ordering::SeqCst);
            }
            Ok(self.exit)
        }

        async fn signed_in(&self, _kind: HarnessKind, _program: &Path) -> Option<bool> {
            Some(self.signed_in.load(Ordering::SeqCst))
        }

        async fn sign_in(
            &self,
            _kind: HarnessKind,
            _program: &Path,
            _same_machine: bool,
            updates: mpsc::UnboundedSender<SignInUpdate>,
            mut codes: mpsc::UnboundedReceiver<String>,
        ) -> Result<(), String> {
            let _ = updates.send(SignInUpdate::Prompt(HarnessSignInPrompt {
                url: "https://claude.ai/oauth".into(),
                user_code: None,
                accepts_code: true,
            }));
            if self.hang {
                std::future::pending::<()>().await;
            }
            match codes.recv().await.as_deref() {
                Some("good") => {
                    self.signed_in.store(true, Ordering::SeqCst);
                    Ok(())
                }
                _ => Err("That code didn't work.".into()),
            }
        }
    }

    fn setup(
        installed: bool,
        exit: i32,
        hang: bool,
    ) -> (
        Arc<HarnessSetupService>,
        Arc<FakeRunner>,
        broadcast::Receiver<HarnessSetupEvent>,
    ) {
        setup_gated(installed, exit, hang, None)
    }

    fn setup_gated(
        installed: bool,
        exit: i32,
        hang: bool,
        gate: Option<Arc<Gate>>,
    ) -> (
        Arc<HarnessSetupService>,
        Arc<FakeRunner>,
        broadcast::Receiver<HarnessSetupEvent>,
    ) {
        let flag = Arc::new(AtomicBool::new(installed));
        let catalog = StaticHarnessCatalog::new()
            .and(Arc::new(Switchable {
                kind: HarnessKind::ClaudeCode,
                installed: Arc::clone(&flag),
                gate: gate.clone(),
            }))
            .and(Arc::new(Switchable {
                kind: HarnessKind::Opencode,
                installed: Arc::new(AtomicBool::new(true)),
                gate: None,
            }));
        let runner = Arc::new(FakeRunner {
            installed: flag,
            exit,
            hang,
            signed_in: Arc::new(AtomicBool::new(false)),
            commands: StdMutex::new(Vec::new()),
        });
        let service = Arc::new(HarnessSetupService::new(
            Arc::new(catalog),
            runner.clone(),
            Arc::new(NoSetupChanged),
        ));
        let events = service.subscribe();
        (service, runner, events)
    }

    async fn next(events: &mut broadcast::Receiver<HarnessSetupEvent>) -> HarnessSetupEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event in time")
            .expect("an event")
    }

    async fn finished(events: &mut broadcast::Receiver<HarnessSetupEvent>) -> HarnessSetupEvent {
        loop {
            let event = next(events).await;
            if matches!(event, HarnessSetupEvent::Finished { .. }) {
                return event;
            }
        }
    }

    #[tokio::test]
    async fn the_list_names_only_runnable_harnesses_with_their_installer_and_sign_in() {
        let (service, _, _) = setup(false, 0, false);
        let rows = service.list().await;
        let kinds: Vec<_> = rows.iter().map(|row| row.harness).collect();
        assert_eq!(kinds, vec![HarnessKind::ClaudeCode, HarnessKind::Opencode]);
        let claude = &rows[0];
        assert!(!claude.installed);
        assert_eq!(claude.signed_in, None, "a missing CLI is not asked");
        assert_eq!(
            claude.install_command.as_deref(),
            Some("curl -fsSL https://claude.ai/install.sh | bash")
        );
        assert_eq!(claude.sign_in, HarnessSignInMethod::InApp);
        let opencode = &rows[1];
        assert!(opencode.installed);
        assert!(matches!(
            opencode.sign_in,
            HarnessSignInMethod::Terminal { .. }
        ));
    }

    #[tokio::test]
    async fn an_install_streams_and_ends_with_the_harness_as_it_now_is() {
        let (service, runner, mut events) = setup(false, 0, false);
        service
            .start_install(HarnessKind::ClaudeCode)
            .await
            .expect("started");
        let HarnessSetupEvent::Started { command, .. } = next(&mut events).await else {
            panic!("started first");
        };
        assert_eq!(command, "curl -fsSL https://claude.ai/install.sh | bash");
        assert!(matches!(
            next(&mut events).await,
            HarnessSetupEvent::Output { line, .. } if line == "Downloading…"
        ));
        let HarnessSetupEvent::Finished {
            outcome,
            message,
            info,
            ..
        } = finished(&mut events).await
        else {
            unreachable!()
        };
        assert_eq!(outcome, HarnessSetupOutcome::Done);
        assert_eq!(message, "Installed Claude Code 1.0.0.");
        let info = info.expect("info");
        assert!(info.installed);
        assert_eq!(info.signed_in, Some(false));
        assert_eq!(info.running, None);
        assert_eq!(runner.commands.lock().expect("commands").len(), 1);
        assert_eq!(service.info(HarnessKind::ClaudeCode).await.running, None);
    }

    #[tokio::test]
    async fn a_failed_installer_says_its_exit_code() {
        let (service, _, mut events) = setup(false, 7, false);
        service
            .start_install(HarnessKind::ClaudeCode)
            .await
            .expect("started");
        let HarnessSetupEvent::Finished {
            outcome, message, ..
        } = finished(&mut events).await
        else {
            unreachable!()
        };
        assert_eq!(outcome, HarnessSetupOutcome::Failed);
        assert!(message.contains("exit code 7"), "{message}");
    }

    #[tokio::test]
    async fn an_installed_harness_is_not_installed_again() {
        let (service, runner, _) = setup(true, 0, false);
        let error = service
            .start_install(HarnessKind::ClaudeCode)
            .await
            .expect_err("refused");
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(runner.commands.lock().expect("commands").is_empty());
        // The refused start left no step behind.
        assert_eq!(service.info(HarnessKind::ClaudeCode).await.running, None);
    }

    #[tokio::test]
    async fn one_step_per_harness_and_a_cancel_ends_it_once() {
        let (service, _, mut events) = setup(false, 0, true);
        service
            .start_install(HarnessKind::ClaudeCode)
            .await
            .expect("started");
        let busy = service
            .start_install(HarnessKind::ClaudeCode)
            .await
            .expect_err("one at a time");
        assert_eq!(busy.code, ProtoErrorCode::Conflict);
        assert_eq!(
            service.info(HarnessKind::ClaudeCode).await.running,
            Some(HarnessSetupStep::Install)
        );
        service.cancel(HarnessKind::ClaudeCode).expect("cancelled");
        let HarnessSetupEvent::Finished { outcome, .. } = finished(&mut events).await else {
            unreachable!()
        };
        assert_eq!(outcome, HarnessSetupOutcome::Cancelled);
        // No second `finished` arrives from the aborted task.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(events.try_recv().is_err());
        assert!(service.cancel(HarnessKind::ClaudeCode).is_err());
        assert_eq!(service.info(HarnessKind::ClaudeCode).await.running, None);
    }

    /// Starts `step` with Claude Code's detection held, cancels while it is
    /// held, then lets it finish.
    async fn cancel_during_detection(step: HarnessSetupStep) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Arc::new(Gate {
            entered: StdMutex::new(Some(entered_tx)),
            release: StdMutex::new(Some(release_rx)),
        });
        // Installed for a sign-in, missing for an install.
        let installed = step == HarnessSetupStep::SignIn;
        let (service, runner, mut events) = setup_gated(installed, 0, false, Some(gate));
        let start = tokio::spawn({
            let service = Arc::clone(&service);
            async move {
                match step {
                    HarnessSetupStep::Install => {
                        service.start_install(HarnessKind::ClaudeCode).await
                    }
                    HarnessSetupStep::SignIn => {
                        service.start_sign_in(HarnessKind::ClaudeCode, false).await
                    }
                }
            }
        });
        tokio::task::spawn_blocking(move || entered_rx.recv())
            .await
            .expect("joined")
            .expect("detection started");
        // The step is visible, so the page offers Cancel.
        service.cancel(HarnessKind::ClaudeCode).expect("cancelled");
        release_tx.send(()).expect("release");
        start.await.expect("joined").expect("no error");
        let HarnessSetupEvent::Finished { outcome, .. } = next(&mut events).await else {
            panic!("only the cancel's finished event");
        };
        assert_eq!(outcome, HarnessSetupOutcome::Cancelled);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            events.try_recv().is_err(),
            "nothing started after the cancel"
        );
        assert!(runner.commands.lock().expect("commands").is_empty());
        assert!(
            service
                .submit_code(HarnessKind::ClaudeCode, "good".into())
                .is_err()
        );
        assert!(!runner.signed_in.load(Ordering::SeqCst));
        assert_eq!(service.info(HarnessKind::ClaudeCode).await.running, None);
    }

    #[tokio::test]
    async fn a_cancel_while_the_install_is_being_checked_stops_it_starting() {
        cancel_during_detection(HarnessSetupStep::Install).await;
    }

    #[tokio::test]
    async fn a_cancel_while_the_sign_in_is_being_checked_stops_it_starting() {
        cancel_during_detection(HarnessSetupStep::SignIn).await;
    }

    #[tokio::test]
    async fn a_sign_in_shows_its_prompt_and_takes_the_pasted_code() {
        let (service, _, mut events) = setup(true, 0, false);
        assert!(
            service
                .submit_code(HarnessKind::ClaudeCode, "early".into())
                .is_err(),
            "no sign-in is running"
        );
        service
            .start_sign_in(HarnessKind::ClaudeCode, false)
            .await
            .expect("started");
        let prompt = loop {
            if let HarnessSetupEvent::Prompt { prompt, .. } = next(&mut events).await {
                break prompt;
            }
        };
        assert!(prompt.accepts_code);
        // A page opened now still sees the prompt.
        let info = service.info(HarnessKind::ClaudeCode).await;
        assert_eq!(info.running, Some(HarnessSetupStep::SignIn));
        assert_eq!(info.prompt, Some(prompt));
        service
            .submit_code(HarnessKind::ClaudeCode, "good".into())
            .expect("sent");
        let HarnessSetupEvent::Finished {
            outcome,
            message,
            info,
            ..
        } = finished(&mut events).await
        else {
            unreachable!()
        };
        assert_eq!(outcome, HarnessSetupOutcome::Done);
        assert_eq!(message, "Signed in to Claude Code.");
        assert_eq!(info.and_then(|info| info.signed_in), Some(true));
    }

    #[tokio::test]
    async fn a_terminal_only_harness_is_not_signed_in_from_the_app() {
        let (service, _, _) = setup(true, 0, false);
        let error = service
            .start_sign_in(HarnessKind::Opencode, true)
            .await
            .expect_err("terminal only");
        assert_eq!(error.code, ProtoErrorCode::Unsupported);
        let hint = error.hint.unwrap_or_default();
        assert!(hint.contains("opencode auth login"), "{hint}");
    }

    #[tokio::test]
    async fn a_missing_harness_cannot_sign_in() {
        let (service, _, _) = setup(false, 0, false);
        let error = service
            .start_sign_in(HarnessKind::ClaudeCode, true)
            .await
            .expect_err("not installed");
        assert_eq!(error.code, ProtoErrorCode::NotFound);
        assert_eq!(service.info(HarnessKind::ClaudeCode).await.running, None);
    }
}
