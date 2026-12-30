//! Daemon assembly: builder, bound listeners and graceful shutdown.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rein_harness::Harness;
use rein_protocol::{MachineHostInput, MachineHostKind};
use rein_transport::keys::{DeviceIdentity, FileKeyStore, KEY_LEN, load_or_create};
use rein_transport::server::{SecureOptions, SecureService};
use rein_transport::wire::TOKEN_LEN;
use tokio::net::TcpListener;

use crate::auth::TokenStore;
use crate::blobs::{AttachmentResolver, BlobStore};
use crate::config::Config;
use crate::forge::ForgeService;
use crate::fs::FsService;
use crate::harnesses::{HarnessCatalog, StaticHarnessCatalog};
use crate::hosts::HostInventory;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp::McpService;
use crate::network_access::NetworkAccess;
use crate::remote::{
    ConnectClient, DeviceRegistry, RemoteState, TailscaleMode, advertised_addresses,
    pairing::{
        direct_pairing_is_consumed, invalidate_direct_pairing, pending_direct_pairing,
        read_direct_pairing, remove_direct_pairing,
    },
};
use crate::schedules::ScheduleService;
use crate::server::{self, AppState};
use crate::subagents::{SubagentManager, SubagentOptions, SubagentProvider};
use crate::terminal::{FileAudit, TerminalManager};
use crate::threads::{McpSessionProvider, ThreadManager, ThreadManagerOptions};

/// How long startup waits after opening stores for harness detection before
/// binding anyway (ADR-178). Harness probes start in the background early in
/// `DaemonBuilder::build()`, so fast or fake harnesses finish before this
/// grace expires; slow real CLIs (`--version` taking seconds) push their
/// results over `hosts.changes` asynchronously without stalling startup.
const HARNESS_DETECTION_GRACE: std::time::Duration = std::time::Duration::from_millis(75);

/// An exclusive, OS-released lock on one daemon data directory.
///
/// The file itself may remain after a crash; the operating system releases the
/// lock when the process exits, so it is never stale.
pub(crate) struct DataDirLock {
    _file: std::fs::File,
}

#[cfg(unix)]
impl Drop for DataDirLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // Closing the descriptor releases an flock, but an explicit unlock
        // makes the handoff to a restarted daemon immediate even if a copy of
        // the descriptor was inherited elsewhere.
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl DataDirLock {
    pub(crate) fn acquire(data_dir: &std::path::Path) -> anyhow::Result<Self> {
        // A daemon started to take over from one restarting in place waits
        // for that one to exit (ADR-161); any other start fails at once.
        let wait = if crate::host_update::launch_env().handoff {
            crate::host_update::in_place::HANDOFF_WAIT
        } else {
            std::time::Duration::ZERO
        };
        Self::acquire_waiting(data_dir, wait)
    }

    /// Takes the lock, trying again for up to `wait` while another process
    /// holds it.
    fn acquire_waiting(
        data_dir: &std::path::Path,
        wait: std::time::Duration,
    ) -> anyhow::Result<Self> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            match Self::try_acquire(data_dir) {
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                result => return result,
            }
        }
    }

    fn try_acquire(data_dir: &std::path::Path) -> anyhow::Result<Self> {
        // The 1.x name on purpose: a 2.x daemon and a 1.x daemon on the same
        // folder must exclude each other (ADR-066).
        let path = data_dir.join(crate::legacy::LEGACY_DAEMON_LOCK_FILE);
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&path)
                .map_err(|error| {
                    anyhow::anyhow!("could not open the daemon lock {}: {error}", path.display())
                })?;
            // A forked child briefly inherits every open descriptor until it
            // execs, including another thread's lock. Retry just long enough
            // for that child to exec before treating the folder as owned.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
            loop {
                let locked =
                    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if locked == 0 {
                    return Ok(Self { _file: file });
                }
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(anyhow::anyhow!(
                        "another rein daemon is already using {} ({error})",
                        data_dir.display()
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Windows has no flock; denying every other open is the same
            // process-scoped guarantee and is released by the OS on exit.
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "another rein daemon is already using {} ({error})",
                        data_dir.display()
                    )
                })?;
            Ok(Self { _file: file })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(anyhow::anyhow!(
                "this platform has no daemon data-directory lock"
            ))
        }
    }
}

/// Builds a daemon with injectable storage, harnesses and lifecycle timings.
pub struct DaemonBuilder {
    config: Config,
    catalog: Option<Arc<dyn HarnessCatalog>>,
    extra_harnesses: Vec<Arc<dyn Harness>>,
    journal: Option<Arc<dyn Journal>>,
    pr_source: Option<Arc<dyn crate::pr_links::PrSource>>,
    options: ThreadManagerOptions,
    /// Only serve records the agents it starts and ends the ones a crashed
    /// predecessor left running (ADR-202); tests share one process.
    agent_ledger: bool,
    secure: Option<Arc<SecureService>>,
    mcp: Option<Arc<McpService>>,
    mcp_gate: Option<Arc<dyn rein_mcp::sharing::ConfirmationGate>>,
    subagent_options: SubagentOptions,
    devices: Option<Arc<DeviceRegistry>>,
    local_host: Option<(rein_protocol::HostId, String)>,
    harness_registry: Option<Arc<dyn rein_harness::RegistryClient>>,
    update_runner: Option<Arc<dyn rein_harness::UpdateRunner>>,
    text_generation: Option<Arc<crate::text_generation::TextGenerationService>>,
    /// Whether a title job may look for the host's own `claude` or `codex`.
    detect_title_agents: bool,
    /// Linear GraphQL endpoint; tests point it at a local server.
    linear_endpoint: Option<String>,
    /// Replaces terminal shell detection; tests gate it.
    shell_detector: Option<crate::terminal::ShellDetector>,
    /// Only serve opts into writing the current user's harness sign-ins.
    proxy_files: Option<rein_proxy::HarnessFiles>,
    /// Which home folder's skill folders the skill service manages.
    skills_home: SkillsHome,
    /// Claude Code's and Codex's own folders, where imports and the
    /// harnesses' own subagent transcripts are read; tests point them at a
    /// sandbox. `None` resolves them from the home folder.
    harness_homes: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// What this computer's administrator set.
    managed_policy: Arc<rein_managed_policy::ManagedPolicy>,
}

/// Which skill folders a daemon manages (ADR-130).
///
/// Only the production entry point ([`serve`]) manages the person's own
/// folders. Every other daemon (all the tests) gets a sandbox home under its
/// data directory, so it can never read, rewrite or set aside a real skill.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SkillsHome {
    /// `<data_dir>/skills/home`, with harness env overrides ignored.
    #[default]
    Sandbox,
    /// The person's home folder, with `$CODEX_HOME` and the other overrides.
    User,
    /// A given folder as the home, overrides ignored.
    At(std::path::PathBuf),
}

impl DaemonBuilder {
    /// Starts from a resolved configuration.
    pub fn new(config: Config) -> Self {
        Self {
            config,
            catalog: None,
            extra_harnesses: Vec::new(),
            journal: None,
            pr_source: None,
            options: ThreadManagerOptions::default(),
            agent_ledger: false,
            secure: None,
            mcp: None,
            mcp_gate: None,
            subagent_options: SubagentOptions::default(),
            devices: None,
            local_host: None,
            harness_registry: None,
            update_runner: None,
            text_generation: None,
            detect_title_agents: true,
            linear_endpoint: None,
            shell_detector: None,
            proxy_files: None,
            skills_home: SkillsHome::Sandbox,
            harness_homes: None,
            managed_policy: crate::managed_policy::current(),
        }
    }

    /// Holds the daemon to `policy` instead of the one `reind` started under
    /// (tests and embedders).
    pub fn with_managed_policy(mut self, policy: Arc<rein_managed_policy::ManagedPolicy>) -> Self {
        self.managed_policy = policy;
        self
    }

    /// Reads Claude Code's and Codex's own folders at `claude` and `codex`
    /// (imports, and the harnesses' own subagent transcripts), not the home
    /// folder's.
    pub fn with_harness_homes(
        mut self,
        claude: std::path::PathBuf,
        codex: std::path::PathBuf,
    ) -> Self {
        self.harness_homes = Some((claude, codex));
        self
    }

    /// Chooses which skill folders the daemon manages. The default is a
    /// sandbox under the data directory; [`serve`] passes
    /// [`SkillsHome::User`].
    pub fn with_skills_home(mut self, home: SkillsHome) -> Self {
        self.skills_home = home;
        self
    }

    /// Replaces how the terminal shell picker finds installed shells.
    pub fn with_shell_detector(mut self, detector: crate::terminal::ShellDetector) -> Self {
        self.shell_detector = Some(detector);
        self
    }

    /// Overrides the detected local host id and display name.
    pub fn with_local_host(mut self, id: rein_protocol::HostId, name: impl Into<String>) -> Self {
        self.local_host = Some((id, name.into()));
        self
    }

