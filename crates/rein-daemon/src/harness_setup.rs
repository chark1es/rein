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
//!
//! **Who sees what.** A sign-in's prompt (Codex's device code, Claude's
//! code-page link) is enough to finish that sign-in with someone else's
//! account, and an installer's output can carry links and codes too. So every
//! event carries a [`SetupAudience`] that each connection checks when it
//! forwards it: a step starting and finishing reaches everyone, output reaches
//! connections that hold `admin`, and a prompt reaches only the connection
//! that started the step. If that connection goes away or loses `admin`, any
//! `admin` connection takes the prompt over, so a reloaded page can finish
//! the sign-in. [`HarnessSetupService::list`] applies the same rule to the
//! prompt it reports.
//!
//! Only rein's own sentences reach everyone. What a CLI printed, including
//! the words it gave up with, is output: a failed sign-in's `finished` says
//! that it failed, and the CLI's last words follow as an `admin`-only output
//! line just before it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use rein_harness::setup::{InstallCommand, Platform, SignInFailure, SignInUpdate};
use rein_harness::versions::UpdateLine;
use rein_harness::{Detection, HarnessProgram};
use rein_protocol::{
    HarnessKind, HarnessOutputStream, HarnessSetupEvent, HarnessSetupInfo, HarnessSetupOutcome,
    HarnessSetupStep, HarnessSignInMethod, HarnessSignInPrompt, ProtoError, ProtoErrorCode,
};
use tokio::sync::{broadcast, mpsc};

use crate::harnesses::{HarnessCatalog, all_harness_kinds, check_policy};

/// How often a running sign-in checks that its starter still holds `admin`.
pub const DEMOTION_CHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// Runs the setup commands. Production uses [`ProcessSetupRunner`].
#[async_trait]
pub trait SetupRunner: Send + Sync {
    /// The installer for `kind` on this platform.
    fn install_command(&self, kind: HarnessKind) -> Option<InstallCommand>;

    /// Runs an installer; returns its exit code. Dropping the future stops it.
    /// The error is rein's own sentence, shown on every device: the
    /// installer's words go only to `on_line`.
    async fn install(
        &self,
        command: &InstallCommand,
        on_line: &(dyn Fn(UpdateLine) + Send + Sync),
    ) -> Result<i32, String>;

    /// Whether the CLI says it is signed in.
    async fn signed_in(&self, kind: HarnessKind, program: &HarnessProgram) -> Option<bool>;

    /// Runs the CLI's own sign-in to the end.
    async fn sign_in(
        &self,
        kind: HarnessKind,
        program: &HarnessProgram,
        same_machine: bool,
        updates: mpsc::UnboundedSender<SignInUpdate>,
        codes: mpsc::UnboundedReceiver<String>,
    ) -> Result<(), SignInFailure>;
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

    async fn signed_in(&self, kind: HarnessKind, program: &HarnessProgram) -> Option<bool> {
        rein_harness::setup::signed_in(kind, program).await
    }

    async fn sign_in(
        &self,
        kind: HarnessKind,
        program: &HarnessProgram,
        same_machine: bool,
        updates: mpsc::UnboundedSender<SignInUpdate>,
        codes: mpsc::UnboundedReceiver<String>,
    ) -> Result<(), SignInFailure> {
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

/// One client connection, as the setup service tells them apart.
///
/// A connection holds its `Arc` for as long as it is open; a step keeps only
/// a [`Weak`] to the one that started it, so a step outlives its page without
/// keeping the page's identity alive.
pub struct SetupClient {
    id: u64,
    /// Whether the connection holds `admin` right now. Scopes change while a
    /// connection stays open (a grant expires, a device is re-paired with
    /// fewer), so this is asked again each time it matters.
    admin: Box<dyn Fn() -> bool + Send + Sync>,
}

impl std::fmt::Debug for SetupClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupClient").field("id", &self.id).finish()
    }
}

impl SetupClient {
    /// A client whose `admin` never lapses, distinct from every other one in
    /// this process. For connections that are not checked per scope.
    pub fn new() -> Arc<Self> {
        Self::checked(|| true)
    }

    /// A client that holds `admin` while `admin` says so.
    pub fn checked(admin: impl Fn() -> bool + Send + Sync + 'static) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            admin: Box::new(admin),
        })
    }

    /// Whether this connection holds `admin` now.
    pub fn is_admin(&self) -> bool {
        (self.admin)()
    }
}