    /// Replaces the MCP hub (tests and embedders that bring their own storage).
    pub fn with_mcp(mut self, mcp: Arc<McpService>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    /// Replaces the confirmation gate used for shared tool calls.
    pub fn with_mcp_confirmation_gate(
        mut self,
        gate: Arc<dyn rein_mcp::sharing::ConfirmationGate>,
    ) -> Self {
        self.mcp_gate = Some(gate);
        self
    }

    /// Replaces the Noise-encrypted multipath transport (ADR-009, ADR-010).
    ///
    /// A daemon always runs a secure service; this injects one with a specific
    /// identity or allowlist (tests and embedders). Network access decides
    /// whether it is exposed beyond loopback.
    pub fn with_secure(mut self, secure: Arc<SecureService>) -> Self {
        self.secure = Some(secure);
        self
    }

    /// Supplies the device registry instead of opening `devices.json` in the
    /// data directory (tests and embedders). Remote access is authorised by
    /// this registry alone.
    pub fn with_devices(mut self, devices: Arc<DeviceRegistry>) -> Self {
        self.devices = Some(devices);
        self
    }

    /// Replaces the npm registry client behind harness version checks.
    pub fn with_harness_registry(
        mut self,
        registry: Arc<dyn rein_harness::RegistryClient>,
    ) -> Self {
        self.harness_registry = Some(registry);
        self
    }

    /// Replaces the process runner behind harness updates.
    pub fn with_update_runner(mut self, runner: Arc<dyn rein_harness::UpdateRunner>) -> Self {
        self.update_runner = Some(runner);
        self
    }

    /// Replaces the harness catalog wholesale.
    pub fn with_catalog(mut self, catalog: Arc<dyn HarnessCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// Replaces the text-generation service (tests and fixture CLIs).
    pub fn with_text_generation(
        mut self,
        service: Arc<crate::text_generation::TextGenerationService>,
    ) -> Self {
        self.text_generation = Some(service);
        self
    }

    /// Points Linear at another GraphQL endpoint (tests use a local server).
    ///
    /// The endpoint is passed to [`crate::linear::LinearService::open_with_endpoint`]
    /// instead of a process-wide environment variable, so parallel tests never
    /// see each other's server.
    pub fn with_linear_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.linear_endpoint = Some(endpoint.into());
        self
    }

    /// Keeps title jobs away from the host's own harness CLIs.
    ///
    /// Tests and embedders use this: a generated title may never spawn the
    /// machine's `claude`. The service still runs, so it fails
    /// honestly with "not installed" instead of silently doing nothing.
    pub fn without_title_agents(mut self) -> Self {
        self.detect_title_agents = false;
        self
    }

    /// Registers one harness adapter.
    pub fn with_harness(mut self, harness: Arc<dyn Harness>) -> Self {
        self.extra_harnesses.push(harness);
        self
    }

    /// Replaces durable storage (tests use the in-memory SQLite journal).
    pub fn with_journal(mut self, journal: Arc<dyn Journal>) -> Self {
        self.journal = Some(journal);
        self
    }

    /// Supply scripted forge reads while keeping the daemon's own watch registry and journal.
    pub fn with_pr_source(mut self, source: Arc<dyn crate::pr_links::PrSource>) -> Self {
        self.pr_source = Some(source);
        self
    }

    /// Overrides lifecycle timings.
    pub fn with_lifecycle(mut self, options: ThreadManagerOptions) -> Self {
        self.options = options;
        self
    }

    /// Overrides the background ticker interval.
    pub fn with_tick_interval(mut self, interval: std::time::Duration) -> Self {
        self.options.tick_interval = interval;
        self
    }

    /// Overrides subagent policy (nesting depth, default budgets, tick).
    pub fn with_subagent_options(mut self, options: SubagentOptions) -> Self {
        self.subagent_options = options;
        self
    }

    /// Builds the daemon, opening storage and restoring thread projections.
    pub async fn build(mut self) -> anyhow::Result<Daemon> {
        self.config.apply_listener_policy(&self.managed_policy)?;
        self.config.ensure_data_dir()?;
        // One daemon per data directory. This is taken before the journal is
        // restored or any recovery sweep runs, and held until shutdown: a
        // second process on the same directory must not adopt or clear what
        // the first one owns.
        let data_lock = DataDirLock::acquire(&self.config.data_dir)?;
        // Every client's hello names the time zone, and the first look at it
        // can take Windows seconds: start it now, beside the rest of the start.
        #[cfg(windows)]
        drop(tokio::task::spawn_blocking(
            crate::schedules::daemon_timezone,
        ));
        // Whatever a predecessor announced no longer answers (ADR-261).
        crate::serving::clear(&self.config.data_dir);
        // Agents a crashed predecessor left running end here, before any
        // thread is restored or a cut-short turn continues in the same native
        // session (ADR-117, ADR-202). From here on each agent is recorded.
        #[cfg(unix)]
        if self.agent_ledger {
            let data_dir = self.config.data_dir.clone();
            tokio::task::spawn_blocking(move || crate::agent_ledger::start(&data_dir))
                .await
                .map_err(|error| anyhow::anyhow!("sweep the agent process ledger: {error}"))?;
        }
        // Windows: each agent's job object already ends with the daemon.
        #[cfg(not(unix))]
        let _ = self.agent_ledger;
        // A restart in place waits for a slow start (a migration) from here
        // while this process lives (ADR-161).
        crate::host_update::in_place::announce_started();
        // Resolve the daemon-owned setting once: it decides whether the secure
        // transport is exposed on a LAN interface and is persisted so the CLI
        // and the desktop agree.
        let managed_policy = self.managed_policy;
        let network_access_enabled = self.config.network_access_under(&managed_policy);
        if self
            .config
            .network_access
            .is_some_and(|asked| asked != network_access_enabled)
        {
            tracing::warn!(
                enabled = network_access_enabled,
                "--network-access has no effect: an administrator manages network access"
            );
        }

        let managed_programs = crate::managed_policy::providers::programs(&managed_policy)?;
        let acp_agents = Arc::new(
            crate::acp_agents::AcpAgentService::open_managed(
                &self.config.data_dir,
                &managed_policy,
            )
            .map_err(|error| anyhow::anyhow!("open the ACP agent list: {error}"))?,
        );

        let catalog: Arc<dyn HarnessCatalog> = match self.catalog {
            Some(catalog) => catalog,
            None => {
                let mut catalog = StaticHarnessCatalog::new();
                for harness in rein_harness::registry::builtin_adapters_with(&managed_programs) {
                    catalog.register(harness);
                }
                catalog
                    .register(Arc::new(rein_harness::GenericAcpHarness::new(
                        Arc::clone(&acp_agents) as Arc<dyn rein_harness::AcpAgentConfigSource>,
                    )));
                // The fake adapter is available to the UI e2e through an
                // explicit environment switch and never in a normal daemon.
                if std::env::var("REIN_FAKE_HARNESS").as_deref() == Ok("1") {
                    catalog.register(Arc::new(rein_harness::FakeHarness::new()));
                }
                for harness in self.extra_harnesses {
                    catalog.register(harness);
                }
                Arc::new(catalog)
            }
        };
        let catalog = crate::managed_policy::providers::restrict(catalog, &managed_policy);

        let journal: Arc<dyn Journal> = match self.journal {
            Some(journal) => journal,
            None => Arc::new(
                SqliteJournal::connect(self.config.event_db_path())
                    .await
                    .map_err(|error| journal_open_error(error, &self.config.event_db_path()))?,
            ),
        };
        // Guest links share the journal database, so take its pool before the
        // manager owns the trait object (ADR-044).
        let guest_pool = journal.sql_pool().cloned();
        if let Some(pool) = journal.sql_pool().cloned() {
            spawn_sqlite_optimize(pool);
        }

        let mut inventory = HostInventory::detect(Arc::clone(&catalog));
        if let Some((id, name)) = self.local_host {
            inventory = inventory.with_local(id, name);
        }
        let hosts = Arc::new(inventory);
        // Start probing installed harnesses in the background right away so
        // it overlaps with opening the SQLite stores, and never hold up
        // binding for seconds when a real CLI's `--version` is slow (ADR-178).
        // `HostInventory::set_installed` broadcasts changes once detection
        // finishes.
        let harness_detection = {
            let hosts = Arc::clone(&hosts);
            tokio::task::spawn_blocking(move || {
                hosts.detect_installed();
            })
        };
        let mut terminals = TerminalManager::new(
            hosts.local_id(),
            Arc::new(FileAudit::new(&self.config.data_dir)),
        );
        if let Some(detector) = self.shell_detector {
            terminals = terminals.with_shell_detector(detector);
        }
        let terminals = Arc::new(terminals);
        // Terminals nobody views are closed after a grace period (ADR-123).
        terminals.spawn_reaper();
        let blobs = Arc::new(
            BlobStore::open(
                self.config.blob_dir(),
                self.config.attachments_dir(),
                self.config.max_blob_bytes(),
                self.config.blob_gc_grace(),
            )
            .await
            .map_err(|error| {
                store_open_error(
                    "The attachment store",
                    self.config.blob_dir().join("meta.db"),
                    &error,
                )
            })?,
        );
        crate::blobs::spawn_gc(&blobs, self.config.blob_gc_interval());
        let resolver: Arc<dyn AttachmentResolver> =
            Arc::clone(&blobs) as Arc<dyn AttachmentResolver>;
        let fs = Arc::new(
            FsService::new(&self.config.data_dir)
                .map_err(|error| anyhow::anyhow!("open filesystem service: {error}"))?,
        );
        let project_folders = Arc::new(crate::project_folders::ProjectFolderService::open(
            &self.config.data_dir,
        ));
        let projects = Arc::new(
            crate::projects::ProjectService::open(&self.config.data_dir, hosts.local_id())
                .map_err(|error| anyhow::anyhow!("open the project list: {error}"))?
                .with_startup_fs(Arc::clone(&fs)),
        );
        let mut startup =
            crate::fs::startup::StartupPaths::with_projects(&projects, project_folders.clone())
                .await;
        let pending_imports =
            crate::import::registration::queue(journal.as_ref(), &projects, &mut startup).await;
        let pending_clones = projects.check_unfinished(&mut startup);
        let manager = Arc::new(
            ThreadManager::open_checked(
                &mut startup,
                Arc::clone(&journal),
                Arc::clone(&catalog),
                hosts.local_id(),
                self.options,
                Some(resolver),
            )
            .await
            .map_err(|error| {
                // A journal can open and still have a damaged page further in,
                // which the first read of every thread finds.
                if crate::data_compat::says_damaged(&error.to_string()) {
                    damaged_journal(&self.config.event_db_path())
                } else {
                    anyhow::anyhow!("open thread manager: {error}")
                }
            })?,
        );

        pending_imports.finish(journal.as_ref(), &projects).await;
        let _ = terminals.threads.set(Arc::downgrade(&manager));
        pending_clones.finish(&projects);
        // Settling winds a thread's idle shells down, and a command running
        // in one keeps the thread from settling on its own (ADR-258).
        manager.set_settle_hook(Arc::clone(&terminals) as Arc<dyn crate::threads::SettleHook>);
        manager.set_thread_terminals(
            Arc::clone(&terminals) as Arc<dyn crate::threads::ThreadTerminals>
        );
        manager.set_stall_window(self.config.turn_stall_window());

        // Thread worktrees use this machine's location and branch prefix, and
        // are created by the daemon that owns the project.
        let worktree_settings = Arc::new(
            crate::worktrees::settings::WorktreeSettingsStore::open_managed(
                &self.config.data_dir,
                &managed_policy,
            )
            .map_err(|error| anyhow::anyhow!("open worktree settings: {error}"))?,
        );
        // `rein.json` approvals, overrides and action runs (ADR-147). New
        // worktrees read each project's base branch and submodules from it.
        let project_config = Arc::new(crate::project_config::ProjectConfigStore::open(
            &self.config.data_dir,
        ));
        let project_actions = Arc::new(crate::project_config::ProjectActions::new(
            hosts.local_id(),
            Arc::clone(&project_config),
            Arc::clone(&terminals),
        ));
        project_actions.set_manager(&manager);
        manager
            .set_settle_hook(Arc::clone(&project_actions) as Arc<dyn crate::threads::SettleHook>);
        manager.set_worktree_hook(
            Arc::clone(&project_actions) as Arc<dyn crate::threads::WorktreeHook>
        );
        let worktree_creator = Arc::new(
            crate::worktrees::create::WorktreeCreator::new(
                self.config.data_dir.clone(),
                Arc::clone(&worktree_settings),
            )
            .with_project_config(Arc::clone(&project_config)),
        );
        manager.set_worktree_creator(Arc::clone(&worktree_creator));
        // Before anything asks which checkouts threads use (ADR-278).
        manager.set_project_folders(Arc::clone(&project_folders));
        // What an older version left to tell whose a worktree is by. Interrupted
        // rewinds, watches, scheduled tasks and queued messages all ask.
        let deadline = startup.deadline();
        crate::worktrees::tell_older_threads(&manager, &self.config.data_dir, Some(deadline)).await;
        crate::worktrees::sweep_unfinished_creates(&manager, &self.config.data_dir, &startup).await;

        // File restore is a Labs feature, off by default. The store owns the
        // machine-wide choice; the manager enforces it and advertises it in
        // every thread summary.
        let rewind_settings = Arc::new(
            crate::rewind::RewindSettingsStore::open(&self.config.data_dir)
                .map_err(|error| anyhow::anyhow!("open rewind settings: {error}"))?,
        );
        manager.set_file_rewind_enabled(rewind_settings.files_enabled());
        // Compaction checkpoints are a Labs feature, off by default
        // (ADR-245); records, the timeline row and Compact now are not.
        let compaction_settings = Arc::new(crate::compaction::CompactionSettingsStore::open(
            &self.config.data_dir,
        ));
        manager.set_compaction_settings(Arc::clone(&compaction_settings));
        // Fork pull requests in the main project are a Labs feature, off by
        // default; git status and the pinned open read it per request.
        let git_settings = Arc::new(
            crate::git_settings::GitSettingsStore::open_managed(
                &self.config.data_dir,
                &managed_policy,
            )
            .map_err(|error| anyhow::anyhow!("open git settings: {error}"))?,
        );
        // This computer's colour, shown on every device that connects (ADR-150).
        let machine_appearance = Arc::new(crate::machine_appearance::MachineAppearanceStore::open(
            &self.config.data_dir,
        ));
        // Secret cards and the owner-only files they deliver (ADR-151).
        // A folder that cannot be opened safely turns secret cards off on
        // this computer, and Settings → Secrets says why; the daemon starts.
        let secret_requests =
            crate::secret_requests::SecretRequests::open_or_unavailable(&self.config.data_dir);

        // Scheduled tasks share the journal so the timer, secrets and run
        // history survive a restart. The runner starts once the worktree
        // tracker exists, so a task that protects a checkout is wired before
        // it can fire.
        let schedules = Arc::new(
            ScheduleService::open(
                Arc::clone(&journal),
                Arc::clone(&manager),
                hosts.local_id().clone(),
                Arc::new(crate::threads::SystemClock),
            )
            .await
            .map_err(|error| anyhow::anyhow!("open scheduled tasks: {error:?}"))?,
        );

        // Profiles and their keys are daemon-global; sessions pick them up
        // through `ThreadManager::set_proxy` at start time (ADR-015).
        let secrets = Arc::new(crate::secrets::DaemonSecretStore::open(
            self.config.proxy_secret_dir(),
        )?);
        let dir = self.config.proxy_dir();
        let ttl = rein_proxy::DEFAULT_CAPABILITY_TTL;
        let proxy = Arc::new(
            match self.proxy_files {
                Some(files) => rein_proxy::ProxyService::open_with_files(dir, secrets, ttl, files),
                None => rein_proxy::ProxyService::open(dir, secrets, ttl),
            }
            .map_err(|error| anyhow::anyhow!("open CLIProxyAPI profiles: {error}"))?,
        );
        manager.set_proxy(Arc::clone(&proxy));
        // A harness switch resolves a target ACP agent's catalogue before it
        // commits, so the mode and effort it carries over are ones the agent
        // really offers.
        manager.set_acp_capabilities(
            Arc::clone(&acp_agents) as Arc<dyn crate::threads::AcpCapabilitySource>
        );

        let guest = Arc::new(
            crate::guest::GuestService::open(
                &self.config.data_dir,
                guest_pool.as_ref(),
                Arc::clone(&manager),
                Arc::clone(&blobs),
            )
            .await
            .map_err(|error| anyhow::anyhow!("open guest links: {error}"))?,
        );
        // Every settle (by hand or by the auto-settle sweep) ends the thread's
        // guest link, so the manager tells the guest service (ADR-044).
        manager.set_settle_hook(Arc::clone(&guest) as Arc<dyn crate::threads::SettleHook>);
        // The machine's auto-settle settings (ADR-056), read by the sweep.
        manager.set_lifecycle_settings_store(Arc::new(
            crate::thread_lifecycle::ThreadLifecycleSettingsStore::load_managed(
                self.config.data_dir.join("thread-lifecycle.json"),
                &managed_policy,
            )
            .await
            .map_err(|error| anyhow::anyhow!("open thread settings: {error}"))?,
        ));

        // Titles can come from an installed coding agent or a configured text
        // generator; the service decides per thread from its saved settings.
        let text_generation = match self.text_generation {
            Some(service) => service,
            None => {
                let service =
                    crate::text_generation::TextGenerationService::open(&self.config.data_dir)
                        .map_err(|error| anyhow::anyhow!("open text generation: {error}"))?;
                // A unit-test build must never spawn the host's own CLIs
                // either, even when the builder was left at its defaults.
                // Titles are the one place a harness CLI runs outside the
                // catalog, so the policy's drivers are asked here too.
                let service = if self.detect_title_agents
                    && !cfg!(test)
                    && crate::managed_policy::providers::allows(
                        &managed_policy,
                        rein_protocol::HarnessKind::ClaudeCode,
                    ) {
                    match managed_programs.get(&rein_protocol::HarnessKind::ClaudeCode) {
                        Some(program) => service.with_agent_program(
                            rein_protocol::HarnessKind::ClaudeCode,
                            program.clone(),
                        ),
                        None => service,
                    }
                } else {
                    service.without_detected_agents()
                };
                Arc::new(service)
            }
        };
        manager.set_text_generation(
            Arc::clone(&text_generation) as Arc<dyn crate::text_generation::TextGeneration>
        );

        // Durable metering and auto-resume share the daemon data directory but
        // own a separate SQLite file so ledger writes never block the journal.
        let meter = Arc::new(
            rein_meter::MeterHub::open(self.config.meter_db_path())
                .await
                .map_err(|error| {
                    store_open_error("The usage ledger", self.config.meter_db_path(), &error)
                })?,
        );
        manager.set_meter(Arc::clone(&meter));
        let supervisor_recovery = SubagentManager::read_recovery(&manager, &self.config.data_dir)
            .await
            .map_err(|error| anyhow::anyhow!("read the subagent supervisor: {error}"))?;
        manager.resync_meter_state().await;
        // A price saved just before the daemon stopped may not have reached
        // every thread's cost yet; finish that before clients read them.
        manager.resume_pending_reprice().await;
        // The ticker starts once Workflows is open (below), never before the
        // resync: a fire checks that the thread's record names the schedule
        // before claiming it, and a record that has not learned its ledger
        // schedule would leave that attempt consumed without a delivery.

        startup.finish(&manager, &projects, &fs).await;
        manager.set_snapshot_store(fs.snapshots());
        // Turn snapshots past the retention are removed a few minutes after
        // start and once a day (ADR-123).
        crate::fs::snapshots::spawn_pruner(fs.snapshots(), manager.protected_snapshot_ids());
        // An interrupted restore is finished or rolled back here. A journal
        // that cannot be read is reported on its thread and kept on disk; it
        // never stops the daemon from starting.
        if let Err(error) = manager.recover_restores_before(Some(deadline)).await {
            tracing::error!(%error, "could not finish the interrupted file restores");
        }
        project_folders.attach_projects(Arc::clone(&projects));
        // New chats go in `<managed root>/chats`, so they follow the "Cloned
        // repositories" setting; the root is read at each chat's start.
        manager.set_managed_root({
            let projects = Arc::clone(&projects);
            Arc::new(move || projects.managed_root())
        });

        let forge = ForgeService::open(&self.config.data_dir)
            .map_err(|error| anyhow::anyhow!("open the forge service: {error}"))?;
        // Outside-agent grants are opened before the PR watch: a watch wakes
        // through the same grant check that revocation writes, so the sink and
        // the OAuth endpoint must read one store.
        let oauth = Arc::new(
            crate::mcp_server::OAuthStore::open(&self.config.data_dir)
                .map_err(|error| anyhow::anyhow!("open outside-agent grants: {error}"))?,
        );
        // Imports read the harnesses' own transcripts and turn selected
        // conversations into ordinary threads on this daemon.
        let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"));
        let import = Arc::new(match self.harness_homes.clone() {
            Some((claude, codex)) => crate::import::ImportService::with_homes(
                Arc::clone(&journal),
                Arc::clone(&projects),
                Arc::clone(&manager),
                hosts.local_id().clone(),
                home,
                claude,
                codex,
            ),
            None => crate::import::ImportService::open(
                Arc::clone(&journal),
                Arc::clone(&projects),
                Arc::clone(&manager),
                hosts.local_id().clone(),
                home,
            ),
        });
        // A harness subagent's transcript is read where the import reads
        // that harness's conversations (ADR-156).
        manager.set_harness_homes(
            [
                rein_protocol::HarnessKind::ClaudeCode,
                rein_protocol::HarnessKind::Codex,
            ]
            .into_iter()
            .filter_map(|kind| Some((kind, import.harness_home(kind)?.to_path_buf()))),
        );
        let pr_links = crate::pr_links::PrLinkService::new(
            Arc::clone(&journal),
            self.pr_source.unwrap_or_else(|| {
                Arc::new(crate::pr_links::ForgePrSource::new(Arc::clone(&forge)))
            }),
            Arc::new(crate::pr_links::ThreadWakeSink::new(
                Arc::clone(&manager),
                Arc::clone(&oauth),
            )),
        );
        // Watches outlive the daemon; load the ones the journal holds before
        // the poll loop starts, so a restart neither drops them nor loses the
        // grants they were created under.
        pr_links.restore_watches().await;
        // Settling stops a thread's watches, and the auto-settle sweep reads
        // its links (a watch holds settlement; "keep threads with a pull
        // request" holds any linked thread).
        manager.set_settle_hook(Arc::clone(&pr_links) as Arc<dyn crate::threads::SettleHook>);
        manager.set_link_facts_source(
            Arc::clone(&pr_links) as Arc<dyn crate::threads::LinkFactsSource>
        );
        // The first tick can send queued news immediately. Install the
        // watch and account checks before starting it.
        pr_links.start();
        let app_appearance = crate::app_appearance::AppAppearanceService::new();
        let home_widgets = Arc::new(crate::home_widgets::HomeWidgetStore::open(
            &self.config.data_dir,
        ));
        let local_speech = Arc::new(crate::local_speech::LocalSpeechService::open(
            &self.config.data_dir,
        )?);
        let linear = match self.linear_endpoint.as_deref() {
            Some(endpoint) => {
                crate::linear::LinearService::open_with_endpoint(&self.config.data_dir, endpoint)
            }
            None => crate::linear::LinearService::open(&self.config.data_dir),
        }
        .map_err(|error| anyhow::anyhow!("open the Linear service: {error}"))?;
        let jira = crate::jira::JiraService::open(&self.config.data_dir)
            .map_err(|error| anyhow::anyhow!("open the Jira service: {error}"))?;
        let issue_links = crate::issue_links::IssueLinkService::new(
            journal,
            Arc::new(
                crate::issue_links::TrackerIssueSource::new(
                    Arc::clone(&forge),
                    Arc::clone(&linear),
                )
                .with_jira(Arc::clone(&jira)),
            ),
            Arc::new(crate::issue_links::ThreadTitleSink::new(Arc::clone(
                &manager,
            ))),
        );

        let tokens = TokenStore::new(&self.config.data_dir);
        // Provision on first serve so a client has a token to read.
        let _ = tokens.load_or_create()?;

        // One identity serves the Noise listener and every pairing payload, so a
        // device is the same device on every path. Connect requests are signed
        // with a separate key that can be replaced if connect revokes it.
        let identity = load_or_create(&FileKeyStore::new(self.config.transport_identity_path()))
            .map_err(|error| anyhow::anyhow!("load the transport identity: {error}"))?;
        let proof_key = crate::remote::ProofKey::load(
            self.config.connect_identity_path(),
            &self.config.transport_identity_path(),
        )?;

        // A signed-in daemon loads its connect session before deciding whether
        // the secure listener is needed: remote access implies `/secure`.
        let devices = self
            .devices
            .clone()
            .unwrap_or_else(|| Arc::new(DeviceRegistry::open(self.config.devices_path())));
        let connect = Arc::new(crate::remote::ConnectClient::new(
            &self.config.data_dir,
            identity.clone(),
            proof_key,
        )?);
        let remote = RemoteState::with_client(
            &self.config.data_dir,
            Arc::clone(&connect),
            Arc::clone(&devices),
        );
        // The relay connector and its companions follow this client's stored
        // session, so they run whether or not the daemon was signed in at
        // start (ADR-090).
        let connect_client = Arc::clone(&connect);
        let owner_client = Arc::clone(&connect);
        let here_client = Arc::clone(&connect);

        // The skill registry lives beside the journal and is shared by every
        // client of this daemon. Skills always get the connect client, signed
        // in or not: it re-reads the stored session before each sync, so a
        // `reind login` after the daemon started is seen without a restart.
        let sync_api: Option<Arc<dyn rein_skills::SkillSyncApi>> =
            Some(connect as Arc<dyn rein_skills::SkillSyncApi>);
        // The catalog's policy, so a skill is placed for the harnesses that
        // run here and a pinned one counts by its pin, on PATH or not.
        let skill_access =
            crate::managed_policy::providers::skill_access(&managed_policy, &managed_programs);
        let skills = match &self.skills_home {
            SkillsHome::User => {
                rein_skills::SkillsService::open_managed(
                    &self.config.data_dir,
                    hosts.local_id(),
                    sync_api,
                    &skill_access,
                )
                .await
            }
            SkillsHome::Sandbox => {
                rein_skills::SkillsService::open_sandbox_managed(
                    &self.config.data_dir,
                    hosts.local_id(),
                    sync_api,
                    &self.config.data_dir.join("skills").join("home"),
                    &skill_access,
                )
                .await
            }
            SkillsHome::At(home) => {
                rein_skills::SkillsService::open_sandbox_managed(
                    &self.config.data_dir,
                    hosts.local_id(),
                    sync_api,
                    home,
                    &skill_access,
                )
                .await
            }
        };
        let skills =
            Arc::new(skills.map_err(|error| anyhow::anyhow!("open the skill registry: {error}"))?);

        let secure = match self.secure {
            Some(service) => Some(service),
            None => Some(secure_from_env(identity.clone())?),
        };

        // The connect grants belong to the session the daemon holds: a new
        // one (another account, a sign-out) drops the previous one's devices
        // the moment it is stored (ADR-097).
        crate::remote::follow_connect_owner(&owner_client, &devices, secure.clone());
        // Skill sync belongs to one Connect session: another one (a sign-in,
        // a sign-out, another account) starts it over at once (ADR-135).
        // The observer runs while the client stores the session, so it only
        // wakes the sync loop, which reads the session itself.
        {
            let skills = Arc::clone(&skills);
            owner_client.observe_identity(Arc::new(move |_| skills.session_moved()));
        }

        if let Some(service) = &secure {
            // The registry is the only source of authorisation, so the
            // transport allowlist is rebuilt from it. Only entries whose
            // authoritative source has verified them this run are admitted: a
            // connect-managed key waits for the first snapshot (or, for a peer
            // daemon, the first peer report), so a device revoked while the
            // daemon could not reach connect is not let in by a restart.
            let admitted: std::collections::HashSet<_> =
                devices.admitted_keys().into_iter().collect();
            for key in &admitted {
                service.allow(*key);
            }
            // Pending and not-yet-verified entries are still recorded; only a
            // key with no entry at all means the allowlist is stale.
            let registered: std::collections::HashSet<_> = devices.keys().into_iter().collect();
            match rein_transport::keys::read_allowlist(&self.config.allowlist_path()) {
                Ok(keys) => {
                    let orphaned = keys.iter().filter(|key| !registered.contains(*key)).count();
                    if orphaned > 0 {
                        tracing::warn!(
                            orphaned,
                            "ignoring paired devices with no recorded authorisation; pair them again"
                        );
                    }
                }
                Err(error) => tracing::debug!(%error, "no legacy allowlist to compare"),
            }
            service.set_allowlist_path(self.config.allowlist_path());
            // A device that pairs through the one-time secret gets the scopes
            // the pairing was armed with, recorded before it is allowed.
            let registry = Arc::clone(&devices);
            service.set_pairing_hook(Arc::new(move |key| {
                registry.complete_direct(key).map_err(|error| {
                    tracing::warn!(%error, "could not record a direct pairing");
                    error.to_string()
                })
            }));
            // Invalidate the durable pairing file the moment its secret is
            // consumed, before the device is authorised: a restart must never
            // re-arm a used QR. A failure here refuses the pairing, so the PSK
            // stays closed and a restart still cannot re-arm it through this
            // handshake.
            let pairing_dir = self.config.data_dir.clone();
            service.set_psk_consumed_hook(Arc::new(move |psk| {
                match invalidate_direct_pairing(&pairing_dir, &psk) {
                    Ok(true) => {
                        tracing::info!("deleted the consumed direct pairing file");
                        Ok(())
                    }
                    Ok(false) => Ok(()),
                    Err(error) => Err(error.to_string()),
                }
            }));
            tracing::info!(
                devices = service.allowed_devices().len(),
                "secure transport enabled"
            );
        }

        // Without an injected gate the service installs its own approval gate,
        // which raises a card and waits for the owner.
        let gate = self.mcp_gate.clone();
        let mcp = match self.mcp {
            Some(mcp) => mcp,
            None => Arc::new(
                McpService::open(
                    &self.config,
                    hosts.local_id().clone(),
                    remote.as_ref().map(|remote| Arc::clone(&remote.audit)),
                    gate,
                )
                .await?,
            ),
        };
        mcp.set_devices(Arc::clone(&devices));
        mcp.peers().attach_devices(Arc::clone(&devices));
        // MCP servers sync between the account's machines with their secret
        // values sealed to each machine's Noise key (ADR-136), over the same
        // connect client and session rules as skills: another session starts
        // it over at once.
        match mcp
            .start_sync(
                Arc::clone(&owner_client) as Arc<dyn rein_mcp::sync::McpSyncApi>,
                *identity.noise_secret(),
            )
            .await
        {
            Ok(sync) => owner_client.observe_identity(Arc::new(move |_| sync.session_moved())),
            Err(error) => {
                tracing::warn!(%error, "MCP sync could not start; servers stay on this machine")
            }
        }
        // Peer daemons are admitted on, and revoked from, the same transport
        // that serves `/secure-mcp`.
        if let Some(service) = &secure {
            mcp.peers().attach_secure(Arc::clone(service));
        }
        // The endpoint is unknown until `bind`; until then `prepare` returns
        // `None` and a session starts without MCP rather than with a bogus URL.
        manager.set_mcp_provider(Arc::clone(&mcp) as Arc<dyn McpSessionProvider>);
        // A request is bound to the turn that was running when it arrived, so
        // work it asks for (a watch, a delegated child) inherits that turn's
        // grant even if another turn starts while the tool is still setting up.
        mcp.http_state()
            .set_tool_admission(Arc::new(ThreadToolAdmission(Arc::clone(&manager))));

        // rein's own tools for the agents it runs act on the calling thread
        // (ADR-046); the hub's per-session token names that thread.
        let agent_tool_settings = Arc::new(
            crate::mcp_server::AgentToolSettingsStore::open_managed(
                &self.config.data_dir,
                hosts.local_id().clone(),
                &managed_policy,
            )
            .map_err(|error| anyhow::anyhow!("open the rein tool switches: {error}"))?,
        );
        mcp.set_agent_tools(Arc::clone(&agent_tool_settings));
        // One redactor for both seats: rein's own tools and the outside tools
        // answer with the same redacted title, and one token store feeds it.
        let redactor = Arc::new(crate::mcp_server::Redactor::new());
        // Titles are cleaned at the source, before the 80-character cut.
        manager.set_redactor(Arc::clone(&redactor));
        // A value an agent got from a secret card is removed from the
        // transcript and from outside reads (ADR-151).
        redactor.set_delivered(secret_requests.delivered());
        // A thread waits on its scheduled wake-ups (ADR-078).
        manager.set_wakeup_source(Arc::clone(&schedules) as Arc<dyn crate::threads::WakeupSource>);
        // Outside agents connect through OAuth to `/mcp`; they never
        // see the person's own upstream servers.
        let outside = Arc::new(crate::mcp_server::OutsideAgents::new(
            oauth,
            Arc::clone(&manager),
            Arc::clone(&projects),
            Arc::clone(&hosts),
            Arc::clone(&proxy),
            Arc::clone(&redactor),
            hosts.local_id().clone(),
        ));
        mcp.set_outside_agents(Arc::clone(&outside));

        // Cross-harness memory (ADR-085): its own SQLite file beside the
        // journal, so a memory write never blocks a thread write. It is a
        // Labs feature, off by default; the store opens either way so export,
        // stats and delete-all work while it is off.
        let host_label = hosts
            .summaries()
            .into_iter()
            .find(|summary| summary.host_id == hosts.local_id())
            .map(|summary| summary.name)
            .unwrap_or_default();
        let memory = match crate::memory::MemoryService::open(
            &self.config.data_dir,
            Arc::clone(&manager),
            Some(Arc::clone(&projects)),
            hosts.local_id().clone(),
            host_label,
        )
        .await
        {
            Ok(memory) => Arc::new(memory),
            Err(error) => {
                // A newer rein's migration is a typed reason the desktop app
                // shows, not a crash to restart (ADR-220).
                let path = self.config.data_dir.join(crate::memory::DB_FILE);
                let known = rein_memory::store::migration_versions();
                return Err(
                    match crate::data_compat::newer_applied(&path, &known).await {
                        Some(version) => anyhow::Error::new(crate::data_compat::NewerData {
                            store: "Memory (memory.db)",
                            version,
                        }),
                        None => store_open_error("Memory", path.clone(), &error),
                    },
                );
            }
        };
        manager
            .set_memory_source(Arc::clone(&memory) as Arc<dyn crate::memory::MemoryContextSource>);
        mcp.hub()
            .register_provider(Arc::new(crate::memory::tools::MemoryToolsProvider::new(
                Arc::clone(&memory),
                Arc::clone(&agent_tool_settings),
                hosts.local_id().clone(),
            )));
        outside.set_memory(Arc::clone(&memory));
        // Live secret values refuse memory writes and hold notes back
        // (ADR-240).
        memory.set_live_secrets(Arc::clone(&redactor) as Arc<dyn rein_core::secrets::LiveSecrets>);
        memory.start();

        // The person's instruction layers (ADR-242) live in memory.db and are
        // read whether or not memory is switched on.
        let instructions = Arc::new(
            crate::instructions::InstructionService::open(
                rein_memory::layers::LayerStore::new(memory.store().clone()),
                hosts.local_id().as_str().to_owned(),
            )
            .await,
        );
        // While memory is on, rein core carries its memory section (ADR-243).
        {
            let memory = Arc::clone(&memory);
            instructions.set_memory_switch(Arc::new(move || memory.enabled()));
        }
        // While compaction checkpoints are on, rein core says how to recover
        // what a compaction dropped (ADR-245).
        {
            let compaction = Arc::clone(&compaction_settings);
            instructions.set_recall_switch(Arc::new(move || compaction.get().checkpoints));
        }
        manager.set_instructions(Arc::clone(&instructions));

        // Vault sync (ADR-249): notes, project records and instruction layers
        // kept the same on every computer the person trusts, sealed under the
        // account vault key. It follows the stored Connect session, like MCP
        // sync, and trusts the computers the person confirmed there.
        let vault = crate::vault::VaultService::new(
            memory.store().clone(),
            Arc::clone(&owner_client) as Arc<dyn crate::vault::VaultApi>,
            *identity.noise_secret(),
            crate::vault::key_stores(&self.config.data_dir),
            {
                let memory = Arc::clone(&memory);
                Arc::new(move || memory.enabled())
            },
            Some(mcp.registry_pool()),
        );
        {
            // A pulled layer or project record reaches composition at once.
            let instructions = Arc::clone(&instructions);
            vault.set_layers_changed(Arc::new(move || {
                let instructions = Arc::clone(&instructions);
                tokio::spawn(async move {
                    instructions.reload_layers().await;
                    instructions.forget_projects();
                });
            }));
        }
        {
            let vault = Arc::clone(&vault);
            owner_client.observe_identity(Arc::new(move |_| vault.session_moved()));
        }
        vault.start();

        // Agents using a desktop app's built-in browser (ADR-148): the tools
        // list only while Labs → Agent browser access is on.
        let browser_agent =
            crate::browser_agent::BrowserAgentService::new(self.config.data_dir.clone());
        // The computer's own browser, for when no desktop app has one
        // (ADR-283): off by default, and nothing runs until a tab opens.
        let server_browser = crate::server_browser::ServerBrowserService::new(
            &self.config.data_dir,
            crate::server_browser::chrome::Env::from_process(),
            Arc::clone(&browser_agent),
            Arc::clone(&blobs),
        );
        mcp.hub().register_provider(Arc::new(
            crate::browser_agent::BrowserToolsProvider::new(
                Arc::clone(&browser_agent),
                Arc::clone(&agent_tool_settings),
                hosts.local_id().clone(),
            )
            .with_attachments(Arc::clone(&blobs))
            .with_server_browser(Arc::clone(&server_browser)),
        ));

        // Pages agents check and show in their threads (ADR-277).
        mcp.hub()
            .register_provider(Arc::new(crate::html_tools::HtmlToolsProvider::new(
                Arc::clone(&manager) as Arc<dyn crate::html_tools::ThreadFolders>,
                &self.config.data_dir,
                Arc::clone(&agent_tool_settings),
                Arc::clone(&redactor),
                hosts.local_id().clone(),
            )));

        // Simulators, emulators and Android phones (ADR-153): a Labs
        // feature, off by default. Its agent tools are listed only while
        // both of its switches are on.
        let device_hub = crate::devices::DeviceService::new(
            &self.config.data_dir,
            crate::devices::toolchain::ToolEnv::from_process(),
            crate::devices::Timing::default(),
        );
        mcp.hub()
            .register_provider(Arc::new(crate::devices::tools::DeviceToolsProvider::new(
                Arc::clone(&device_hub),
                Arc::clone(&agent_tool_settings),
                hosts.local_id().clone(),
            )));

        // Delegation rides the same hub and namespace as the diagnostic tools;
        // each session's bearer token scopes a call to its own thread.
        let subagents = Arc::new(
            SubagentManager::open_prepared(
                Arc::clone(&manager),
                Arc::clone(&catalog),
                self.config.data_dir.clone(),
                self.subagent_options,
                supervisor_recovery,
            )
            .await
            .map_err(|error| anyhow::anyhow!("open the subagent supervisor: {error}"))?,
        );
        mcp.hub()
            .register_provider(Arc::new(SubagentProvider::new(Arc::clone(&subagents))));
        // A subagent can run on another of the account's computers, and
        // theirs here (ADR-157): this side picks the child's folder from its
        // projects and serves peers on `/secure-mcp`.
        subagents.set_projects(Arc::clone(&projects));
        // A child can run on one of the configured ACP agents.
        subagents.set_agents(Arc::clone(&acp_agents));
        // Agents on two computers that both allow thread coordination can
        // list each other's threads over the same route. The switch is read
        // on every request.
        subagents.set_thread_listing(crate::subagents::ThreadListing {
            settings: Arc::clone(&agent_tool_settings),
            redactor: Arc::clone(&redactor),
            host: hosts.local_id().clone(),
        });
        let here_hosts = Arc::clone(&hosts);
        subagents.set_here(crate::subagents::Here {
            name: Arc::new(move || here_hosts.computer_name()),
            machine_id: Arc::new(move || here_client.machine_id()),
        });
        mcp.set_subagent_peers(crate::subagents::PeerSubagents::new((*subagents).clone()));
        subagents.start();

        // Worktrees rein made, plus the ones threads and their harnesses use.
        let worktrees = Arc::new(
            crate::worktrees::WorktreeTracker::open(
                Arc::clone(&manager),
                Arc::clone(&subagents),
                self.config.data_dir.clone(),
            )
            .await
            .map_err(|error| anyhow::anyhow!("open the worktree tracker: {error}"))?,
        );
        worktrees.set_schedule_service(Arc::clone(&schedules));
        worktrees.set_settings(Arc::clone(&worktree_settings));
        worktrees.set_project_config(Arc::clone(&project_config));
        worktrees.set_terminals(Arc::clone(&terminals));
        worktrees.start_cleanup(crate::worktrees::cleanup::CleanupServices {
            creator: Arc::clone(&worktree_creator),
            projects: Arc::clone(&projects),
            merged: Arc::clone(&pr_links) as Arc<dyn crate::worktrees::cleanup::MergedWork>,
        });
        // A worktree checked out again (ADR-264): its folder may have been
        // missing when the roots were authorised above, and the clear that
        // removed it forgot its row.
        manager.set_worktree_restored({
            let fs = Arc::clone(&fs);
            let worktrees = Arc::downgrade(&worktrees);
            Arc::new(
                move |thread_id: rein_protocol::ThreadId,
                      checkout: crate::journal::ThreadCheckout| {
                    let path = Path::new(&checkout.path);
                    if path.is_dir()
                        && let Err(error) = fs.allow_root(path)
                    {
                        tracing::warn!(path = %path.display(), %error, "IDE root not authorised");
                    }
                    let Some(worktrees) = worktrees.upgrade() else {
                        return;
                    };
                    tokio::spawn(async move {
                        worktrees.record_checkout(&thread_id, &checkout).await;
                        worktrees.invalidate_listing();
                    });
                },
            )
        });

        // Durable workflows (ADR-152): definitions in `<data dir>/workflows`,
        // runs in their own `workflows.db`. A Labs feature, off by default;
        // the service opens either way so the page can show the folder.
        let workflows = Arc::new(
            crate::workflows::WorkflowService::open(
                &self.config.data_dir,
                Arc::new(
                    crate::workflows::ManagerAgentHost::new(
                        Arc::clone(&manager),
                        hosts.local_id().clone(),
                    )
                    .with_computers(Arc::clone(&subagents)),
                ),
                Arc::new(crate::threads::SystemClock),
            )
            .await
            .map_err(|error| {
                store_open_error(
                    "The workflow store",
                    self.config.data_dir.join("workflows.db"),
                    &error,
                )
            })?,
        );
        let agent_tools = Arc::new(
            crate::mcp_server::AgentToolsProvider::new(
                Arc::clone(&manager),
                Arc::clone(&pr_links),
                Arc::clone(&forge),
                Arc::clone(&agent_tool_settings),
                Arc::clone(&redactor),
                hosts.local_id().clone(),
            )
            .with_attachments(Arc::clone(&blobs))
            .with_appearance(Arc::clone(&app_appearance))
            .with_home_widgets(Arc::clone(&home_widgets))
            .with_issue_trackers(Arc::clone(&linear), Arc::clone(&issue_links))
            .with_workflows(Arc::clone(&workflows))
            .with_project_services(Arc::clone(&project_config), Arc::clone(&import))
            .with_environment(crate::mcp_server::agent_tools::EnvironmentServices::new(
                self.config.data_dir.clone(),
                Arc::clone(&hosts),
                Arc::clone(&machine_appearance),
                Arc::clone(&worktree_settings),
                Arc::clone(&connect_client),
                mcp.peers(),
                &mcp.hub(),
                mcp.approval_gate(),
            ))
            .with_coordination(
                Arc::clone(&projects),
                Arc::clone(&subagents),
                Arc::clone(&fs),
                Arc::clone(&worktrees),
            )
            .with_council(Arc::clone(&text_generation))
            .with_schedules(Arc::clone(&schedules))
            .with_secret_requests(Arc::clone(&secret_requests)),
        );
        manager.set_private_cards(Arc::downgrade(&agent_tools));
        mcp.hub().register_provider(agent_tools);

        worktrees.start();
        schedules.start();

        // The ticker fires due auto-resumes, so it starts only once a
        // cancelled run's turn has been held: an auto-resume that turn left
        // armed across the restart is cancelled before the first tick, and
        // its restart mark dropped before any continuation (ADR-152).
        workflows.set_forge_events(
            Arc::new(crate::workflows::ForgeEventSource::new(Arc::clone(&forge))),
            Arc::clone(&issue_links) as Arc<dyn crate::workflows::IssueAttacher>,
        );
        workflows.start_ticker_after_held_turns(&manager).await;
        workflows.start();

        let harness_versions = Arc::new(
            crate::harness_versions::HarnessVersionService::new(
                Arc::clone(&catalog),
                self.harness_registry
                    .unwrap_or_else(|| Arc::new(rein_harness::NpmRegistry::new())),
                self.update_runner
                    .unwrap_or_else(|| Arc::new(rein_harness::ProcessUpdateRunner)),
                Arc::clone(&manager) as Arc<dyn crate::harness_versions::TurnBusy>,
            )
            .with_data_dir(self.config.data_dir.clone()),
        );
        // A session start waits while an update replaces its CLI (ADR-227).
        manager.set_update_gate(harness_versions.update_gate());

        let harness_commands = Arc::new(crate::harness_commands::HarnessCommandService::new(
            Arc::clone(&catalog),
        ));
        let harness_models = Arc::new(crate::harness_models::HarnessModelService::new(
            Arc::clone(&catalog),
            Some(Arc::clone(&proxy)),
            Some(Arc::clone(&acp_agents) as Arc<dyn crate::harness_models::AgentModelSource>),
            Some(
                self.config
                    .data_dir
                    .join(crate::harness_models::MODELS_FILE),
            ),
        ));
        manager.set_reported_efforts(
            Arc::clone(&harness_models) as Arc<dyn crate::threads::ReportedEfforts>
        );
        subagents.set_models(Arc::clone(&harness_models));
        // How long an agent process may sit idle before it is ended and
        // resumed on the next message (ADR-123).
        manager.set_idle_session_timeout(crate::config::idle_session_timeout(
            std::env::var(crate::config::IDLE_SESSION_ENV)
                .ok()
                .as_deref(),
        ));
        // Installing and signing in harnesses from the Welcome page (ADR-116).
        // Its installs share the machine's slot and restart count with
        // harness updates (ADR-161).
        let harness_setup = Arc::new(
            crate::harness_setup::HarnessSetupService::new(
                Arc::clone(&catalog),
                Arc::new(crate::harness_setup::ProcessSetupRunner),
                Arc::new(crate::harness_setup::DaemonSetupChanged {
                    versions: Arc::clone(&harness_versions),
                    models: Arc::clone(&harness_models),
                    hosts: Arc::clone(&hosts),
                }),
            )
            .with_machine_installs(harness_versions.machine_installs()),
        );
        let account_limits = crate::account_limits::AccountLimitService::new(
            Arc::clone(&catalog),
            Arc::clone(&hosts),
            Arc::clone(&proxy),
            crate::account_limits::settings::AccountLimitsSettingsStore::open(
                &self.config.data_dir,
            ),
            remote.as_ref().map(|remote| {
                Arc::clone(&remote.client) as Arc<dyn crate::account_limits::remote::RemoteLimits>
            }),
        );

        // Suggested prompts stop near an account's limit (ADR-143).
        manager.set_limit_gauge(
            Arc::clone(&account_limits) as Arc<dyn crate::threads::AccountLimitGauge>
        );

        // Updating this machine from another rein (ADR-095).
        // A restart stops running turns and harness installs (ADR-138).
        let host_updates = crate::host_update::HostUpdateService::production(
            &self.config.data_dir,
            &managed_policy,
            Arc::new(crate::host_update::RestartWork {
                turns: Arc::clone(&manager) as Arc<dyn crate::host_update::ActiveTurns>,
                installs: harness_versions.machine_installs(),
                terminals: {
                    let terminals = Arc::clone(&terminals);
                    Arc::new(move || terminals.running_count())
                },
            }),
        )
        .await;

        let relay_dialer = Arc::new(crate::remote::RelayDialer::new());
        let alert_settings = Arc::new(crate::alerts::AgentAlertSettingsStore::open(
            &self.config.data_dir,
        ));
        let publisher = Arc::clone(&relay_dialer) as Arc<dyn crate::alerts::ActivityPublisher>;
        let alerts = Arc::new(
            crate::alerts::AgentAlertService::new(
                alert_settings,
                Some(Arc::clone(&manager) as Arc<dyn crate::alerts::ThreadLookup>),
                publisher,
                Some(crate::alerts::WorktreeRoots::configured(
                    Arc::clone(&worktree_settings),
                    self.config.data_dir.clone(),
                )),
            )
            .with_hosts(Arc::clone(&hosts)),
        );

        // Give fast/in-memory harness probes a brief grace to finish before
        // returning; slow real CLIs continue in the background and push their
        // results via `hosts.changes` (ADR-178).
        if tokio::time::timeout(HARNESS_DETECTION_GRACE, harness_detection)
            .await
            .is_err()
        {
            tracing::info!(
                grace_ms = HARNESS_DETECTION_GRACE.as_millis() as u64,
                "harness detection continuing in background; clients will update as probes finish"
            );
        }

        Ok(Daemon {
            config: self.config,
            _data_lock: data_lock,
            acp_agents,
            harness_versions,
            harness_setup,
            harness_models,
            harness_commands,
            account_limits,
            host_updates,
            projects,
            project_actions,
            import,
            manager,
            subagents,
            worktrees,
            worktree_creator,
            worktree_settings,
            rewind_settings,
            git_settings,
            machine_appearance,
            secret_requests,
            hosts,
            terminals,
            blobs,
            tokens,
            fs,
            forge,
            pr_links,
            app_appearance,
            home_widgets,
            local_speech,
            project_folders,
            linear,
            jira,
            issue_links,
            skills,
            secure,
            remote,
            connect: connect_client,
            devices,
            mcp,
            outside,
            relay_dialer,
            alerts,
            proxy,
            meter,
            network_access_enabled,
            managed_policy,
            text_generation,
            guest,
            schedules,
            memory,
            instructions,
            vault,
            workflows,
            browser_agent,
            server_browser,
            device_hub,
        })
    }
}

/// A built daemon that has not bound sockets yet.
pub struct Daemon {
    config: Config,
    _data_lock: DataDirLock,
    manager: Arc<ThreadManager>,
    subagents: Arc<SubagentManager>,
    worktrees: Arc<crate::worktrees::WorktreeTracker>,
    /// Waits for a create's rollback when the daemon stops.
    worktree_creator: Arc<crate::worktrees::create::WorktreeCreator>,
    worktree_settings: Arc<crate::worktrees::settings::WorktreeSettingsStore>,
    rewind_settings: Arc<crate::rewind::RewindSettingsStore>,
    git_settings: Arc<crate::git_settings::GitSettingsStore>,
    machine_appearance: Arc<crate::machine_appearance::MachineAppearanceStore>,
    secret_requests: Arc<crate::secret_requests::SecretRequests>,
    hosts: Arc<HostInventory>,
    terminals: Arc<TerminalManager>,
    blobs: Arc<BlobStore>,
    tokens: TokenStore,
    fs: Arc<FsService>,
    forge: Arc<ForgeService>,
    pr_links: Arc<crate::pr_links::PrLinkService>,
    app_appearance: Arc<crate::app_appearance::AppAppearanceService>,
    home_widgets: Arc<crate::home_widgets::HomeWidgetStore>,
    local_speech: Arc<crate::local_speech::LocalSpeechService>,
    project_folders: Arc<crate::project_folders::ProjectFolderService>,
    linear: Arc<crate::linear::LinearService>,
    jira: Arc<crate::jira::JiraService>,
    issue_links: Arc<crate::issue_links::IssueLinkService>,
    skills: Arc<rein_skills::SkillsService>,
    secure: Option<Arc<SecureService>>,
    remote: Option<Arc<RemoteState>>,
    /// The connect client, signed in or not: the relay connector, presence
    /// and usage sync follow its stored session.
    connect: Arc<ConnectClient>,
    devices: Arc<DeviceRegistry>,
    mcp: Arc<McpService>,
    /// Outside-agent OAuth and its MCP endpoint.
    outside: Arc<crate::mcp_server::OutsideAgents>,
    /// Multiplexes peer MCP sessions over the daemon's one relay socket.
    relay_dialer: Arc<crate::remote::RelayDialer>,
    /// Publishes phone alerts while the setting is on (ADR-051).
    alerts: Arc<crate::alerts::AgentAlertService>,
    proxy: Arc<rein_proxy::ProxyService>,
    meter: Arc<rein_meter::MeterHub>,
    harness_versions: Arc<crate::harness_versions::HarnessVersionService>,
    harness_setup: Arc<crate::harness_setup::HarnessSetupService>,
    harness_models: Arc<crate::harness_models::HarnessModelService>,
    harness_commands: Arc<crate::harness_commands::HarnessCommandService>,
    account_limits: Arc<crate::account_limits::AccountLimitService>,
    /// Updates of this machine asked for from another rein (ADR-095).
    host_updates: Arc<crate::host_update::HostUpdateService>,
    acp_agents: Arc<crate::acp_agents::AcpAgentService>,
    projects: Arc<crate::projects::ProjectService>,
    project_actions: Arc<crate::project_config::ProjectActions>,
    import: Arc<crate::import::ImportService>,
    text_generation: Arc<crate::text_generation::TextGenerationService>,
    guest: Arc<crate::guest::GuestService>,
    schedules: Arc<ScheduleService>,
    /// Cross-harness memory (ADR-085).
    memory: Arc<crate::memory::MemoryService>,
    /// The person's instruction layers (ADR-242).
    instructions: Arc<crate::instructions::InstructionService>,
    /// Vault sync of memory, projects and instructions (ADR-249).
    vault: Arc<crate::vault::VaultService>,
    /// Durable workflows (ADR-152).
    workflows: Arc<crate::workflows::WorkflowService>,
    /// Agents using a desktop app's built-in browser (ADR-148).
    browser_agent: Arc<crate::browser_agent::BrowserAgentService>,
    /// The browser on this computer itself (ADR-283).
    server_browser: Arc<crate::server_browser::ServerBrowserService>,
    /// Simulators, emulators and Android phones (ADR-153).
    device_hub: Arc<crate::devices::DeviceService>,
    /// The network-listener setting resolved at build time.
    network_access_enabled: bool,
    /// What this computer's administrator set.
    managed_policy: Arc<rein_managed_policy::ManagedPolicy>,
}

/// The OAuth store as the thread manager's grant authority.
struct OAuthGrantAuthority(Arc<crate::mcp_server::OutsideAgents>);

impl crate::threads::GrantAuthority for OAuthGrantAuthority {
    fn family_is_live(&self, family: &str) -> bool {
        self.0.store().grant_is_live(family)
    }

    fn begin_delivery(&self, family: &str) -> Option<crate::threads::GrantWrite> {
        self.0
            .store()
            .begin_delivery(family)
            .map(|ticket| crate::threads::GrantWrite::tracked(Box::new(ticket)))
    }
}

/// Binds each admitted MCP request to the turn that was running then.
struct ThreadToolAdmission(Arc<crate::threads::ThreadManager>);

#[async_trait::async_trait]
impl rein_mcp::provider::ToolAdmissionSource for ThreadToolAdmission {
    async fn admission(
        &self,
        scope: &rein_mcp::session::McpScope,
    ) -> rein_mcp::provider::ToolAdmission {
        let Some(thread_id) = &scope.thread_id else {
            return rein_mcp::provider::ToolAdmission::default();
        };
        // A thread another computer's work started reads that computer's
        // grant between turns too (ADR-157).
        self.0.admission(thread_id).await
    }
}

/// The loopback socket that really serves MCP, from the sockets that bound.
///
/// A listener whose bound address is loopback is used as it is, so `[::1]` stays
/// `[::1]`. A wildcard bind answers this machine on its own port, so its
/// loopback name is advertised. Any other bind has no eligible socket and the
/// caller reports the feature unavailable.
fn mcp_serving_socket(listeners: &[(SocketAddr, server::ListenerKind)]) -> Option<SocketAddr> {
    let mut wildcard = None;
    for (addr, _kind) in listeners {
        if addr.ip().is_loopback() {
            return Some(*addr);
        }
        if addr.ip().is_unspecified() && wildcard.is_none() {
            wildcard = Some(*addr);
        }
    }
    wildcard.map(|addr| {
        let ip = if addr.is_ipv6() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        SocketAddr::new(ip, addr.port())
    })
}

/// The loopback socket outside agents may use, from the sockets that bound.
///
/// OAuth finishes only on a loopback listener, so a wildcard bind cannot serve
/// an outside agent even though the hub reaches this machine through it. Only a
/// socket whose listener kind is [`server::ListenerKind::Loopback`] qualifies;
/// any other bind has no eligible socket and the feature reports itself
/// unavailable.
fn outside_serving_socket(listeners: &[(SocketAddr, server::ListenerKind)]) -> Option<SocketAddr> {
    listeners
        .iter()
        .find(|(addr, kind)| *kind == server::ListenerKind::Loopback && addr.ip().is_loopback())
        .map(|(addr, _kind)| *addr)
}

impl Daemon {
    /// Harness model detection and cache (tests and diagnostics).
    pub fn harness_models(&self) -> Arc<crate::harness_models::HarnessModelService> {
        Arc::clone(&self.harness_models)
    }