/// The connection asking, and whether it holds `admin` right now.
#[derive(Clone, Copy, Debug)]
pub struct SetupViewer<'a> {
    /// The asking connection.
    pub client: &'a Arc<SetupClient>,
    /// Whether it may change this computer's configuration (`admin`).
    pub admin: bool,
}

/// Which connections an event may reach.
#[derive(Clone, Debug)]
pub enum SetupAudience {
    /// Every connection: a step started or finished.
    Everyone,
    /// Connections that hold `admin`: output, which can carry links and codes.
    Admins,
    /// The `admin` connection that started the step, or every `admin`
    /// connection once that one has gone or lost `admin`: a sign-in's prompt.
    Starter(Weak<SetupClient>),
}

impl SetupAudience {
    /// Whether `viewer` gets an event meant for this audience.
    pub fn reaches(&self, viewer: SetupViewer<'_>) -> bool {
        match self {
            Self::Everyone => true,
            Self::Admins => viewer.admin,
            Self::Starter(starter) => {
                viewer.admin
                    && starter
                        .upgrade()
                        .is_none_or(|starter| starter.id == viewer.client.id || !starter.is_admin())
            }
        }
    }
}

/// One setup event and who may see it.
#[derive(Clone, Debug)]
pub struct SetupBroadcast {
    /// The event as the client gets it.
    pub event: HarnessSetupEvent,
    /// Who may get it.
    pub audience: SetupAudience,
}

struct Running {
    id: u64,
    step: HarnessSetupStep,
    task: Option<tokio::task::AbortHandle>,
    codes: Option<mpsc::UnboundedSender<String>>,
    prompt: Option<HarnessSignInPrompt>,
    /// The connection that started the step; dangling once it has gone.
    starter: Weak<SetupClient>,
    /// A cancel stopped the task and is re-reading the harness; it, not the
    /// task, sends this step's `finished`.
    cancelling: bool,
}

/// One harness's install, sign-in, and their progress.
pub struct HarnessSetupService {
    catalog: Arc<dyn HarnessCatalog>,
    runner: Arc<dyn SetupRunner>,
    changed: Arc<dyn SetupChanged>,
    events: broadcast::Sender<SetupBroadcast>,
    running: std::sync::Mutex<HashMap<HarnessKind, Running>>,
    next_id: AtomicU64,
    /// The machine's install slot and restart count, shared with harness
    /// updates (ADR-161).
    installs: Arc<crate::harness_versions::MachineInstalls>,
}