    /// This machine's harness install admission (tests and diagnostics).
    pub fn harness_installs(&self) -> Arc<crate::harness_versions::MachineInstalls> {
        self.harness_versions.machine_installs()
    }

    /// Remote updates of this machine (ADR-095).
    pub fn host_updates(&self) -> Arc<crate::host_update::HostUpdateService> {
        Arc::clone(&self.host_updates)
    }

    /// Bound configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }
    /// The secure transport service, when enabled.
    pub fn secure(&self) -> Option<Arc<SecureService>> {
        self.secure.clone()
    }

    /// Thread manager handle (tests and diagnostics).
    pub fn manager(&self) -> Arc<ThreadManager> {
        Arc::clone(&self.manager)
    }

    /// The host id this daemon reports for its own machine.
    pub fn local_host(&self) -> rein_protocol::HostId {
        self.hosts.local_id().clone()
    }

    /// Registered projects (tests and diagnostics).
    pub fn projects(&self) -> Arc<crate::projects::ProjectService> {
        Arc::clone(&self.projects)
    }

    /// Subagent supervisor handle (tests and diagnostics).
    pub fn subagents(&self) -> Arc<SubagentManager> {
        Arc::clone(&self.subagents)
    }

    /// Worktree tracker handle (tests and diagnostics).
    pub fn worktrees(&self) -> Arc<crate::worktrees::WorktreeTracker> {
        Arc::clone(&self.worktrees)
    }

    /// Terminal manager handle (tests and diagnostics).
    pub fn terminals(&self) -> Arc<TerminalManager> {
        Arc::clone(&self.terminals)
    }

    /// CLIProxyAPI profile service (tests and diagnostics).
    pub fn proxy(&self) -> Arc<rein_proxy::ProxyService> {
        Arc::clone(&self.proxy)
    }

    /// Skill registry handle (tests and diagnostics).
    pub fn skills(&self) -> Arc<rein_skills::SkillsService> {
        Arc::clone(&self.skills)
    }

    /// MCP hub service handle (tests and diagnostics).
    pub fn mcp(&self) -> Arc<McpService> {
        Arc::clone(&self.mcp)
    }

    /// Durable metering hub (tests and diagnostics).
    pub fn meter(&self) -> Arc<rein_meter::MeterHub> {
        Arc::clone(&self.meter)
    }

    /// Pull request links and watches (tests and diagnostics).
    pub fn pr_links(&self) -> Arc<crate::pr_links::PrLinkService> {
        Arc::clone(&self.pr_links)
    }

    /// Scheduled tasks (tests and diagnostics).
    pub fn schedules(&self) -> Arc<ScheduleService> {
        Arc::clone(&self.schedules)
    }

    /// Cross-harness memory (tests and diagnostics).
    pub fn memory(&self) -> Arc<crate::memory::MemoryService> {
        Arc::clone(&self.memory)
    }

    /// The person's instruction layers (tests and diagnostics).
    pub fn instructions(&self) -> Arc<crate::instructions::InstructionService> {
        Arc::clone(&self.instructions)
    }

    /// Durable workflows (tests and diagnostics).
    pub fn workflows(&self) -> Arc<crate::workflows::WorkflowService> {
        Arc::clone(&self.workflows)
    }

    /// Binds the primary and optional extra listener.
    pub async fn bind(self) -> anyhow::Result<BoundDaemon> {
        // Every durable piece of outside-grant work is re-checked against the
        // OAuth store's live token families when it is delivered.
        self.manager
            .set_grant_authority(Arc::new(OAuthGrantAuthority(Arc::clone(&self.outside))));
        let mut listeners = Vec::new();
        let mut addrs = Vec::new();

        let primary = TcpListener::bind(self.config.bind)
            .await
            .map_err(|error| anyhow::anyhow!("bind {}: {error}", self.config.bind))?;
        let primary_addr = primary.local_addr()?;
        addrs.push(primary_addr);
        // Classified from the address the socket really has, not from which
        // flag named it: a wildcard or LAN bind must not serve OAuth or `/mcp`.
        listeners.push((primary, server::ListenerKind::for_bind(primary_addr)));

        if let Some(extra) = self.config.extra_bind
            && extra != self.config.bind
        {
            let listener = TcpListener::bind(extra)
                .await
                .map_err(|error| anyhow::anyhow!("bind extra address {extra}: {error}"))?;
            addrs.push(listener.local_addr()?);
            listeners.push((listener, server::ListenerKind::ExtraBind));
        }

        // The hub endpoint is served by a socket this machine can reach as
        // loopback. Derive it from the sockets that really bound rather than
        // assuming the primary is `127.0.0.1`: an IPv6 loopback bind answers on
        // `[::1]`, and a wildcard bind answers loopback on its own port while
        // the advertised name stays `127.0.0.1`/`[::1]`. A concrete LAN bind
        // with no loopback socket has no eligible listener, and the features
        // that need one are reported unavailable instead of advertising an
        // address that does not answer.
        let serving = listeners
            .iter()
            .filter_map(|(listener, kind)| listener.local_addr().ok().map(|addr| (addr, *kind)))
            .collect::<Vec<_>>();
        match mcp_serving_socket(&serving) {
            Some(socket) => self.mcp.set_endpoint(format!("http://{socket}/mcp")).await,
            None => {
                tracing::warn!(
                    bind = %self.config.bind,
                    "no loopback socket serves MCP; harness tools are unavailable"
                );
            }
        }
        // Outside agents are stricter than the hub: OAuth finishes only on a
        // loopback listener, so a wildcard or LAN-only bind must not advertise
        // an address whose socket serves no sign-in.
        match outside_serving_socket(&serving) {
            Some(socket) => self.outside.set_base_url(format!("http://{socket}")),
            None => {
                tracing::warn!(
                    bind = %self.config.bind,
                    "no loopback listener serves outside agents; sign-in is unavailable"
                );
            }
        }
        // A thread may quote the person's own access token; an outside agent
        // must never read it back out of `get_thread`.
        self.outside.set_owner_token(&self.tokens);
        // With a secure transport this daemon can reach its peers' shared MCP
        // servers, authenticating as its own daemon key.
        if let Some(service) = &self.secure {
            self.mcp.start_peering(
                service.options().identity.clone(),
                Some(Arc::clone(&self.relay_dialer)),
            );
            // The same peers, key and relay carry subagents to the account's
            // other computers (ADR-157).
            self.subagents.attach_peers(crate::subagents::RemoteDial {
                peers: self.mcp.peers(),
                identity: service.options().identity.clone(),
                relay: Some(Arc::clone(&self.relay_dialer)),
            });
        }

        let hosts = Arc::clone(&self.hosts);
        let remote = self.remote;
        let devices = self.devices;
        let secure = self.secure;
        let mcp = Arc::clone(&self.mcp);
        let outside = Arc::clone(&self.outside);
        let config = self.config.clone();
        let (network, network_commands) = NetworkAccess::new(
            config.data_dir.clone(),
            config.network_port,
            secure.clone(),
            Arc::clone(&devices),
            Arc::clone(&self.managed_policy),
        );
        self.alerts.start().await;
        let uptime = Arc::new(crate::uptime::UptimeTracker::open(&config.data_dir));
        // This machine's load warnings (ADR-140): sampled until the daemon
        // stops, which aborts the sampler with the other background tasks.
        let host_load = Arc::new(crate::host_load::HostLoadService::new());
        let host_load_task = host_load.start(
            Arc::new(ManagerAgents(Arc::clone(&self.manager))),
            Arc::new(crate::host_load::ProjectVolumes {
                data_dir: config.data_dir.clone(),
                projects: Arc::clone(&self.projects),
            }),
        );
        // Agents on two computers that both let them manage computers can read
        // how loaded the other is. The switch is read on every request.
        self.subagents.set_machine_load(Arc::clone(&host_load));
        // The name every device shows for this computer (ADR-141).
        let computer_names =
            crate::computer_name::ComputerNames::load(&config.data_dir, Arc::clone(&hosts));
        let state = AppState {
            active_requests: Arc::default(),
            manager: Arc::clone(&self.manager),
            subagents: Arc::clone(&self.subagents),
            worktrees: Arc::clone(&self.worktrees),
            thread_starts: Arc::default(),
            message_sends: Arc::default(),
            worktree_settings: Arc::clone(&self.worktree_settings),
            rewind_settings: Arc::clone(&self.rewind_settings),
            git_settings: Arc::clone(&self.git_settings),
            machine_appearance: Arc::clone(&self.machine_appearance),
            secret_requests: Arc::clone(&self.secret_requests),
            hosts,
            computer_names: Arc::clone(&computer_names),
            terminals: Arc::clone(&self.terminals),
            blobs: Arc::clone(&self.blobs),
            message_images: Arc::new(crate::message_images::MessageImages::new(
                Arc::clone(&self.manager),
                Arc::clone(&self.blobs),
            )),
            tokens: self.tokens,
            fs: self.fs,
            forge: Arc::clone(&self.forge),
            pr_links: Arc::clone(&self.pr_links),
            app_appearance: Arc::clone(&self.app_appearance),
            home_widgets: Arc::clone(&self.home_widgets),
            local_speech: Arc::clone(&self.local_speech),
            project_folders: Arc::clone(&self.project_folders),
            linear: Arc::clone(&self.linear),
            jira: Arc::clone(&self.jira),
            issue_links: Arc::clone(&self.issue_links),
            skills: Arc::clone(&self.skills),
            secure: secure.clone(),
            remote: remote.as_ref().map(|remote| Arc::clone(&remote.audit)),
            devices: Arc::clone(&devices),
            network: Arc::clone(&network),
            mcp: Arc::clone(&mcp),
            outside: Arc::clone(&outside),
            started: std::time::Instant::now(),
            proxy: Arc::clone(&self.proxy),
            meter: Arc::clone(&self.meter),
            harness_versions: Arc::clone(&self.harness_versions),
            harness_setup: Arc::clone(&self.harness_setup),
            harness_models: Arc::clone(&self.harness_models),
            harness_commands: Arc::clone(&self.harness_commands),
            account_limits: Arc::clone(&self.account_limits),
            host_updates: Arc::clone(&self.host_updates),
            managed_policy: Arc::clone(&self.managed_policy),
            host_load,
            acp_agents: Arc::clone(&self.acp_agents),
            projects: Arc::clone(&self.projects),
            project_actions: Arc::clone(&self.project_actions),
            import: Arc::clone(&self.import),
            text_generation: Arc::clone(&self.text_generation),
            guest: Arc::clone(&self.guest),
            alerts: Arc::clone(&self.alerts),
            relay: Arc::clone(&self.relay_dialer),
            connect_sign_in: crate::remote::ConnectSignIn::new(
                Arc::clone(&self.connect),
                Arc::clone(&self.relay_dialer),
            ),
            schedules: Arc::clone(&self.schedules),
            memory: Arc::clone(&self.memory),
            instructions: Arc::clone(&self.instructions),
            vault: Arc::clone(&self.vault),
            workflows: Arc::clone(&self.workflows),
            device_hub: Arc::clone(&self.device_hub),
            uptime: Arc::clone(&uptime),
            local_servers: {
                let service = crate::local_servers::LocalServerService::new(
                    config.data_dir.clone(),
                    crate::local_servers::daemon_roots(
                        Arc::clone(&self.manager),
                        Arc::clone(&self.terminals),
                    ),
                );
                service.start();
                // The idle reaper keeps a session whose agent server listens
                // (ADR-203).
                self.manager.set_agent_servers(
                    Arc::clone(&service) as Arc<dyn crate::threads::AgentServers>
                );
                // It also ends idle sessions a network change cut off
                // (ADR-251).
                self.manager
                    .set_host_network(Arc::new(crate::host_network::SystemNetwork));
                service
            },
            browser_agent: Arc::clone(&self.browser_agent),
            server_browser: Arc::clone(&self.server_browser),
        };
        // An agent's tab there reaches only the servers its thread started.
        state
            .server_browser
            .start(Arc::clone(&state.local_servers)
                as Arc<dyn crate::server_browser::policy::ThreadPorts>);

        // The network listener serves a restricted router: liveness and the
        // two Noise routes only. Starting it here means `bind()` returns a
        // daemon whose reported state is already the truth.
        network
            .start(
                server::network_router(state.clone()),
                self.network_access_enabled,
                network_commands,
            )
            .await;

        // A guest link without the relay names this machine directly. The
        // daemon has no TLS listener, so a direct link is loopback only: the
        // bearer token must never cross a LAN in plaintext. The share dialog
        // says the link works only on this machine, and Connect is the way to
        // share with a teammate elsewhere. Name the first listener that really
        // serves direct guest routes: a loopback primary, an unspecified bind
        // (which answers loopback on the same port), or a loopback extra bind.
        // A LAN-only daemon has none, and the share dialog must say so instead
        // of handing out a dead link.
        if let Some(base) = addrs
            .iter()
            .find_map(|addr| server::direct_guest_base(*addr))
        {
            self.guest.set_local_base(base);
        }

        let mut remote_tasks = vec![host_load_task];
        // Follows `reind name` and gives rein-connect each rename made here,
        // whenever this computer is signed in (ADR-141).
        remote_tasks.push(tokio::spawn(
            Arc::clone(&computer_names).run(Arc::clone(&self.connect)),
        ));
        // Marks every five minutes this daemon runs, so a client can tell a
        // machine that is usually on from one that is often offline (ADR-115).
        remote_tasks.push(tokio::spawn(Arc::clone(&uptime).run()));
        // A secret card's file lasts a day (ADR-151).
        remote_tasks.push(tokio::spawn({
            let secret_requests = Arc::clone(&self.secret_requests);
            async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(300));
                loop {
                    ticker.tick().await;
                    secret_requests.sweep();
                }
            }
        }));
        // Guest links expire after 24 hours. Sweeping keeps their waiting
        // files from outliving them even when nobody opens the page again.
        remote_tasks.push(tokio::spawn({
            let guest = Arc::clone(&self.guest);
            async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(600));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticker.tick().await;
                    if let Err(error) = guest.sweep_expired().await {
                        tracing::warn!(%error, "could not sweep expired guest links");
                    }
                }
            }
        }));
        // A failed peer admission retries on its own backoff timer instead of
        // waiting for the next topology report, which may never come while the
        // peer set is stable.
        remote_tasks.push(tokio::spawn(mcp.peers().run_retries()));
        remote_tasks.push(self.account_limits.start_polling());
        // Follows sign-in changes for the Skills screen and, in managed mode,
        // keeps each harness's skill folder to the selected skills (ADR-076).
        remote_tasks.push(tokio::spawn(
            Arc::clone(&self.skills).run_maintenance(std::time::Duration::from_secs(15)),
        ));
        remote_tasks.push(tokio::spawn(proxy_usage_ingest_loop(
            Arc::clone(&self.proxy),
            Arc::clone(&self.meter),
            self.hosts.local_id().as_str().to_owned(),
        )));
        // These follow the stored connect session instead of a snapshot taken
        // at start: a `reind login` after the daemon started brings the relay
        // up within seconds, and a `reind logout` takes it down (ADR-090).
        // Each skips its work while signed out.
        remote_tasks.push(tokio::spawn(usage_sync_loop(
            Arc::clone(&self.meter),
            Arc::clone(&self.connect),
        )));
        // Keeps this computer from idle sleep while its agents work (ADR-262).
        // Aborting the task at shutdown releases it.
        if let Some(inhibitor) = crate::keep_awake::system_inhibitor().filter(|_| !cfg!(test)) {
            remote_tasks.push(tokio::spawn(crate::keep_awake::run(
                Arc::new(AgentWork {
                    manager: Arc::clone(&self.manager),
                    watches: Arc::clone(&self.pr_links),
                    power: Default::default(),
                }),
                inhibitor,
            )));
        }
        // The secure transport is the only remote path worth exposing on a
        // tailnet, so its listener shares the primary port. It serves no
        // webhook paths: those stay on the loopback and explicit binds. It
        // follows Tailscale coming and going, signed in or not.
        let tailnet = Arc::new(crate::remote::tailnet::TailnetListener::default());
        if self.config.tailscale == TailscaleMode::Auto {
            remote_tasks.push(tokio::spawn(Arc::clone(&tailnet).run(
                Arc::new(crate::remote::tailnet::SystemTailnet),
                server::ListenerKind::Tailnet.router(state.clone(), addrs[0]),
                addrs[0].port(),
                addrs.clone(),
            )));
        }
        if let Some(service) = &secure {
            self.relay_dialer.prime(self.connect.is_logged_in());
            remote_tasks.push(tokio::spawn(crate::remote::peers::run_peer_sync(
                Arc::clone(&self.connect),
                mcp.peers(),
                Arc::clone(&devices),
                Arc::clone(&self.hosts),
                Arc::clone(&computer_names),
            )));
            remote_tasks.push(tokio::spawn(crate::remote::run_grant_expiry(
                Arc::clone(service),
                Arc::clone(&devices),
            )));
            remote_tasks.push(tokio::spawn(crate::remote::run_relay(
                state.clone(),
                Arc::clone(service),
                Arc::clone(&self.connect),
                Arc::clone(&devices),
                Arc::clone(&self.relay_dialer),
            )));
            remote_tasks.push(tokio::spawn(publish_presence(
                state.clone(),
                Arc::clone(&self.connect),
                config.clone(),
                Arc::clone(&tailnet),
                self.relay_dialer.watch_reconnects(),
            )));
        }

        if let Some(service) = &secure {
            remote_tasks.push(tokio::spawn(watch_direct_pairing(
                Arc::clone(service),
                Arc::clone(&devices),
                config.data_dir.clone(),
            )));
        }

        // The desktop app sends its token only to the port named here (ADR-261).
        crate::serving::announce(&self.config.data_dir, &addrs);

        Ok(BoundDaemon {
            _data_lock: self._data_lock,
            state,
            network,
            listeners,
            addrs,
            manager: self.manager,
            subagents: self.subagents,
            worktrees: self.worktrees,
            worktree_creator: self.worktree_creator,
            hosts: self.hosts,
            terminals: self.terminals,
            forge: self.forge,
            pr_links: self.pr_links,
            schedules: self.schedules,
            mcp: self.mcp,
            outside: self.outside,
            guest: self.guest,
            data_dir: self.config.data_dir,
            remote_tasks,
        })
    }
}