/// What detection found.
struct Found {
    installed: bool,
    version: Option<String>,
    program: Option<HarnessProgram>,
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
            installs: crate::harness_versions::MachineInstalls::new(),
        }
    }

    /// The same service sharing `installs` with harness updates, so an
    /// installer and an update never run at once and both count when rein
    /// restarts (ADR-161).
    #[must_use]
    pub fn with_machine_installs(
        mut self,
        installs: Arc<crate::harness_versions::MachineInstalls>,
    ) -> Self {
        self.installs = installs;
        self
    }

    /// Subscribes to setup progress. Each receiver must check
    /// [`SetupBroadcast::audience`] before passing an event on.
    pub fn subscribe(&self) -> broadcast::Receiver<SetupBroadcast> {
        self.events.subscribe()
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<HarnessKind, Running>> {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Every harness this daemon can run, in stable order, as `viewer` may
    /// see it: a running sign-in's prompt only goes to whoever would get its
    /// [`HarnessSetupEvent::Prompt`].
    pub async fn list(&self, viewer: SetupViewer<'_>) -> Vec<HarnessSetupInfo> {
        let kinds: Vec<HarnessKind> = all_harness_kinds()
            .into_iter()
            .filter(|kind| self.catalog.get(*kind).is_some())
            .collect();
        futures::future::join_all(kinds.into_iter().map(|kind| self.info(kind, viewer))).await
    }

    /// The program an administrator pinned for `kind`.
    fn managed(&self, kind: HarnessKind) -> Option<HarnessProgram> {
        self.catalog.get(kind)?.managed_program().cloned()
    }

    /// The installer rein would run for `kind`: none for a pinned program,
    /// which is the administrator's to install.
    fn install_command(&self, kind: HarnessKind) -> Option<InstallCommand> {
        match self.managed(kind) {
            Some(_) => None,
            None => self.runner.install_command(kind),
        }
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
                program: self
                    .managed(kind)
                    .or_else(|| Some(HarnessProgram::new(install.path))),
            },
            Detection::TimedOut => Found {
                installed: true,
                version: None,
                program: None,
            },
            Detection::Missing => Found {
                installed: false,
                version: None,
                program: None,
            },
        }
    }

    /// One harness as it is now, as `viewer` may see it.
    pub async fn info(&self, kind: HarnessKind, viewer: SetupViewer<'_>) -> HarnessSetupInfo {
        let found = self.detect(kind).await;
        let (running, prompt) = {
            let running = self.running();
            running.get(&kind).map_or((None, None), |run| {
                let shown = SetupAudience::Starter(run.starter.clone()).reaches(viewer);
                (Some(run.step), run.prompt.clone().filter(|_| shown))
            })
        };
        let signed_in = match (&found.program, running) {
            (Some(program), None) => self.runner.signed_in(kind, program).await,
            _ => None,
        };
        HarnessSetupInfo {
            harness: kind,
            installed: found.installed,
            version: found.version,
            signed_in,
            install_command: self.install_command(kind).map(|command| command.display),
            sign_in: rein_harness::setup::sign_in_method(kind),
            running,
            prompt,
        }
    }

    fn send(&self, event: HarnessSetupEvent, audience: SetupAudience) {
        let _ = self.events.send(SetupBroadcast { event, audience });
    }

    /// The harness as it is once a step ends: detected again, asked whether
    /// it is signed in, with nothing running.
    async fn settled_info(&self, kind: HarnessKind) -> HarnessSetupInfo {
        let found = self.detect(kind).await;
        let signed_in = match &found.program {
            Some(program) => self.runner.signed_in(kind, program).await,
            None => None,
        };
        HarnessSetupInfo {
            harness: kind,
            installed: found.installed,
            version: found.version,
            signed_in,
            install_command: self.install_command(kind).map(|command| command.display),
            sign_in: rein_harness::setup::sign_in_method(kind),
            running: None,
            prompt: None,
        }
    }

    /// Hands the prompts of steps `client` started to every `admin`
    /// connection; called when that connection closes, so an open page
    /// can take over without reloading.
    pub fn client_left(&self, client: &Arc<SetupClient>) {
        self.hand_over(|starter| starter.id == client.id);
    }

    /// Hands the prompts of steps whose starter no longer holds `admin` to
    /// every `admin` connection, as if that starter had left. A demoted
    /// starter's own page stops getting the prompt at once (each event is
    /// checked against its scopes); this pushes it to the pages that may now
    /// finish the sign-in. Asked about every [`DEMOTION_CHECK`] while a
    /// sign-in runs.
    pub fn starters_demoted(&self) {
        self.hand_over(|starter| !starter.is_admin());
    }

    /// Gives up the starter of every running step `leaving` picks, and sends
    /// its prompt, if it has one, to every `admin` connection.
    fn hand_over(&self, leaving: impl Fn(&SetupClient) -> bool) {
        let mut running = self.running();
        for (kind, run) in running.iter_mut() {
            let gone = run
                .starter
                .upgrade()
                .is_some_and(|starter| leaving(&starter));
            if !gone {
                continue;
            }
            run.starter = Weak::new();
            if let Some(prompt) = run.prompt.clone() {
                self.send(
                    HarnessSetupEvent::Prompt {
                        harness: *kind,
                        prompt,
                    },
                    SetupAudience::Admins,
                );
            }
        }
    }

    /// Claims `kind`'s one slot for `step`, or says what is running.
    fn reserve(
        &self,
        kind: HarnessKind,
        step: HarnessSetupStep,
        starter: &Arc<SetupClient>,
    ) -> Result<u64, ProtoError> {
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
                starter: Arc::downgrade(starter),
                cancelling: false,
            },
        );
        Ok(id)
    }

    /// Gives up run `id` without an event, unless a cancel owns its end.
    fn release(&self, kind: HarnessKind, id: u64) {
        let mut running = self.running();
        if running
            .get(&kind)
            .is_some_and(|run| run.id == id && !run.cancelling)
        {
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
        let Some(run) = running
            .get_mut(&kind)
            .filter(|run| run.id == id && !run.cancelling)
        else {
            return false;
        };
        self.send(started, SetupAudience::Everyone);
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
        if !running
            .get(&kind)
            .is_some_and(|run| run.id == id && !run.cancelling)
        {
            return;
        }
        running.remove(&kind);
        self.send(
            HarnessSetupEvent::Finished {
                harness: kind,
                step,
                outcome,
                message,
                info,
            },
            SetupAudience::Everyone,
        );
    }

    /// Installs `kind` with its vendor's installer, for `starter`.
    pub async fn start_install(
        self: &Arc<Self>,
        kind: HarnessKind,
        starter: &Arc<SetupClient>,
    ) -> Result<(), ProtoError> {
        check_policy(self.catalog.as_ref(), kind)?;
        if self.catalog.get(kind).is_none() {
            return Err(unknown(kind));
        }
        if self.managed(kind).is_some() {
            return Err(ProtoError::new(
                ProtoErrorCode::Forbidden,
                format!(
                    "An administrator chose the {} this computer runs, so rein can't install one.",
                    display_name(kind)
                ),
                "Ask them to install it.",
            ));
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
        let id = self.reserve(kind, HarnessSetupStep::Install, starter)?;
        if self.detect(kind).await.installed {
            self.release(kind, id);
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                format!("{} is already installed.", display_name(kind)),
                "Sign in to it, or update it in Settings → Harnesses.",
            ));
        }
        // Counted from here until the task ends (or a cancel drops it).
        let ticket = match self.installs.admit() {
            Ok(ticket) => ticket,
            Err(error) => {
                self.release(kind, id);
                return Err(error);
            }
        };
        let started = HarnessSetupEvent::Started {
            harness: kind,
            step: HarnessSetupStep::Install,
            command: command.display.clone(),
        };
        let service = Arc::clone(self);
        let task = async move {
            let sender = service.events.clone();
            // One install or update at a time on this machine.
            let _slot = match ticket.try_slot() {
                Some(slot) => slot,
                None => {
                    let _ = sender.send(SetupBroadcast {
                        event: HarnessSetupEvent::Output {
                            harness: kind,
                            step: HarnessSetupStep::Install,
                            stream: HarnessOutputStream::Stdout,
                            line: format!(
                                "Waiting for another install or update on this machine to finish before {} starts.",
                                display_name(kind)
                            ),
                        },
                        audience: SetupAudience::Everyone,
                    });
                    ticket.slot().await
                }
            };
            let result = service
                .runner
                .install(&command, &move |line: UpdateLine| {
                    let _ = sender.send(SetupBroadcast {
                        event: HarnessSetupEvent::Output {
                            harness: kind,
                            step: HarnessSetupStep::Install,
                            stream: line.stream,
                            line: line.text,
                        },
                        audience: SetupAudience::Admins,
                    });
                })
                .await;
            service.changed.changed(kind).await;
            // The harness as it is once this step ends (`running: None`, and
            // its sign-in asked), not as "installing": the step is released
            // by `finish` below, which sends this.
            let info = service.settled_info(kind).await;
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
            drop(ticket);
        };
        // A cancel while detection ran already ended the step.
        self.launch(kind, id, started, None, task);
        Ok(())
    }

    /// Starts `kind`'s own sign-in for `starter`, the only connection its
    /// prompt goes to while it stays open.
    pub async fn start_sign_in(
        self: &Arc<Self>,
        kind: HarnessKind,
        same_machine: bool,
        starter: &Arc<SetupClient>,
    ) -> Result<(), ProtoError> {
        check_policy(self.catalog.as_ref(), kind)?;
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
        let id = self.reserve(kind, HarnessSetupStep::SignIn, starter)?;
        let Some(program) = self.detect(kind).await.program else {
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
                let mut demotions = tokio::time::interval(DEMOTION_CHECK);
                demotions.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    let update = tokio::select! {
                        update = progress.recv() => update,
                        _ = demotions.tick() => {
                            service.starters_demoted();
                            continue;
                        }
                    };
                    let Some(update) = update else { break };
                    match update {
                        SignInUpdate::Output(line) => service.send(
                            HarnessSetupEvent::Output {
                                harness: kind,
                                step: HarnessSetupStep::SignIn,
                                stream: line.stream,
                                line: line.text,
                            },
                            SetupAudience::Admins,
                        ),
                        SignInUpdate::Prompt(prompt) => {
                            // Recorded and sent under one lock, so a starter
                            // leaving in between cannot miss handing it over.
                            let mut running = service.running();
                            let Some(run) = running.get_mut(&kind).filter(|run| run.id == id)
                            else {
                                continue;
                            };
                            run.prompt = Some(prompt.clone());
                            service.send(
                                HarnessSetupEvent::Prompt {
                                    harness: kind,
                                    prompt,
                                },
                                SetupAudience::Starter(run.starter.clone()),
                            );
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
            let mut info = service.settled_info(kind).await;
            info.signed_in = info.signed_in.or(result.as_ref().ok().map(|()| true));
            let (outcome, message) = match result {
                Ok(()) => (
                    HarnessSetupOutcome::Done,
                    format!("Signed in to {}.", display_name(kind)),
                ),
                Err(SignInFailure { message, detail }) => {
                    // The CLI's last words are output, for admins; the
                    // `finished` everyone gets carries only rein's sentence.
                    if let Some(detail) = detail {
                        service.send(
                            HarnessSetupEvent::Output {
                                harness: kind,
                                step: HarnessSetupStep::SignIn,
                                stream: HarnessOutputStream::Stderr,
                                line: detail,
                            },
                            SetupAudience::Admins,
                        );
                    }
                    (HarnessSetupOutcome::Failed, message)
                }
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
    ///
    /// The step's command stops at once. Its `finished` follows once the
    /// harness has been read again, so it says what is really there: a cancel
    /// that lands after the installer finished still reports the installed
    /// CLI. Until then the slot stays taken, so no new step's `started` can be
    /// overtaken by this one's `finished`.
    pub fn cancel(self: &Arc<Self>, kind: HarnessKind) -> Result<(), ProtoError> {
        let (id, step) = {
            let mut running = self.running();
            let Some(run) = running.get_mut(&kind) else {
                return Err(ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    format!("Nothing is running for {}.", display_name(kind)),
                ));
            };
            if run.cancelling {
                // Already stopping; its `finished` is on the way.
                return Ok(());
            }
            run.cancelling = true;
            run.codes = None;
            if let Some(task) = run.task.take() {
                task.abort();
            }
            (run.id, run.step)
        };
        let service = Arc::clone(self);
        tokio::spawn(async move {
            service.changed.changed(kind).await;
            let info = service.settled_info(kind).await;
            let message = match step {
                HarnessSetupStep::Install => format!("Stopped installing {}.", display_name(kind)),
                HarnessSetupStep::SignIn => {
                    format!("Stopped signing in to {}.", display_name(kind))
                }
            };
            let mut running = service.running();
            if running.get(&kind).is_some_and(|run| run.id == id) {
                running.remove(&kind);
            }
            service.send(
                HarnessSetupEvent::Finished {
                    harness: kind,
                    step,
                    outcome: HarnessSetupOutcome::Cancelled,
                    message,
                    info: Some(info),
                },
                SetupAudience::Everyone,
            );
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
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use async_trait::async_trait;
    use rein_harness::{Harness, HarnessError, HarnessInstall, HarnessSession, SessionSpec};

    use super::*;
    use crate::harnesses::StaticHarnessCatalog;

    /// A connection the setup service has not seen, kept alive by the test.
    pub(crate) fn admin() -> Arc<SetupClient> {
        SetupClient::new()
    }

    /// The local app: `admin`, and never the starter of a test's step.
    pub(crate) fn local() -> SetupViewer<'static> {
        static LOCAL: std::sync::LazyLock<Arc<SetupClient>> =
            std::sync::LazyLock::new(SetupClient::new);
        SetupViewer {
            client: &LOCAL,
            admin: true,
        }
    }

    /// A harness whose CLI appears once `installed` is set.
    struct Switchable {
        kind: HarnessKind,
        installed: Arc<AtomicBool>,
        gate: Option<Arc<Gate>>,
    }

    /// Holds the first detection until the test lets it go.
    pub(crate) struct Gate {
        entered: StdMutex<Option<std::sync::mpsc::Sender<()>>>,
        release: StdMutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl Gate {
        /// A gate, the receiver that hears the first pass enter it, and the
        /// sender that lets that pass go.
        pub(crate) fn new() -> (
            Arc<Self>,
            std::sync::mpsc::Receiver<()>,
            std::sync::mpsc::Sender<()>,
        ) {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let gate = Arc::new(Self {
                entered: StdMutex::new(Some(entered_tx)),
                release: StdMutex::new(Some(release_rx)),
            });
            (gate, entered_rx, release_tx)
        }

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
    pub(crate) struct FakeRunner {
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

        async fn signed_in(&self, _kind: HarnessKind, _program: &HarnessProgram) -> Option<bool> {
            Some(self.signed_in.load(Ordering::SeqCst))
        }

        async fn sign_in(
            &self,
            _kind: HarnessKind,
            _program: &HarnessProgram,
            _same_machine: bool,
            updates: mpsc::UnboundedSender<SignInUpdate>,
            mut codes: mpsc::UnboundedReceiver<String>,
        ) -> Result<(), SignInFailure> {
            let _ = updates.send(SignInUpdate::Output(UpdateLine {
                stream: HarnessOutputStream::Stdout,
                text: "Open https://claude.ai/oauth to sign in.".into(),
            }));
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
                // A CLI that printed a link and a code to stderr as it gave up.
                Some("loud") => Err(SignInFailure {
                    message: "Claude Code could not finish signing in. Start sign-in again.".into(),
                    detail: Some(loud_detail()),
                }),
                _ => Err("That code didn't work.".into()),
            }
        }
    }

    /// What the "loud" stand-in CLI said as it gave up: a vendor link and a
    /// short device code, built at runtime.
    pub(crate) fn loud_detail() -> String {
        let code = ["ZX", "CV-", "2468"].concat();
        format!("Visit https://vendor.example/activate and enter {code}")
    }

    pub(crate) fn setup(
        installed: bool,
        exit: i32,
        hang: bool,
    ) -> (
        Arc<HarnessSetupService>,
        Arc<FakeRunner>,
        broadcast::Receiver<SetupBroadcast>,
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
        broadcast::Receiver<SetupBroadcast>,
    ) {
        setup_with(installed, exit, hang, gate, Arc::new(NoSetupChanged))
    }

    /// A missing Claude Code whose installs share `installs` with harness
    /// updates (ADR-161).
    pub(crate) fn setup_sharing(
        installs: Arc<crate::harness_versions::MachineInstalls>,
        hang: bool,
    ) -> (
        Arc<HarnessSetupService>,
        Arc<FakeRunner>,
        broadcast::Receiver<SetupBroadcast>,
    ) {
        let flag = Arc::new(AtomicBool::new(false));
        let catalog = StaticHarnessCatalog::new().and(Arc::new(Switchable {
            kind: HarnessKind::ClaudeCode,
            installed: Arc::clone(&flag),
            gate: None,
        }));
        let runner = Arc::new(FakeRunner {
            installed: flag,
            exit: 0,
            hang,
            signed_in: Arc::new(AtomicBool::new(false)),
            commands: StdMutex::new(Vec::new()),
        });
        let service = Arc::new(
            HarnessSetupService::new(Arc::new(catalog), runner.clone(), Arc::new(NoSetupChanged))
                .with_machine_installs(installs),
        );
        let events = service.subscribe();
        (service, runner, events)
    }

    impl FakeRunner {
        /// The installers it ran.
        pub(crate) fn commands(&self) -> Vec<String> {
            self.commands.lock().expect("commands").clone()
        }
    }

    fn setup_with(
        installed: bool,
        exit: i32,
        hang: bool,
        gate: Option<Arc<Gate>>,
        changed: Arc<dyn SetupChanged>,
    ) -> (
        Arc<HarnessSetupService>,
        Arc<FakeRunner>,
        broadcast::Receiver<SetupBroadcast>,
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
            changed,
        ));
        let events = service.subscribe();
        (service, runner, events)
    }

    async fn next(events: &mut broadcast::Receiver<SetupBroadcast>) -> HarnessSetupEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event in time")
            .expect("an event")
            .event
    }

    async fn finished(events: &mut broadcast::Receiver<SetupBroadcast>) -> HarnessSetupEvent {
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
        let rows = service.list(local()).await;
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
            .start_install(HarnessKind::ClaudeCode, &admin())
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
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
            None
        );
    }

    #[tokio::test]
    async fn a_failed_installer_says_its_exit_code() {
        let (service, _, mut events) = setup(false, 7, false);
        service
            .start_install(HarnessKind::ClaudeCode, &admin())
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
            .start_install(HarnessKind::ClaudeCode, &admin())
            .await
            .expect_err("refused");
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(runner.commands.lock().expect("commands").is_empty());
        // The refused start left no step behind.
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
            None
        );
    }

    #[tokio::test]
    async fn one_step_per_harness_and_a_cancel_ends_it_once() {
        let (service, _, mut events) = setup(false, 0, true);
        service
            .start_install(HarnessKind::ClaudeCode, &admin())
            .await
            .expect("started");
        let busy = service
            .start_install(HarnessKind::ClaudeCode, &admin())
            .await
            .expect_err("one at a time");
        assert_eq!(busy.code, ProtoErrorCode::Conflict);
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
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
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
            None
        );
    }

    /// Starts `step` with Claude Code's detection held, cancels while it is
    /// held, then lets it finish.
    async fn cancel_during_detection(step: HarnessSetupStep) {
        let (gate, entered_rx, release_tx) = Gate::new();
        // Installed for a sign-in, missing for an install.
        let installed = step == HarnessSetupStep::SignIn;
        let (service, runner, mut events) = setup_gated(installed, 0, false, Some(gate));
        let start = tokio::spawn({
            let service = Arc::clone(&service);
            async move {
                match step {
                    HarnessSetupStep::Install => {
                        service
                            .start_install(HarnessKind::ClaudeCode, &admin())
                            .await
                    }
                    HarnessSetupStep::SignIn => {
                        service
                            .start_sign_in(HarnessKind::ClaudeCode, false, &admin())
                            .await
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
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
            None
        );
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
            .start_sign_in(HarnessKind::ClaudeCode, false, &admin())
            .await
            .expect("started");
        let prompt = loop {
            if let HarnessSetupEvent::Prompt { prompt, .. } = next(&mut events).await {
                break prompt;
            }
        };
        assert!(prompt.accepts_code);
        // A page opened now still sees the prompt.
        let info = service.info(HarnessKind::ClaudeCode, local()).await;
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
            .start_sign_in(HarnessKind::Opencode, true, &admin())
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
            .start_sign_in(HarnessKind::ClaudeCode, true, &admin())
            .await
            .expect_err("not installed");
        assert_eq!(error.code, ProtoErrorCode::NotFound);
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
            None
        );
    }

    /// Holds the first `changed` call (made once the installer is done)
    /// until the test lets it go.
    struct GatedChanged(Arc<Gate>);

    #[async_trait]
    impl SetupChanged for GatedChanged {
        async fn changed(&self, _kind: HarnessKind) {
            let gate = Arc::clone(&self.0);
            let _ = tokio::task::spawn_blocking(move || gate.pass()).await;
        }
    }

    #[tokio::test]
    async fn a_cancel_after_the_installer_finished_reports_what_it_installed() {
        let (gate, entered, release) = Gate::new();
        let (service, _, mut events) =
            setup_with(false, 0, false, None, Arc::new(GatedChanged(gate)));
        service
            .start_install(HarnessKind::ClaudeCode, &admin())
            .await
            .expect("started");
        // The installer ran to the end; the step is re-reading the harness.
        tokio::task::spawn_blocking(move || entered.recv())
            .await
            .expect("joined")
            .expect("the installer finished");
        service.cancel(HarnessKind::ClaudeCode).expect("cancelled");
        release.send(()).expect("release");
        let HarnessSetupEvent::Finished { outcome, info, .. } = finished(&mut events).await else {
            unreachable!()
        };
        assert_eq!(outcome, HarnessSetupOutcome::Cancelled);
        let info = info.expect("the cancel says what is there now");
        assert!(info.installed, "the CLI the installer put down is reported");
        assert_eq!(info.version.as_deref(), Some("1.0.0"));
        assert_eq!(info.running, None);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(events.try_recv().is_err(), "exactly one finished");
        assert_eq!(
            service.info(HarnessKind::ClaudeCode, local()).await.running,
            None
        );
    }

    #[tokio::test]
    async fn a_second_step_waits_until_a_cancel_has_reported() {
        let (gate, entered, release) = Gate::new();
        let (service, _, mut events) =
            setup_with(true, 0, true, None, Arc::new(GatedChanged(gate)));
        service
            .start_sign_in(HarnessKind::ClaudeCode, false, &admin())
            .await
            .expect("started");
        service.cancel(HarnessKind::ClaudeCode).expect("cancelled");
        // A double click on Cancel is not an error, and sends nothing more.
        service
            .cancel(HarnessKind::ClaudeCode)
            .expect("still stopping");
        tokio::task::spawn_blocking(move || entered.recv())
            .await
            .expect("joined")
            .expect("the cancel is re-reading the harness");
        let busy = service
            .start_sign_in(HarnessKind::ClaudeCode, false, &admin())
            .await
            .expect_err("the cancelled step still holds the slot");
        assert_eq!(busy.code, ProtoErrorCode::Conflict);
        release.send(()).expect("release");
        let HarnessSetupEvent::Finished { outcome, .. } = finished(&mut events).await else {
            unreachable!()
        };
        assert_eq!(outcome, HarnessSetupOutcome::Cancelled);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(events.try_recv().is_err(), "exactly one finished");
    }

    /// Every broadcast up to and including the first prompt.
    async fn until_prompt(events: &mut broadcast::Receiver<SetupBroadcast>) -> Vec<SetupBroadcast> {
        let mut seen = Vec::new();
        loop {
            let broadcast = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .expect("an event in time")
                .expect("an event");
            let prompt = matches!(broadcast.event, HarnessSetupEvent::Prompt { .. });
            seen.push(broadcast);
            if prompt {
                return seen;
            }
        }
    }

    #[tokio::test]
    async fn a_sign_in_prompt_reaches_only_its_starter_and_output_only_admins() {
        let (service, _, mut events) = setup(true, 0, false);
        let starter = admin();
        let other_admin = admin();
        let viewer = admin();
        let as_starter = SetupViewer {
            client: &starter,
            admin: true,
        };
        let as_other_admin = SetupViewer {
            client: &other_admin,
            admin: true,
        };
        let as_viewer = SetupViewer {
            client: &viewer,
            admin: false,
        };
        service
            .start_sign_in(HarnessKind::ClaudeCode, false, &starter)
            .await
            .expect("started");
        let seen = until_prompt(&mut events).await;
        let reaching = |who: SetupViewer<'_>| -> Vec<&'static str> {
            seen.iter()
                .filter(|broadcast| broadcast.audience.reaches(who))
                .map(|broadcast| match broadcast.event {
                    HarnessSetupEvent::Started { .. } => "started",
                    HarnessSetupEvent::Output { .. } => "output",
                    HarnessSetupEvent::Prompt { .. } => "prompt",
                    HarnessSetupEvent::Finished { .. } => "finished",
                })
                .collect()
        };
        assert_eq!(reaching(as_starter), ["started", "output", "prompt"]);
        assert_eq!(reaching(as_other_admin), ["started", "output"]);
        assert_eq!(reaching(as_viewer), ["started"]);

        // The setup list follows the same rule.
        let prompt_for = |info: HarnessSetupInfo| info.prompt.is_some();
        assert!(prompt_for(
            service.info(HarnessKind::ClaudeCode, as_starter).await
        ));
        assert!(!prompt_for(
            service.info(HarnessKind::ClaudeCode, as_other_admin).await
        ));
        assert!(!prompt_for(
            service.info(HarnessKind::ClaudeCode, as_viewer).await
        ));
        // Even the starter loses it if its `admin` scope is taken away.
        let starter_demoted = SetupViewer {
            client: &starter,
            admin: false,
        };
        assert!(!prompt_for(
            service.info(HarnessKind::ClaudeCode, starter_demoted).await
        ));

        // The starter's page closes: another admin takes the prompt over, at
        // once and in the list, and a view-only device still never sees it.
        service.client_left(&starter);
        drop(starter);
        let handed = next_broadcast(&mut events).await;
        assert!(matches!(handed.event, HarnessSetupEvent::Prompt { .. }));
        assert!(handed.audience.reaches(as_other_admin));
        assert!(!handed.audience.reaches(as_viewer));
        assert!(prompt_for(
            service.info(HarnessKind::ClaudeCode, as_other_admin).await
        ));
        assert!(!prompt_for(
            service.info(HarnessKind::ClaudeCode, as_viewer).await
        ));
        // The earlier prompt, still queued for some connection, now goes to
        // admins but never to the viewer.
        let earlier = seen.last().expect("the prompt");
        assert!(earlier.audience.reaches(as_other_admin));
        assert!(!earlier.audience.reaches(as_viewer));
    }

    #[tokio::test]
    async fn install_output_reaches_admins_only() {
        let (service, _, mut events) = setup(false, 0, false);
        service
            .start_install(HarnessKind::ClaudeCode, &admin())
            .await
            .expect("started");
        let viewer = admin();
        let as_viewer = SetupViewer {
            client: &viewer,
            admin: false,
        };
        let mut kinds = Vec::new();
        loop {
            let broadcast = next_broadcast(&mut events).await;
            let done = matches!(broadcast.event, HarnessSetupEvent::Finished { .. });
            if let HarnessSetupEvent::Output { .. } = broadcast.event {
                assert!(broadcast.audience.reaches(local()));
                assert!(!broadcast.audience.reaches(as_viewer));
                kinds.push("output");
            } else {
                assert!(broadcast.audience.reaches(as_viewer));
                kinds.push("other");
            }
            if done {
                break;
            }
        }
        assert!(kinds.contains(&"output"));
    }

    async fn next_broadcast(events: &mut broadcast::Receiver<SetupBroadcast>) -> SetupBroadcast {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event in time")
            .expect("an event")
    }
}