/// A daemon with sockets bound, ready for [`BoundDaemon::serve`].
pub struct BoundDaemon {
    _data_lock: DataDirLock,
    state: AppState,
    /// The dedicated LAN/tailnet listener, when network access is on.
    network: Arc<NetworkAccess>,
    /// One socket and the routes it serves. OAuth and `/mcp` exist only where
    /// [`server::ListenerKind::router`] says they are safe.
    listeners: Vec<(TcpListener, server::ListenerKind)>,
    addrs: Vec<SocketAddr>,
    manager: Arc<ThreadManager>,
    subagents: Arc<SubagentManager>,
    worktrees: Arc<crate::worktrees::WorktreeTracker>,
    worktree_creator: Arc<crate::worktrees::create::WorktreeCreator>,
    hosts: Arc<HostInventory>,
    terminals: Arc<TerminalManager>,
    forge: Arc<ForgeService>,
    pr_links: Arc<crate::pr_links::PrLinkService>,
    schedules: Arc<ScheduleService>,
    mcp: Arc<McpService>,
    outside: Arc<crate::mcp_server::OutsideAgents>,
    guest: Arc<crate::guest::GuestService>,
    data_dir: PathBuf,
    remote_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl BoundDaemon {
    /// Primary bound address (resolves port `0` for tests).
    pub fn local_addr(&self) -> SocketAddr {
        self.addrs[0]
    }

    /// The shared state the routers and the relay loop use.
    ///
    /// Exposed to a unit test that has to drive the real relay loop rather than
    /// a reimplementation of it.
    #[doc(hidden)]
    pub fn app_state(&self) -> &AppState {
        &self.state
    }

    /// Every bound address, primary first.
    pub fn addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }

    /// The network access handle (tests and diagnostics).
    pub fn network(&self) -> Arc<NetworkAccess> {
        Arc::clone(&self.network)
    }

    /// Thread manager for in-process tests.
    pub fn manager(&self) -> Arc<ThreadManager> {
        Arc::clone(&self.manager)
    }

    /// Subagent supervisor for in-process tests and diagnostics.
    pub fn subagents(&self) -> Arc<SubagentManager> {
        Arc::clone(&self.subagents)
    }

    /// Worktree tracker for in-process tests and diagnostics.
    pub fn worktrees(&self) -> Arc<crate::worktrees::WorktreeTracker> {
        Arc::clone(&self.worktrees)
    }

    /// MCP hub service for in-process tests and diagnostics.
    pub fn mcp(&self) -> Arc<McpService> {
        Arc::clone(&self.mcp)
    }

    /// Outside-agent access for in-process tests and diagnostics.
    pub fn outside_agents(&self) -> Arc<crate::mcp_server::OutsideAgents> {
        Arc::clone(&self.outside)
    }

    /// Guest links service for in-process tests and diagnostics.
    pub fn guest(&self) -> Arc<crate::guest::GuestService> {
        Arc::clone(&self.guest)
    }

    /// Host inventory for in-process tests.
    pub fn host_inventory(&self) -> Arc<HostInventory> {
        Arc::clone(&self.hosts)
    }

    /// Data directory, for tests that inspect the durable journal.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// Serves until `shutdown` resolves, then interrupts turns and kills
    /// registered harness process groups (ADR-021).
    pub async fn serve(
        self,
        shutdown: impl std::future::Future<Output = ()>,
    ) -> anyhow::Result<()> {
        let Self {
            _data_lock,
            state,
            network,
            listeners,
            addrs,
            manager,
            subagents,
            worktrees,
            worktree_creator,
            hosts: _,
            terminals,
            forge,
            pr_links,
            schedules,
            mcp,
            outside: _,
            guest: _guest,
            data_dir,
            remote_tasks,
        } = self;

        tracing::info!(
            addresses = ?addrs,
            data_dir = %data_dir.display(),
            "rein daemon listening"
        );

        let routes: Vec<(TcpListener, axum::Router)> = {
            let mut routes = Vec::new();
            for (listener, kind) in listeners {
                let bound = listener.local_addr()?;
                routes.push((listener, kind.router(state.clone(), bound)));
            }
            routes
        };
        // Turns the last stop or crash cut short continue now that every
        // service a session needs is up (ADR-117). In the background: a
        // session start must never hold the listener back. A cancelled
        // workflow run's turn is not continued: its stop was cut short, not
        // its work, and its restart mark was dropped before the ticker
        // started (ADR-152).
        {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager.continue_restarted_threads().await;
            });
        }
        // The file that vouches for this daemon's port goes before the port
        // does: another account could bind it next (ADR-261).
        let shutdown = crate::serving::withdraw_on(&data_dir, shutdown);
        server::serve_all(routes, shutdown).await?;
        // Clones are stopped first and in the background: their wait is
        // bounded (`SHUTDOWN_CLONE_WAIT`) and runs alongside the rest, so the
        // whole stop still fits the desktop shell's quit budget. A clone killed
        // with the process would leave a half-cloned folder behind.
        let clones_stopped = {
            let projects = Arc::clone(&state.projects);
            tokio::spawn(async move { projects.shutdown().await })
        };
        // An upgraded WebSocket task can outlive the listener. Close create
        // admission now, before anything is torn down, and drain the creates
        // already admitted before the thread manager stops.
        worktree_creator.close_admission();
        // Close the LAN/tailnet listener before the services it routes to go
        // away, so no new remote session starts during shutdown.
        network.shutdown().await;
        // Stop the relay connector and pairing watcher before tearing down the
        // thread manager so no new session starts during shutdown.
        for task in remote_tasks {
            task.abort();
        }
        // A token refresh runs on its own (rein-connect has already rotated
        // the token once it answers): let one in flight store the new token
        // before the process ends. Alongside the rest of the teardown and
        // bounded, like the clones, so the stop still fits the desktop
        // shell's quit budget.
        let refresh_settled = {
            let sign_in = Arc::clone(&state.connect_sign_in);
            tokio::spawn(async move {
                sign_in
                    .settle_refresh(crate::remote::connect::SHUTDOWN_REFRESH_WAIT)
                    .await;
            })
        };
        schedules.shutdown().await;
        // Before the thread manager: a driver aborted here records nothing,
        // so its run resumes on the next start.
        state.workflows.shutdown().await;
        // Agents' device sessions would outlive this process and keep other
        // threads off the devices.
        state.device_hub.shutdown().await;
        // Its profiles are written whole before the process goes.
        state.server_browser.shutdown().await;
        forge.shutdown();
        pr_links.shutdown();
        mcp.shutdown().await;
        // Every admitted create has now either committed a thread (and called
        // `keep`) or started its rollback. No create can appear after this.
        worktree_creator.drain_admissions().await;
        worktrees.shutdown().await;
        subagents.shutdown().await;
        manager.shutdown().await;
        // After the manager: a turn that was still being delivered may record
        // its injection on the way out.
        state.memory.shutdown().await;
        // Every create whose thread never started rolls back here; the wait
        // keeps a shutdown from losing that cleanup with the process. A thread
        // that committed while admission drained keeps its checkout.
        let in_use = manager.protected_workspaces().await;
        worktree_creator.shutdown_guarded(in_use.as_deref()).await;
        terminals.shutdown().await;
        let _ = clones_stopped.await;
        let _ = refresh_settled.await;
        // Release the data folder only after every service has stopped.
        drop(_data_lock);
        tracing::info!("rein daemon stopped");
        Ok(())
    }
}

/// How long the daemon keeps a silent path. An app on a poor relay link waits
/// up to 10 s for an answer before it gives a path up (ADR-293), and that is
/// its decision: closing the path here first only makes it dial again.
const SECURE_PATH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Builds the secure service the daemon always runs.
///
/// The transport identity and the Noise endpoint exist in every daemon so the
/// UI can turn network access on later without a restart. Exposure is what the
/// network-access setting controls: until it is on, `/secure` is reachable on
/// loopback only, and every handshake still needs a paired key or the one-time
/// secret from `REIN_PAIRING_PSK`.
fn secure_from_env(identity: DeviceIdentity) -> anyhow::Result<Arc<SecureService>> {
    let env_psk = pairing_psk_from_env();
    let mut options = SecureOptions::new(identity);
    options.path_timeout = SECURE_PATH_TIMEOUT;
    if let Some(value) = env_psk {
        let value = value.trim();
        let bytes = hex::decode(value)
            .map_err(|error| anyhow::anyhow!("REIN_PAIRING_PSK is not hex: {error}"))?;
        if bytes.len() != KEY_LEN {
            anyhow::bail!("REIN_PAIRING_PSK must be {KEY_LEN} bytes of hex");
        }
        let mut psk = [0u8; KEY_LEN];
        psk.copy_from_slice(&bytes);
        options = options.with_psk(psk);
    }
    Ok(Arc::new(SecureService::new(options)))
}

/// The variable an operator provisions a one-time pairing secret in.
pub const PAIRING_PSK_ENV: &str = "REIN_PAIRING_PSK";

/// The pairing secret [`capture_pairing_psk`] took out of the environment.
static CAPTURED_PAIRING_PSK: std::sync::OnceLock<Option<zeroize::Zeroizing<String>>> =
    std::sync::OnceLock::new();

/// Takes `REIN_PAIRING_PSK` out of the process environment and keeps it for
/// [`secure_from_env`].
///
/// Anyone holding the secret can pair a device with full control, and every
/// agent, terminal and dev server inherits the daemon's environment, so a
/// prompt-injected agent could simply read it (t3code #26652). Removing it
/// once at startup keeps it from every child at once, rather than relying on
/// each spawn's blocklist.
///
/// # Safety
///
/// Changes the environment: call it before any other thread exists.
pub unsafe fn capture_pairing_psk() {
    // SAFETY: the caller guarantees no other thread reads the environment.
    let value = unsafe { take_env_secret(PAIRING_PSK_ENV) };
    // The 1.x name was promoted to the rein one (ADR-066) but stays set; it
    // is the same secret, so it goes too.
    // SAFETY: as above.
    let _ = unsafe { take_env_secret(LEGACY_PAIRING_PSK_ENV) };
    let _ = CAPTURED_PAIRING_PSK.set(value.map(zeroize::Zeroizing::new));
}

/// The 1.x spelling of [`PAIRING_PSK_ENV`].
const LEGACY_PAIRING_PSK_ENV: &str = "H4RN_PAIRING_PSK";

/// Reads `name` and removes it from the environment, so no child process
/// started afterwards inherits it.
///
/// # Safety
///
/// Changes the environment: no other thread may read or write it meanwhile.
unsafe fn take_env_secret(name: &str) -> Option<String> {
    let value = std::env::var(name).ok();
    // SAFETY: the caller guarantees exclusive access to the environment.
    unsafe { std::env::remove_var(name) };
    value
}

/// The captured pairing secret as the variable a restarted `reind` reads.
///
/// An in-place restart after a remote update (ADR-161) starts the new binary,
/// or the watcher that starts it, with this process's environment, from which
/// the secret is gone. The restart passes it to that `reind` alone, so an
/// operator's secret survives an update as it survives nothing else.
pub(crate) fn pairing_psk_for_restart() -> Option<(&'static str, String)> {
    CAPTURED_PAIRING_PSK
        .get()?
        .as_ref()
        .map(|value| (PAIRING_PSK_ENV, value.to_string()))
}

/// Everything a restarted `reind` gets back that [`capture_pairing_psk`] and
/// [`crate::cli::capture_log_file_env`] took out of this process's
/// environment: the pairing secret and the service's log file.
pub(crate) fn restart_env() -> Vec<(&'static str, std::ffi::OsString)> {
    pairing_psk_for_restart()
        .map(|(name, value)| (name, std::ffi::OsString::from(value)))
        .into_iter()
        .chain(crate::cli::log_file_for_restart())
        .collect()
}

/// The operator's pairing secret: the one captured at startup, or (for an
/// embedder or test that never captured it) the environment's.
fn pairing_psk_from_env() -> Option<String> {
    match CAPTURED_PAIRING_PSK.get() {
        Some(captured) => captured.as_ref().map(|value| value.to_string()),
        None => std::env::var(PAIRING_PSK_ENV).ok(),
    }
}

/// Periodically ingests the fork's per-call performance records.
///
/// Rows get a stable proxy-derived id, so polling the same window twice is
/// idempotent. Dedupe against rein's own observation lives in the ledger, not
/// here: this loop never decides to skip a record on its own.
async fn proxy_usage_ingest_loop(
    proxy: Arc<rein_proxy::ProxyService>,
    meter: Arc<rein_meter::MeterHub>,
    machine: String,
) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let until = chrono::Utc::now();
        let since = until - chrono::Duration::hours(1);
        for profile in proxy.profiles() {
            let supports = profile
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.performance);
            if !supports {
                continue;
            }
            match proxy.performance(&profile.id, since, until, 500).await {
                Ok(calls) => {
                    for call in calls {
                        let model = call.model.clone().unwrap_or_default();
                        let estimate = meter.prices().estimate(
                            &model,
                            call.completed_at(),
                            call.output_tokens
                                .saturating_mul(rein_meter::PROXY_INPUT_PER_OUTPUT),
                            call.output_tokens,
                            0,
                            0,
                        );
                        let row = rein_meter::UsageRow {
                            row_id: format!("proxy_{}_{}", profile.id.as_str(), call.stable_id()),
                            thread_id: None,
                            parent_thread_id: None,
                            run_id: None,
                            workspace: None,
                            machine: Some(machine.clone()),
                            account: None,
                            harness: None,
                            model: call.model.clone(),
                            provider: provider_label(call.provider.as_deref(), &model),
                            credential: None,
                            source: rein_protocol::UsageProvenance::ProxyReported,
                            correlation_id: Some(call.stable_id()),
                            tokens_in: 0,
                            tokens_out: call.output_tokens,
                            tokens_cached_read: 0,
                            tokens_cached_creation: 0,
                            cost_micros: estimate.cost_micros,
                            cost_source: estimate.source,
                            price_table: estimate.price_table,
                            ttft_ms: call.ttft_ms,
                            tps: call.tps,
                            generation_ms: call.duration_ms.unwrap_or(0),
                            wall_ms: call.duration_ms.unwrap_or(0),
                            started_at: call.requested_at,
                            completed_at: call.completed_at(),
                            ts: call.completed_at(),
                            raw: serde_json::to_value(&call).ok(),
                            deduped: false,
                            synced: false,
                        };
                        if let Err(error) = meter.record_proxy_row(row).await {
                            tracing::warn!(%error, "could not record a proxy performance row");
                        }
                    }
                }
                Err(error) => {
                    tracing::debug!(
                        profile = %profile.id,
                        %error,
                        "proxy performance ingest skipped"
                    );
                }
            }
        }
    }
}

/// A normalised provider label, preferring the model family so a proxy row and
/// a self-metered row agree even when one side reports a vendor alias.
fn provider_label(proxy_provider: Option<&str>, model: &str) -> Option<String> {
    let model = model.to_ascii_lowercase();
    if model.contains("claude") || model.contains("sonnet") || model.contains("opus") {
        Some("anthropic".into())
    } else if model.starts_with("gpt") || model.contains("o3") || model.contains("o4") {
        Some("openai".into())
    } else if model.contains("gemini") {
        Some("google".into())
    } else if model.contains("grok") {
        Some("xai".into())
    } else {
        proxy_provider.map(str::to_owned)
    }
}

/// Pushes unsynced ledger rows to rein-connect in idempotent batches.
///
/// Offline this retries every tick, but only the first failure after a success
/// is warned about: a missing network must not fill the log every 30 seconds.
async fn usage_sync_loop(meter: Arc<rein_meter::MeterHub>, client: Arc<ConnectClient>) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut failing = false;
    loop {
        ticker.tick().await;
        // Pick up a `reind login` or `reind logout` made by another process.
        client.reload_credentials();
        if !client.is_logged_in() {
            continue;
        }
        let rows = match meter.unsynced(200).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "could not read unsynced usage rows");
                continue;
            }
        };
        if rows.is_empty() {
            continue;
        }
        let request = rein_protocol::UsageSyncRequest {
            rows: rows.iter().map(|row| row.to_sync_row()).collect(),
        };
        match client.post_usage(&request).await {
            Ok(response) => {
                if failing {
                    failing = false;
                    tracing::info!(
                        accepted = response.accepted,
                        "usage sync recovered; queued rows are uploading again"
                    );
                }
                let ids: Vec<String> = rows.iter().map(|row| row.row_id.clone()).collect();
                if let Err(error) = meter.mark_synced(&ids).await {
                    tracing::warn!(%error, "could not mark synced usage rows");
                }
                tracing::debug!(
                    accepted = response.accepted,
                    duplicates = response.duplicates,
                    "synced the usage ledger"
                );
            }
            Err(error) if failing => {
                tracing::debug!(%error, "usage sync is still failing; the rows stay queued");
            }
            Err(error) => {
                failing = true;
                tracing::warn!(%error, "usage sync failed; the rows stay queued");
            }
        }
    }
}

/// Reports hosts and address candidates, then keeps presence fresh.
///
/// Hosts go out every minute and on every relay reconnect. Addresses follow
/// [`crate::remote::network::republish_addresses`]: a network change reaches
/// connect within seconds. A failure is only logged: connect may be
/// restarting, and the next round retries. Nothing is sent while signed out.
async fn publish_presence(
    state: AppState,
    client: Arc<ConnectClient>,
    config: Config,
    tailnet: Arc<crate::remote::tailnet::TailnetListener>,
    reconnects: tokio::sync::watch::Receiver<u64>,
) {
    let port = Arc::new(DaemonAddresses {
        client: Arc::clone(&client),
        config,
        tailnet,
    });
    let addresses = tokio::spawn(crate::remote::network::republish_addresses(
        port,
        reconnects.clone(),
    ));
    // Aborting this task (daemon shutdown) must stop the address loop too.
    let _addresses = AbortOnDrop(addresses);
    let mut reconnects = reconnects;
    let mut watching = true;
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            changed = reconnects.changed(), if watching => watching = changed.is_ok(),
        }
        if !client.is_logged_in() {
            continue;
        }
        let hosts = machine_hosts(&state.hosts);
        if let Err(error) = client.update_hosts(hosts).await {
            tracing::debug!(%error, "could not publish hosts to connect");
        }
    }
}

/// Aborts a task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The daemon's real interfaces and connect, for the address publisher.
struct DaemonAddresses {
    client: Arc<ConnectClient>,
    config: Config,
    tailnet: Arc<crate::remote::tailnet::TailnetListener>,
}

impl DaemonAddresses {
    fn relay_url(&self) -> Option<String> {
        self.client
            .credentials()
            .map(|credentials| credentials.connect_url)
    }
}

#[async_trait::async_trait]
impl crate::remote::network::AddressPort for DaemonAddresses {
    fn signed_in(&self) -> bool {
        self.client.is_logged_in()
    }

    fn fingerprint(&self) -> Vec<String> {
        crate::remote::network::address_fingerprint(
            &self.config,
            self.relay_url().as_deref(),
            self.tailnet.bound(),
        )
    }

    async fn addresses(&self) -> Vec<String> {
        advertised_addresses(
            &self.config,
            self.relay_url().as_deref(),
            self.tailnet.bound(),
        )
    }

    async fn publish(&self, addresses: Vec<String>) -> anyhow::Result<()> {
        self.client.update_addresses(addresses).await
    }
}

/// Converts the daemon's host inventory into the connect report.
pub(crate) fn machine_hosts(hosts: &HostInventory) -> Vec<MachineHostInput> {
    hosts
        .summaries()
        .into_iter()
        .map(|summary| {
            let distro = summary.platform.strip_prefix("wsl:").map(str::to_owned);
            MachineHostInput {
                name: summary.name,
                kind: if distro.is_some() {
                    MachineHostKind::Wsl
                } else {
                    MachineHostKind::Host
                },
                distro,
            }
        })
        .collect()
}

/// Arms a direct pairing's secret: an SSH pairing (ADR-142) pairs only over
/// loopback, where its forward ends; any other pairs from any listener.
fn arm_direct_secret(service: &SecureService, psk: [u8; TOKEN_LEN], loopback_only: bool) {
    if loopback_only {
        service.set_loopback_psk(psk);
    } else {
        service.set_psk(psk);
    }
}

/// Watches `<data_dir>/direct-pairing.json` and arms the one-time PSK.
///
/// The CLI writes the file; the daemon applies it within a couple of seconds.
/// The transport consumes the secret on the first successful pairing and calls
/// the consumed hook, which deletes the file, so restart can never re-arm a
/// used QR. An expired file is deleted too. The watcher only ever clears a
/// secret it installed itself: an operator's `REIN_PAIRING_PSK` stays armed,
/// and a direct file that would replace it is ignored with a warning.
async fn watch_direct_pairing(
    service: Arc<SecureService>,
    devices: Arc<DeviceRegistry>,
    data_dir: PathBuf,
) {
    // The secret this watcher installed, hex, and the file it came from.
    let mut applied: Option<String> = None;
    // A live file that was not armed because another secret already was.
    let mut blocked: Option<String> = None;
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        match pending_direct_pairing(&data_dir) {
            Ok(Some(pairing)) if !pairing.expired() => {
                if applied.as_deref() == Some(pairing.psk.as_str())
                    || blocked.as_deref() == Some(pairing.psk.as_str())
                {
                    continue;
                }
                blocked = None;
                match pairing.psk() {
                    Ok(psk) => match service.psk() {
                        Some(current) if current != psk => {
                            let current_hex = hex::encode(current);
                            if applied.as_deref() == Some(current_hex.as_str()) {
                                // The live secret came from a file this
                                // watcher applied: an earlier CLI QR or a UI
                                // offer. A newer offer replaces it, so the CLI
                                // and the UI take turns instead of deadlocking
                                // on whichever armed first.
                                devices.arm_direct(pairing.scopes.clone());
                                arm_direct_secret(&service, psk, pairing.loopback_only);
                                applied = Some(pairing.psk.clone());
                                tracing::info!(
                                    label = ?pairing.label,
                                    expires_at = pairing.expires_at,
                                    "replaced the open direct pairing"
                                );
                            } else {
                                // Never replace a secret someone else armed. An
                                // operator PSK keeps precedence; the file stays
                                // for operator review until it expires.
                                tracing::warn!(
                                    label = ?pairing.label,
                                    "a direct pairing is waiting but another pairing secret is already armed; leaving it untouched"
                                );
                                blocked = Some(pairing.psk.clone());
                            }
                        }
                        _ => {
                            // Arm the scopes first: the device that pairs with
                            // this secret is recorded with exactly these.
                            devices.arm_direct(pairing.scopes.clone());
                            arm_direct_secret(&service, psk, pairing.loopback_only);
                            applied = Some(pairing.psk.clone());
                            tracing::info!(
                                label = ?pairing.label,
                                expires_at = pairing.expires_at,
                                "armed a direct pairing; scan the QR now"
                            );
                        }
                    },
                    Err(error) => {
                        tracing::warn!(%error, "ignoring a malformed direct pairing file")
                    }
                }
            }
            Ok(_) => {
                if let Some(hex) = applied.take() {
                    // Clear only the secret this watcher installed. Comparing
                    // by value keeps an operator rotation intact.
                    let ours = hex::decode(&hex)
                        .ok()
                        .and_then(|bytes| <[u8; TOKEN_LEN]>::try_from(bytes.as_slice()).ok());
                    if ours.is_some() && service.psk() == ours {
                        service.clear_psk();
                    }
                    devices.clear_direct();
                    tracing::info!("direct pairing expired, was used or was closed");
                }
                blocked = None;
                // A consumed or expired secret must not survive a restart. A
                // consumed file that could not be deleted is also retried
                // here, now that its sidecar keeps the watcher from arming it.
                if let Ok(Some(pairing)) = read_direct_pairing(&data_dir)
                    && (pairing.expired()
                        || pairing
                            .psk()
                            .ok()
                            .is_some_and(|psk| direct_pairing_is_consumed(&data_dir, &psk)))
                    && let Err(error) = remove_direct_pairing(&data_dir)
                {
                    tracing::debug!(%error, "could not delete the expired direct pairing");
                }
            }
            Err(error) => tracing::debug!(%error, "could not read the direct pairing file"),
        }
    }
}

/// Starts a production daemon with the default catalog.
///
/// The harness registry from `rein-harness` plugs in here once the Claude
/// adapter lands; this function deliberately contains no fake adapter.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    let launched = std::time::SystemTime::now();
    rein_harness::resources::initialize();
    // A daemon taking over from a restart in place listens for a stop from
    // its first moments, before its data folder and any migration: a stop
    // then is a stop its watcher honours, not a failed start that brings the
    // previous version back (ADR-161). Any other start listens once bound.
    let stops = Arc::new(Stops::default());
    if crate::host_update::launch_env().ready_file.is_some() {
        stops
            .listen(crate::supervisor::ShutdownSignal::install())
            .await;
    }
    // The one place a daemon manages the person's own skill folders.
    let mut builder = DaemonBuilder::new(config).with_skills_home(SkillsHome::User);
    builder.agent_ledger = true;
    builder.proxy_files = dirs::home_dir().map(|home| {
        rein_proxy::HarnessFiles::new(
            &home,
            |name| std::env::var_os(name),
            |path| {
                #[cfg(windows)]
                return crate::secret_requests::windows_acl::restrict(path, false);
                #[cfg(not(windows))]
                {
                    let _ = path;
                    Ok(())
                }
            },
        )
    });
    let daemon = builder.build().await?;
    // A tool allocation can fail while its harness stays alive. Surface
    // that event on the owning thread without changing the turn lifecycle.
    let manager = Arc::downgrade(&daemon.manager());
    let (sender, mut notices) = tokio::sync::mpsc::channel(64);
    rein_harness::resources::on_limit(move |family, reason| {
        if sender
            .try_send((rein_protocol::ThreadId::new(family), reason))
            .is_err()
        {
            tracing::warn!("workload notice unavailable");
        }
    });
    tokio::spawn(async move {
        while let Some((id, reason)) = notices.recv().await {
            let Some(manager) = manager.upgrade() else {
                return;
            };
            let notice = rein_protocol::Event::Error {
                thread_id: Some(id.clone()),
                message: reason.into(),
                hint: Some(
                    "Check the command output and any files it changed before retrying".into(),
                ),
                retryable: false,
            };
            if let Err(error) = manager.append_wire_only(&id, vec![notice]).await {
                tracing::debug!(%error, "could not append workload notice");
            }
        }
    });
    let models = daemon.harness_models();
    let restart = daemon.host_updates().restart_signal();
    let journal_id = daemon.manager.journal_id().await;
    let _ = stops.restart.set(Arc::clone(&restart));
    let bound = daemon.bind().await?;
    // Detect every harness's models as soon as the daemon is up, so the
    // first picker opens on a fresh list. Reads are answered from the cache
    // meanwhile.
    models.start();
    // Listening for SIGTERM before saying it is ready: from that line on, a
    // stop is graceful (a signal before the listener would kill it outright).
    if !stops.listening() {
        stops
            .listen(crate::supervisor::ShutdownSignal::install())
            .await;
    }
    if crate::host_update::launch_env().desktop_control {
        crate::host_update::desktop::emit_ready(bound.local_addr().port(), journal_id);
    }
    tracing::info!(addr = %bound.local_addr(), "reind ready");
    // Off unless the data folder's `telemetry.json` names a collector.
    let telemetry = crate::telemetry::start(bound.data_dir(), launched);
    // A restart in place hands over only once this daemon serves (ADR-161).
    stops.serving();
    // A unit written by an older release lacks OOMPolicy=continue, so one
    // agent killed at its memory cap would stop reind with it.
    tokio::task::spawn_blocking(|| match crate::service::heal_systemd_oom_policy() {
        Ok(crate::service::OomPolicyHeal::Healed) => {
            tracing::info!("the reind unit now outlives an agent killed at its memory cap");
        }
        Ok(outcome) => tracing::debug!(?outcome, "reind unit OOM policy"),
        Err(error) => tracing::warn!(%error, "could not set the reind unit's OOM policy"),
    });
    let stop = Arc::clone(&restart);
    // A stop signal, even one that arrives while an update's restart is
    // already shutting the daemon down, means stop: never start the new
    // binary after it (ADR-161). One listener, for the rest of the process:
    // the stop stays in the restart signal, which a commit finishing later
    // and the restart itself read again.
    let stop_seen = Arc::clone(&stops.seen);
    let served = bound
        .serve(async move {
            tokio::select! {
                () = stop_seen.notified() => {}
                () = stop.wait() => {
                    tracing::info!("stopping to start the updated reind");
                }
            }
        })
        .await;
    if let Some(telemetry) = telemetry {
        telemetry.shutdown().await;
    }
    served?;
    let exit = after_serve(restart.requested(), restart.stopping());
    if exit == AfterServe::Exit && restart.requested() {
        // The stop left a restart in place's watcher its note.
        tracing::info!("stopped during an update; nothing is started");
    }
    if exit == AfterServe::Restart {
        rein_harness::resources::shutdown();
        // This exit skips `main`'s own: end the git trees still running
        // first, as it would (ADR-099).
        let ended = crate::process_tree::end_running_trees();
        if ended > 0 {
            tracing::info!(ended, "ended child processes still running at exit");
        }
        // Nothing would start this daemon again: it starts the new binary
        // itself (ADR-161).
        if let Some(handoff) = restart.in_place() {
            tracing::info!(
                path = %handoff.current.display(),
                "restarting in place on the updated reind"
            );
            crate::host_update::in_place::restart(&handoff, &restart);
        }
        // A failure code, so the service starts the new binary (ADR-095).
        std::process::exit(crate::service::RESTART_EXIT_CODE);
    }
    Ok(())
}

/// How `reind` names the journal when it cannot open it.
const JOURNAL_STORE: &str = "The event journal (events.db)";

/// The daemon's error for a journal at `path` that did not open: typed when a
/// newer rein wrote it (ADR-220) or the file is damaged (ADR-263), so `reind`
/// exits with a code the desktop app does not restart.
pub(crate) fn journal_open_error(
    error: crate::journal::JournalError,
    path: &std::path::Path,
) -> anyhow::Error {
    match crate::data_compat::missing_migration(&error) {
        Some(version) => anyhow::Error::new(crate::data_compat::NewerData {
            store: JOURNAL_STORE,
            version,
        }),
        None if crate::data_compat::is_damaged(&error) => damaged_journal(path),
        None => anyhow::anyhow!("open event journal: {error}"),
    }
}

/// Why another of the daemon's databases did not open. A damaged one is named
/// with its file, as the journal is (ADR-263): starting again would not help.
fn store_open_error(
    store: &'static str,
    path: std::path::PathBuf,
    error: &dyn std::fmt::Display,
) -> anyhow::Error {
    let message = error.to_string();
    if crate::data_compat::says_damaged(&message) {
        anyhow::Error::new(crate::data_compat::DamagedData { store, path })
    } else {
        anyhow::anyhow!("open {store}: {message}")
    }
}

fn damaged_journal(path: &std::path::Path) -> anyhow::Error {
    anyhow::Error::new(crate::data_compat::DamagedData {
        store: JOURNAL_STORE,
        path: path.to_path_buf(),
    })
}

/// The stop signal as `serve` follows it, from before the daemon serves.
#[derive(Default)]
struct Stops {
    /// Set once the daemon serves, under the lock a stop before then takes.
    serving: std::sync::Mutex<bool>,
    /// A listener is installed.
    listening: std::sync::atomic::AtomicBool,
    /// Where a stop goes once the daemon serves.
    restart: std::sync::OnceLock<Arc<crate::host_update::RestartSignal>>,
    /// Told when a stop came after the daemon served.
    seen: Arc<tokio::sync::Notify>,
}

impl Stops {
    fn listening(&self) -> bool {
        self.listening.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Follows `shutdown` for the rest of the process. A stop before the
    /// daemon serves ends it at once, with a "stopped" note for a restart
    /// in place's watcher; after, it goes to the restart signal and `serve`.
    ///
    /// Returns once the listener runs: a task only spawned could wait behind
    /// a worker that blocks next (the data-folder lock's wait, a migration).
    async fn listen(self: &Arc<Self>, shutdown: crate::supervisor::ShutdownSignal) {
        self.listening
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let stops = Arc::clone(self);
        let (running, started) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = running.send(());
            shutdown.recv().await;
            {
                let serving = stops
                    .serving
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !*serving {
                    crate::host_update::in_place::announce_stopped();
                    tracing::info!("stopped before serving");
                    std::process::exit(0);
                }
            }
            if let Some(restart) = stops.restart.get() {
                restart.stop();
            }
            stops.seen.notify_one();
        });
        let _ = started.await;
    }

    /// The daemon serves: says so to a restart in place's watcher, under the
    /// lock a stop before serving takes, so the two never cross.
    fn serving(&self) {
        let mut serving = self
            .serving
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::host_update::in_place::announce_ready();
        *serving = true;
    }
}

/// What `serve` does once its shutdown is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterServe {
    /// Return: the process exits normally.
    Exit,
    /// Start the updated binary (the service, or in place).
    Restart,
}

/// A stop signal wins over an update's restart, whenever it arrived: the
/// person asked the daemon to stop (ADR-161).
fn after_serve(restart_requested: bool, stop_signalled: bool) -> AfterServe {
    if restart_requested && !stop_signalled {
        AfterServe::Restart
    } else {
        AfterServe::Exit
    }
}

/// The thread manager as the load sampler's list of agents (ADR-140).
struct ManagerAgents(Arc<ThreadManager>);

#[async_trait::async_trait]
impl crate::host_load::AgentSource for ManagerAgents {
    async fn live_agents(&self) -> Vec<crate::host_load::agents::Root> {
        self.0.live_agents().await
    }
}

/// Work that needs this computer to stay awake (ADR-262, ADR-312).
struct AgentWork {
    manager: Arc<ThreadManager>,
    watches: Arc<crate::pr_links::PrLinkService>,
    power: crate::keep_awake::Power,
}

#[async_trait::async_trait]
impl crate::keep_awake::Work for AgentWork {
    async fn enabled(&self) -> bool {
        self.manager.thread_lifecycle_settings().await.keeps_awake()
    }

    async fn working(&self) -> bool {
        self.manager.agents_working().await
            || self.watches.running_ci(true)
            || (self.watches.running_ci(false) && self.power.plugged_in().await)
    }
}

/// How often the journal refreshes its planner statistics. The daemon runs
/// for weeks, and SQLite advises `PRAGMA optimize` every few hours on a
/// long-lived connection (t3code #18471).
const SQLITE_OPTIMIZE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Runs `PRAGMA optimize` on `pool` every [`SQLITE_OPTIMIZE_INTERVAL`] until it
/// closes.
fn spawn_sqlite_optimize(pool: sqlx::SqlitePool) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SQLITE_OPTIMIZE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if pool.is_closed() {
                break;
            }
            rein_core::optimize_sqlite(&pool).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_secret_reaches_no_child_process() {
        // A name of its own, so no other test sees the variable come and go.
        let name = format!("REIN_TEST_TAKEN_SECRET_{}", std::process::id());
        let secret = format!("s-{}", std::process::id());
        // SAFETY: the variable is unique to this test; nothing else reads it.
        unsafe { std::env::set_var(&name, &secret) };
        // SAFETY: as above.
        let taken = unsafe { take_env_secret(&name) };
        assert_eq!(taken.as_deref(), Some(secret.as_str()));
        assert!(std::env::var_os(&name).is_none());
        #[cfg(unix)]
        let output = std::process::Command::new("env").output().unwrap();
        #[cfg(windows)]
        let output = std::process::Command::new("cmd")
            .args(["/C", "set"])
            .output()
            .unwrap();
        let child_env = String::from_utf8_lossy(&output.stdout);
        assert!(!child_env.contains(&name), "a child inherited {name}");
        assert!(!child_env.contains(&secret), "a child inherited the secret");
        // SAFETY: as above.
        assert_eq!(unsafe { take_env_secret(&name) }, None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn build_sweeps_the_agent_ledger_before_journal_restore() {
        // Installing the ledger is process-wide. Isolate it from other tests.
        const DATA: &str = "REIN_AGENT_LEDGER_TEST_DATA";
        if let Some(data) = std::env::var_os(DATA) {
            let config = Config::with_data_dir(data);
            let blocked = config.event_db_path().is_dir();
            let mut builder = DaemonBuilder::new(config)
                .without_title_agents()
                .with_catalog(Arc::new(StaticHarnessCatalog::new()));
            builder.agent_ledger = true;
            let result = builder.build().await;
            if blocked {
                assert!(
                    result
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("open event journal")
                );
            } else {
                result.expect("build");
            }
            return;
        }

        for block_restore in [true, false] {
            let data = tempfile::tempdir().unwrap();
            let path = crate::agent_ledger::tests::leave_dead_owner_ledger(data.path());
            if block_restore {
                // If the hook moves below journal open this run will leave the ledger behind.
                std::fs::create_dir(Config::with_data_dir(data.path()).event_db_path()).unwrap();
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "daemon::tests::build_sweeps_the_agent_ledger_before_journal_restore",
                ])
                .env(DATA, data.path())
                .status()
                .unwrap();
            assert!(status.success());
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_stop_signal_wins_over_an_update_restart() {
        assert_eq!(after_serve(true, false), AfterServe::Restart);
        assert_eq!(after_serve(true, true), AfterServe::Exit);
        assert_eq!(after_serve(false, true), AfterServe::Exit);
        assert_eq!(after_serve(false, false), AfterServe::Exit);
    }

    /// A daemon taking over from one restarting in place waits for its
    /// data-folder lock; any other start fails at once.
    #[test]
    fn a_handed_over_start_waits_for_the_data_folder_lock() {
        let dir = tempfile::tempdir().unwrap();
        let held = DataDirLock::acquire_waiting(dir.path(), std::time::Duration::ZERO).unwrap();
        assert!(
            DataDirLock::acquire_waiting(dir.path(), std::time::Duration::ZERO).is_err(),
            "a plain start fails at once"
        );
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        DataDirLock::acquire_waiting(dir.path(), std::time::Duration::from_secs(10))
            .expect("the handed-over start gets it once released");
        release.join().unwrap();
    }

    fn bound(addr: &str) -> (SocketAddr, server::ListenerKind) {
        let addr: SocketAddr = addr.parse().expect("address");
        (addr, server::ListenerKind::for_bind(addr))
    }

    #[test]
    fn the_mcp_socket_follows_the_loopback_socket_it_serves() {
        let ipv6 = bound("[::1]:47800");
        assert_eq!(mcp_serving_socket(&[ipv6]), Some(ipv6.0));

        // A wildcard bind answers this machine on its own port, under the
        // matching loopback name.
        assert_eq!(
            mcp_serving_socket(&[bound("0.0.0.0:47800")]),
            Some("127.0.0.1:47800".parse().expect("addr"))
        );
        assert_eq!(
            mcp_serving_socket(&[bound("[::]:47800")]),
            Some("[::1]:47800".parse().expect("addr"))
        );

        // A loopback extra bind is the eligible socket when the primary is not.
        let extra = bound("127.0.0.1:5000");
        assert_eq!(
            mcp_serving_socket(&[bound("192.168.1.5:47800"), extra]),
            Some(extra.0)
        );

        // A concrete LAN bind with no loopback socket has nowhere to serve.
        assert_eq!(mcp_serving_socket(&[bound("192.168.1.5:47800")]), None);
    }

    /// A power cut can damage several files at once; the daemon still starts
    /// (ADR-262).
    #[tokio::test]
    async fn damaged_data_files_never_stop_the_daemon_from_starting() {
        for damaged in crate::atomic_file::DAMAGED {
            let data = tempfile::tempdir().expect("data");
            for file in [
                "forge-accounts.json",
                "forge-hosts.json",
                "linear-accounts.json",
                "linear-projects.json",
                "jira-accounts.json",
                "jira-projects.json",
                "connect-credentials.json",
                "devices.json",
                "projects.json",
                "acp-agents.json",
                "mcp-agent-tools.json",
                "network-access.json",
            ] {
                std::fs::write(data.path().join(file), damaged).expect("damage");
            }
            let mut config = Config::with_data_dir(data.path());
            config.tailscale = TailscaleMode::Off;
            DaemonBuilder::new(config)
                .without_title_agents()
                .with_catalog(Arc::new(StaticHarnessCatalog::with(Arc::new(
                    rein_harness::FakeHarness::new(),
                ))))
                .build()
                .await
                .expect("the daemon starts");
        }
    }

    /// The load sampler stops with the daemon (ADR-140): a daemon shut down
    /// on a runtime that keeps running leaves no sampling loop behind.
    #[tokio::test]
    async fn the_load_sampler_stops_when_the_daemon_does() {
        let data = tempfile::tempdir().expect("data");
        let config = Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: TailscaleMode::Auto,
            network_access: None,
            network_port: 0,
        };
        let daemon = DaemonBuilder::new(config)
            .without_title_agents()
            .with_catalog(Arc::new(StaticHarnessCatalog::with(Arc::new(
                rein_harness::FakeHarness::new(),
            ))))
            .build()
            .await
            .expect("daemon");
        let bound = daemon.bind().await.expect("bind");
        let load = Arc::clone(&bound.state.host_load);
        let serving = data.path().join(crate::serving::SERVING_FILE);
        assert!(serving.exists(), "a bound daemon names its port");
        let (shutdown, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            bound
                .serve(async move {
                    let _ = rx.await;
                })
                .await
        });
        let wait_for = |sampling: bool| {
            let load = Arc::clone(&load);
            async move {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                while load.is_sampling() != sampling {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "sampling never became {sampling}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        };
        wait_for(true).await;
        let _ = shutdown.send(());
        task.await.expect("serve task").expect("serve");
        assert!(!serving.exists(), "a stopped one vouches for no port");
        wait_for(false).await;
    }

    /// The first start after an update from a version that recorded no worktree
    /// token (ADR-264): a file rewind the old daemon died in is rolled back, and
    /// a watch with news starts a turn in the thread's worktree at once. Both
    /// know it for the thread's own by then. A rewind that was interrupted in a
    /// worktree which was then removed is never put back in the one that comes in its
    /// place.
    #[tokio::test]
    async fn an_older_threads_worktree_is_known_before_anything_at_startup_asks() {
        use crate::pr_links::{StoredPrWatch, tests as pull_requests};

        let data = tempfile::tempdir().expect("data");
        let repo = tempfile::tempdir().expect("repo");
        let git = |args: &[&str]| {
            crate::worktrees::git::run(repo.path(), args)
                .unwrap_or_else(|error| panic!("git {args:?}: {error}"))
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "wt@rein.invalid"]);
        git(&["config", "user.name", "rein test"]);
        std::fs::write(repo.path().join("README.md"), "hello\n").expect("readme");
        git(&["add", "README.md"]);
        git(&["commit", "-q", "-m", "init"]);
        let server = wiremock::MockServer::start().await;
        pull_requests::serve_pr(&server, false).await;
        pull_requests::sign_in(data.path(), &server);
        let pull_request = pull_requests::wiremock_repo(&server);

        let start = async || {
            let mut config = Config::with_data_dir(data.path());
            config.tailscale = TailscaleMode::Off;
            let harness = rein_harness::FakeHarness::new();
            DaemonBuilder::new(config)
                .without_title_agents()
                .with_catalog(Arc::new(StaticHarnessCatalog::with(Arc::new(
                    harness.with_kind(rein_protocol::HarnessKind::Codex),
                ))))
                .build()
                .await
                .expect("the daemon starts")
        };
        // How each turn of the thread ended, once `count` have.
        let ended = async |daemon: &Daemon, thread_id: &rein_protocol::ThreadId, count: usize| {
            for _ in 0..600 {
                let events = daemon.manager.replay_global_since(0).await;
                let ended: Vec<_> = events
                    .expect("events")
                    .iter()
                    .filter(|wire| wire.thread_id == *thread_id)
                    .filter_map(|wire| match &wire.event {
                        rein_protocol::Event::TurnCompleted { status, .. } => Some(*status),
                        _ => None,
                    })
                    .collect();
                if ended.len() >= count {
                    return ended;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("turn {count} never ended");
        };
        let stop = async |daemon: Daemon| {
            daemon.pr_links.shutdown();
            daemon.manager.shutdown().await;
        };

        let daemon = start().await;
        daemon.manager.set_file_rewind_enabled(true);
        let request = crate::threads::NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: daemon.manager.local_host(),
            harness: rein_protocol::HarnessKind::Codex,
            agent_id: None,
            workspace_path: repo.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "start".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: Some(rein_protocol::WorktreeRequest::Generated(true)),
            start_from_origin: false,
            chat: false,
            start_id: None,
        };
        let created = daemon.manager.create_thread(request).await.expect("create");
        let thread_id = created.thread_id;
        ended(&daemon, &thread_id, 1).await;
        let before = daemon.manager.thread_meta(&thread_id).await.expect("meta");
        let path = PathBuf::from(&before.workspace_path);
        // As the request handler does after every create, then as now.
        daemon
            .worktrees
            .register_thread_worktree(&thread_id, &before.workspace_path)
            .await;
        // The agent is on a branch of its own by now.
        crate::worktrees::git::run(&path, ["checkout", "-q", "-b", "mine"]).expect("switch");

        let links = &daemon.pr_links;
        links
            .link(&thread_id, None, &pull_request, 7)
            .await
            .expect("link");
        links
            .watch(&thread_id, &pull_request, 7)
            .await
            .expect("watch");
        let told = links.told().pop();
        assert!(told.is_some());

        // The old daemon died before the rewind was committed.
        std::fs::write(path.join("README.md"), "after\n").expect("edit");
        let interrupted_rewind = |daemon: &Daemon| {
            let prepared = crate::rewind::prepare_restore(
                &daemon.fs.snapshots(),
                &path,
                &thread_id,
                std::slice::from_ref(&created.turn_id),
            )
            .expect("prepare");
            crate::rewind::apply_restore(&prepared).expect("apply");
        };
        interrupted_rewind(&daemon);
        let readme = || std::fs::read_to_string(path.join("README.md")).expect("readme");
        assert_eq!(readme(), "hello\n");
        stop(daemon).await;

        // The rows as 2.9.1 wrote them, and news for the watch.
        let database = Config::with_data_dir(data.path()).event_db_path();
        let journal = crate::journal::SqliteJournal::connect(&database)
            .await
            .expect("journal");
        let mut older = before.clone();
        older.checkout = None;
        journal.upsert_thread(&older).await.expect("row");
        journal
            .replace_pr_watches(&[StoredPrWatch {
                dispatch: None,
                thread_id: thread_id.clone(),
                account_id: "acct_1".into(),
                repo: pull_request.clone(),
                number: 7,
                grant: None,
                watched_at: chrono::Utc::now(),
                told,
            }])
            .await
            .expect("watch");
        drop(journal);
        server.reset().await;
        pull_requests::serve_pr(&server, true).await;

        let daemon = start().await;
        assert_eq!(readme(), "after\n", "the rewind is rolled back");
        assert!(crate::rewind::pending_restore_ids(&daemon.fs.snapshots()).is_empty());
        let turns = ended(&daemon, &thread_id, 2).await;
        assert_eq!(turns[1], rein_protocol::TurnStatus::Completed);
        let after = daemon.manager.thread_meta(&thread_id).await.expect("meta");
        assert!(before.worktree_identity.is_some());
        assert_eq!(after.worktree_identity, before.worktree_identity);

        // It dies in another rewind, and the worktree is removed before the next start.
        daemon.manager.note_checkout(&thread_id).await;
        interrupted_rewind(&daemon);
        assert_eq!(readme(), "hello\n");
        stop(daemon).await;
        git(&["worktree", "remove", path.to_str().expect("path")]);
        let daemon = start().await;
        let pending =
            |daemon: &Daemon| crate::rewind::pending_restore_ids(&daemon.fs.snapshots()).len();
        assert_eq!(pending(&daemon), 1, "kept while the worktree is away");
        let sent = daemon
            .manager
            .send_message(&thread_id, "go on".into(), Vec::new());
        sent.await.expect("send");
        let turns = ended(&daemon, &thread_id, 3).await;
        assert_eq!(turns[2], rein_protocol::TurnStatus::Completed);
        assert_eq!(pending(&daemon), 0, "not for the new checkout");
        let restores = std::fs::read_dir(daemon.fs.snapshots().restores_dir()).expect("restores");
        let kept: Vec<_> = restores.map(|entry| entry.expect("entry").path()).collect();
        let [kept] = &kept[..] else {
            panic!("{kept:?}");
        };
        let events = daemon.manager.replay_global_since(0).await.expect("events");
        assert!(events.iter().any(|wire| matches!(
            &wire.event,
            rein_protocol::Event::Error { message, .. }
                if message.contains(&kept.display().to_string())
        )));

        // What is written there since is nobody's to put back.
        std::fs::write(path.join("README.md"), "newer\n").expect("edit");
        stop(daemon).await;
        let daemon = start().await;
        assert_eq!(readme(), "newer\n", "the old rewind is not applied");
        assert!(kept.is_file());
        stop(daemon).await;
    }

    /// Stopping the daemon waits for a worktree rollback that has already
    /// started, instead of exiting while the checkout is still on disk.
    #[tokio::test]
    async fn shutdown_waits_for_a_started_worktree_rollback() {
        let data = tempfile::tempdir().expect("data");
        let repo = tempfile::tempdir().expect("repo");
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "wt@rein.invalid"]);
        run(&["config", "user.name", "rein test"]);
        std::fs::write(repo.path().join("README.md"), "hello\n").expect("readme");
        run(&["add", "README.md"]);
        run(&["commit", "-q", "-m", "init"]);

        let config = Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: TailscaleMode::Auto,
            network_access: None,
            network_port: 0,
        };
        let daemon = DaemonBuilder::new(config)
            .without_title_agents()
            .with_catalog(Arc::new(StaticHarnessCatalog::with(Arc::new(
                rein_harness::FakeHarness::new(),
            ))))
            .build()
            .await
            .expect("daemon");
        let creator = Arc::clone(&daemon.worktree_creator);
        let bound = daemon.bind().await.expect("bind");
        let (shutdown, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            bound
                .serve(async move {
                    let _ = rx.await;
                })
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let created = creator
            .create_for_thread(
                repo.path().to_str().expect("path"),
                &rein_protocol::WorktreeRequest::Named("shutdown/daemon".into()),
                "shutdown",
            )
            .await
            .expect("create");
        let path = created.path.clone();
        crate::worktrees::create::test_hooks::hold_rollback(
            path.clone(),
            std::time::Duration::from_secs(2),
        );
        crate::threads::rollback_worktree_for_test(created);
        let started = std::time::Instant::now();
        let _ = shutdown.send(());
        task.await.expect("serve task").expect("serve");
        assert!(
            started.elapsed() >= std::time::Duration::from_secs(1),
            "shutdown waited for the rollback it had started"
        );
        assert!(!path.exists(), "the checkout is gone");
        crate::worktrees::create::test_hooks::clear_rollback();
    }

    /// Only a real loopback listener serves OAuth, so only it is advertised.
    #[test]
    fn outside_agents_are_named_only_by_a_loopback_listener() {
        let loopback = bound("127.0.0.1:47800");
        assert_eq!(outside_serving_socket(&[loopback]), Some(loopback.0));

        // The hub may use a wildcard's loopback name; OAuth cannot.
        assert_eq!(outside_serving_socket(&[bound("0.0.0.0:47800")]), None);
        assert_eq!(outside_serving_socket(&[bound("[::]:47800")]), None);

        let extra = bound("127.0.0.1:5000");
        assert_eq!(
            outside_serving_socket(&[bound("192.168.1.5:47800"), extra]),
            Some(extra.0)
        );
        assert_eq!(outside_serving_socket(&[bound("192.168.1.5:47800")]), None);
    }
}
