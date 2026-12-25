//! `reind service`: run the daemon as a per-user background service.
//!
//! Linux uses the systemd user unit that ships in `packaging/daemon/systemd`,
//! macOS the launch agent in `packaging/daemon/launchd`, and Windows a
//! per-user Task Scheduler task (a scheduled task, not a service: the daemon
//! does not speak the Service Control Manager protocol). Every external command
//! runs from an argument array — never a shell string — so a path with a space
//! or a quote cannot turn into a second command.
//!
//! The unit/plist/task is rendered from the file that ships with the release,
//! with this executable's absolute path and the current data directory
//! substituted. Installation is idempotent: an identical unit is kept, and the
//! platform's enable/start step is still applied so a stopped service is
//! repaired. A launch agent that is already running with an unchanged plist is
//! left alone, so reinstalling does not bounce a healthy daemon.
//!
//! The Windows task is named per account (`rein-<user>`), because Task
//! Scheduler names are machine-wide and two users must not share one task.

use std::ffi::OsStr;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

use crate::config::Config;

/// The systemd user unit name.
pub const UNIT_NAME: &str = "reind.service";
/// The launchd job label.
pub const LAUNCHD_LABEL: &str = "dev.rein.reind";
/// h4rn 1.x's launchd label; handled like [`LEGACY_UNIT_NAME`].
pub use crate::legacy::LEGACY_LAUNCHD_LABEL;
/// h4rn 1.x's systemd unit; used while it is the only one installed, and
/// replaced by `reind service install` (ADR-066).
pub use crate::legacy::LEGACY_UNIT_NAME;

/// The systemd unit this host's service is registered under: rein's, or
/// h4rn 1.x's while only that one is installed.
pub fn systemd_unit_name() -> &'static str {
    // Unit tests never look at the real home's units.
    if cfg!(test) {
        return UNIT_NAME;
    }
    match home_dir() {
        Ok(home) => systemd_unit_name_in(&home, xdg_config_home().as_deref()),
        Err(_) => UNIT_NAME,
    }
}

/// [`systemd_unit_name`] under a given home and XDG config directory.
pub fn systemd_unit_name_in(home: &Path, xdg_config_home: Option<&Path>) -> &'static str {
    let new = systemd_unit_path_named(home, xdg_config_home, UNIT_NAME);
    let legacy = systemd_unit_path_named(home, xdg_config_home, LEGACY_UNIT_NAME);
    if !new.exists() && legacy.exists() {
        LEGACY_UNIT_NAME
    } else {
        UNIT_NAME
    }
}

/// The launchd label this host's service is registered under, like
/// [`systemd_unit_name`].
pub fn launchd_label() -> &'static str {
    if cfg!(test) {
        return LAUNCHD_LABEL;
    }
    match home_dir() {
        Ok(home) => launchd_label_in(&home),
        Err(_) => LAUNCHD_LABEL,
    }
}

/// [`launchd_label`] under a given home.
pub fn launchd_label_in(home: &Path) -> &'static str {
    if !launchd_plist_path_named(home, LAUNCHD_LABEL).exists()
        && launchd_plist_path_named(home, LEGACY_LAUNCHD_LABEL).exists()
    {
        LEGACY_LAUNCHD_LABEL
    } else {
        LAUNCHD_LABEL
    }
}

/// The listen address a service environment names: `REIN_BIND`, else the
/// `H4RN_BIND` a 1.x unit or plist set (the daemon reads it the same way).
fn bind_in(variables: Vec<(String, String)>) -> Option<String> {
    let find = |name: &str| {
        variables
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    find("REIN_BIND").or_else(|| find(&legacy_env("REIN_BIND")))
}

/// The 1.x name of a `REIN_*` variable a 1.x unit, plist or task may set.
fn legacy_env(name: &str) -> String {
    rein_protocol::legacy::legacy_env_name(name).unwrap_or_else(|| name.to_owned())
}

/// The data directory a service environment names, `REIN_DATA_DIR` or 1.x's
/// `H4RN_DATA_DIR`.
fn data_dir_in(variables: &[(String, String)]) -> Option<PathBuf> {
    ["REIN_DATA_DIR".to_owned(), legacy_env("REIN_DATA_DIR")]
        .iter()
        .find_map(|name| {
            variables
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| PathBuf::from(value))
        })
}
/// The Task Scheduler names older releases used beside `task`: h4rn 1.x's
/// per-account `h4rn-<user>` and the machine-wide `h4rn` before it (ADR-066).
pub fn legacy_windows_tasks_for(task: &str) -> Vec<String> {
    let per_account = match task.strip_prefix("rein") {
        Some(rest) => format!("{}{rest}", rein_protocol::legacy::LEGACY_APP_DIR),
        None => return Vec::new(),
    };
    let mut names = vec![per_account];
    if !names
        .iter()
        .any(|name| name == rein_protocol::legacy::LEGACY_APP_DIR)
    {
        names.push(rein_protocol::legacy::LEGACY_APP_DIR.to_owned());
    }
    names
}

const SYSTEMD_TEMPLATE: &str = include_str!("../../../packaging/daemon/systemd/reind.service");
const LAUNCHD_TEMPLATE: &str =
    include_str!("../../../packaging/daemon/launchd/dev.rein.reind.plist");
const WINDOWS_INSTALL_SCRIPT: &str =
    include_str!("../../../packaging/daemon/windows/install-scheduled-task.ps1");
const WINDOWS_UNINSTALL_SCRIPT: &str =
    include_str!("../../../packaging/daemon/windows/uninstall-scheduled-task.ps1");

/// One external command, as an executable and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Program to execute.
    pub program: String,
    /// Arguments, passed one by one without a shell.
    pub args: Vec<String>,
}

impl CommandSpec {
    /// Builds a command from a program and arguments.
    pub fn new<I, S>(program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// A readable form for error messages.
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(quote_for_display)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The platform whose service manager this host uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServicePlatform {
    /// Linux systemd user units.
    Systemd,
    /// macOS launch agents.
    Launchd,
    /// Windows Task Scheduler.
    Windows,
}

impl ServicePlatform {
    /// The platform this binary was built for.
    pub const fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Systemd
        }
        #[cfg(target_os = "macos")]
        {
            Self::Launchd
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Self::Systemd
        }
    }

    /// A short name for output.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Launchd => "launchd",
            Self::Windows => "Task Scheduler",
        }
    }
}

/// What the platform's service manager reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServiceStatus {
    /// Whether the unit/plist/task exists.
    pub installed: bool,
    /// Whether it is running now.
    pub active: bool,
    /// Whether it starts at login/boot; `None` when the platform does not say.
    pub enabled: Option<bool>,
}

/// What the installed service actually runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstalledService {
    /// No unit/plist/task is installed.
    NotInstalled,
    /// The service launches this executable.
    Runs(PathBuf),
    /// A service is installed, but its executable could not be read.
    Unknown,
}

/// The registered service and the health endpoint its own daemon uses.
///
/// `reind update` probes this endpoint, never the updater's own `--bind`: the
/// daemon that has to restart is the one the unit, plist or task starts, and its
/// bind address lives in that service's environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisteredTarget {
    /// No unit/plist/task is installed.
    NotInstalled,
    /// The service and the endpoint resolved from its own configuration.
    Runs {
        /// Executable the service launches.
        binary: PathBuf,
        /// Health endpoint the service's daemon listens on.
        health: SocketAddr,
        /// Data directory the service's daemon runs with (`--data-dir` or
        /// `REIN_DATA_DIR`), when the service names one; `None` means the
        /// daemon's own default.
        data_dir: Option<PathBuf>,
    },
    /// A service exists, but its executable or endpoint could not be verified.
    Unverified {
        /// Why the target could not be verified.
        reason: String,
    },
}

/// The decision about restarting after a binary was replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartDecision {
    /// Restart the service: it runs the binary that was replaced.
    Restart,
    /// Nothing is installed, so the user restarts the daemon by hand.
    NotInstalled,
    /// The service runs another installation; do not restart it.
    OtherInstall(PathBuf),
    /// The installed service's executable could not be read.
    Unknown,
}

/// What `reind update` should tell the user after replacing the binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartOutcome {
    /// The service was restarted.
    Restarted,
    /// No service is installed.
    NotInstalled,
    /// The service runs a different binary and was left alone.
    OtherInstall(PathBuf),
    /// The service is installed but its executable could not be read.
    UnknownInstall,
    /// The restart was attempted and failed; the binary is still installed.
    Failed(String),
}

/// The `service` subcommands.
#[derive(Clone, Copy, Debug, clap::Subcommand)]
pub enum ServiceCommand {
    /// Install (or repair) the service and start it.
    Install {
        /// Install even from a build or temporary directory.
        #[arg(long)]
        force: bool,
        /// Whether `--data-dir`/`REIN_DATA_DIR` named the data directory.
        /// Set from the global option, not parsed here.
        #[arg(skip)]
        explicit_data_dir: bool,
        /// Whether `--bind`/`REIN_BIND` named the listen address.
        /// Set from the global option, not parsed here.
        #[arg(skip)]
        explicit_bind: bool,
    },
    /// Stop and remove the service; the data directory is kept.
    Uninstall,
    /// Report whether the service is installed, running and enabled.
    Status,
    /// Restart the service.
    Restart,
    /// Show recent service logs.
    Logs,
}

/// Runs one `reind service` subcommand.
pub fn run(config: &Config, command: ServiceCommand) -> Result<()> {
    match command {
        ServiceCommand::Install {
            force,
            explicit_data_dir,
            explicit_bind,
        } => install_with_bind(config, force, explicit_data_dir, explicit_bind),
        ServiceCommand::Uninstall => uninstall(),
        ServiceCommand::Status => status(),
        ServiceCommand::Restart => restart(config),
        ServiceCommand::Logs => logs(),
    }
}

/// Installs and starts the service for the current user.
///
/// `explicit_data_dir` says the person named `config.data_dir`; it is then
/// used as it is, even over the folder an h4rn 1.x service ran with.
pub fn install(config: &Config, force: bool, explicit_data_dir: bool) -> Result<()> {
    install_with_bind(config, force, explicit_data_dir, false)
}

/// Like [`install`], additionally honoring an explicit `--bind`/`REIN_BIND`
/// when writing a systemd unit (ADR-179: per-distro WSL ports).
pub fn install_with_bind(
    config: &Config,
    force: bool,
    explicit_data_dir: bool,
    explicit_bind: bool,
) -> Result<()> {
    let binary = current_binary_path()?;
    if !force && is_build_or_temp_path(&binary, &std::env::temp_dir()) {
        bail!(
            "refusing to install a service for {}: it is a build or temporary path and would \
             disappear; install reind outside target/ (or pass --force if you are sure)",
            binary.display()
        );
    }
    // h4rn 1.x's service goes first, so its daemon has stopped (and released
    // the port and its data folder) before this one starts (ADR-066).
    let legacy_data_dir = retire_legacy_service()?;
    let home = home_dir().ok();
    let data_dir = install_data_dir(DataDirSources {
        configured: &config.data_dir,
        explicit: explicit_data_dir,
        legacy_service: legacy_data_dir,
        installed_service: home.as_deref().and_then(installed_service_data_dir),
        base: &crate::config::platform_data_dir(),
        home: home.as_deref(),
        launchd: ServicePlatform::current() == ServicePlatform::Launchd,
    });
    let data_dir = absolute_path(&data_dir)?;
    crate::config::create_private_dir(&data_dir)?;

    let bind = if explicit_bind {
        config.bind
    } else {
        installed_service_bind(home.as_deref()).unwrap_or(config.bind)
    };

    match ServicePlatform::current() {
        ServicePlatform::Systemd => install_systemd(&binary, &data_dir, bind)?,
        ServicePlatform::Launchd => install_launchd(&binary, &data_dir)?,
        ServicePlatform::Windows => install_windows(&binary, &data_dir)?,
    }
    Ok(())
}

/// The `REIN_BIND` an existing systemd service unit already runs with, if any.
fn installed_service_bind(home: Option<&Path>) -> Option<SocketAddr> {
    if ServicePlatform::current() != ServicePlatform::Systemd {
        return None;
    }
    let home = home?;
    let unit_path = systemd_unit_path_in(home, xdg_config_home().as_deref());
    let unit = SystemdUnitText::read(&unit_path).ok()?;
    let bind = bind_in(unit.environment(home))?;
    crate::config::parse_addr(&bind).ok()
}

/// What `reind service install` knows when it picks the data directory.
struct DataDirSources<'a> {
    /// The directory `--data-dir`/`REIN_DATA_DIR` or the default resolved to.
    configured: &'a Path,
    /// Whether the person named it (`--data-dir`, `REIN_DATA_DIR`).
    explicit: bool,
    /// The folder h4rn 1.x's service ran with, if it named one.
    legacy_service: Option<PathBuf>,
    /// The folder rein's own installed service runs with, if it names one.
    installed_service: Option<PathBuf>,
    /// The platform data directory (`<base>/rein` is the default).
    base: &'a Path,
    home: Option<&'a Path>,
    /// Whether this is a macOS launch agent, whose 1.x installer kept its
    /// data in `~/.local/share/h4rn`.
    launchd: bool,
}

/// The data directory a new service runs with.
///
/// An explicit one is kept, even when it is the default spelling: it wins over
/// whatever a 1.x service used. Otherwise the default is resolved again now
/// that a 1.x daemon may have stopped, so its folder can move to the rein
/// name; a 1.x service that ran a custom folder keeps that folder, and so does
/// a rein service being reinstalled. The folder 1.x's macOS `install.sh` launch
/// agent used (`~/.local/share/h4rn`) was that installer's default, so it
/// follows the move to `~/.local/share/rein` (ADR-066). That folder is found
/// even when no plist names it any more (1.x's agent was uninstalled first, or
/// an earlier upgrade was interrupted after retiring it), as long as the
/// platform folder holds no data: a launch agent never starts on an empty
/// folder while the 1.x installer's one has data.
fn install_data_dir(sources: DataDirSources<'_>) -> PathBuf {
    let DataDirSources {
        configured,
        explicit,
        legacy_service,
        installed_service,
        base,
        home,
        launchd,
    } = sources;
    let new_default = base.join(crate::config::APP_DIR);
    let legacy_default = base.join(rein_protocol::legacy::LEGACY_APP_DIR);
    let is_default = |path: &Path| path == new_default || path == legacy_default;
    if explicit || !is_default(configured) {
        return configured.to_path_buf();
    }
    if let Some(custom) = legacy_service.filter(|custom| !is_default(custom)) {
        if let Some((installer_legacy, installer_new)) =
            home.map(crate::legacy::launchd_installer_dirs)
            && custom == installer_legacy
        {
            let resolved = crate::legacy::resolve_moved_dir(&installer_legacy, &installer_new);
            println!(
                "Using {} for h4rn's launch agent data folder {}",
                resolved.display(),
                installer_legacy.display()
            );
            return resolved;
        }
        println!(
            "Keeping the data directory the h4rn service used: {}",
            custom.display()
        );
        return custom;
    }
    if let Some(current) = installed_service.filter(|current| !is_default(current)) {
        println!(
            "Keeping the data directory the installed service uses: {}",
            current.display()
        );
        return current;
    }
    if launchd && let Some(home) = home {
        let (installer_legacy, installer_new) = crate::legacy::launchd_installer_dirs(home);
        let installer = crate::legacy::peek_moved_dir(&installer_legacy, &installer_new);
        if crate::legacy::has_data(&installer) {
            let platform = crate::legacy::peek_default_data_dir(base);
            if !crate::legacy::has_data(&platform) {
                let resolved = crate::legacy::resolve_moved_dir(&installer_legacy, &installer_new);
                println!(
                    "Using {}, the data folder h4rn's launch agent used",
                    resolved.display()
                );
                return resolved;
            }
            println!(
                "Using {}; {} (h4rn's launch agent folder) is left as it is",
                platform.display(),
                installer.display()
            );
        }
    }
    crate::legacy::resolve_default_data_dir(base)
}

/// The data directory rein's installed systemd unit or launch agent names,
/// so reinstalling (or rerunning `install.sh`) keeps it. Windows' task is
/// rewritten with the default unless `--data-dir` names another.
fn installed_service_data_dir(home: &Path) -> Option<PathBuf> {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => {
            let path = systemd_unit_path_named(home, xdg_config_home().as_deref(), UNIT_NAME);
            let unit = SystemdUnitText::read(&path).ok()?;
            data_dir_in(&unit.environment(home))
        }
        ServicePlatform::Launchd => {
            let plist = std::fs::read_to_string(launchd_plist_path_in(home)).ok()?;
            data_dir_in(&launchd_environment(&plist))
        }
        ServicePlatform::Windows => None,
    }
}

/// Stops and removes h4rn 1.x's service, returning the data directory it ran
/// with when it named one. Windows' install script removes the legacy task
/// after the new one is registered; here its action is only read.
fn retire_legacy_service() -> Result<Option<PathBuf>> {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => retire_legacy_systemd(),
        ServicePlatform::Launchd => retire_legacy_launchd(),
        ServicePlatform::Windows => legacy_windows_data_dir_with(
            &windows_task_name(),
            command_available("powershell"),
            &|spec| run_capture_allow_failure(spec).map(CommandOutput::from_process),
        ),
    }
}

/// The data directory h4rn 1.x's scheduled task passes to its daemon, if any.
///
/// The install script removes that task, so its action is read first: a task
/// registered with `--data-dir D:\h4rn-data` must hand that folder to the new
/// one. An installed task whose action cannot be read fails closed, before
/// anything is registered or removed (ADR-066).
pub(crate) fn legacy_windows_data_dir_with(
    task: &str,
    powershell_available: bool,
    run: CommandRunner<'_>,
) -> Result<Option<PathBuf>> {
    if !powershell_available {
        // `install_windows` stops on the missing PowerShell before it can
        // remove anything.
        return Ok(None);
    }
    for legacy in legacy_windows_tasks_for(task) {
        let refusal = |problem: String| {
            anyhow::anyhow!(
                "{problem}, so it was left in place and nothing was installed. Check which data \
                 folder its action passes in Task Scheduler, remove it with `reind service \
                 uninstall`, then run `reind service install --data-dir <that folder>`"
            )
        };
        let status = run(&windows_status_command(&legacy)).map_err(|error| {
            refusal(format!(
                "the status of h4rn's scheduled task {legacy} could not be read ({error})"
            ))
        })?;
        if !status.success {
            return Err(refusal(format!(
                "the status of h4rn's scheduled task {legacy} could not be read"
            )));
        }
        if !parse_windows_task_state(&status.text()).installed {
            continue;
        }
        let output = run(&windows_task_executable_command(&legacy)).map_err(|error| {
            refusal(format!(
                "the action of h4rn's scheduled task {legacy} could not be read ({error})"
            ))
        })?;
        if !output.success {
            return Err(refusal(format!(
                "the action of h4rn's scheduled task {legacy} could not be read"
            )));
        }
        let Some(action) = windows_task_action(&output.text()) else {
            return Err(refusal(format!(
                "the action of h4rn's scheduled task {legacy} could not be parsed"
            )));
        };
        return Ok(task_data_dir(&action.arguments));
    }
    Ok(None)
}

fn retire_legacy_systemd() -> Result<Option<PathBuf>> {
    let home = home_dir()?;
    let path = systemd_unit_path_named(&home, xdg_config_home().as_deref(), LEGACY_UNIT_NAME);
    if !path.exists() {
        return Ok(None);
    }
    let data_dir = SystemdUnitText::read(&path)
        .ok()
        .and_then(|unit| data_dir_in(&unit.environment(&home)));
    if command_available("systemctl") {
        // Fails harmlessly when it is not loaded.
        let _ = run_capture_allow_failure(&CommandSpec::new(
            "systemctl",
            ["--user", "disable", "--now", LEGACY_UNIT_NAME],
        ));
    }
    std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    // A daemon that ran under the h4rn unit healed it with a drop-in.
    remove_oom_policy_drop_in(&path);
    if command_available("systemctl") {
        let _ =
            run_capture_allow_failure(&CommandSpec::new("systemctl", ["--user", "daemon-reload"]));
    }
    println!("Stopped and removed h4rn's {LEGACY_UNIT_NAME}.");
    Ok(data_dir)
}

fn retire_legacy_launchd() -> Result<Option<PathBuf>> {
    let home = home_dir()?;
    let path = launchd_plist_path_named(&home, LEGACY_LAUNCHD_LABEL);
    if !path.exists() {
        return Ok(None);
    }
    let data_dir = std::fs::read_to_string(&path)
        .ok()
        .and_then(|plist| data_dir_in(&launchd_environment(&plist)));
    if command_available("launchctl") {
        for command in launchd_bootout_commands(current_uid()?, LEGACY_LAUNCHD_LABEL) {
            let _ = run_capture_allow_failure(&command);
        }
    }
    std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    println!("Stopped and removed h4rn's {LEGACY_LAUNCHD_LABEL} launch agent.");
    Ok(data_dir)
}

/// Stops and removes the service without touching the data directory.
pub fn uninstall() -> Result<()> {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => uninstall_systemd(),
        ServicePlatform::Launchd => uninstall_launchd(),
        ServicePlatform::Windows => uninstall_windows(),
    }
}

/// Prints installed/active/enabled and, on Linux, whether lingering is on.
pub fn status() -> Result<()> {
    let (platform, path, status) = match ServicePlatform::current() {
        ServicePlatform::Systemd => {
            let path = systemd_unit_path()?;
            let mut status = systemd_status()?;
            status.installed |= path.exists();
            (ServicePlatform::Systemd, path, status)
        }
        ServicePlatform::Launchd => {
            let path = launchd_plist_path()?;
            let mut status = launchd_status()?;
            status.installed |= path.exists();
            (ServicePlatform::Launchd, path, status)
        }
        ServicePlatform::Windows => (
            ServicePlatform::Windows,
            PathBuf::from(windows_installed_task().unwrap_or_else(windows_task_name)),
            windows_status()?,
        ),
    };

    print!("{}", format_status(platform, &path, status));
    if platform == ServicePlatform::Systemd {
        print_linger_advice();
    }
    Ok(())
}

/// Restarts the installed service.
pub fn restart(_config: &Config) -> Result<()> {
    if !is_installed()? {
        bail!("the reind service is not installed; run `reind service install` first");
    }
    restart_current_service()
}

fn restart_current_service() -> Result<()> {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => {
            ensure_available("systemctl")?;
            run_checked(&systemd_restart_command())?;
            println!("Restarted {}.", systemd_unit_name());
        }
        ServicePlatform::Launchd => {
            ensure_available("launchctl")?;
            run_checked(&launchd_restart_command(current_uid()?))?;
            println!("Restarted {}.", launchd_label());
        }
        ServicePlatform::Windows => {
            ensure_available("schtasks")?;
            let task = windows_installed_task().unwrap_or_else(windows_task_name);
            run_windows_restart(&task, |command| run_checked(command).map(|_| ()))?;
            println!("Restarted scheduled task {task}.");
        }
    }
    Ok(())
}

/// Shows recent logs, or the command that shows them when the tool is absent.
pub fn logs() -> Result<()> {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => {
            if command_available("journalctl") {
                run_inherit(&systemd_logs_command())
            } else {
                println!("journalctl is not installed; the service logs go to the journal.");
                println!(
                    "Run this on a host with journald: {}",
                    systemd_logs_command().display()
                );
                Ok(())
            }
        }
        ServicePlatform::Launchd => {
            let home = home_dir()?;
            let logs = home.join("Library").join("Logs").join("rein");
            println!(
                "Log:    {} (capped at 10 MB; reind.log.1 and reind.log.2 are older)",
                logs.join("reind.log").display()
            );
            println!("Errors: {}", logs.join("reind.err.log").display());
            println!();
            println!("  tail -n 200 {}", logs.join("reind.log").display());
            Ok(())
        }
        ServicePlatform::Windows => {
            let task = windows_installed_task().unwrap_or_else(windows_task_name);
            println!("Task Scheduler runs {task} without a console, so reind writes no log file.");
            println!("Run `reind serve` in a terminal to watch logs, or open Task Scheduler →");
            println!("{task} → History for start and exit events.");
            Ok(())
        }
    }
}

/// Whether the service is installed.
pub fn is_installed() -> Result<bool> {
    Ok(match ServicePlatform::current() {
        ServicePlatform::Systemd => systemd_unit_path()?.exists(),
        ServicePlatform::Launchd => launchd_plist_path()?.exists(),
        ServicePlatform::Windows => !matches!(installed_service(), InstalledService::NotInstalled),
    })
}

/// Whether the service manager says the service is running now.
///
/// Used by `reind update`: an active service whose daemon does not answer the
/// health check must block the update rather than look stopped. Errors count as
/// "not active"; the update's TCP probe still fails closed.
pub fn is_active() -> bool {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => systemd_status()
            .map(|status| status.active)
            .unwrap_or(false),
        ServicePlatform::Launchd => launchd_status()
            .map(|status| status.active)
            .unwrap_or(false),
        ServicePlatform::Windows => windows_status()
            .map(|status| status.active)
            .unwrap_or(false),
    }
}

/// The executable the installed service launches, read from the effective
/// unit/plist/task configuration.
pub fn installed_service() -> InstalledService {
    match registered_target() {
        RegisteredTarget::NotInstalled => InstalledService::NotInstalled,
        RegisteredTarget::Runs { binary, .. } => InstalledService::Runs(binary),
        RegisteredTarget::Unverified { .. } => InstalledService::Unknown,
    }
}

/// One external command's result, reduced to what the resolvers need.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CommandOutput {
    /// Whether the command exited successfully.
    pub success: bool,
    /// Standard output.
    pub stdout: Vec<u8>,
    /// Standard error, for a failed command's explanation.
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    fn from_process(output: Output) -> Self {
        Self {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: output.stderr,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Runs one external command, so a test can answer like systemctl/PowerShell
/// without running the real service manager.
pub(crate) type CommandRunner<'a> = &'a dyn Fn(&CommandSpec) -> Result<CommandOutput>;

/// Resolves the registered service and the health endpoint its daemon uses.
///
/// The endpoint follows the daemon's own precedence: the `--bind` argument in
/// the registered command line first, then `REIN_BIND` from the service's
/// environment (systemd `Environment=`/`EnvironmentFile=` and the user manager
/// environment, launchd `EnvironmentVariables`, or the account-wide Windows
/// environment), then the compiled default. reind has no config file, so there
/// is no config-file step. It is deliberately independent of the current
/// process's `--bind`/`REIN_BIND`, which may describe a different daemon.
pub fn registered_target() -> RegisteredTarget {
    registered_target_with(&|spec| run_capture_allow_failure(spec).map(CommandOutput::from_process))
}

fn registered_target_with(run: CommandRunner<'_>) -> RegisteredTarget {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => systemd_registered_target(run),
        ServicePlatform::Launchd => launchd_registered_target(),
        ServicePlatform::Windows => windows_registered_target(run),
    }
}

/// Decides whether `reind update` should restart the service.
pub fn restart_decision(service: &InstalledService, current: &Path) -> RestartDecision {
    match service {
        InstalledService::NotInstalled => RestartDecision::NotInstalled,
        InstalledService::Unknown => RestartDecision::Unknown,
        InstalledService::Runs(installed) if !same_binary(installed, current) => {
            RestartDecision::OtherInstall(installed.clone())
        }
        InstalledService::Runs(_) => RestartDecision::Restart,
    }
}

/// Restarts the service after replacing `current`, only when it runs that path.
pub fn restart_after_update(current: &Path) -> RestartOutcome {
    match restart_decision(&installed_service(), current) {
        RestartDecision::NotInstalled => RestartOutcome::NotInstalled,
        RestartDecision::Unknown => RestartOutcome::UnknownInstall,
        RestartDecision::OtherInstall(installed) => RestartOutcome::OtherInstall(installed),
        RestartDecision::Restart => match restart_current_service() {
            Ok(()) => RestartOutcome::Restarted,
            // The binary is already installed; a failed bounce is a warning.
            Err(error) => RestartOutcome::Failed(error.to_string()),
        },
    }
}

/// Whether two paths name the same file, tolerating symlinks and `..`.
pub fn same_binary(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    canonical(left) == canonical(right)
}

// --- The login shell's environment (ADR-220) --------------------------------

/// Set to `1` by the launch agent: `reind` then reads the login shell's
/// `PATH`, locale, CA and agent-socket variables when it starts, because
/// launchd starts it with none of them. A daemon from a terminal already has
/// them, and the desktop app passes them to its sidecar itself.
pub const LOGIN_SHELL_ENV_VAR: &str = "REIN_LOGIN_SHELL_ENV";

/// Adds the login shell's variables to this process's environment when the
/// service asked for it ([`LOGIN_SHELL_ENV_VAR`]), without replacing any
/// value already set. Returns a line for the log, which starts later: the
/// names it set, never their values.
///
/// # Safety
///
/// Changes the process environment: call it before any other thread exists
/// (before the async runtime starts). The thread that reads the shell's
/// output never reads the environment.
pub unsafe fn apply_login_shell_env() -> Option<String> {
    if std::env::var_os(LOGIN_SHELL_ENV_VAR).as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    // SAFETY: the caller guarantees no other thread reads the environment.
    unsafe { std::env::remove_var(LOGIN_SHELL_ENV_VAR) };
    let vars = match rein_shell_env::login_environment(rein_shell_env::DEFAULT_TIMEOUT) {
        Ok(vars) => vars,
        Err(error) => {
            return Some(format!(
                "running without the login shell's environment: {error}"
            ));
        }
    };
    let names: Vec<String> = vars.iter().map(|(name, _)| name.clone()).collect();
    for (name, value) in vars {
        // SAFETY: as above.
        unsafe { std::env::set_var(name, value) };
    }
    Some(if names.is_empty() {
        "the login shell's environment added nothing".to_owned()
    } else {
        format!("added the login shell's {}", names.join(", "))
    })
}

// --- Restart after a remote update (ADR-095) --------------------------------

/// The exit code a daemon uses after replacing its own binary, so the service
/// starts the new one: systemd's `Restart=on-failure` and launchd's
/// `KeepAlive { SuccessfulExit = false }` restart on any failure code, and the
/// Windows launcher loops on exactly this one.
pub const RESTART_EXIT_CODE: i32 = 75;

/// The variable the Windows task's launcher sets for the daemon it runs, with
/// [`WINDOWS_LAUNCHER_LOOP`] as its value: that launcher runs the daemon again
/// when it exits with [`RESTART_EXIT_CODE`]. An older launcher sets nothing.
pub const WINDOWS_LAUNCHER_ENV: &str = "REIN_SERVICE_LAUNCHER";

/// The value of [`WINDOWS_LAUNCHER_ENV`] from a launcher that loops.
pub const WINDOWS_LAUNCHER_LOOP: &str = "restart-loop";

/// Whether this process runs under rein's registered service, and whether
/// that service starts it again after it exits with [`RESTART_EXIT_CODE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Supervision {
    /// Started by hand, by a desktop app, or by a service that runs another
    /// installation: nothing would bring it back.
    NotStarted,
    /// Started by the registered service.
    Started {
        /// The service starts it again after a failure exit.
        restarts: bool,
    },
}

/// The command that reports the unit's main process and its effective
/// restart policy: `Restart=` and every exit-status list that changes what it
/// does with [`RESTART_EXIT_CODE`], drop-ins included.
pub fn systemd_supervision_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            systemd_unit_name(),
            "--property=MainPID,Restart,RestartPreventExitStatus,RestartForceExitStatus,SuccessExitStatus",
            "--no-pager",
        ],
    )
}

/// Whether a `systemctl show` exit-status list (`75 SIGKILL`, or empty)
/// names [`RESTART_EXIT_CODE`].
fn lists_restart_code(list: &str) -> bool {
    let code = RESTART_EXIT_CODE.to_string();
    list.split_whitespace().any(|status| status == code)
}

/// Reads `systemctl show` ([`systemd_supervision_command`]) for the process
/// `pid`.
///
/// Only the unit's main process is its daemon. Whether systemd starts it
/// again after it exits with [`RESTART_EXIT_CODE`] is the effective policy:
/// `RestartPreventExitStatus=` listing it never restarts;
/// `RestartForceExitStatus=` listing it always does; otherwise `always`
/// restarts, `on-failure` restarts unless `SuccessExitStatus=` makes the code
/// a clean exit, and `on-success` only when it does. `on-abnormal`,
/// `on-watchdog` and `on-abort` ignore exit codes.
pub fn parse_systemd_supervision(output: &str, pid: u32) -> Supervision {
    let mut main_pid = None;
    let mut restart = "";
    let mut prevent = false;
    let mut force = false;
    let mut success = false;
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "MainPID" => main_pid = value.parse::<u32>().ok(),
            "Restart" => restart = value,
            "RestartPreventExitStatus" => prevent = lists_restart_code(value),
            "RestartForceExitStatus" => force = lists_restart_code(value),
            "SuccessExitStatus" => success = lists_restart_code(value),
            _ => {}
        }
    }
    if main_pid != Some(pid) || pid == 0 {
        return Supervision::NotStarted;
    }
    let by_policy = match restart {
        "always" => true,
        "on-failure" => !success,
        "on-success" => success,
        _ => false,
    };
    Supervision::Started {
        restarts: !prevent && (force || by_policy),
    }
}

/// Whether a launch agent's `KeepAlive` starts it again after a failure exit:
/// `<true/>`, or a dictionary with `SuccessfulExit` set to `<false/>`.
pub fn launchd_restarts_on_failure(plist: &str) -> bool {
    let compact: String = plist.split_whitespace().collect();
    let Some(start) = compact.find("<key>KeepAlive</key>") else {
        return false;
    };
    let rest = &compact[start + "<key>KeepAlive</key>".len()..];
    if rest.starts_with("<true/>") {
        return true;
    }
    if !rest.starts_with("<dict>") {
        return false;
    }
    let body = rest.find("</dict>").map_or(rest, |end| &rest[..end]);
    body.contains("<key>SuccessfulExit</key><false/>")
}

/// Whether the job launchd has loaded starts it again after a failure exit,
/// from `launchctl print gui/<uid>/<label>` ([`launchd_status_command`]).
///
/// That is the policy that decides the restart, whatever the plist on disk
/// says since: an edit takes effect only when the job is loaded again.
/// `KeepAlive = true` prints as a `keepalive` property; a `KeepAlive`
/// dictionary prints its conditions in a `semaphores` block, where
/// `SuccessfulExit = false` reads `successful exit => 0`. With a
/// `semaphores` block only that condition restarts after exit
/// [`RESTART_EXIT_CODE`] (crashes, paths and other jobs do not). `None` when
/// the output does not describe a job, so the caller can fall back to the
/// plist.
pub fn parse_launchd_keepalive(output: &str) -> Option<bool> {
    let lines: Vec<&str> = output.lines().map(str::trim).collect();
    if !lines.iter().any(|line| line.starts_with("state =")) {
        return None;
    }
    if let Some(start) = lines.iter().position(|line| *line == "semaphores = {") {
        let restarts = lines[start + 1..]
            .iter()
            .take_while(|line| **line != "}")
            .any(|line| {
                line.split_once("=>").is_some_and(|(key, value)| {
                    key.trim() == "successful exit" && value.trim() == "0"
                })
            });
        return Some(restarts);
    }
    let keepalive = lines.iter().any(|line| {
        line.strip_prefix("properties =")
            .is_some_and(|value| value.split('|').any(|flag| flag.trim() == "keepalive"))
    });
    Some(keepalive)
}

/// [`parse_launchd_keepalive`] for this account's job, or `None` when
/// `launchctl` cannot say.
fn loaded_launchd_keepalive() -> Option<bool> {
    if !command_available("launchctl") {
        return None;
    }
    let output = run_capture_allow_failure(&launchd_status_command(current_uid().ok()?)).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_launchd_keepalive(&String::from_utf8_lossy(&output.stdout))
}

/// [`Supervision`] for this process, asking the platform's service manager.
///
/// `launcher_env` is the value [`WINDOWS_LAUNCHER_ENV`] had at startup, and
/// `launchd_job` the value of `XPC_SERVICE_NAME` (the job launchd started).
/// Blocking: it may run `systemctl` or PowerShell.
pub fn supervision(launcher_env: Option<&str>, launchd_job: Option<&str>) -> Supervision {
    match ServicePlatform::current() {
        ServicePlatform::Systemd => {
            if !command_available("systemctl") {
                return Supervision::NotStarted;
            }
            match run_capture_allow_failure(&systemd_supervision_command()) {
                Ok(output) if output.status.success() => parse_systemd_supervision(
                    &String::from_utf8_lossy(&output.stdout),
                    std::process::id(),
                ),
                _ => Supervision::NotStarted,
            }
        }
        ServicePlatform::Launchd => {
            if launchd_job != Some(launchd_label()) {
                return Supervision::NotStarted;
            }
            // The loaded job decides; the plist only when launchctl can't say.
            let restarts = loaded_launchd_keepalive().unwrap_or_else(|| {
                launchd_plist_path()
                    .ok()
                    .and_then(|path| std::fs::read_to_string(path).ok())
                    .is_some_and(|plist| launchd_restarts_on_failure(&plist))
            });
            Supervision::Started { restarts }
        }
        ServicePlatform::Windows => {
            if launcher_env == Some(WINDOWS_LAUNCHER_LOOP) {
                return Supervision::Started { restarts: true };
            }
            // An older launcher sets nothing. When the registered task runs
            // this very binary it is most likely what started it, and a
            // reinstall gives it the loop.
            match (installed_service(), current_binary_path()) {
                (InstalledService::Runs(binary), Ok(current)) if same_binary(&binary, &current) => {
                    Supervision::Started { restarts: false }
                }
                _ => Supervision::NotStarted,
            }
        }
    }
}

// --- Linux -----------------------------------------------------------------

/// The text of a systemd unit and the drop-ins that override it.
///
/// Drop-ins change the effective `ExecStart=` and `Environment=`, so both the
/// restart decision and the busy probe read the combined file set instead of
/// the base unit alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemdUnitText {
    /// The unit file itself.
    pub fragment: String,
    /// Drop-in files, in the order systemd applies them.
    pub dropins: Vec<String>,
}

impl SystemdUnitText {
    /// Reads a unit and every drop-in that systemd would apply to it.
    pub fn read(fragment: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(fragment)
            .with_context(|| format!("read {}", fragment.display()))?;
        let mut dropins = Vec::new();
        for path in systemd_dropin_files(fragment) {
            if let Ok(dropin) = std::fs::read_to_string(&path) {
                dropins.push(dropin);
            }
        }
        Ok(Self {
            fragment: text,
            dropins,
        })
    }

    /// The last `ExecStart=` in the unit and its drop-ins, expanded.
    ///
    /// `%h` and `%%` are resolved because systemd expands them before running
    /// the command; an empty assignment resets the list, as systemd documents.
    pub fn exec_start(&self, home: &Path) -> Option<String> {
        let mut current = None;
        for text in std::iter::once(&self.fragment).chain(self.dropins.iter()) {
            for line in text.lines() {
                let Some(value) = line.trim().strip_prefix("ExecStart=") else {
                    continue;
                };
                let value = value.trim();
                current = if value.is_empty() {
                    None
                } else {
                    Some(expand_systemd_specifiers(value, home))
                };
            }
        }
        current
    }

    /// The effective environment after drop-in overrides.
    pub fn environment(&self, home: &Path) -> Vec<(String, String)> {
        let mut variables: Vec<(String, String)> = Vec::new();
        for text in std::iter::once(&self.fragment).chain(self.dropins.iter()) {
            for line in text.lines() {
                let Some(value) = line.trim().strip_prefix("Environment=") else {
                    continue;
                };
                let assignments = parse_systemd_assignments(value);
                if assignments.is_empty() {
                    // `Environment=` with no assignment clears the list.
                    variables.clear();
                    continue;
                }
                for (key, value) in assignments {
                    let key = expand_systemd_specifiers(&key, home);
                    let value = expand_systemd_specifiers(&value, home);
                    match variables.iter_mut().find(|(existing, _)| *existing == key) {
                        Some(existing) => existing.1 = value,
                        None => variables.push((key, value)),
                    }
                }
            }
        }
        variables
    }

    /// The `EnvironmentFile=` files, in order, with whether a missing file is
    /// tolerated (`-/path`).
    ///
    /// A relative path is resolved against the unit's directory, which is where
    /// a user unit keeps its files.
    pub fn environment_files(&self, home: &Path) -> Vec<(PathBuf, bool)> {
        let mut files = Vec::new();
        for text in std::iter::once(&self.fragment).chain(self.dropins.iter()) {
            for line in text.lines() {
                let Some(value) = line.trim().strip_prefix("EnvironmentFile=") else {
                    continue;
                };
                for word in parse_systemd_words(value) {
                    let (path, optional) = match word.strip_prefix('-') {
                        Some(path) => (path, true),
                        None => (word.as_str(), false),
                    };
                    let path = expand_systemd_specifiers(path, home);
                    if !path.is_empty() {
                        files.push((PathBuf::from(path), optional));
                    }
                }
            }
        }
        files
    }

    /// The unit's environment after `EnvironmentFile=` files are applied.
    ///
    /// systemd applies the files in order and they override `Environment=`, so
    /// a later file wins over both an earlier file and an inline assignment.
    pub fn effective_environment(
        &self,
        home: &Path,
        unit_dir: &Path,
    ) -> std::result::Result<Vec<(String, String)>, String> {
        let mut variables = self.environment(home);
        apply_environment_files(&mut variables, self.environment_files(home), home, unit_dir)?;
        Ok(variables)
    }

    /// The `REIN_BIND` the unit sets, if any.
    pub fn bind(
        &self,
        home: &Path,
        unit_dir: &Path,
    ) -> std::result::Result<Option<String>, String> {
        Ok(bind_in(self.effective_environment(home, unit_dir)?))
    }

    /// The health endpoint the service's daemon uses.
    ///
    /// A unit that names no bind uses the daemon's compiled default, so this is
    /// still the service's own address and not the updater's.
    pub fn health_endpoint(
        &self,
        home: &Path,
        unit_dir: &Path,
    ) -> std::result::Result<SocketAddr, String> {
        let bind = self.bind(home, unit_dir)?;
        health_endpoint_for(bind.as_deref(), "the service unit")
    }
}

/// Applies `EnvironmentFile=` files over an environment, later files winning.
fn apply_environment_files(
    variables: &mut Vec<(String, String)>,
    files: Vec<(PathBuf, bool)>,
    home: &Path,
    unit_dir: &Path,
) -> std::result::Result<(), String> {
    for (path, optional) in files {
        let path = if path.is_absolute() {
            path
        } else {
            unit_dir.join(path)
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "EnvironmentFile {} could not be read: {error}",
                    path.display()
                ));
            }
        };
        for (key, value) in parse_environment_file(&text) {
            let key = expand_systemd_specifiers(&key, home);
            let value = expand_systemd_specifiers(&value, home);
            match variables.iter_mut().find(|(existing, _)| *existing == key) {
                Some(existing) => existing.1 = value,
                None => variables.push((key, value)),
            }
        }
    }
    Ok(())
}

/// The service manager's effective `Environment=` and `EnvironmentFiles=`.
///
/// Both values are asked for separately because `systemctl show --value` prints
/// an `EnvironmentFiles=` entry as `<path> (ignore_errors=yes|no)`, one per
/// line, and that is not distinguishable from a single property's output when
/// two properties are asked for at once. Runtime drop-ins appear here even
/// though they are not on disk under the user's config directory, which is why
/// the manager is the source of truth.
pub fn parse_systemd_manager_environment(
    environment: &str,
    environment_files: &str,
    home: &Path,
    unit_dir: &Path,
) -> std::result::Result<Vec<(String, String)>, String> {
    let mut variables: Vec<(String, String)> = Vec::new();
    for (key, value) in parse_systemd_assignments(environment) {
        let key = expand_systemd_specifiers(&key, home);
        let value = expand_systemd_specifiers(&value, home);
        match variables.iter_mut().find(|(existing, _)| *existing == key) {
            Some(existing) => existing.1 = value,
            None => variables.push((key, value)),
        }
    }
    let files = environment_files
        .lines()
        .filter_map(|line| parse_systemd_manager_environment_file(line, home))
        .collect();
    apply_environment_files(&mut variables, files, home, unit_dir)?;
    Ok(variables)
}

/// One `EnvironmentFiles=` line from `systemctl show --value`.
///
/// systemd prints `<path> (ignore_errors=yes|no)` for every file, never the
/// `-` prefix a unit file may use. `yes` means a missing file is tolerated.
fn parse_systemd_manager_environment_file(line: &str, home: &Path) -> Option<(PathBuf, bool)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let (path, optional) = match line.rsplit_once(" (ignore_errors=") {
        Some((path, flag)) => match flag.strip_suffix(')') {
            Some("yes") => (path, true),
            Some("no") => (path, false),
            _ => (line, false),
        },
        None => (line, false),
    };
    let path = expand_systemd_specifiers(path, home);
    (!path.is_empty()).then(|| (PathBuf::from(path), optional))
}

/// `KEY=VALUE` lines of a systemd `EnvironmentFile=`.
///
/// Blank lines and comments are skipped, and one layer of single or double
/// quotes is removed, as systemd does for a plain assignment.
fn parse_environment_file(text: &str) -> Vec<(String, String)> {
    let mut variables = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        let value = value.trim();
        let value = match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            Some(unquoted) => unquoted.to_owned(),
            None => match value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
                Some(unquoted) => unquoted.to_owned(),
                None => value.to_owned(),
            },
        };
        variables.push((key.trim().to_owned(), value));
    }
    variables
}

/// The health endpoint for a bind a service names, or the compiled default.
fn health_endpoint_for(
    bind: Option<&str>,
    source: &str,
) -> std::result::Result<SocketAddr, String> {
    match bind {
        None => Ok(default_health_endpoint()),
        Some(value) => crate::config::parse_addr(value).map_err(|error| {
            format!("REIN_BIND={value:?} in {source} is not a listen address: {error}")
        }),
    }
}

/// The value after `--bind` or `--bind=` in an argument list.
///
/// The last occurrence wins, as a later flag overrides an earlier one.
pub fn bind_argument<I, S>(arguments: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    flag_argument(arguments, "--bind")
}

/// The value after `--data-dir` or `--data-dir=` in an argument list, the
/// last one winning.
pub fn data_dir_argument<I, S>(arguments: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    flag_argument(arguments, "--data-dir").map(PathBuf::from)
}

/// The value after `flag` or `flag=` in an argument list, the last one winning.
fn flag_argument<I, S>(arguments: I, flag: &str) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut arguments = arguments.into_iter();
    let joined = format!("{flag}=");
    let mut found = None;
    while let Some(argument) = arguments.next() {
        let argument = argument.as_ref();
        if argument == flag {
            if let Some(value) = arguments.next() {
                found = Some(value.as_ref().to_owned());
            }
        } else if let Some(value) = argument.strip_prefix(&joined) {
            found = Some(value.to_owned());
        }
    }
    found
}

/// The daemon's compiled default health endpoint.
fn default_health_endpoint() -> SocketAddr {
    crate::config::DEFAULT_BIND
        .parse()
        .expect("the default bind address is valid")
}

/// Expands the systemd specifiers a path or environment value may contain.
fn expand_systemd_specifiers(value: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let mut expanded = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            expanded.push(ch);
            continue;
        }
        match chars.peek() {
            Some('%') => {
                chars.next();
                expanded.push('%');
            }
            Some('h') => {
                chars.next();
                expanded.push_str(&home);
            }
            _ => expanded.push('%'),
        }
    }
    expanded
}

/// Splits `Environment=` words the way systemd does, honouring quotes and
/// backslash escapes.
fn parse_systemd_assignments(value: &str) -> Vec<(String, String)> {
    parse_systemd_words(value)
        .into_iter()
        .filter_map(|word| {
            let (key, value) = word.split_once('=')?;
            (!key.is_empty()).then(|| (key.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Splits a unit directive's value into words, honouring quotes and escapes.
fn parse_systemd_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = value.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => break,
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                word.push(escaped);
                            }
                        }
                        other => word.push(other),
                    }
                }
            }
            '\\' => {
                if let Some(escaped) = chars.next() {
                    word.push(escaped);
                }
            }
            ch if ch.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            other => word.push(other),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Every drop-in file systemd applies to a unit, in application order.
///
/// Later file names override earlier ones; when the same file name exists in
/// two directories, the higher-priority directory wins, as in systemd.
pub fn systemd_dropin_files(fragment: &Path) -> Vec<PathBuf> {
    let name = fragment
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| UNIT_NAME.to_owned());
    let mut directories = Vec::new();
    if let Some(parent) = fragment.parent() {
        directories.push(parent.join(format!("{name}.d")));
    }
    for base in [
        "/etc/systemd/user",
        "/usr/local/lib/systemd/user",
        "/usr/lib/systemd/user",
    ] {
        directories.push(Path::new(base).join(format!("{name}.d")));
    }
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !file_name.ends_with(".conf") {
                continue;
            }
            if found.iter().any(|(existing, _)| *existing == file_name) {
                continue;
            }
            found.push((file_name, entry.path()));
        }
    }
    found.sort_by(|left, right| left.0.cmp(&right.0));
    found.into_iter().map(|(_, path)| path).collect()
}

/// The unit file systemd actually loaded, which may not be at the default path.
fn systemd_fragment_path_with(run: CommandRunner<'_>) -> Option<PathBuf> {
    if let Ok(output) = run(&systemd_fragment_path_command())
        && output.success
    {
        let path = output.text().trim().to_owned();
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    systemd_unit_path().ok()
}

fn systemd_registered_target(run: CommandRunner<'_>) -> RegisteredTarget {
    let Some(fragment) = systemd_fragment_path_with(run) else {
        return RegisteredTarget::Unverified {
            reason: "the systemd user unit path could not be resolved".to_owned(),
        };
    };
    let home = match home_dir() {
        Ok(home) => home,
        Err(error) => {
            return RegisteredTarget::Unverified {
                reason: error.to_string(),
            };
        }
    };
    systemd_target_from(&fragment, &home, run)
}

/// Resolves a systemd unit at an explicit path.
///
/// The loaded unit is the source of truth: `systemctl show` reports the
/// effective `ExecStart` including runtime drop-ins. The files are read only for
/// the environment and when systemctl cannot answer (it is unavailable, or the
/// unit is on disk but not loaded yet).
pub(crate) fn systemd_target_from(
    fragment: &Path,
    home: &Path,
    run: CommandRunner<'_>,
) -> RegisteredTarget {
    if !fragment.exists() {
        return RegisteredTarget::NotInstalled;
    }
    let text = match SystemdUnitText::read(fragment) {
        Ok(text) => text,
        Err(error) => {
            return RegisteredTarget::Unverified {
                reason: error.to_string(),
            };
        }
    };
    let manager_argv = match run(&systemd_exec_start_command()) {
        Ok(output) if output.success => systemd_show_exec_argv(&output.text()),
        _ => None,
    };
    let argv = match manager_argv {
        Some(argv) if !argv.is_empty() => argv,
        _ => match text.exec_start(home) {
            Some(value) => systemd_exec_argv(&value),
            None => Vec::new(),
        },
    };
    let Some(program) = argv.first() else {
        return RegisteredTarget::Unverified {
            reason: format!("{} has no readable ExecStart", fragment.display()),
        };
    };
    let unit_dir = fragment.parent().unwrap_or(home);
    let mut bind = bind_argument(argv.iter().skip(1));
    let mut data_dir = data_dir_argument(argv.iter().skip(1));
    if bind.is_none() || data_dir.is_none() {
        // Ask the manager first: its Environment= includes runtime drop-ins,
        // which are not among the files read from the config directories. The
        // unit files are a fallback only when systemctl cannot answer both
        // parts of the environment.
        let manager_environment = match run(&systemd_service_environment_command()) {
            Ok(output) if output.success => Some(output),
            _ => None,
        };
        let manager_files = match run(&systemd_service_environment_files_command()) {
            Ok(output) if output.success => Some(output),
            _ => None,
        };
        let variables = match manager_environment.zip(manager_files) {
            Some((environment, files)) => parse_systemd_manager_environment(
                &environment.text(),
                &files.text(),
                home,
                unit_dir,
            ),
            None => text.effective_environment(home, unit_dir),
        };
        match variables {
            Ok(variables) => {
                if data_dir.is_none() {
                    data_dir = data_dir_in(&variables);
                }
                if bind.is_none() {
                    bind = bind_in(variables);
                }
            }
            // The endpoint must be known. A bind named on the command line
            // still is; the data directory is then the daemon's default.
            Err(reason) if bind.is_none() => return RegisteredTarget::Unverified { reason },
            Err(_) => {}
        }
    }
    if bind.is_none() {
        // The unit inherits REIN_BIND from the user manager unless it names its
        // own, so an unreadable manager environment leaves the endpoint unknown.
        match run(&systemd_show_environment_command()) {
            Ok(output) if output.success => {
                let text = output.text();
                bind = parse_show_environment(&text, "REIN_BIND")
                    .or_else(|| parse_show_environment(&text, &legacy_env("REIN_BIND")));
                if data_dir.is_none() {
                    data_dir = parse_show_environment(&text, "REIN_DATA_DIR")
                        .or_else(|| parse_show_environment(&text, &legacy_env("REIN_DATA_DIR")))
                        .map(PathBuf::from);
                }
            }
            _ => {
                return RegisteredTarget::Unverified {
                    reason: "the systemd user manager environment (`systemctl --user \
                             show-environment`) could not be read"
                        .to_owned(),
                };
            }
        }
    }
    match health_endpoint_for(bind.as_deref(), "the service unit") {
        Ok(health) => RegisteredTarget::Runs {
            binary: PathBuf::from(program),
            health,
            data_dir,
        },
        Err(reason) => RegisteredTarget::Unverified { reason },
    }
}

/// The command that names the unit file systemd loaded.
pub fn systemd_fragment_path_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            systemd_unit_name(),
            "--property=FragmentPath",
            "--value",
            "--no-pager",
        ],
    )
}

/// The command that prints the unit's effective `ExecStart=`.
///
/// `systemctl show` applies runtime drop-ins, so this is what systemd would run
/// even when the files on disk have been changed since the last daemon-reload.
pub fn systemd_exec_start_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            systemd_unit_name(),
            "--property=ExecStart",
            "--value",
            "--no-pager",
        ],
    )
}

/// The command that prints the user manager's environment.
pub fn systemd_show_environment_command() -> CommandSpec {
    CommandSpec::new("systemctl", ["--user", "show-environment"])
}

/// The command that prints the unit's effective inline environment.
///
/// The manager applies runtime drop-ins when it answers this, so the busy guard
/// sees the bind the running daemon actually inherited.
pub fn systemd_service_environment_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            "-p",
            "Environment",
            "--value",
            systemd_unit_name(),
        ],
    )
}

/// The command that prints the unit's effective `EnvironmentFile=` list.
///
/// Asked for separately: each file is printed as `<path> (ignore_errors=no)` or
/// `(ignore_errors=yes)`.
pub fn systemd_service_environment_files_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            "-p",
            "EnvironmentFiles",
            "--value",
            systemd_unit_name(),
        ],
    )
}

/// The systemd user unit path.
pub fn systemd_unit_path() -> Result<PathBuf> {
    let home = home_dir()?;
    Ok(systemd_unit_path_named(
        &home,
        xdg_config_home().as_deref(),
        systemd_unit_name(),
    ))
}

/// The systemd user unit path under a given home and XDG config directory.
pub fn systemd_unit_path_in(home: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    systemd_unit_path_named(home, xdg_config_home, UNIT_NAME)
}

/// The path of the systemd user unit `name`.
pub fn systemd_unit_path_named(home: &Path, xdg_config_home: Option<&Path>, name: &str) -> PathBuf {
    let config = xdg_config_home
        .filter(|path| path.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"));
    config.join("systemd").join("user").join(name)
}

fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn systemd_status() -> Result<ServiceStatus> {
    if !command_available("systemctl") {
        return Ok(ServiceStatus::default());
    }
    let output = run_capture_allow_failure(&systemd_status_command())?;
    Ok(parse_systemd_show(&String::from_utf8_lossy(&output.stdout)))
}

fn install_systemd(binary: &Path, data_dir: &Path, bind: SocketAddr) -> Result<()> {
    ensure_available("systemctl")?;
    let home = home_dir()?;
    let unit_path = systemd_unit_path_in(&home, xdg_config_home().as_deref());
    install_systemd_at(binary, data_dir, bind, &unit_path, &|spec| {
        run_capture_allow_failure(spec).map(CommandOutput::from_process)
    })?;
    print_linger_advice();
    Ok(())
}

/// Installs the unit at an explicit path through an injected runner.
fn install_systemd_at(
    binary: &Path,
    data_dir: &Path,
    bind: SocketAddr,
    unit_path: &Path,
    run: CommandRunner<'_>,
) -> Result<()> {
    let rendered = render_systemd_unit_with_bind(binary, data_dir, bind);
    let write = should_write_file(unit_path, rendered.as_bytes())
        .with_context(|| format!("inspect {}", unit_path.display()))?;
    // Read the manager's view before the reload: a written file does not take
    // effect until then, and this is the unit that is running right now.
    let active = match run(&systemd_status_command()) {
        Ok(output) if output.success => parse_systemd_show(&output.text()).active,
        _ => false,
    };
    if write {
        if let Some(parent) = unit_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::write(unit_path, rendered.as_bytes())
            .with_context(|| format!("write {}", unit_path.display()))?;
        println!("Wrote {}.", unit_path.display());
    } else {
        println!("{} is already up to date.", unit_path.display());
    }
    for command in systemd_install_steps(write, active) {
        run_checked_with(&command, run)?;
    }
    if write && active {
        println!("Enabled and restarted {UNIT_NAME} with the updated unit.");
    } else {
        println!("Installed and started {UNIT_NAME}.");
    }
    println!("Data directory: {}", data_dir.display());
    Ok(())
}

/// The commands an install runs after writing (or keeping) the unit.
///
/// A changed unit that is already running is enabled and then restarted,
/// mirroring launchd: the restart makes the new `ExecStart=` and environment
/// take effect now, and the enable keeps an active-but-disabled unit coming
/// back at login. Otherwise `enable --now` repairs a stopped or disabled unit.
pub fn systemd_install_steps(write: bool, active: bool) -> Vec<CommandSpec> {
    let mut commands = vec![CommandSpec::new("systemctl", ["--user", "daemon-reload"])];
    if write && active {
        commands.push(systemd_enable_command());
        commands.push(systemd_restart_command());
    } else {
        commands.push(CommandSpec::new(
            "systemctl",
            ["--user", "enable", "--now", UNIT_NAME],
        ));
    }
    commands
}

/// Enables the unit without starting it, so it also comes back at login.
pub fn systemd_enable_command() -> CommandSpec {
    CommandSpec::new("systemctl", ["--user", "enable", systemd_unit_name()])
}

/// The drop-in that gives a unit written by an older release
/// `OOMPolicy=continue`, under the unit's own `.d` folder.
pub const OOM_POLICY_DROP_IN: &str = "50-rein-oom-policy.conf";
const OOM_POLICY_DROP_IN_TEXT: &str = "# Written by reind: an agent killed at its memory cap must not stop reind.\n\
     # `reind service uninstall` removes this file.\n[Service]\nOOMPolicy=continue\n";

/// What [`heal_systemd_oom_policy`] found or did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OomPolicyHeal {
    /// This process is not the unit's main process (a terminal or the desktop
    /// started it), so the unit is not its to change.
    NotTheService,
    /// The unit already continues after an OOM kill.
    AlreadyContinues,
    /// This systemd has no `OOMPolicy` (before 243).
    Unsupported,
    /// The unit's own files set a policy; the person chose it.
    SetByThePerson(String),
    /// The drop-in was written and the manager reloaded.
    Healed,
}

/// The `systemctl show` read the OOM-policy heal needs.
pub fn systemd_oom_policy_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            systemd_unit_name(),
            "--property=MainPID,OOMPolicy,FragmentPath,DropInPaths",
            "--no-pager",
        ],
    )
}

/// Gives the running unit `OOMPolicy=continue` when an older release wrote it
/// without one (systemd's default `stop` ends the whole unit when the kernel
/// kills any agent at rein's memory cap).
///
/// A unit installed before this setting existed keeps its file until the next
/// `reind service install`, and an update only replaces the binary, so the
/// daemon heals its own unit at start: a drop-in leaves every line the person
/// may have edited alone, and the reload applies it to the running unit
/// without a restart. Blocking: it runs `systemctl`.
pub fn heal_systemd_oom_policy() -> Result<OomPolicyHeal> {
    if ServicePlatform::current() != ServicePlatform::Systemd || !command_available("systemctl") {
        return Ok(OomPolicyHeal::NotTheService);
    }
    let drop_in = systemd_unit_path()?
        .with_extension("service.d")
        .join(OOM_POLICY_DROP_IN);
    heal_systemd_oom_policy_at(&drop_in, std::process::id(), &|spec| {
        run_capture_allow_failure(spec).map(CommandOutput::from_process)
    })
}

/// [`heal_systemd_oom_policy`] for the process `pid`, writing `drop_in`,
/// through an injected runner.
fn heal_systemd_oom_policy_at(
    drop_in: &Path,
    pid: u32,
    run: CommandRunner<'_>,
) -> Result<OomPolicyHeal> {
    let output = run(&systemd_oom_policy_command())?;
    if !output.success {
        return Ok(OomPolicyHeal::NotTheService);
    }
    let text = output.text();
    let value = |name: &str| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
            .map(str::trim)
            .unwrap_or_default()
    };
    if pid == 0 || value("MainPID").parse::<u32>().ok() != Some(pid) {
        return Ok(OomPolicyHeal::NotTheService);
    }
    match value("OOMPolicy") {
        "" => return Ok(OomPolicyHeal::Unsupported),
        "continue" => return Ok(OomPolicyHeal::AlreadyContinues),
        _ => {}
    }
    let files = std::iter::once(value("FragmentPath"))
        .chain(value("DropInPaths").split_whitespace())
        .filter(|path| !path.is_empty());
    for file in files {
        // An unreadable file says nothing; the reload below is harmless.
        let Ok(unit) = std::fs::read_to_string(file) else {
            continue;
        };
        if let Some(line) = service_oom_policy(&unit) {
            return Ok(OomPolicyHeal::SetByThePerson(line.to_owned()));
        }
    }
    let folder = drop_in.parent().context("the drop-in path has no folder")?;
    std::fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
    crate::text_generation::write_atomic(drop_in, OOM_POLICY_DROP_IN_TEXT.as_bytes())
        .with_context(|| format!("write {}", drop_in.display()))?;
    run_checked_with(
        &CommandSpec::new("systemctl", ["--user", "daemon-reload"]),
        run,
    )?;
    Ok(OomPolicyHeal::Healed)
}

/// The line of a unit file's `[Service]` section that sets `OOMPolicy`, with
/// or without spaces around `=` (systemd accepts both); comments and other
/// sections do not count.
fn service_oom_policy(unit: &str) -> Option<&str> {
    let mut in_service = false;
    for line in unit.lines().map(str::trim) {
        if line.starts_with('[') {
            in_service = line == "[Service]";
        } else if in_service
            && !line.starts_with(['#', ';'])
            && line
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == "OOMPolicy")
        {
            return Some(line);
        }
    }
    None
}

/// Removes the drop-in [`heal_systemd_oom_policy`] wrote beside `unit_path`,
/// and its folder once nothing else is in it.
fn remove_oom_policy_drop_in(unit_path: &Path) {
    let folder = unit_path.with_extension("service.d");
    let _ = std::fs::remove_file(folder.join(OOM_POLICY_DROP_IN));
    // Fails while another drop-in (the WSL path one) still lives there.
    let _ = std::fs::remove_dir(&folder);
}

fn uninstall_systemd() -> Result<()> {
    let unit_path = systemd_unit_path()?;
    if !unit_path.exists() {
        println!("{UNIT_NAME} is not installed.");
        return Ok(());
    }
    let unit = systemd_unit_name();
    ensure_available("systemctl")?;
    for command in systemd_uninstall_commands() {
        run_checked(&command)?;
    }
    std::fs::remove_file(&unit_path).with_context(|| format!("remove {}", unit_path.display()))?;
    remove_oom_policy_drop_in(&unit_path);
    run_checked(&CommandSpec::new("systemctl", ["--user", "daemon-reload"]))?;
    println!("Stopped and removed {unit}. The data directory was left untouched.");
    // An h4rn 1.x unit left beside a rein one goes too.
    if unit == UNIT_NAME {
        let _ = retire_legacy_systemd();
    }
    Ok(())
}

/// Renders the shipped systemd unit with this executable and data directory,
/// using the default loopback listen address.
pub fn render_systemd_unit(binary: &Path, data_dir: &Path) -> String {
    render_systemd_unit_with_bind(binary, data_dir, Config::default().bind)
}

/// Renders the shipped systemd unit with this executable, data directory and
/// listen address (ADR-179: per-distro WSL ports).
pub fn render_systemd_unit_with_bind(binary: &Path, data_dir: &Path, bind: SocketAddr) -> String {
    let mut rendered = String::with_capacity(SYSTEMD_TEMPLATE.len() + 128);
    let bind_text = bind.to_string();
    for line in SYSTEMD_TEMPLATE.lines() {
        if line.starts_with("ExecStart=") {
            rendered.push_str("ExecStart=");
            // systemd does not expand variables in the executable token, so a
            // literal `$` stays single there. Only the arguments that follow
            // undergo `$` expansion and need `$$`.
            rendered.push_str(&systemd_quote(&binary.to_string_lossy(), false));
            rendered.push(' ');
            rendered.push_str(&systemd_escape_exec("serve"));
        } else if let Some(name) = ["REIN_DATA_DIR", "H4RN_DATA_DIR"]
            .into_iter()
            .find(|name| line.starts_with(&format!("Environment={name}=")))
        {
            // Both names: a 1.3 daemon rolled back under this unit reads only
            // `H4RN_DATA_DIR` (ADR-066).
            rendered.push_str(&format!("Environment=\"{name}="));
            rendered.push_str(&systemd_escape_env(&data_dir.to_string_lossy()));
            rendered.push('"');
        } else if let Some(name) = ["REIN_BIND", "H4RN_BIND"]
            .into_iter()
            .find(|name| line.starts_with(&format!("Environment={name}=")))
        {
            rendered.push_str(&format!("Environment={name}={bind_text}"));
        } else {
            rendered.push_str(line);
        }
        rendered.push('\n');
    }
    rendered
}

/// Quotes one `ExecStart=` argument.
fn systemd_quote(value: &str, escape_dollar: bool) -> String {
    format!("\"{}\"", systemd_escape(value, escape_dollar))
}

/// Escapes an `Environment=` value.
///
/// Systemd expands `%` specifiers in environment values, so a literal percent
/// is doubled; quotes, backslashes and newlines are the other characters that
/// matter. `$` is *not* expanded in `Environment=`, so it stays single.
fn systemd_escape_env(value: &str) -> String {
    systemd_escape(value, false)
}

/// Escapes an `ExecStart=` argument.
///
/// `ExecStart=` expands both `%` specifiers and `$` variables, so both are
/// doubled.
fn systemd_escape_exec(value: &str) -> String {
    systemd_escape(value, true)
}

fn systemd_escape(value: &str, escape_dollar: bool) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' | '\\' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '%' => {
                escaped.push('%');
                escaped.push('%');
            }
            '$' if escape_dollar => {
                escaped.push('$');
                escaped.push('$');
            }
            // C escapes keep a path containing a newline from starting a new
            // directive.
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// The program an `ExecStart=` line launches, with systemd quoting undone.
pub fn systemd_unit_program(unit: &str) -> Option<String> {
    unit.lines().find_map(|line| {
        let value = line.trim_start().strip_prefix("ExecStart=")?;
        systemd_exec_program(value)
    })
}

/// The argv of one `ExecStart=` value, with systemd quoting undone.
///
/// The value may carry the `-@!+:` prefixes systemd allows before the program.
pub fn systemd_exec_argv(value: &str) -> Vec<String> {
    let value = value
        .trim()
        .trim_start_matches(['-', '+', '!', '@', ':'])
        .trim_start();
    if value.is_empty() {
        return Vec::new();
    }
    parse_systemd_words(value)
        .into_iter()
        .map(|word| systemd_unescape(&word))
        .collect()
}

/// The program from one `ExecStart=` value (which may carry `-@!+:` prefixes).
pub fn systemd_exec_program(value: &str) -> Option<String> {
    systemd_exec_argv(value).into_iter().next()
}

/// The argv of the last `ExecStart=` in `systemctl show -p ExecStart --value`.
///
/// The property prints one `{ path=… ; argv[]=… ; … }` block per command, and
/// the last block is the one whose argv ends the list.
pub fn systemd_show_exec_argv(output: &str) -> Option<Vec<String>> {
    let argv = output
        .lines()
        .flat_map(|line| line.split("argv[]=").skip(1))
        .last()?;
    let argv = argv.split(" ; ").next().unwrap_or(argv).trim();
    (!argv.is_empty()).then(|| systemd_exec_argv(argv))
}

/// One `KEY=VALUE` line of `systemctl --user show-environment`.
pub fn parse_show_environment(output: &str, key: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (name, value) = line.trim().split_once('=')?;
        (name == key).then(|| value.to_owned())
    })
}

/// Undoes the `%` and `$` doubling that keeps a literal in a unit.
fn systemd_unescape(value: &str) -> String {
    value.replace("%%", "%").replace("$$", "$")
}

/// The commands an install runs when it does not need to restart a changed unit.
pub fn systemd_install_commands() -> Vec<CommandSpec> {
    systemd_install_steps(false, false)
}

/// Every command an uninstall runs before the unit file is removed.
pub fn systemd_uninstall_commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new(
        "systemctl",
        ["--user", "disable", "--now", systemd_unit_name()],
    )]
}

/// The systemd restart command.
pub fn systemd_restart_command() -> CommandSpec {
    CommandSpec::new("systemctl", ["--user", "restart", systemd_unit_name()])
}

/// The systemd status query.
pub fn systemd_status_command() -> CommandSpec {
    CommandSpec::new(
        "systemctl",
        [
            "--user",
            "show",
            systemd_unit_name(),
            "--property=LoadState,ActiveState,UnitFileState",
            "--no-pager",
        ],
    )
}

/// The systemd log query.
pub fn systemd_logs_command() -> CommandSpec {
    CommandSpec::new(
        "journalctl",
        [
            "--user",
            "-u",
            systemd_unit_name(),
            "-n",
            "200",
            "--no-pager",
        ],
    )
}

/// The lingering query for a user or uid.
pub fn systemd_linger_command(user: &str) -> CommandSpec {
    CommandSpec::new(
        "loginctl",
        ["show-user", user, "--property=Linger", "--no-pager"],
    )
}

/// Parses `systemctl show` output.
pub fn parse_systemd_show(output: &str) -> ServiceStatus {
    let mut status = ServiceStatus::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "LoadState" => status.installed = value.trim() != "not-found",
            "ActiveState" => status.active = value.trim() == "active",
            "UnitFileState" => {
                let value = value.trim();
                status.enabled = Some(value == "enabled" || value == "enabled-runtime");
            }
            _ => {}
        }
    }
    status
}

/// Parses `loginctl show-user --property=Linger` output.
pub fn parse_linger(output: &str) -> bool {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix("Linger="))
        .map(|value| value.trim() == "yes")
        .unwrap_or(false)
}

fn print_linger_advice() {
    if !command_available("loginctl") {
        return;
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| current_uid().map(|uid| uid.to_string()).unwrap_or_default());
    if user.is_empty() {
        return;
    }
    let Ok(output) = run_capture_allow_failure(&systemd_linger_command(&user)) else {
        return;
    };
    if output.status.success() && !parse_linger(&String::from_utf8_lossy(&output.stdout)) {
        println!();
        println!("Lingering is off: the service stops when you log out.");
        println!("  To keep it running, run: loginctl enable-linger {user}");
        println!("(This command was not run for you; some systems need an administrator.)");
    }
}

// --- macOS -----------------------------------------------------------------

/// The launch agent path.
pub fn launchd_plist_path() -> Result<PathBuf> {
    Ok(launchd_plist_path_named(&home_dir()?, launchd_label()))
}

/// The launch agent path under a given home.
pub fn launchd_plist_path_in(home: &Path) -> PathBuf {
    launchd_plist_path_named(home, LAUNCHD_LABEL)
}

/// The launch agent path for `label` under a given home.
pub fn launchd_plist_path_named(home: &Path, label: &str) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{label}.plist"))
}

fn launchd_status() -> Result<ServiceStatus> {
    if !command_available("launchctl") {
        return Ok(ServiceStatus::default());
    }
    let uid = current_uid()?;
    let output = run_capture_allow_failure(&launchd_status_command(uid))?;
    if !output.status.success() {
        return Ok(ServiceStatus::default());
    }
    // "enabled" is only known when `launchctl print-disabled` was read.
    let disabled_output = run_capture_allow_failure(&launchd_print_disabled_command(uid))
        .ok()
        .filter(|disabled| disabled.status.success())
        .map(|disabled| String::from_utf8_lossy(&disabled.stdout).into_owned());
    Ok(launchd_service_status(
        &String::from_utf8_lossy(&output.stdout),
        disabled_output.as_deref(),
    ))
}

/// Combines `launchctl print` and `launchctl print-disabled` output.
pub fn launchd_service_status(print: &str, disabled: Option<&str>) -> ServiceStatus {
    ServiceStatus {
        installed: true,
        active: parse_launchd_print(print).active,
        enabled: disabled.map(|output| !parse_launchd_disabled(output, launchd_label())),
    }
}

/// Whether `launchctl print-disabled` lists a job as disabled.
///
/// A job that is not listed is enabled; `None` means the output could not be
/// read at all, so the status reports "unknown".
pub fn parse_launchd_disabled(output: &str, label: &str) -> bool {
    let marker = format!("\"{label}\" =>");
    output.lines().any(|line| {
        line.trim()
            .strip_prefix(&marker)
            .map(str::trim)
            .is_some_and(|value| matches!(value, "true" | "disabled"))
    })
}

fn launchd_registered_target() -> RegisteredTarget {
    let Ok(path) = launchd_plist_path() else {
        return RegisteredTarget::Unverified {
            reason: "the launch agent path could not be resolved".to_owned(),
        };
    };
    launchd_target_from(&path)
}

/// Resolves a launch agent at an explicit path.
pub(crate) fn launchd_target_from(path: &Path) -> RegisteredTarget {
    if !path.exists() {
        return RegisteredTarget::NotInstalled;
    }
    let Ok(plist) = std::fs::read_to_string(path) else {
        return RegisteredTarget::Unverified {
            reason: format!("{} could not be read", path.display()),
        };
    };
    let Some(arguments) = launchd_program_arguments(&plist) else {
        return RegisteredTarget::Unverified {
            reason: format!("{} has no ProgramArguments", path.display()),
        };
    };
    let Some(program) = arguments.first() else {
        return RegisteredTarget::Unverified {
            reason: format!("{} has no ProgramArguments", path.display()),
        };
    };
    // A `--bind` in ProgramArguments wins over EnvironmentVariables, which wins
    // over the daemon's compiled default.
    let bind =
        bind_argument(arguments.iter().skip(1)).or_else(|| bind_in(launchd_environment(&plist)));
    let data_dir = data_dir_argument(arguments.iter().skip(1))
        .or_else(|| data_dir_in(&launchd_environment(&plist)));
    match health_endpoint_for(bind.as_deref(), "the launch agent") {
        Ok(health) => RegisteredTarget::Runs {
            binary: PathBuf::from(program),
            health,
            data_dir,
        },
        Err(reason) => RegisteredTarget::Unverified { reason },
    }
}

/// The health endpoint named in a launch agent's `EnvironmentVariables`.
pub fn launchd_health_endpoint(plist: &str) -> std::result::Result<SocketAddr, String> {
    let bind = bind_in(launchd_environment(plist));
    health_endpoint_for(bind.as_deref(), "the launch agent")
}

/// The `EnvironmentVariables` dictionary of a launch agent.
pub fn launchd_environment(plist: &str) -> Vec<(String, String)> {
    let Some(key) = plist.find("<key>EnvironmentVariables</key>") else {
        return Vec::new();
    };
    let rest = &plist[key..];
    let Some(dict) = rest.find("<dict>") else {
        return Vec::new();
    };
    let rest = &rest[dict + "<dict>".len()..];
    let Some(end) = rest.find("</dict>") else {
        return Vec::new();
    };
    let body = &rest[..end];
    let mut variables = Vec::new();
    let mut rest = body;
    while let Some(key_start) = rest.find("<key>") {
        let after = &rest[key_start + "<key>".len()..];
        let Some(key_end) = after.find("</key>") else {
            break;
        };
        let name = xml_unescape(after[..key_end].trim());
        let after = &after[key_end + "</key>".len()..];
        let Some(value_start) = after.find("<string>") else {
            break;
        };
        let after = &after[value_start + "<string>".len()..];
        let Some(value_end) = after.find("</string>") else {
            break;
        };
        let value = xml_unescape(after[..value_end].trim());
        variables.push((name, value));
        rest = &after[value_end + "</string>".len()..];
    }
    variables
}

fn install_launchd(binary: &Path, data_dir: &Path) -> Result<()> {
    ensure_available("launchctl")?;
    let home = home_dir()?;
    let plist_path = launchd_plist_path_in(&home);
    let log_dir = home.join("Library").join("Logs").join("rein");
    // Keep the log history 1.x's launch agent wrote (ADR-066).
    let _ = crate::legacy::migrate_dir(
        &home
            .join("Library")
            .join("Logs")
            .join(crate::legacy::LEGACY_LOG_DIR),
        &log_dir,
    );
    std::fs::create_dir_all(&log_dir).with_context(|| format!("create {}", log_dir.display()))?;
    let rendered = render_launchd_plist(binary, data_dir, &home);
    let write = should_write_file(&plist_path, rendered.as_bytes())
        .with_context(|| format!("inspect {}", plist_path.display()))?;
    if write {
        if let Some(parent) = plist_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::write(&plist_path, rendered.as_bytes())
            .with_context(|| format!("write {}", plist_path.display()))?;
        println!("Wrote {}.", plist_path.display());
    } else {
        println!("{} is already up to date.", plist_path.display());
    }
    let running = launchd_status()
        .map(|status| status.active)
        .unwrap_or(false);
    if !should_reload_launchd(write, running) {
        // Reinstalling the same plist must not bounce a healthy daemon.
        println!("{LAUNCHD_LABEL} is running with an unchanged plist; left it alone.");
        println!("Data directory: {}", data_dir.display());
        println!("Logs: {}", log_dir.display());
        return Ok(());
    }
    for command in launchd_install_commands(current_uid()?, &plist_path) {
        // `bootout` fails when the agent is not loaded, which is exactly the
        // first install; the bootstrap below is the step that must succeed.
        if command.args.first().is_some_and(|arg| arg == "bootout") {
            let _ = run_capture_allow_failure(&command)?;
        } else {
            run_checked(&command)?;
        }
    }
    println!("Installed and started {LAUNCHD_LABEL}.");
    println!("Data directory: {}", data_dir.display());
    println!("Logs: {}", log_dir.display());
    Ok(())
}

/// Whether an install must boot the agent out and back in.
pub fn should_reload_launchd(plist_changed: bool, running: bool) -> bool {
    plist_changed || !running
}

fn uninstall_launchd() -> Result<()> {
    let plist_path = launchd_plist_path()?;
    if !plist_path.exists() {
        println!("{LAUNCHD_LABEL} is not installed.");
        return Ok(());
    }
    let label = launchd_label();
    ensure_available("launchctl")?;
    for command in launchd_uninstall_commands(current_uid()?) {
        // A plist that is present but not bootstrapped still uninstalls.
        let _ = run_capture_allow_failure(&command)?;
    }
    std::fs::remove_file(&plist_path)
        .with_context(|| format!("remove {}", plist_path.display()))?;
    println!("Stopped and removed {label}. The data directory was left untouched.");
    if label == LAUNCHD_LABEL {
        let _ = retire_legacy_launchd();
    }
    Ok(())
}

/// Renders the shipped launch agent with this executable, data directory and home.
pub fn render_launchd_plist(binary: &Path, data_dir: &Path, home: &Path) -> String {
    let binary = xml_escape(&binary.to_string_lossy());
    let data_dir = xml_escape(&data_dir.to_string_lossy());
    let home = xml_escape(&home.to_string_lossy());
    replace_placeholders(
        LAUNCHD_TEMPLATE,
        &[
            ("__HOME__/.local/share/rein", &data_dir),
            ("/usr/local/bin/reind", &binary),
            ("__HOME__", &home),
        ],
    )
}

/// Replaces placeholders in one pass, so a substituted value that happens to
/// contain another placeholder is never re-expanded.
fn replace_placeholders(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while !rest.is_empty() {
        if let Some((placeholder, value)) = replacements
            .iter()
            .find(|(placeholder, _)| rest.starts_with(placeholder))
        {
            rendered.push_str(value);
            rest = &rest[placeholder.len()..];
        } else {
            let ch = rest.chars().next().expect("rest is not empty");
            rendered.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    rendered
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The program a launch agent starts, from its `ProgramArguments` array.
pub fn launchd_program(plist: &str) -> Option<String> {
    launchd_program_arguments(plist)?.into_iter().next()
}

/// The `ProgramArguments` array of a launch agent, in order.
pub fn launchd_program_arguments(plist: &str) -> Option<Vec<String>> {
    let key = plist.find("<key>ProgramArguments</key>")?;
    let rest = &plist[key..];
    let array = rest.find("<array>")?;
    let rest = &rest[array + "<array>".len()..];
    let end = rest.find("</array>")?;
    let body = &rest[..end];
    let mut arguments = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<string>") {
        let after = &rest[start + "<string>".len()..];
        let end = after.find("</string>")?;
        arguments.push(xml_unescape(after[..end].trim()));
        rest = &after[end + "</string>".len()..];
    }
    (!arguments.is_empty()).then_some(arguments)
}

/// Every command a launchd install runs, in order.
pub fn launchd_install_commands(uid: u32, plist: &Path) -> Vec<CommandSpec> {
    vec![
        CommandSpec::new(
            "launchctl",
            ["bootout", &format!("gui/{uid}/{}", launchd_label())],
        ),
        CommandSpec::new(
            "launchctl",
            ["bootstrap", &format!("gui/{uid}"), &plist.to_string_lossy()],
        ),
    ]
}

/// Every command a launchd uninstall runs.
pub fn launchd_uninstall_commands(uid: u32) -> Vec<CommandSpec> {
    launchd_bootout_commands(uid, launchd_label())
}

/// Boots out the launch agent `label`.
pub fn launchd_bootout_commands(uid: u32, label: &str) -> Vec<CommandSpec> {
    vec![CommandSpec::new(
        "launchctl",
        ["bootout", &format!("gui/{uid}/{label}")],
    )]
}

/// The launchd restart command.
pub fn launchd_restart_command(uid: u32) -> CommandSpec {
    CommandSpec::new(
        "launchctl",
        ["kickstart", "-k", &format!("gui/{uid}/{}", launchd_label())],
    )
}

/// The launchd status query.
pub fn launchd_status_command(uid: u32) -> CommandSpec {
    CommandSpec::new(
        "launchctl",
        ["print", &format!("gui/{uid}/{}", launchd_label())],
    )
}

/// The launchd disabled-jobs query, which is the only source for `enabled`.
pub fn launchd_print_disabled_command(uid: u32) -> CommandSpec {
    CommandSpec::new("launchctl", ["print-disabled", &format!("gui/{uid}")])
}

/// What `launchctl print` says about the job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchdState {
    /// Whether the job is running.
    pub active: bool,
}

/// Parses `launchctl print` output.
pub fn parse_launchd_print(output: &str) -> LaunchdState {
    let active = output.lines().any(|line| {
        line.trim()
            .strip_prefix("state =")
            .is_some_and(|value| value.trim() == "running")
    });
    LaunchdState { active }
}

// --- Windows ---------------------------------------------------------------

/// The scheduled-task name for this account, for example `rein-alice`.
pub fn windows_task_name() -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok();
    windows_task_name_for(user.as_deref())
}

/// The scheduled-task name for a given account name.
///
/// Task Scheduler names are machine-wide, so the account is part of the name.
/// Anything outside `A-Z a-z 0-9 . _ -` becomes `-`, which keeps the name safe
/// to pass as one argument and inside a PowerShell single-quoted string.
pub fn windows_task_name_for(user: Option<&str>) -> String {
    let user = user.unwrap_or_default();
    let user = user.rsplit(['\\', '/']).next().unwrap_or_default();
    let sanitized: String = user
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('-');
    if sanitized.is_empty() {
        "rein".to_owned()
    } else {
        format!("rein-{sanitized}")
    }
}

/// A PowerShell single-quoted string literal.
fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn windows_status() -> Result<ServiceStatus> {
    let current = windows_status_for(&windows_task_name())?;
    if current.installed {
        return Ok(current);
    }
    // A task registered by an older release is still reind: report it so
    // uninstall removes it and install migrates it.
    for legacy in legacy_windows_tasks_for(&windows_task_name()) {
        let legacy = windows_status_for(&legacy)?;
        if legacy.installed {
            return Ok(legacy);
        }
    }
    Ok(current)
}

fn windows_status_for(task: &str) -> Result<ServiceStatus> {
    if !command_available("powershell") {
        return Ok(ServiceStatus::default());
    }
    let output = run_capture_allow_failure(&windows_status_command(task))?;
    Ok(parse_windows_task_state(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// The registered task to restart, preferring this account's task and falling
/// back to one an older release registered under the shared `rein` name.
fn windows_installed_task() -> Option<String> {
    let current = windows_task_name();
    if windows_status_for(&current)
        .map(|status| status.installed)
        .unwrap_or(false)
    {
        return Some(current);
    }
    legacy_windows_tasks_for(&current)
        .into_iter()
        .find(|legacy| {
            windows_status_for(legacy)
                .map(|status| status.installed)
                .unwrap_or(false)
        })
}

fn windows_registered_target(run: CommandRunner<'_>) -> RegisteredTarget {
    if !command_available("powershell") {
        return RegisteredTarget::NotInstalled;
    }
    let Some(task) = windows_installed_task() else {
        return RegisteredTarget::NotInstalled;
    };
    let Ok(output) = run(&windows_task_executable_command(&task)) else {
        return RegisteredTarget::Unverified {
            reason: format!("the action of scheduled task {task} could not be read"),
        };
    };
    if !output.success {
        return RegisteredTarget::NotInstalled;
    }
    let stdout = output.text();
    let Some(action) = windows_task_action(&stdout) else {
        return match windows_installed_binary(&stdout) {
            InstalledService::NotInstalled => RegisteredTarget::NotInstalled,
            _ => RegisteredTarget::Unverified {
                reason: format!("the action of scheduled task {task} could not be parsed"),
            },
        };
    };
    windows_target_from_action(&action, || match run(&windows_bind_env_command()) {
        Ok(output) if output.success => Ok(parse_windows_bind_env(&output.text())),
        _ => Err(format!(
            "the account-wide REIN_BIND used by scheduled task {task} could not be read"
        )),
    })
}

/// Resolves one task action and the account environment it inherits.
///
/// A `--bind` in the registered action wins over the account-wide
/// `REIN_BIND`, which wins over the daemon's compiled default. The environment
/// is only read when the action names no bind.
fn windows_target_from_action<F>(action: &TaskAction, account_bind: F) -> RegisteredTarget
where
    F: FnOnce() -> std::result::Result<Option<String>, String>,
{
    let binary =
        inline_task_binary(&action.arguments).unwrap_or_else(|| PathBuf::from(&action.execute));
    let mut bind = bind_argument(action.arguments.split_whitespace());
    if bind.is_none() {
        // Task Scheduler starts the daemon from the account environment. If
        // that cannot be read, the endpoint cannot be verified, so the update
        // must ask for `--force`.
        match account_bind() {
            Ok(from_environment) => bind = from_environment,
            Err(reason) => return RegisteredTarget::Unverified { reason },
        }
    }
    let data_dir = data_dir_argument(action.arguments.split_whitespace());
    match health_endpoint_for(bind.as_deref(), "the scheduled task") {
        Ok(health) => RegisteredTarget::Runs {
            binary,
            health,
            data_dir,
        },
        Err(reason) => RegisteredTarget::Unverified { reason },
    }
}

/// Whether a task's action launches the installation being replaced.
///
/// A task that runs another installation keeps its action: it is the only
/// recovery path for that binary and must not be repointed by this update.
fn task_runs_installation(installed: &InstalledService, current: &Path) -> bool {
    matches!(installed, InstalledService::Runs(binary) if same_binary(binary, current))
}

/// Prepares an installation for a Windows replace or rollback.
///
/// Both move the running `reind.exe` aside, so the registered task must already
/// be able to recover a missing install path. The stable launcher
/// (which waits for the update lock and repairs the install path itself) is
/// written before any rename, so a crash mid-update leaves a task that can still
/// start, even when the binary at the install path is an older image that does
/// not understand `--recover-only`.
pub fn prepare_replace(current: &Path) -> Result<bool> {
    prepare_replace_with(
        ServicePlatform::current(),
        current,
        &windows_task_name(),
        command_available("powershell"),
        &crate::config::default_data_dir(),
        &|spec| run_capture_allow_failure(spec).map(CommandOutput::from_process),
    )
}

/// The manual path shown when the Windows task cannot be inspected or rewritten.
///
/// The update must not rename the running binary when the task that recovers a
/// missing install path cannot be updated, because a crash in that window would
/// leave the machine without a startable daemon.
fn prepare_refusal(problem: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!(
        "{problem}, so the update was refused before renaming anything. Repair the scheduled \
         task by hand: stop it, replace reind.exe with the new binary, and start it again (or \
         run `reind service install` from the new binary)."
    )
}

/// [`prepare_replace`] with the platform, task name and external commands injected.
///
/// Fails closed: once a task is installed, an action that cannot be read or a
/// prepare step that cannot run is an error rather than a silent "nothing to do".
///
/// Returns whether the `-NoStart` migration actually ran and stopped a legacy
/// machine-wide task, and with it the daemon that task was running. Only a
/// `true` here means the service may be down as a result of this step: an early
/// refusal, a missing task or a task for another installation changes nothing.
pub(crate) fn prepare_replace_with(
    platform: ServicePlatform,
    current: &Path,
    task: &str,
    powershell_available: bool,
    default_data_dir: &Path,
    run: CommandRunner<'_>,
) -> Result<bool> {
    if platform != ServicePlatform::Windows {
        return Ok(false);
    }
    if !powershell_available {
        return Err(prepare_refusal(
            "PowerShell was not found, so the reind scheduled task could not be inspected",
        ));
    }
    let current_installed = windows_task_installed_with(task, run)?;
    let mut legacy_task = None;
    for legacy in legacy_windows_tasks_for(task) {
        if windows_task_installed_with(&legacy, run)? {
            legacy_task = Some(legacy);
            break;
        }
    }
    let legacy_installed = legacy_task.is_some();
    if !current_installed && !legacy_installed {
        return Ok(false);
    }
    let installed_task = match &legacy_task {
        Some(legacy) if !current_installed => legacy.as_str(),
        _ => task,
    };
    // Never repoint a task that belongs to another installation: its existing
    // action is the only recovery path that machine has. But an unreadable
    // action is not "another installation": it is unknown, so refuse.
    let output = run(&windows_task_executable_command(installed_task)).with_context(|| {
        format!(
            "the action of scheduled task {installed_task} could not be read; \
                 the update was refused before renaming anything. Repair the task by hand: \
                 stop it, replace reind.exe, and start it again (or run `reind service install`)"
        )
    })?;
    if !output.success {
        return Err(prepare_refusal(format!(
            "the action of scheduled task {installed_task} could not be read"
        )));
    }
    let stdout = output.text();
    let Some(action) = windows_task_action(&stdout) else {
        return Err(prepare_refusal(format!(
            "the action of scheduled task {installed_task} could not be parsed"
        )));
    };
    let installed = windows_installed_binary(&stdout);
    if !task_runs_installation(&installed, current) {
        return Ok(false);
    }
    // Keep the data directory the service already uses. The updater's own
    // data directory can differ (a service installed with `--data-dir`), and
    // repointing the task would restart the daemon on an empty one. A task from
    // an older release passes no `--data-dir` and therefore ran the daemon's
    // default directory, which is what the migration must keep.
    let data_dir =
        task_data_dir(&action.arguments).unwrap_or_else(|| default_data_dir.to_path_buf());
    let script = PrivateScript::create("install-scheduled-task.ps1", WINDOWS_INSTALL_SCRIPT)?;
    let command = windows_prepare_command(script.path(), current, &data_dir, task);
    let output = run(&command).with_context(|| {
        format!(
            "the reind scheduled task could not be prepared for recovery ({}); the update was \
             refused before renaming anything. Repair the task by hand: stop it, replace \
             reind.exe, and start it again (or run `reind service install`)",
            command.display()
        )
    })?;
    if !output.success {
        return Err(prepare_refusal(format!(
            "preparing scheduled task {task} failed ({})",
            command.display()
        )));
    }
    drop(script);
    println!("Updated scheduled task {task} with the recovery launcher.");
    Ok(legacy_installed)
}

/// Whether the scheduled task exists. An unreadable status fails closed.
fn windows_task_installed_with(task: &str, run: CommandRunner<'_>) -> Result<bool> {
    let output = run(&windows_status_command(task)).map_err(|error| {
        prepare_refusal(format!(
            "the status of scheduled task {task} could not be read: {error}"
        ))
    })?;
    if !output.success {
        return Err(prepare_refusal(format!(
            "the status of scheduled task {task} could not be read"
        )));
    }
    Ok(parse_windows_task_state(&output.text()).installed)
}

/// Whether preparing an update would stop the machine-wide task older releases
/// installed, and with it the daemon that task is running.
pub fn prepare_stops_legacy() -> bool {
    if ServicePlatform::current() != ServicePlatform::Windows {
        return false;
    }
    let legacy = legacy_windows_tasks_for(&windows_task_name());
    if legacy.is_empty() {
        return false;
    }
    if !command_available("powershell") {
        // Unknown: an extra idle probe costs little, and the prepare step will
        // refuse the update anyway.
        return true;
    }
    // An unreadable status is treated as "may stop it" so the guard probes
    // again rather than silently skipping the check.
    legacy.iter().any(|task| {
        windows_status_for(task)
            .map(|status| status.installed)
            .unwrap_or(true)
    })
}

fn install_windows(binary: &Path, data_dir: &Path) -> Result<()> {
    ensure_available("powershell")?;
    let task = windows_task_name();
    let script = PrivateScript::create("install-scheduled-task.ps1", WINDOWS_INSTALL_SCRIPT)?;
    run_checked(&windows_install_command(
        script.path(),
        binary,
        data_dir,
        &task,
    ))?;
    drop(script);
    println!("Installed and started scheduled task {task}.");
    println!("Data directory: {}", data_dir.display());
    Ok(())
}

fn uninstall_windows() -> Result<()> {
    let task = windows_task_name();
    let current = windows_status_for(&task)?;
    let mut legacy = false;
    for name in legacy_windows_tasks_for(&task) {
        legacy |= windows_status_for(&name)?.installed;
    }
    if !current.installed && !legacy {
        println!("Scheduled task {task} is not installed.");
        return Ok(());
    }
    ensure_available("powershell")?;
    let script = PrivateScript::create("uninstall-scheduled-task.ps1", WINDOWS_UNINSTALL_SCRIPT)?;
    run_checked(&windows_uninstall_command(script.path(), &task))?;
    drop(script);
    println!(
        "Stopped and removed the reind scheduled task(s). The data directory was left untouched."
    );
    Ok(())
}

/// A PowerShell script in a private, exclusively created directory.
///
/// The directory name carries the process id and a random suffix and is created
/// with `create_dir` (never `create_dir_all`), so an existing directory is never
/// reused. On Windows `%TEMP%` is per-user and the directory can only be opened
/// by its owner; on Unix it is mode 0700. The script is removed when the guard
/// is dropped, after the child process exits.
struct PrivateScript {
    directory: PathBuf,
    file: PathBuf,
}

impl PrivateScript {
    fn create(name: &str, contents: &str) -> Result<Self> {
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let directory = base.join(format!(
                "rein-service-{}-{:08x}",
                std::process::id(),
                rand::random::<u32>()
            ));
            match std::fs::create_dir(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("create {}", directory.display()));
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700));
            }
            let file = directory.join(name);
            let opened = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file);
            let mut file_handle = match opened {
                Ok(file_handle) => file_handle,
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&directory);
                    return Err(error).with_context(|| format!("create {}", file.display()));
                }
            };
            if let Err(error) = file_handle.write_all(contents.as_bytes()) {
                let _ = std::fs::remove_dir_all(&directory);
                return Err(error).with_context(|| format!("write {}", file.display()));
            }
            drop(file_handle);
            return Ok(Self { directory, file });
        }
        bail!("could not create a private directory for the service script")
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for PrivateScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_dir(&self.directory);
    }
}

/// The command that runs the shipped install script with explicit paths.
pub fn windows_install_command(
    script: &Path,
    binary: &Path,
    data_dir: &Path,
    task: &str,
) -> CommandSpec {
    windows_task_script_command(script, binary, data_dir, task, &[])
}

/// The command that rewrites the task's launcher before a Windows update.
///
/// It passes `-NoStart` because the daemon must keep running until the binary
/// has been replaced; the update restarts the task afterwards.
pub fn windows_prepare_command(
    script: &Path,
    binary: &Path,
    data_dir: &Path,
    task: &str,
) -> CommandSpec {
    windows_task_script_command(script, binary, data_dir, task, &["-NoStart"])
}

fn windows_task_script_command(
    script: &Path,
    binary: &Path,
    data_dir: &Path,
    task: &str,
    extra: &[&str],
) -> CommandSpec {
    let mut args = vec![
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-ExecutionPolicy".to_owned(),
        "Bypass".to_owned(),
        "-File".to_owned(),
        script.to_string_lossy().into_owned(),
        "-Binary".to_owned(),
        binary.to_string_lossy().into_owned(),
        "-DataDir".to_owned(),
        data_dir.to_string_lossy().into_owned(),
        "-TaskName".to_owned(),
        task.to_owned(),
        "-LegacyTaskName".to_owned(),
        legacy_windows_tasks_for(task).join(","),
    ];
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    CommandSpec::new("powershell", args)
}

/// The command that runs the shipped uninstall script.
pub fn windows_uninstall_command(script: &Path, task: &str) -> CommandSpec {
    CommandSpec::new(
        "powershell",
        [
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-File".to_owned(),
            script.to_string_lossy().into_owned(),
            "-TaskName".to_owned(),
            task.to_owned(),
            "-LegacyTaskName".to_owned(),
            legacy_windows_tasks_for(task).join(","),
        ],
    )
}

/// The Task Scheduler restart steps, with whether each one must succeed.
///
/// `/End` fails harmlessly when the task is not running, so only `/Run` is
/// checked. `reind service restart` and the update's restart use this list.
pub fn windows_restart_steps(task: &str) -> Vec<(CommandSpec, bool)> {
    vec![
        (CommandSpec::new("schtasks", ["/End", "/TN", task]), false),
        (CommandSpec::new("schtasks", ["/Run", "/TN", task]), true),
    ]
}

/// Runs the restart steps: a failed stop (`/End` on a task that is not running)
/// is ignored, while a failed start is returned.
fn run_windows_restart<F>(task: &str, mut run: F) -> Result<()>
where
    F: FnMut(&CommandSpec) -> Result<()>,
{
    for (command, required) in windows_restart_steps(task) {
        if required {
            run(&command)?;
        } else {
            let _ = run(&command);
        }
    }
    Ok(())
}

/// The Task Scheduler status query.
///
/// `Get-ScheduledTask` reports a locale-independent `State` enum, so a German
/// or Japanese Windows does not break the parser the way English `schtasks`
/// status text would.
pub fn windows_status_command(task: &str) -> CommandSpec {
    CommandSpec::new(
        "powershell",
        [
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            format!(
                "$ErrorActionPreference='SilentlyContinue'; \
                 $task = Get-ScheduledTask -TaskName {}; \
                 if ($null -eq $task) {{ 'State=missing' }} else {{ 'State=' + $task.State }}",
                powershell_quote(task)
            ),
        ],
    )
}

/// The command that prints the executable and arguments each task action runs,
/// separated by a tab.
pub fn windows_task_executable_command(task: &str) -> CommandSpec {
    CommandSpec::new(
        "powershell",
        [
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            format!(
                "$ErrorActionPreference='SilentlyContinue'; \
                 $task = Get-ScheduledTask -TaskName {}; \
                 if ($null -ne $task) {{ \
                   $task.Actions | ForEach-Object {{ \
                     $_.Execute + \"`t\" + $(if ($null -ne $_.Arguments) {{ $_.Arguments }} else {{ '' }}).Replace(\"`r\", ' ').Replace(\"`n\", ' ').Replace(\"`t\", ' ') \
                   }} \
                 }}",
                powershell_quote(task)
            ),
        ],
    )
}

/// The install binary named by the inline recovery command in a task action.
///
/// The command starts with `$b = '<install path>'; ...`; single quotes inside
/// the path are doubled by PowerShell.
pub fn inline_task_binary(arguments: &str) -> Option<PathBuf> {
    inline_task_value(arguments, "$b = '")
}

/// The data directory a task's action passes to the daemon.
///
/// The recovery launcher names it as `$d = '<dir>'`; a task registered by an
/// older install runs `reind.exe --data-dir <dir> serve`, with the directory
/// quoted when it contains spaces.
pub fn task_data_dir(arguments: &str) -> Option<PathBuf> {
    if let Some(dir) = inline_task_value(arguments, "$d = '") {
        return Some(dir);
    }
    let rest = arguments.split_once("--data-dir")?.1;
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        return Some(PathBuf::from(&quoted[..end]));
    }
    rest.split_whitespace().next().map(PathBuf::from)
}

/// A single-quoted PowerShell value that follows `marker` in a task action.
fn inline_task_value(arguments: &str, marker: &str) -> Option<PathBuf> {
    let start = arguments.find(marker)? + marker.len();
    let mut value = String::new();
    let mut chars = arguments[start..].chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                value.push('\'');
            } else {
                return Some(PathBuf::from(value));
            }
        } else {
            value.push(ch);
        }
    }
    None
}

/// One action of a scheduled task: its executable and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskAction {
    /// The action's `Execute` value.
    pub execute: String,
    /// The action's `Arguments` value (`""` when it has none).
    pub arguments: String,
}

/// The first action of a task that names a binary, from `Execute<TAB>Arguments`
/// lines printed by [`windows_task_executable_command`].
pub fn windows_task_action(output: &str) -> Option<TaskAction> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find_map(|line| {
            let (execute, arguments) = match line.split_once('\t') {
                Some((execute, arguments)) => (execute.trim(), arguments.trim()),
                None => (line, ""),
            };
            let named = !execute.is_empty() || inline_task_binary(arguments).is_some();
            named.then(|| TaskAction {
                execute: execute.to_owned(),
                arguments: arguments.to_owned(),
            })
        })
}

/// The binary a task's actions run, from `Execute<TAB>Arguments` lines.
///
/// `reind service install` registers an inline recovery step (the task recovers
/// from an interrupted update before starting the daemon); a task registered by
/// an older install runs the binary directly.
pub fn windows_installed_binary(output: &str) -> InstalledService {
    let mut saw_action = false;
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        saw_action = true;
        let (execute, arguments) = match line.split_once('\t') {
            Some((execute, arguments)) => (execute.trim(), arguments.trim()),
            None => (line, ""),
        };
        if let Some(binary) = inline_task_binary(arguments) {
            return InstalledService::Runs(binary);
        }
        if !execute.is_empty() {
            return InstalledService::Runs(PathBuf::from(execute));
        }
    }
    if saw_action {
        InstalledService::Unknown
    } else {
        InstalledService::NotInstalled
    }
}

/// The command that prints the account-wide `REIN_BIND` the task inherits.
///
/// The user value wins over the machine value, as it does for the process
/// environment. `Unset` means neither scope names one.
pub fn windows_bind_env_command() -> CommandSpec {
    CommandSpec::new(
        "powershell",
        [
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-Command".to_owned(),
            format!(
                "$u=[Environment]::GetEnvironmentVariable('REIN_BIND','User'); \
                 $m=[Environment]::GetEnvironmentVariable('REIN_BIND','Machine'); \
                 $lu=[Environment]::GetEnvironmentVariable('{legacy}','User'); \
                 $lm=[Environment]::GetEnvironmentVariable('{legacy}','Machine'); \
                 if ($u) {{ 'User=' + $u }} elseif ($m) {{ 'Machine=' + $m }} \
                 elseif ($lu) {{ 'User=' + $lu }} elseif ($lm) {{ 'Machine=' + $lm }} else {{ 'Unset' }}",
                legacy = legacy_env("REIN_BIND")
            ),
        ],
    )
}

/// Parses the output of [`windows_bind_env_command`].
pub fn parse_windows_bind_env(output: &str) -> Option<String> {
    let value = output.trim();
    if value == "Unset" {
        return None;
    }
    value
        .strip_prefix("User=")
        .or_else(|| value.strip_prefix("Machine="))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Parses the `State=...` line printed by [`windows_status_command`].
pub fn parse_windows_task_state(output: &str) -> ServiceStatus {
    let state = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("State="))
        .map(str::trim)
        .unwrap_or("missing");
    if state.eq_ignore_ascii_case("missing") {
        return ServiceStatus::default();
    }
    ServiceStatus {
        installed: true,
        active: state.eq_ignore_ascii_case("Running"),
        // Task Scheduler knows whether a task is enabled, but mapping its
        // states to "starts at logon" is not reliable; report unknown.
        enabled: None,
    }
}

// --- shared ----------------------------------------------------------------

/// Formats the human status block.
pub fn format_status(platform: ServicePlatform, path: &Path, status: ServiceStatus) -> String {
    let yes_no = |value: bool| if value { "yes" } else { "no" };
    let mut out = String::new();
    out.push_str(&format!("reind service ({})\n", platform.name()));
    out.push_str(&format!(
        "  installed: {}\n",
        if status.installed {
            format!("yes — {}", path.display())
        } else {
            "no".to_owned()
        }
    ));
    out.push_str(&format!("  active:    {}\n", yes_no(status.active)));
    match status.enabled {
        Some(enabled) => out.push_str(&format!("  enabled:   {}\n", yes_no(enabled))),
        None => out.push_str("  enabled:   unknown\n"),
    }
    out
}

/// Whether a unit file must be written: missing or different from the render.
pub fn should_write_file(path: &Path, rendered: &[u8]) -> std::io::Result<bool> {
    match std::fs::read(path) {
        Ok(existing) => Ok(existing != rendered),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether a path looks like a build or temporary directory.
///
/// `~/.cargo/bin` is a legitimate install location; only a Cargo `target/`
/// (or `*-target/`) directory holding `debug`/`release` output is rejected. The
/// temp root is canonicalized first so `/tmp` and `/private/tmp` (or a symlinked
/// cache directory) compare equal.
pub fn is_build_or_temp_path(path: &Path, temp_root: &Path) -> bool {
    let path = canonical_or_owned(path);
    let temp_root = canonical_or_owned(temp_root);
    if path.starts_with(&temp_root) {
        return true;
    }
    let components: Vec<String> = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let mut seen_target = false;
    for component in &components {
        if component == "target" || component.ends_with("-target") {
            seen_target = true;
            continue;
        }
        if seen_target && (component == "debug" || component == "release") {
            return true;
        }
    }
    false
}

/// Canonicalizes a path, falling back to canonicalizing its existing parents so
/// a not-yet-created leaf still resolves a symlinked directory.
fn canonical_or_owned(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            canonical_or_owned(parent).join(name)
        }
        _ => path.to_path_buf(),
    }
}

/// Resolves a possibly relative path against the current directory without
/// requiring the path to exist yet.
pub fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::path::absolute(path).context("resolve the data directory")
}

/// This executable's absolute path, with the Windows verbatim prefix removed
/// so Task Scheduler and launchd accept it.
pub fn current_binary_path() -> Result<PathBuf> {
    let executable = std::env::current_exe().context("locate the running reind executable")?;
    let executable = executable.canonicalize().unwrap_or(executable);
    Ok(strip_verbatim_prefix(executable))
}

/// Removes the `\\?\` prefix Windows uses for long paths.
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn home_dir() -> Result<PathBuf> {
    dirs::home_dir()
        .filter(|home| !home.as_os_str().is_empty())
        .context("no home directory: set HOME (or USERPROFILE on Windows)")
}

fn current_uid() -> Result<u32> {
    #[cfg(unix)]
    {
        Ok(unsafe { libc::getuid() })
    }
    #[cfg(not(unix))]
    {
        bail!("a numeric user id is only available on Unix")
    }
}

fn quote_for_display(value: &str) -> String {
    if value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "_-./:=@".contains(ch))
    {
        value.to_owned()
    } else {
        format!("{value:?}")
    }
}

fn command_available(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    find_program(program, &path, cfg!(windows)).is_some()
}

fn find_program(program: &str, path: &OsStr, windows: bool) -> Option<PathBuf> {
    let extensions: &[&str] = if windows {
        &["exe", "cmd", "bat", "com"]
    } else {
        &[""]
    };
    for directory in std::env::split_paths(path) {
        for extension in extensions {
            let candidate = if extension.is_empty() {
                directory.join(program)
            } else {
                directory.join(format!("{program}.{extension}"))
            };
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn ensure_available(program: &str) -> Result<()> {
    if command_available(program) {
        Ok(())
    } else {
        bail!(
            "{program} was not found in PATH; install it or run `reind serve` in a terminal instead"
        )
    }
}

fn run_capture_allow_failure(spec: &CommandSpec) -> Result<Output> {
    Command::new(&spec.program)
        .args(&spec.args)
        .output()
        .with_context(|| format!("run {}", spec.display()))
}

fn run_capture(spec: &CommandSpec) -> Result<Output> {
    let output = run_capture_allow_failure(spec)?;
    if !output.status.success() {
        bail!(
            "`{}` failed ({}): {}",
            spec.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

fn run_checked(spec: &CommandSpec) -> Result<Output> {
    run_capture(spec)
}

/// Runs a command through an injected runner and fails on a non-zero status.
fn run_checked_with(spec: &CommandSpec, run: CommandRunner<'_>) -> Result<()> {
    let output = run(spec)?;
    if !output.success {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("`{}` failed: {}", spec.display(), stderr.trim());
    }
    Ok(())
}

fn run_inherit(spec: &CommandSpec) -> Result<()> {
    let status = Command::new(&spec.program)
        .args(&spec.args)
        .status()
        .with_context(|| format!("run {}", spec.display()))?;
    if !status.success() {
        bail!("`{}` failed ({status})", spec.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_unit_substitutes_and_escapes_paths() {
        let rendered = render_systemd_unit(
            Path::new("/opt/my rein/bin/reind"),
            Path::new("/home/a/100% $data/\"quoted\""),
        );
        assert!(rendered.contains("ExecStart=\"/opt/my rein/bin/reind\" serve"));
        // Environment= doubles `%` but not `$`: systemd expands specifiers, not
        // variables, in environment values.
        assert!(
            rendered.contains("Environment=\"REIN_DATA_DIR=/home/a/100%% $data/\\\"quoted\\\"\"")
        );

        // ExecStart= does expand `$`, so it keeps the doubling.
        let rendered =
            render_systemd_unit(Path::new("/opt/price$bin/reind"), Path::new("/home/a/data"));
        assert!(rendered.contains("ExecStart=\"/opt/price$bin/reind\" serve"));

        // The shipped unit's other settings survive the substitution.
        assert!(rendered.contains("Restart=on-failure"));
        assert!(rendered.contains("WantedBy=default.target"));
        assert!(!rendered.contains("/usr/local/bin/reind"));

        // A newline in a path must not become a new directive.
        let rendered =
            render_systemd_unit(Path::new("/bin/reind"), Path::new("/data\nInjected=yes"));
        assert!(rendered.contains("REIN_DATA_DIR=/data\\nInjected=yes"));
        assert!(!rendered.contains("\nInjected=yes"));
    }

    #[test]
    fn rendered_services_name_the_data_dir_and_bind_for_a_1x_rollback_too() {
        // A daemon `reind update --rollback` returns to 1.3 is restarted by
        // this unit or agent and reads only the H4RN_* names (ADR-066).
        let home = Path::new("/home/a");
        let data = Path::new("/home/a/.local/share/rein");
        let unit = SystemdUnitText {
            fragment: render_systemd_unit(Path::new("/bin/reind"), data),
            dropins: Vec::new(),
        };
        let launchd =
            launchd_environment(&render_launchd_plist(Path::new("/bin/reind"), data, home));
        for environment in [unit.environment(home), launchd] {
            let value = |name: &str| {
                environment
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            };
            assert_eq!(
                value("REIN_DATA_DIR").as_deref(),
                Some("/home/a/.local/share/rein")
            );
            assert_eq!(value("H4RN_DATA_DIR"), value("REIN_DATA_DIR"));
            assert_eq!(value("REIN_BIND").as_deref(), Some("127.0.0.1:47800"));
            assert_eq!(value("H4RN_BIND"), value("REIN_BIND"));
            let both: Vec<_> = environment
                .iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect();
            assert!(rein_protocol::legacy::legacy_env_to_promote_in(&both).is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_dollar_path_is_accepted_by_systemd_analyze() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("price$bin").join("reind");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let unit = render_systemd_unit(&binary, &dir.path().join("data"));
        assert!(
            unit.contains(&format!("ExecStart=\"{}\" serve", binary.display())),
            "the executable token keeps a single `$`: {unit}"
        );

        let unit_path = dir.path().join("reind.service");
        std::fs::write(&unit_path, &unit).unwrap();
        if command_available("systemd-analyze") {
            let output = Command::new("systemd-analyze")
                .args(["verify", &unit_path.to_string_lossy()])
                .output()
                .expect("run systemd-analyze verify");
            assert!(
                output.status.success(),
                "systemd-analyze verify rejected the unit: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn a_rendered_unit_round_trips_to_its_program() {
        let binary = Path::new("/opt/my rein/price$%bin/reind");
        let rendered = render_systemd_unit(binary, Path::new("/home/a/data"));
        assert_eq!(
            systemd_unit_program(&rendered),
            Some(binary.to_string_lossy().into_owned())
        );
        // Unquoted paths, prefixes and specifier escapes are understood.
        assert_eq!(
            systemd_exec_program("-/usr/bin/reind serve"),
            Some("/usr/bin/reind".to_owned())
        );
        assert_eq!(
            systemd_exec_program("\"/opt/a b/reind\" serve"),
            Some("/opt/a b/reind".to_owned())
        );
        assert_eq!(
            systemd_exec_program("\"/opt/price$$bin/reind\" serve"),
            Some("/opt/price$bin/reind".to_owned())
        );
        assert_eq!(systemd_exec_program("   "), None);
    }

    #[test]
    fn the_launch_agent_asks_reind_for_the_login_shells_environment() {
        // launchd starts agents with a bare PATH and no CA or locale
        // variables (ADR-220).
        let rendered = render_launchd_plist(
            Path::new("/bin/reind"),
            Path::new("/Users/a/.local/share/rein"),
            Path::new("/Users/a"),
        );
        let environment = launchd_environment(&rendered);
        assert!(
            environment
                .iter()
                .any(|(key, value)| key == LOGIN_SHELL_ENV_VAR && value == "1"),
            "{environment:?}"
        );
    }

    #[test]
    fn launchd_plist_substitutes_and_escapes_paths() {
        let rendered = render_launchd_plist(
            Path::new("/Applications/Rein & Co/reind"),
            Path::new("/Users/a/<data>"),
            Path::new("/Users/a & b"),
        );
        assert!(rendered.contains("<string>/Applications/Rein &amp; Co/reind</string>"));
        assert!(rendered.contains("<string>/Users/a/&lt;data&gt;</string>"));
        assert!(rendered.contains("<string>/Users/a &amp; b/Library/Logs/rein/reind.log</string>"));
        // reind writes and caps the log itself; launchd's own redirect, which
        // nothing rotates, gets only what bypasses it.
        let environment = launchd_environment(&rendered);
        assert!(
            environment.iter().any(|(key, value)| key == "REIN_LOG_FILE"
                && value == "/Users/a & b/Library/Logs/rein/reind.log"),
            "{environment:?}"
        );
        let compact: String = rendered.split_whitespace().collect();
        assert!(compact.contains(
            "<key>StandardOutPath</key><string>/Users/a&amp;b/Library/Logs/rein/reind.err.log</string>"
        ));
        assert!(!rendered.contains("__HOME__"));
        assert!(!rendered.contains("/usr/local/bin/reind"));
        assert_eq!(
            launchd_program(&rendered).as_deref(),
            Some("/Applications/Rein & Co/reind")
        );

        // A data directory containing the literal placeholder is not
        // re-expanded by the later home substitution.
        let rendered = render_launchd_plist(
            Path::new("/bin/reind"),
            Path::new("/data/__HOME__/x"),
            Path::new("/Users/a"),
        );
        assert!(rendered.contains("<string>/data/__HOME__/x</string>"));
    }

    #[test]
    fn unit_paths_follow_xdg_and_home() {
        assert_eq!(
            systemd_unit_path_in(Path::new("/home/a"), None),
            PathBuf::from("/home/a/.config/systemd/user/reind.service")
        );
        assert_eq!(
            systemd_unit_path_in(Path::new("/home/a"), Some(Path::new("/cfg"))),
            PathBuf::from("/cfg/systemd/user/reind.service")
        );
        // A relative XDG_CONFIG_HOME is ignored, as the XDG spec says.
        assert_eq!(
            systemd_unit_path_in(Path::new("/home/a"), Some(Path::new("cfg"))),
            PathBuf::from("/home/a/.config/systemd/user/reind.service")
        );
        assert_eq!(
            launchd_plist_path_in(Path::new("/Users/a")),
            PathBuf::from("/Users/a/Library/LaunchAgents/dev.rein.reind.plist")
        );
    }

    #[test]
    fn linux_commands_are_argument_arrays() {
        let install = systemd_install_commands();
        assert_eq!(
            install,
            vec![
                CommandSpec::new("systemctl", ["--user", "daemon-reload"]),
                CommandSpec::new("systemctl", ["--user", "enable", "--now", "reind.service"]),
            ]
        );
        assert_eq!(
            systemd_uninstall_commands(),
            vec![CommandSpec::new(
                "systemctl",
                ["--user", "disable", "--now", "reind.service"]
            )]
        );
        assert_eq!(
            systemd_restart_command(),
            CommandSpec::new("systemctl", ["--user", "restart", "reind.service"])
        );
        assert_eq!(
            systemd_service_environment_command(),
            CommandSpec::new(
                "systemctl",
                [
                    "--user",
                    "show",
                    "-p",
                    "Environment",
                    "--value",
                    "reind.service"
                ]
            )
        );
        assert_eq!(
            systemd_service_environment_files_command(),
            CommandSpec::new(
                "systemctl",
                [
                    "--user",
                    "show",
                    "-p",
                    "EnvironmentFiles",
                    "--value",
                    "reind.service"
                ]
            )
        );
        assert_eq!(
            systemd_install_steps(true, true),
            vec![
                CommandSpec::new("systemctl", ["--user", "daemon-reload"]),
                systemd_enable_command(),
                systemd_restart_command(),
            ],
            "a changed active unit is enabled, then restarted"
        );
        assert_eq!(
            systemd_install_steps(true, true).last(),
            Some(&systemd_restart_command()),
            "a changed active unit is restarted"
        );
        assert_eq!(
            systemd_install_steps(true, false)
                .last()
                .map(|c| c.args.clone()),
            Some(vec![
                "--user".to_owned(),
                "enable".to_owned(),
                "--now".to_owned(),
                "reind.service".to_owned()
            ]),
            "a changed stopped unit is enabled and started"
        );
        assert_eq!(
            systemd_logs_command(),
            CommandSpec::new(
                "journalctl",
                ["--user", "-u", "reind.service", "-n", "200", "--no-pager"]
            )
        );
        // No command may ask a shell to reinterpret a path.
        for command in install {
            assert!(!matches!(
                command.program.as_str(),
                "sh" | "bash" | "cmd" | "powershell"
            ));
            assert!(command.args.iter().all(|arg| arg != "-c"));
        }
    }

    #[test]
    fn macos_commands_are_argument_arrays() {
        let plist = Path::new("/Users/a/Library/LaunchAgents/dev.rein.reind.plist");
        assert_eq!(
            launchd_install_commands(501, plist),
            vec![
                CommandSpec::new("launchctl", ["bootout", "gui/501/dev.rein.reind"]),
                CommandSpec::new(
                    "launchctl",
                    [
                        "bootstrap",
                        "gui/501",
                        "/Users/a/Library/LaunchAgents/dev.rein.reind.plist"
                    ]
                ),
            ]
        );
        assert_eq!(
            launchd_uninstall_commands(501),
            vec![CommandSpec::new(
                "launchctl",
                ["bootout", "gui/501/dev.rein.reind"]
            )]
        );
        assert_eq!(
            launchd_restart_command(501),
            CommandSpec::new("launchctl", ["kickstart", "-k", "gui/501/dev.rein.reind"])
        );
    }

    #[test]
    fn reinstalling_a_running_launchd_job_leaves_it_alone() {
        assert!(!should_reload_launchd(false, true));
        assert!(should_reload_launchd(true, true));
        assert!(should_reload_launchd(false, false));
    }

    #[test]
    fn installing_a_changed_active_unit_restarts_it() {
        let dir = tempfile::tempdir().unwrap();
        let unit_path = dir.path().join("reind.service");
        std::fs::write(&unit_path, "ExecStart=/opt/old/reind serve\n").unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();
        let run = move |spec: &CommandSpec| {
            seen.borrow_mut().push(spec.clone());
            if spec
                .args
                .iter()
                .any(|arg| arg.starts_with("--property=LoadState"))
            {
                return Ok(ok_output(
                    "LoadState=loaded\nActiveState=active\nUnitFileState=enabled\n",
                ));
            }
            Ok(ok_output(""))
        };

        install_systemd_at(
            Path::new("/opt/new/reind"),
            &dir.path().join("data"),
            Config::default().bind,
            &unit_path,
            &run,
        )
        .unwrap();

        let calls = calls.borrow();
        assert_eq!(
            calls.len(),
            4,
            "status, reload, enable and restart only: {calls:?}"
        );
        assert_eq!(calls[0], systemd_status_command());
        assert_eq!(
            calls[1],
            CommandSpec::new("systemctl", ["--user", "daemon-reload"])
        );
        assert_eq!(
            calls[2],
            systemd_enable_command(),
            "an active-but-disabled unit must also come back at login"
        );
        assert_eq!(
            calls[3],
            systemd_restart_command(),
            "the running unit must pick up the new ExecStart now"
        );

        // An unchanged active unit is left alone.
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();
        let run = move |spec: &CommandSpec| {
            seen.borrow_mut().push(spec.clone());
            if spec
                .args
                .iter()
                .any(|arg| arg.starts_with("--property=LoadState"))
            {
                return Ok(ok_output(
                    "LoadState=loaded\nActiveState=active\nUnitFileState=enabled\n",
                ));
            }
            Ok(ok_output(""))
        };
        install_systemd_at(
            Path::new("/opt/new/reind"),
            &dir.path().join("data"),
            Config::default().bind,
            &unit_path,
            &run,
        )
        .unwrap();
        assert!(
            calls
                .borrow()
                .iter()
                .all(|call| call != &systemd_restart_command()),
            "an unchanged unit is not bounced"
        );
        assert!(
            calls
                .borrow()
                .iter()
                .any(|call| call.args.iter().any(|arg| arg == "--now"))
        );
    }

    #[test]
    fn installing_a_changed_stopped_unit_enables_and_starts_it() {
        let dir = tempfile::tempdir().unwrap();
        let unit_path = dir.path().join("reind.service");
        std::fs::write(&unit_path, "ExecStart=/opt/old/reind serve\n").unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();
        let run = move |spec: &CommandSpec| {
            seen.borrow_mut().push(spec.clone());
            if spec
                .args
                .iter()
                .any(|arg| arg.starts_with("--property=LoadState"))
            {
                return Ok(ok_output(
                    "LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\n",
                ));
            }
            Ok(ok_output(""))
        };

        install_systemd_at(
            Path::new("/opt/new/reind"),
            &dir.path().join("data"),
            Config::default().bind,
            &unit_path,
            &run,
        )
        .unwrap();

        let calls = calls.borrow();
        assert!(calls.iter().all(|call| call != &systemd_restart_command()));
        assert!(calls.iter().any(|call| {
            call.args.iter().any(|arg| arg == "enable")
                && call.args.iter().any(|arg| arg == "--now")
        }));
    }

    #[test]
    fn systemd_unit_with_custom_bind_writes_both_rein_and_legacy_bind() {
        let bind: SocketAddr = "127.0.0.1:47803".parse().unwrap();
        let home = Path::new("/home/a");
        let data = Path::new("/home/a/.local/share/rein");
        let unit = SystemdUnitText {
            fragment: render_systemd_unit_with_bind(
                Path::new("/home/a/.local/bin/reind"),
                data,
                bind,
            ),
            dropins: Vec::new(),
        };
        let env = unit.environment(home);
        let value = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(value("REIN_BIND"), Some("127.0.0.1:47803"));
        assert_eq!(value("H4RN_BIND"), Some("127.0.0.1:47803"));
    }

    #[test]
    fn windows_task_names_are_per_account() {
        assert_eq!(windows_task_name_for(Some("alice")), "rein-alice");
        assert_eq!(windows_task_name_for(Some(r"DESKTOP\alice")), "rein-alice");
        assert_eq!(
            windows_task_name_for(Some("alice smith")),
            "rein-alice-smith"
        );
        assert_eq!(windows_task_name_for(Some("a'b")), "rein-a-b");
        assert_eq!(windows_task_name_for(Some("")), "rein");
        assert_eq!(windows_task_name_for(None), "rein");
        // h4rn 1.x's per-account task and the shared one before it.
        assert_eq!(
            legacy_windows_tasks_for("rein-alice"),
            vec!["h4rn-alice".to_owned(), "h4rn".to_owned()]
        );
        assert_eq!(legacy_windows_tasks_for("rein"), vec!["h4rn".to_owned()]);
        // No quote can escape the PowerShell single-quoted literal.
        assert!(!windows_task_name_for(Some("a'; rm -rf")).contains('\''));
    }

    #[test]
    fn windows_commands_run_the_shipped_scripts_without_a_shell_string() {
        let script = Path::new(r"C:\Users\a\AppData\Local\Temp\rein-service-1\install.ps1");
        let install = windows_install_command(
            script,
            Path::new(r"C:\Program Files\rein\reind.exe"),
            Path::new(r"C:\Users\a\AppData\Local\rein"),
            "rein-alice",
        );
        assert_eq!(install.program, "powershell");
        assert_eq!(
            install.args,
            vec![
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                r"C:\Users\a\AppData\Local\Temp\rein-service-1\install.ps1",
                "-Binary",
                r"C:\Program Files\rein\reind.exe",
                "-DataDir",
                r"C:\Users\a\AppData\Local\rein",
                "-TaskName",
                "rein-alice",
                "-LegacyTaskName",
                "h4rn-alice,h4rn",
            ]
        );
        let uninstall = windows_uninstall_command(script, "rein-alice");
        assert_eq!(uninstall.program, "powershell");
        assert_eq!(
            uninstall.args,
            vec![
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                r"C:\Users\a\AppData\Local\Temp\rein-service-1\install.ps1",
                "-TaskName",
                "rein-alice",
                "-LegacyTaskName",
                "h4rn-alice,h4rn",
            ]
        );
        let restart = windows_restart_steps("rein-alice");
        assert_eq!(
            restart,
            vec![
                // `/End` may fail when the task is not running; only `/Run` is
                // required.
                (
                    CommandSpec::new("schtasks", ["/End", "/TN", "rein-alice"]),
                    false
                ),
                (
                    CommandSpec::new("schtasks", ["/Run", "/TN", "rein-alice"]),
                    true
                ),
            ]
        );
        let status = windows_status_command("rein-alice");
        assert!(
            status
                .args
                .iter()
                .any(|arg| arg.contains("Get-ScheduledTask")),
            "status must not depend on English schtasks text"
        );
        // The action query must not let a newline split one action into two.
        let action = windows_task_executable_command("rein-alice");
        assert!(
            action
                .args
                .iter()
                .any(|arg| arg.contains(".Replace(\"`r\", ' ')")),
            "action output must be flattened to one line"
        );
        // An action without arguments has a null `Arguments`, which used to
        // throw before any output was printed.
        assert!(
            action.args.iter().any(|arg| {
                arg.contains("$(if ($null -ne $_.Arguments) { $_.Arguments } else { '' })")
            }),
            "the action query must tolerate a null Arguments value"
        );
    }

    #[test]
    fn a_private_script_directory_is_exclusive_and_removed() {
        let first = PrivateScript::create("install.ps1", "Write-Host hi").unwrap();
        let second = PrivateScript::create("install.ps1", "Write-Host hi").unwrap();
        assert_ne!(first.directory, second.directory);
        assert!(first.path().exists());
        assert_eq!(
            std::fs::read_to_string(first.path()).unwrap(),
            "Write-Host hi"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first.directory)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "the directory is private to its owner");
        }
        let file = first.path().to_path_buf();
        let directory = first.directory.clone();
        drop(first);
        assert!(!file.exists());
        assert!(!directory.exists());
        drop(second);
    }

    #[test]
    fn a_windows_restart_ignores_a_failed_stop_but_not_a_failed_start() {
        let mut seen = Vec::new();
        run_windows_restart("rein-alice", |command| {
            seen.push(command.args[0].clone());
            if command.args[0] == "/End" {
                anyhow::bail!("the task is not running");
            }
            Ok(())
        })
        .expect("a stop that fails because nothing is running is harmless");
        assert_eq!(seen, ["/End", "/Run"]);

        let error = run_windows_restart("rein-alice", |command| {
            if command.args[0] == "/Run" {
                anyhow::bail!("schtasks refused to start the task");
            }
            Ok(())
        })
        .unwrap_err();
        assert!(error.to_string().contains("refused to start"), "{error}");
    }

    #[test]
    fn status_parsers_report_installed_active_and_enabled() {
        let status =
            parse_systemd_show("LoadState=loaded\nActiveState=active\nUnitFileState=enabled\n");
        assert_eq!(
            status,
            ServiceStatus {
                installed: true,
                active: true,
                enabled: Some(true),
            }
        );
        let status =
            parse_systemd_show("LoadState=not-found\nActiveState=inactive\nUnitFileState=\n");
        assert!(!status.installed);
        assert!(!status.active);
        assert_eq!(status.enabled, Some(false));
        assert!(parse_linger("Linger=yes\n"));
        assert!(!parse_linger("Linger=no\n"));
        assert!(parse_launchd_print("state = running\n\tpid = 42\n").active);
    }

    /// A trimmed `launchctl print gui/501/dev.rein.reind`, with `tail`
    /// spliced in before the closing brace.
    fn launchd_print(tail: &str) -> String {
        format!(
            "gui/501/dev.rein.reind = {{\n\tactive count = 1\n\tpath = \
             /Users/me/Library/LaunchAgents/dev.rein.reind.plist\n\ttype = LaunchAgent\n\t\
             state = running\n\n\tprogram = /usr/local/bin/reind\n\targuments = {{\n\t\t\
             /usr/local/bin/reind\n\t\tserve\n\t}}\n\n\tenvironment = {{\n\t\t\
             XPC_SERVICE_NAME => dev.rein.reind\n\t}}\n\n\tpid = 4242\n\t\
             last exit code = (never exited)\n{tail}}}\n"
        )
    }

    #[test]
    fn the_loaded_launchd_job_decides_whether_exit_75_restarts() {
        // KeepAlive { SuccessfulExit = false }, as the shipped plist has it.
        let on_failure = launchd_print(
            "\n\tsemaphores = {\n\t\tsuccessful exit => 0\n\t}\n\n\t\
             properties = runatload | inferred program\n",
        );
        assert_eq!(parse_launchd_keepalive(&on_failure), Some(true));
        // KeepAlive = true.
        let always = launchd_print("\n\tproperties = keepalive | runatload | inferred program\n");
        assert_eq!(parse_launchd_keepalive(&always), Some(true));
        // KeepAlive { SuccessfulExit = true }: only a clean exit restarts.
        let on_success = launchd_print(
            "\n\tsemaphores = {\n\t\tsuccessful exit => 1\n\t}\n\n\t\
             properties = keepalive | runatload\n",
        );
        assert_eq!(parse_launchd_keepalive(&on_success), Some(false));
        // KeepAlive { Crashed = true }: exit 75 is not a crash.
        let crashed = launchd_print(
            "\n\tsemaphores = {\n\t\tcrashed => 1\n\t}\n\n\tproperties = runatload\n",
        );
        assert_eq!(parse_launchd_keepalive(&crashed), Some(false));
        // KeepAlive removed from the plist and the job loaded again.
        let none = launchd_print("\n\tproperties = runatload | inferred program\n");
        assert_eq!(parse_launchd_keepalive(&none), Some(false));
        // Not a job: the caller reads the plist instead.
        assert_eq!(
            parse_launchd_keepalive("Could not find service \"dev.rein.reind\" in domain"),
            None
        );
        assert_eq!(parse_launchd_keepalive(""), None);
        assert!(!parse_launchd_print("state = exited\n").active);

        // Task state comes from the enum, not localized status text.
        let status = parse_windows_task_state("State=Running\n");
        assert!(status.installed && status.active);
        assert_eq!(status.enabled, None, "enabled is unknown on Windows");
        let status = parse_windows_task_state("State=Ready\n");
        assert!(status.installed && !status.active);
        assert_eq!(
            parse_windows_task_state("State=missing\n"),
            ServiceStatus::default()
        );
        // English status text from an old schtasks call is not used.
        assert_eq!(
            parse_windows_task_state("Status: Running\n"),
            ServiceStatus::default()
        );
    }

    #[test]
    fn the_effective_exec_start_comes_from_home_and_dropins() {
        let home = Path::new("/home/a");
        let unit = SystemdUnitText {
            fragment: "[Service]\n\
                       ExecStart=%h/.local/bin/reind serve\n\
                       Environment=REIN_DATA_DIR=%h/.local/share/rein REIN_BIND=127.0.0.1:47901\n"
                .to_owned(),
            dropins: Vec::new(),
        };
        assert_eq!(
            unit.exec_start(home)
                .as_deref()
                .and_then(systemd_exec_program),
            Some("/home/a/.local/bin/reind".to_owned()),
            "%h is expanded the way systemd expands it"
        );
        assert_eq!(
            unit.health_endpoint(home, Path::new("/nonexistent"))
                .unwrap(),
            "127.0.0.1:47901".parse::<SocketAddr>().unwrap()
        );

        // A drop-in overrides both the command and the environment.
        let with_dropin = SystemdUnitText {
            fragment: unit.fragment.clone(),
            dropins: vec![
                "[Service]\nExecStart=/opt/other/reind serve\n".to_owned(),
                "[Service]\nEnvironment=REIN_BIND=\"127.0.0.1:47902\"\n".to_owned(),
            ],
        };
        assert_eq!(
            with_dropin
                .exec_start(home)
                .as_deref()
                .and_then(systemd_exec_program),
            Some("/opt/other/reind".to_owned())
        );
        assert_eq!(
            with_dropin
                .health_endpoint(home, Path::new("/nonexistent"))
                .unwrap(),
            "127.0.0.1:47902".parse::<SocketAddr>().unwrap()
        );

        // No bind in the service means the daemon's compiled default, not this
        // updater's --bind.
        let default = SystemdUnitText {
            fragment: "ExecStart=/usr/local/bin/reind serve\n".to_owned(),
            dropins: Vec::new(),
        };
        assert_eq!(
            default
                .health_endpoint(home, Path::new("/nonexistent"))
                .unwrap(),
            crate::config::DEFAULT_BIND.parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn unit_dropins_are_read_from_the_units_directories() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        std::fs::write(&fragment, "ExecStart=/usr/bin/one serve\n").unwrap();
        let dropins = dir.path().join("reind.service.d");
        std::fs::create_dir(&dropins).unwrap();
        std::fs::write(
            dropins.join("20-other.conf"),
            "ExecStart=/usr/bin/two serve\n",
        )
        .unwrap();
        std::fs::write(
            dropins.join("10-bind.conf"),
            "Environment=REIN_BIND=127.0.0.1:47903\n",
        )
        .unwrap();
        // Not a drop-in.
        std::fs::write(dropins.join("notes.txt"), "ExecStart=/usr/bin/ignored\n").unwrap();

        let text = SystemdUnitText::read(&fragment).unwrap();
        assert_eq!(text.dropins.len(), 2, "only *.conf files are drop-ins");
        assert_eq!(
            text.exec_start(Path::new("/home/a"))
                .as_deref()
                .and_then(systemd_exec_program),
            Some("/usr/bin/two".to_owned()),
            "drop-ins are applied in file-name order"
        );
        assert_eq!(
            text.health_endpoint(Path::new("/home/a"), Path::new("/nonexistent"))
                .unwrap(),
            "127.0.0.1:47903".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn launchd_enabled_is_unknown_without_print_disabled() {
        let status = launchd_service_status("state = running\n", None);
        assert!(status.active);
        assert_eq!(
            status.enabled, None,
            "enabled is unknown unless print-disabled was read"
        );

        let disabled = "disabled services = {\n\t\"dev.rein.reind\" => true\n}\n";
        assert_eq!(
            launchd_service_status("state = running\n", Some(disabled)).enabled,
            Some(false)
        );
        let enabled = "disabled services = {\n\t\"dev.rein.reind\" => false\n}\n";
        assert_eq!(
            launchd_service_status("state = running\n", Some(enabled)).enabled,
            Some(true)
        );
        // Not listed in a successfully read table means enabled.
        assert_eq!(
            launchd_service_status("state = running\n", Some("disabled services = {\n}\n")).enabled,
            Some(true)
        );
        // Newer launchctl versions spell the state instead of using a bool.
        assert!(parse_launchd_disabled(
            "\"dev.rein.reind\" => disabled\n",
            LAUNCHD_LABEL
        ));
    }

    #[test]
    fn launchd_environment_names_the_service_bind() {
        let plist = render_launchd_plist(
            Path::new("/usr/local/bin/reind"),
            Path::new("/Users/a/data"),
            Path::new("/Users/a"),
        );
        assert_eq!(
            launchd_health_endpoint(&plist).unwrap(),
            "127.0.0.1:47800".parse::<SocketAddr>().unwrap()
        );
        let plist = plist.replace(
            "<string>127.0.0.1:47800</string>",
            "<string>127.0.0.1:47904</string>",
        );
        assert_eq!(
            launchd_health_endpoint(&plist).unwrap(),
            "127.0.0.1:47904".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn status_block_is_stable() {
        let block = format_status(
            ServicePlatform::Systemd,
            Path::new("/home/a/.config/systemd/user/reind.service"),
            ServiceStatus {
                installed: true,
                active: true,
                enabled: Some(false),
            },
        );
        assert_eq!(
            block,
            "reind service (systemd)\n  installed: yes — /home/a/.config/systemd/user/reind.service\n  active:    yes\n  enabled:   no\n"
        );
    }

    #[test]
    fn an_agent_killed_at_its_memory_cap_does_not_stop_the_unit() {
        let rendered = render_systemd_unit(Path::new("/bin/reind"), Path::new("/data"));
        let service = rendered.split("[Service]").nth(1).unwrap();
        let service = service.split("[Install]").next().unwrap();
        assert!(
            service.lines().any(|line| line == "OOMPolicy=continue"),
            "{rendered}"
        );
        // A daemon dying itself is still restarted.
        assert!(service.lines().any(|line| line == "Restart=on-failure"));
        // One that cannot open its data is not (ADR-263), and an update's
        // restart still is.
        let prevented = format!(
            "RestartPreventExitStatus={} {}",
            crate::data_compat::DAMAGED_DATA_EXIT_CODE,
            crate::data_compat::INCOMPATIBLE_DATA_EXIT_CODE
        );
        assert!(service.lines().any(|line| line == prevented), "{rendered}");
        assert!(!lists_restart_code(&prevented));
    }

    /// A fake `systemctl` for the OOM-policy heal: `show` answers `show`, and
    /// every command is recorded.
    fn oom_runner(
        show: String,
        calls: &std::sync::Mutex<Vec<String>>,
    ) -> impl Fn(&CommandSpec) -> Result<CommandOutput> + '_ {
        move |spec| {
            calls.lock().unwrap().push(spec.display());
            Ok(CommandOutput {
                success: true,
                stdout: if spec.args.iter().any(|arg| arg == "show") {
                    show.clone().into_bytes()
                } else {
                    Vec::new()
                },
                stderr: Vec::new(),
            })
        }
    }

    #[test]
    fn an_older_unit_gets_oom_policy_continue_from_a_drop_in() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("reind.service");
        // The unit an older release wrote: everything but the OOM policy.
        let old = render_systemd_unit(Path::new("/bin/reind"), Path::new("/data"))
            .replace("OOMPolicy=continue\n", "");
        std::fs::write(&unit, &old).unwrap();
        let drop_in = unit.with_extension("service.d").join(OOM_POLICY_DROP_IN);
        let show = |pid: u32, policy: &str, drop_ins: &str| {
            format!(
                "MainPID={pid}\nOOMPolicy={policy}\nFragmentPath={}\nDropInPaths={drop_ins}\n",
                unit.display()
            )
        };
        let calls = std::sync::Mutex::new(Vec::new());

        // A daemon started from a terminal leaves the unit alone.
        let run = oom_runner(show(17, "stop", ""), &calls);
        assert_eq!(
            heal_systemd_oom_policy_at(&drop_in, 4242, &run).unwrap(),
            OomPolicyHeal::NotTheService
        );
        assert!(!drop_in.exists());

        // The unit's own daemon writes the drop-in and reloads the manager.
        calls.lock().unwrap().clear();
        let run = oom_runner(show(4242, "stop", ""), &calls);
        assert_eq!(
            heal_systemd_oom_policy_at(&drop_in, 4242, &run).unwrap(),
            OomPolicyHeal::Healed
        );
        let written = std::fs::read_to_string(&drop_in).unwrap();
        assert!(
            written.contains("[Service]\nOOMPolicy=continue\n"),
            "{written}"
        );
        assert_eq!(
            calls.lock().unwrap().last().unwrap(),
            "systemctl --user daemon-reload"
        );
        // The person's unit is untouched.
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), old);

        // Once systemd reports `continue`, nothing more happens.
        calls.lock().unwrap().clear();
        let run = oom_runner(
            show(4242, "continue", &drop_in.display().to_string()),
            &calls,
        );
        assert_eq!(
            heal_systemd_oom_policy_at(&drop_in, 4242, &run).unwrap(),
            OomPolicyHeal::AlreadyContinues
        );
        assert_eq!(calls.lock().unwrap().len(), 1);

        // A systemd too old to know the setting gets no file.
        let older = dir.path().join("older.conf");
        let run = oom_runner(
            format!("MainPID=4242\nFragmentPath={}\n", unit.display()),
            &calls,
        );
        assert_eq!(
            heal_systemd_oom_policy_at(&older, 4242, &run).unwrap(),
            OomPolicyHeal::Unsupported
        );
        assert!(!older.exists());

        // A policy the person set in the unit is theirs to keep, written
        // with or without spaces around `=`: no file, no reload.
        for (set, line) in [
            ("OOMPolicy=kill\n", "OOMPolicy=kill"),
            ("  OOMPolicy = kill\n", "OOMPolicy = kill"),
            ("OOMPolicy\t=stop\n", "OOMPolicy\t=stop"),
        ] {
            std::fs::write(
                &unit,
                old.replacen("[Service]\n", &format!("[Service]\n{set}"), 1),
            )
            .unwrap();
            calls.lock().unwrap().clear();
            let run = oom_runner(show(4242, "kill", ""), &calls);
            assert_eq!(
                heal_systemd_oom_policy_at(&older, 4242, &run).unwrap(),
                OomPolicyHeal::SetByThePerson(line.to_owned())
            );
            assert!(!older.exists());
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "{calls:?}");
        }
        // A comment, or the key outside `[Service]`, sets nothing.
        assert_eq!(
            service_oom_policy(
                "[Unit]\nOOMPolicy=kill\n[Service]\n# OOMPolicy=kill\n; OOMPolicy = stop\nOOMPolicyX=1\n"
            ),
            None
        );
        assert_eq!(
            service_oom_policy("[Service]\nType=simple\n[Install]\nOOMPolicy=kill\n"),
            None
        );

        // Uninstalling removes the drop-in and its now-empty folder.
        remove_oom_policy_drop_in(&unit);
        assert!(!drop_in.exists());
        assert!(!drop_in.parent().unwrap().exists());
    }

    #[test]
    fn install_rewrites_a_missing_or_changed_unit_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reind.service");
        assert!(should_write_file(&path, b"one").unwrap());
        std::fs::write(&path, "one").unwrap();
        assert!(!should_write_file(&path, b"one").unwrap());
        assert!(should_write_file(&path, b"two").unwrap());
    }

    #[test]
    fn build_and_temp_paths_are_rejected() {
        let root = Path::new("/home/a/src/rein");
        assert!(is_build_or_temp_path(
            &root.join("target/debug/reind"),
            Path::new("/tmp")
        ));
        assert!(is_build_or_temp_path(
            &root.join("target/release/reind"),
            Path::new("/tmp")
        ));
        assert!(is_build_or_temp_path(
            Path::new("/home/a/.cache/rein-target/impl-22/debug/reind"),
            Path::new("/tmp")
        ));
        assert!(is_build_or_temp_path(
            Path::new("/tmp/reind"),
            Path::new("/tmp")
        ));
        assert!(!is_build_or_temp_path(
            &root.join("bin/reind"),
            Path::new("/tmp")
        ));
        assert!(!is_build_or_temp_path(
            Path::new("/usr/local/bin/reind"),
            Path::new("/tmp")
        ));
        // Cargo's bin directory is where a real install lives.
        assert!(!is_build_or_temp_path(
            Path::new("/home/a/.cargo/bin/reind"),
            Path::new("/tmp")
        ));
        // `release` only counts directly under a Cargo target directory.
        assert!(!is_build_or_temp_path(
            Path::new("/home/a/release/reind"),
            Path::new("/tmp")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_temp_dir_is_still_a_temp_dir() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        symlink(&real, &link).unwrap();

        // The path goes through the link; the temp root is the real directory.
        assert!(is_build_or_temp_path(&link.join("reind"), &real));
        // And the other way round.
        assert!(is_build_or_temp_path(&real.join("reind"), &link));
        // A path outside both is not a temp path.
        assert!(!is_build_or_temp_path(&dir.path().join("bin/reind"), &real));
    }

    #[test]
    fn a_windows_task_recovery_step_names_the_binary_it_restores() {
        let command = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \
             $b = 'C:\\Program Files\\rein\\reind.exe'; \
             $p = 'C:\\Program Files\\rein\\reind.previous.exe'; \
             $o = 'C:\\Program Files\\rein\\reind.old.exe'; \
             $d = 'C:\\Users\\a\\AppData\\Local\\rein'; \
             if (-not (Test-Path -LiteralPath $b)) { \
               if (Test-Path -LiteralPath $o) { \
                 Move-Item -LiteralPath $o -Destination $b -Force \
               } elseif (Test-Path -LiteralPath $p) { \
                 Copy-Item -LiteralPath $p -Destination $b -Force \
               } \
             }; & $b --data-dir $d serve; exit $LASTEXITCODE";
        assert_eq!(
            inline_task_binary(command),
            Some(PathBuf::from(r"C:\Program Files\rein\reind.exe"))
        );
        // PowerShell doubles a quote in a single-quoted literal.
        assert_eq!(
            inline_task_binary("$b = 'C:\\it''s\\reind.exe'; $p = ''"),
            Some(PathBuf::from(r"C:\it's\reind.exe"))
        );
        assert_eq!(
            inline_task_binary("-NoProfile -Command Write-Host hi"),
            None
        );
        assert_eq!(
            windows_installed_binary(&format!("powershell.exe\t{command}\n")),
            InstalledService::Runs(PathBuf::from(r"C:\Program Files\rein\reind.exe"))
        );

        // A task from an older install runs the binary directly.
        assert_eq!(
            windows_installed_binary("C:\\rein\\reind.exe\t--data-dir C:\\data serve\n"),
            InstalledService::Runs(PathBuf::from(r"C:\rein\reind.exe"))
        );
        assert_eq!(windows_installed_binary(""), InstalledService::NotInstalled);
    }

    #[test]
    fn only_the_units_main_process_with_a_failure_restart_counts_as_supervised() {
        assert_eq!(
            parse_systemd_supervision("MainPID=4242\nRestart=on-failure\n", 4242),
            Supervision::Started { restarts: true }
        );
        assert_eq!(
            parse_systemd_supervision("Restart=always\nMainPID=4242\n", 4242),
            Supervision::Started { restarts: true }
        );
        assert_eq!(
            parse_systemd_supervision("MainPID=4242\nRestart=no\n", 4242),
            Supervision::Started { restarts: false }
        );
        assert_eq!(
            parse_systemd_supervision("MainPID=4242\nRestart=on-abnormal\n", 4242),
            Supervision::Started { restarts: false },
            "on-abnormal ignores exit codes"
        );
        assert_eq!(
            parse_systemd_supervision("MainPID=17\nRestart=on-failure\n", 4242),
            Supervision::NotStarted,
            "another process runs the unit"
        );
        assert_eq!(
            parse_systemd_supervision("MainPID=0\nRestart=on-failure\n", 0),
            Supervision::NotStarted
        );
        assert_eq!(parse_systemd_supervision("", 4242), Supervision::NotStarted);
    }

    #[test]
    fn systemd_exit_status_lists_decide_whether_the_update_exit_restarts() {
        let show = |extra: &str| format!("MainPID=4242\nRestart=on-failure\n{extra}");
        assert_eq!(
            parse_systemd_supervision(
                &show("RestartPreventExitStatus=\nSuccessExitStatus=\nRestartForceExitStatus=\n"),
                4242
            ),
            Supervision::Started { restarts: true },
            "empty lists change nothing"
        );
        assert_eq!(
            parse_systemd_supervision(&show("RestartPreventExitStatus=75\n"), 4242),
            Supervision::Started { restarts: false },
            "a drop-in that prevents the restart wins"
        );
        assert_eq!(
            parse_systemd_supervision(&show("RestartPreventExitStatus=1 75 SIGKILL\n"), 4242),
            Supervision::Started { restarts: false }
        );
        assert_eq!(
            parse_systemd_supervision(&show("RestartPreventExitStatus=175 7\n"), 4242),
            Supervision::Started { restarts: true },
            "only the exact code counts"
        );
        assert_eq!(
            parse_systemd_supervision(&show("SuccessExitStatus=75\n"), 4242),
            Supervision::Started { restarts: false },
            "a clean exit is not a failure"
        );
        assert_eq!(
            parse_systemd_supervision(
                "MainPID=4242\nRestart=always\nSuccessExitStatus=75 SIGHUP\n",
                4242
            ),
            Supervision::Started { restarts: true },
            "always restarts a clean exit too"
        );
        assert_eq!(
            parse_systemd_supervision(
                "MainPID=4242\nRestart=always\nRestartPreventExitStatus=75\n",
                4242
            ),
            Supervision::Started { restarts: false }
        );
        assert_eq!(
            parse_systemd_supervision(
                "MainPID=4242\nRestart=no\nRestartForceExitStatus=75\n",
                4242
            ),
            Supervision::Started { restarts: true },
            "a forced restart"
        );
        assert_eq!(
            parse_systemd_supervision(
                "MainPID=4242\nRestart=on-success\nSuccessExitStatus=75\n",
                4242
            ),
            Supervision::Started { restarts: true }
        );
        assert_eq!(
            parse_systemd_supervision("MainPID=4242\nRestart=on-success\n", 4242),
            Supervision::Started { restarts: false }
        );
    }

    #[test]
    fn a_launch_agent_restarts_after_a_failure_exit_only_when_keepalive_says_so() {
        let shipped = include_str!("../../../packaging/daemon/launchd/dev.rein.reind.plist");
        assert!(launchd_restarts_on_failure(shipped));
        assert!(launchd_restarts_on_failure(
            "<dict><key>KeepAlive</key>\n  <true/></dict>"
        ));
        assert!(!launchd_restarts_on_failure(
            "<dict><key>KeepAlive</key><false/></dict>"
        ));
        assert!(!launchd_restarts_on_failure(
            "<dict><key>KeepAlive</key><dict><key>SuccessfulExit</key><true/></dict></dict>"
        ));
        assert!(!launchd_restarts_on_failure(
            "<dict><key>RunAtLoad</key><true/></dict>"
        ));
    }

    #[test]
    fn the_shipped_unit_restarts_after_the_update_exit_code() {
        let unit = include_str!("../../../packaging/daemon/systemd/reind.service");
        assert!(unit.contains("Restart=on-failure"));
        assert_ne!(RESTART_EXIT_CODE, 0);
    }

    #[test]
    fn the_windows_launcher_loops_on_the_update_exit_code_and_says_so() {
        let launcher = &WINDOWS_INSTALL_SCRIPT[WINDOWS_INSTALL_SCRIPT.find("$format = ").unwrap()
            ..WINDOWS_INSTALL_SCRIPT.find("$values = ").unwrap()];
        assert!(launcher.contains(&format!(
            "$env:{WINDOWS_LAUNCHER_ENV} = ''{WINDOWS_LAUNCHER_LOOP}''"
        )));
        assert!(launcher.contains(&format!("while ($c -eq {RESTART_EXIT_CODE})")));
        // The marker is set before the daemon starts.
        assert!(
            launcher.find(WINDOWS_LAUNCHER_ENV).unwrap()
                < launcher.find("& $b --data-dir").unwrap()
        );
    }

    #[test]
    fn the_shipped_windows_install_script_registers_the_recovery_launcher() {
        assert!(WINDOWS_INSTALL_SCRIPT.contains("$format = '$b = {0}"));
        // Recovery belongs to the launcher so it also works with an older image
        // that does not understand the daemon's `--recover-only` flag.
        let launcher = &WINDOWS_INSTALL_SCRIPT[WINDOWS_INSTALL_SCRIPT.find("$format = ").unwrap()
            ..WINDOWS_INSTALL_SCRIPT.find("$values = ").unwrap()];
        assert!(!launcher.contains("--recover-only"));
        // The launcher takes the updater's own lock file, waiting bounded.
        assert!(WINDOWS_INSTALL_SCRIPT.contains(r#".update" + $binaryExt + ".lock"#));
        assert!(WINDOWS_INSTALL_SCRIPT.contains("AddSeconds(30)"));
        assert!(
            WINDOWS_INSTALL_SCRIPT
                .contains(r#"[IO.File]::Open($l, "OpenOrCreate", "ReadWrite", "None")"#)
        );
        // The lock is taken before any recovery step runs.
        assert!(
            launcher.find("[IO.File]::Open").unwrap()
                < launcher.find("Test-Path -LiteralPath $o").unwrap()
        );
        // The same registered action recovers across an interrupted update
        // (`.old`) and an interrupted rollback (`.failed`, then `.previous`).
        // A moved-aside binary is renamed back; a rollback copy is copied to a
        // staging file and then renamed, never copied straight over reind.exe.
        // The rollback copy is only published when it is non-empty and (when a
        // sidecar exists) matches its recorded checksum.
        assert!(launcher.contains("(Get-Item -LiteralPath $p).Length -gt 0"));
        assert!(launcher.contains("Get-FileHash -LiteralPath $p -Algorithm SHA256"));
        assert!(launcher.contains("failed its checksum; leaving it in place"));
        assert!(
            WINDOWS_INSTALL_SCRIPT.contains("Move-Item -LiteralPath $o -Destination $b -Force")
        );
        assert!(
            WINDOWS_INSTALL_SCRIPT.contains("Move-Item -LiteralPath $x -Destination $b -Force")
        );
        assert!(
            WINDOWS_INSTALL_SCRIPT.contains("Copy-Item -LiteralPath $p -Destination $t -Force")
        );
        assert!(
            WINDOWS_INSTALL_SCRIPT.contains("Move-Item -LiteralPath $t -Destination $b -Force")
        );
        // The branch order matches startup recovery: interrupted update, then
        // interrupted rollback, then the rollback copy.
        assert!(
            launcher.find("Test-Path -LiteralPath $o").unwrap()
                < launcher.find("Test-Path -LiteralPath $x").unwrap()
        );
        assert!(
            launcher.find("Test-Path -LiteralPath $x").unwrap()
                < launcher.find("Test-Path -LiteralPath $p").unwrap()
        );
        // Its staging name matches the updater's (`is_staging_name`).
        assert!(WINDOWS_INSTALL_SCRIPT.contains(r#"$f + ".update-" + $PID + "-0-""#));
        // The lock is released before the daemon starts.
        assert!(
            WINDOWS_INSTALL_SCRIPT.find("$lock.Dispose()").unwrap()
                < WINDOWS_INSTALL_SCRIPT
                    .find("& $b --data-dir $d serve")
                    .unwrap()
        );
        assert!(WINDOWS_INSTALL_SCRIPT.contains("& $b --data-dir $d serve"));
        // A rewrite before an update must not bounce the running daemon.
        assert!(WINDOWS_INSTALL_SCRIPT.contains("$NoStart"));
        // The step is inline, so there is no script file to leave behind.
        assert!(!WINDOWS_INSTALL_SCRIPT.contains("reind-launch"));
        // Both scripts migrate the machine-wide task older releases used.
        let install = WINDOWS_INSTALL_SCRIPT.to_ascii_lowercase();
        assert!(install.contains("$legacytaskname"));
        assert!(install.contains("unregister-scheduledtask"));
        let uninstall = WINDOWS_UNINSTALL_SCRIPT.to_ascii_lowercase();
        assert!(uninstall.contains("$legacytaskname"));
        assert!(uninstall.contains("unregister-scheduledtask"));
    }

    #[test]
    fn the_restart_decision_only_restarts_the_replaced_binary() {
        let current = Path::new("/opt/rein/reind");
        assert_eq!(
            restart_decision(&InstalledService::NotInstalled, current),
            RestartDecision::NotInstalled
        );
        assert_eq!(
            restart_decision(&InstalledService::Unknown, current),
            RestartDecision::Unknown
        );
        assert_eq!(
            restart_decision(&InstalledService::Runs(current.to_path_buf()), current),
            RestartDecision::Restart
        );
        assert_eq!(
            restart_decision(
                &InstalledService::Runs(PathBuf::from("/usr/local/bin/reind")),
                current
            ),
            RestartDecision::OtherInstall(PathBuf::from("/usr/local/bin/reind"))
        );
    }

    #[test]
    fn same_binary_follows_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("reind");
        std::fs::write(&real, b"bin").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = dir.path().join("reind-link");
            symlink(&real, &link).unwrap();
            assert!(same_binary(&real, &link));
        }
        assert!(same_binary(&real, &real));
        assert!(!same_binary(&real, &dir.path().join("missing")));
    }

    fn ok_output(stdout: &str) -> CommandOutput {
        CommandOutput {
            success: true,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    /// A runner that answers systemctl commands from a fixed table.
    fn systemd_runner(
        calls: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        exec_start: std::result::Result<&'static str, &'static str>,
        service_environment: std::result::Result<&'static str, &'static str>,
        environment_files: std::result::Result<&'static str, &'static str>,
        environment: std::result::Result<&'static str, &'static str>,
    ) -> impl Fn(&CommandSpec) -> Result<CommandOutput> {
        move |spec: &CommandSpec| {
            calls.borrow_mut().push(spec.display());
            if spec.args.iter().any(|arg| arg == "--property=ExecStart") {
                return match exec_start {
                    Ok(stdout) => Ok(ok_output(stdout)),
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                };
            }
            if spec.args.iter().any(|arg| arg == "EnvironmentFiles") {
                return match environment_files {
                    Ok(stdout) => Ok(ok_output(stdout)),
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                };
            }
            if spec.args.iter().any(|arg| arg == "Environment") {
                return match service_environment {
                    Ok(stdout) => Ok(ok_output(stdout)),
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                };
            }
            if spec.args.iter().any(|arg| arg == "show-environment") {
                return match environment {
                    Ok(stdout) => Ok(ok_output(stdout)),
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                };
            }
            Ok(ok_output(""))
        }
    }

    #[test]
    fn a_service_bind_argument_wins_over_the_unit_and_manager_environment() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        std::fs::write(
            &fragment,
            "ExecStart=/opt/reind/reind serve\nEnvironment=REIN_BIND=127.0.0.1:48002\n",
        )
        .unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let run = systemd_runner(
            calls.clone(),
            Ok(
                "{ path=/opt/reind/reind ; argv[]=/opt/reind/reind serve --bind 127.0.0.1:48001 ; ignore_errors=no }",
            ),
            Ok("REIN_BIND=127.0.0.1:48003 PATH=/usr/bin\n"),
            Ok(""),
            Ok("REIN_BIND=127.0.0.1:48003\n"),
        );

        match systemd_target_from(&fragment, Path::new("/home/a"), &run) {
            RegisteredTarget::Runs { binary, health, .. } => {
                assert_eq!(binary, PathBuf::from("/opt/reind/reind"));
                assert_eq!(health, "127.0.0.1:48001".parse::<SocketAddr>().unwrap());
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
        assert!(
            !calls
                .borrow()
                .iter()
                .any(|call| call.contains("show-environment")),
            "the manager environment is irrelevant when the command line names a bind"
        );
    }

    #[test]
    fn an_environment_file_names_the_service_bind() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        let environment = dir.path().join("bind.env");
        std::fs::write(
            &environment,
            "# bind for this host\nREIN_BIND='127.0.0.1:48004'\n",
        )
        .unwrap();
        std::fs::write(
            &fragment,
            format!(
                "ExecStart=/opt/reind/reind serve\n\
                 Environment=REIN_BIND=127.0.0.1:48002\n\
                 EnvironmentFile={}\n",
                environment.display()
            ),
        )
        .unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        // systemctl is unavailable, so the unit and its environment files are
        // the source of truth.
        let run = systemd_runner(
            calls,
            Err("systemctl not found"),
            Err("systemctl not found"),
            Err("systemctl not found"),
            Err("no manager"),
        );

        match systemd_target_from(&fragment, Path::new("/home/a"), &run) {
            RegisteredTarget::Runs { health, .. } => {
                assert_eq!(
                    health,
                    "127.0.0.1:48004".parse::<SocketAddr>().unwrap(),
                    "EnvironmentFile overrides Environment=, as systemd does"
                );
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
    }

    #[test]
    fn a_dropin_can_reset_and_override_the_units_exec_start() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        std::fs::write(&fragment, "ExecStart=/usr/bin/base serve\n").unwrap();
        let dropins = dir.path().join("reind.service.d");
        std::fs::create_dir(&dropins).unwrap();
        std::fs::write(dropins.join("10-reset.conf"), "ExecStart=\n").unwrap();
        std::fs::write(
            dropins.join("20-replace.conf"),
            "ExecStart=/opt/other/reind serve\nEnvironment=REIN_BIND=127.0.0.1:48005\n",
        )
        .unwrap();

        // No systemctl: the files are read, honouring the empty reset.
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let run = systemd_runner(
            calls,
            Err("systemctl not found"),
            Err("systemctl not found"),
            Err("systemctl not found"),
            Err("no manager"),
        );
        match systemd_target_from(&fragment, Path::new("/home/a"), &run) {
            RegisteredTarget::Runs { binary, health, .. } => {
                assert_eq!(binary, PathBuf::from("/opt/other/reind"));
                assert_eq!(health, "127.0.0.1:48005".parse::<SocketAddr>().unwrap());
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
    }

    #[test]
    fn the_managers_environment_covers_runtime_dropins() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        std::fs::write(&fragment, "ExecStart=/opt/reind/reind serve\n").unwrap();
        // A persistent drop-in on disk names one bind; the manager's answer
        // includes a runtime drop-in with another. The manager wins, because
        // that is the environment the running daemon actually has.
        let dropins = dir.path().join("reind.service.d");
        std::fs::create_dir(&dropins).unwrap();
        std::fs::write(
            dropins.join("10-bind.conf"),
            "Environment=REIN_BIND=127.0.0.1:48031\n",
        )
        .unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let run = systemd_runner(
            calls.clone(),
            Ok("{ path=/opt/reind/reind ; argv[]=/opt/reind/reind serve ; ignore_errors=no }"),
            Ok("REIN_BIND=127.0.0.1:48032\n"),
            Ok(""),
            Ok("REIN_BIND=127.0.0.1:48033\n"),
        );

        match systemd_target_from(&fragment, Path::new("/home/a"), &run) {
            RegisteredTarget::Runs { health, .. } => {
                assert_eq!(
                    health,
                    "127.0.0.1:48032".parse::<SocketAddr>().unwrap(),
                    "the manager applies runtime drop-ins the files do not show"
                );
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
        assert!(
            calls
                .borrow()
                .iter()
                .any(|call| call.contains("EnvironmentFiles")),
            "the unit's environment is read from the manager"
        );
    }

    #[test]
    fn an_environment_file_names_the_service_bind_from_the_manager() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        std::fs::write(&fragment, "ExecStart=/opt/reind/reind serve\n").unwrap();
        let environment = dir.path().join("runtime.env");
        std::fs::write(&environment, "REIN_BIND=127.0.0.1:48034\n").unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let run = systemd_runner(
            calls,
            Ok("{ path=/opt/reind/reind ; argv[]=/opt/reind/reind serve ; ignore_errors=no }"),
            Ok(""),
            Ok(Box::leak(
                format!("\n{} (ignore_errors=no)\n", environment.display()).into_boxed_str(),
            )),
            Err("not needed"),
        );

        match systemd_target_from(&fragment, Path::new("/home/a"), &run) {
            RegisteredTarget::Runs { health, .. } => assert_eq!(
                health,
                "127.0.0.1:48034".parse::<SocketAddr>().unwrap(),
                "the EnvironmentFiles the manager reports are read"
            ),
            other => panic!("expected a resolved service, got {other:?}"),
        }
    }

    #[test]
    fn an_optional_environment_file_that_is_missing_is_skipped() {
        let variables = parse_systemd_manager_environment(
            "REIN_BIND=127.0.0.1:48041\n",
            "\n/etc/default/rein (ignore_errors=yes)\n",
            Path::new("/home/a"),
            Path::new("/home/a/.config/systemd/user"),
        )
        .unwrap();
        assert_eq!(
            variables
                .iter()
                .find(|(key, _)| key == "REIN_BIND")
                .map(|(_, value)| value.as_str()),
            Some("127.0.0.1:48041")
        );
    }

    #[test]
    fn a_required_environment_file_that_is_missing_fails() {
        let error = parse_systemd_manager_environment(
            "",
            "\n/etc/default/rein (ignore_errors=no)\n",
            Path::new("/home/a"),
            Path::new("/home/a/.config/systemd/user"),
        )
        .unwrap_err();
        assert!(error.contains("/etc/default/rein"), "{error}");
    }

    #[test]
    fn every_environment_file_line_is_read_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.env");
        let second = dir.path().join("second.env");
        std::fs::write(&first, "REIN_BIND=127.0.0.1:48042\n").unwrap();
        std::fs::write(&second, "REIN_BIND=127.0.0.1:48043\n").unwrap();
        let files = format!(
            "\n{} (ignore_errors=no)\n{} (ignore_errors=yes)\n",
            first.display(),
            second.display()
        );
        let variables =
            parse_systemd_manager_environment("", &files, Path::new("/home/a"), dir.path())
                .unwrap();
        assert_eq!(
            variables
                .iter()
                .find(|(key, _)| key == "REIN_BIND")
                .map(|(_, value)| value.as_str()),
            Some("127.0.0.1:48043"),
            "every file line is read, and the later file wins"
        );
    }

    #[test]
    fn an_inline_environment_and_an_environment_file_are_both_read() {
        let dir = tempfile::tempdir().unwrap();
        let environment = dir.path().join("bind.env");
        std::fs::write(&environment, "REIN_BIND=127.0.0.1:48044\n").unwrap();
        let files = format!("\n{} (ignore_errors=no)\n", environment.display());
        let variables = parse_systemd_manager_environment(
            "PATH=/usr/bin REIN_BIND=127.0.0.1:48045\n",
            &files,
            Path::new("/home/a"),
            dir.path(),
        )
        .unwrap();
        let value = |key: &str| {
            variables
                .iter()
                .find(|(existing, _)| existing == key)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(value("PATH"), Some("/usr/bin"));
        assert_eq!(
            value("REIN_BIND"),
            Some("127.0.0.1:48044"),
            "an EnvironmentFile overrides Environment=, as systemd does"
        );
    }

    #[test]
    fn an_unreadable_user_manager_environment_leaves_the_service_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("reind.service");
        std::fs::write(&fragment, "ExecStart=/opt/reind/reind serve\n").unwrap();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let run = systemd_runner(
            calls,
            Ok("{ path=/opt/reind/reind ; argv[]=/opt/reind/reind serve ; ignore_errors=no }"),
            Err("Failed to connect to bus"),
            Err("Failed to connect to bus"),
            Err("Failed to connect to bus"),
        );
        match systemd_target_from(&fragment, Path::new("/home/a"), &run) {
            RegisteredTarget::Unverified { reason } => {
                assert!(reason.contains("show-environment"), "{reason}");
            }
            other => panic!("an unreadable source must fail closed, got {other:?}"),
        }
    }

    #[test]
    fn only_the_replaced_installations_task_is_prepared() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        let other = dir.path().join("other-reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        std::fs::write(&other, b"bin").unwrap();
        assert!(task_runs_installation(
            &InstalledService::Runs(current.clone()),
            &current
        ));
        assert!(!task_runs_installation(
            &InstalledService::Runs(other),
            &current
        ));
        assert!(!task_runs_installation(
            &InstalledService::NotInstalled,
            &current
        ));
        assert!(!task_runs_installation(
            &InstalledService::Unknown,
            &current
        ));
    }

    #[test]
    fn the_prepare_step_keeps_the_data_directory_the_task_already_uses() {
        let launcher = "$b = 'C:\\Program Files\\rein\\reind.exe'; $p = 'x'; $o = 'y'; \
                        $x = 'z'; $d = 'D:\\rein data\\o''brien'; $l = 'l'; $f = 'f'; serve";
        assert_eq!(
            task_data_dir(launcher),
            Some(PathBuf::from("D:\\rein data\\o'brien"))
        );
        assert_eq!(
            task_data_dir("--data-dir \"D:\\rein data\" serve"),
            Some(PathBuf::from("D:\\rein data"))
        );
        assert_eq!(
            task_data_dir("--data-dir D:\\rein serve"),
            Some(PathBuf::from("D:\\rein"))
        );
        assert_eq!(
            task_data_dir("--data-dir=D:\\rein serve"),
            Some(PathBuf::from("D:\\rein"))
        );
        assert_eq!(task_data_dir("serve"), None);
        // The action parsed from the task's output is what the prepare step
        // rewrites the task with, never the updater's own data directory.
        let output = format!("powershell.exe\t-Command {launcher}\n");
        let action = windows_task_action(&output).expect("an action");
        let kept = task_data_dir(&action.arguments).expect("a data directory");
        let script = Path::new(r"C:\Temp\install.ps1");
        let binary = Path::new(r"C:\Program Files\rein\reind.exe");
        let prepare = windows_prepare_command(script, binary, &kept, "rein-alice");
        assert!(
            prepare.args.iter().any(|arg| arg.contains("o'brien")),
            "the prepare step must keep the task's data directory: {:?}",
            prepare.args
        );
    }

    #[test]
    fn an_unreadable_task_action_refuses_the_update() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        let default_data = Path::new(r"C:\Users\a\AppData\Roaming\rein");

        // A task exists, but asking for its action fails.
        let run = |spec: &CommandSpec| -> Result<CommandOutput> {
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                return Err(anyhow::anyhow!("PowerShell is not responding"));
            }
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                let installed = spec.display().contains("'rein-alice'");
                return Ok(ok_output(if installed {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            Ok(ok_output(""))
        };
        let error = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &run,
        )
        .unwrap_err();
        assert!(error.to_string().contains("could not be read"), "{error}");
        assert!(
            error.to_string().contains("reind service install"),
            "the manual recovery path is printed: {error}"
        );

        // A non-zero action query is just as unreadable.
        let run = |spec: &CommandSpec| -> Result<CommandOutput> {
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                return Ok(CommandOutput {
                    success: false,
                    stdout: Vec::new(),
                    stderr: b"access denied".to_vec(),
                });
            }
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                let installed = spec.display().contains("'rein-alice'");
                return Ok(ok_output(if installed {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            Ok(ok_output(""))
        };
        assert!(
            prepare_replace_with(
                ServicePlatform::Windows,
                &current,
                "rein-alice",
                true,
                default_data,
                &run,
            )
            .is_err()
        );

        // Without PowerShell no action can be read either.
        assert!(
            prepare_replace_with(
                ServicePlatform::Windows,
                &current,
                "rein-alice",
                false,
                default_data,
                &|_| Ok(CommandOutput::default()),
            )
            .is_err()
        );
    }

    #[test]
    fn an_unparsable_task_action_refuses_the_update() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        let default_data = Path::new(r"C:\Users\a\AppData\Roaming\rein");
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();

        let run = move |spec: &CommandSpec| -> Result<CommandOutput> {
            seen.borrow_mut().push(spec.display());
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                let installed = spec.display().contains("'rein-alice'");
                return Ok(ok_output(if installed {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                // A successful query with no action line: nothing to parse.
                return Ok(ok_output("\n"));
            }
            Ok(ok_output(""))
        };

        let error = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &run,
        )
        .unwrap_err();
        assert!(error.to_string().contains("could not be parsed"), "{error}");
        assert!(
            error.to_string().contains("reind service install"),
            "the manual recovery path is printed: {error}"
        );
        assert!(
            calls.borrow().iter().all(|call| !call.contains("-NoStart")),
            "an unparsable action must refuse before rewriting anything"
        );
    }

    #[test]
    fn an_unreadable_task_status_refuses_the_update() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        let default_data = Path::new(r"C:\Users\a\AppData\Roaming\rein");

        let run = |spec: &CommandSpec| -> Result<CommandOutput> {
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                return Ok(CommandOutput {
                    success: false,
                    stdout: Vec::new(),
                    stderr: b"access denied".to_vec(),
                });
            }
            Ok(ok_output(""))
        };
        let error = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &run,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("status of scheduled task"),
            "{error}"
        );
        assert!(
            error.to_string().contains("reind service install"),
            "the manual recovery path is printed: {error}"
        );

        // A status query that cannot even run fails closed the same way.
        let error = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &|_| Err(anyhow::anyhow!("PowerShell is not responding")),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("reind service install"),
            "the manual recovery path is printed: {error}"
        );
    }

    #[test]
    fn a_task_for_another_installation_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        let other = dir.path().join("other-reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        std::fs::write(&other, b"bin").unwrap();
        let default_data = Path::new(r"C:\Users\a\AppData\Roaming\rein");
        let action = format!("{}\tserve", other.display());
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();

        let run = move |spec: &CommandSpec| -> Result<CommandOutput> {
            seen.borrow_mut().push(spec.display());
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                let installed = spec.display().contains("'rein-alice'");
                return Ok(ok_output(if installed {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                let installed = spec.display().contains("'rein-alice'");
                return Ok(ok_output(if installed { action.as_str() } else { "" }));
            }
            Ok(ok_output(""))
        };

        let stopped_legacy = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &run,
        )
        .expect("another installation's task is not an error");
        assert!(
            !stopped_legacy,
            "this update neither rewrote nor migrated the task"
        );
        assert!(
            calls.borrow().iter().all(|call| !call.contains("-NoStart")),
            "another installation's task is never repointed"
        );
    }

    #[test]
    fn a_host_without_a_task_needs_no_prepare_step() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        let commands = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = commands.clone();
        let run = move |spec: &CommandSpec| -> Result<CommandOutput> {
            seen.borrow_mut().push(spec.clone());
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                return Ok(ok_output("State=missing\n"));
            }
            panic!(
                "no other command may run without a task: {}",
                spec.display()
            );
        };

        let stopped_legacy = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            Path::new(r"C:\Users\a\AppData\Roaming\rein"),
            &run,
        )
        .expect("a standalone Windows daemon can update");
        assert!(!stopped_legacy, "no task was migrated, so none was stopped");
        assert_eq!(
            commands.borrow().len(),
            3,
            "only the status queries run: this task, h4rn 1.x's and the older shared one"
        );
    }

    #[test]
    fn a_legacy_task_without_a_data_dir_keeps_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        let default_data = Path::new(r"C:\Users\a\AppData\Roaming\rein");
        let prepare = std::rc::Rc::new(std::cell::RefCell::new(None::<CommandSpec>));
        let recorded = prepare.clone();
        let action = format!("{}\tserve", current.display());

        let run = move |spec: &CommandSpec| -> Result<CommandOutput> {
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                // Only the machine-wide task from an older release exists.
                let installed = spec.display().contains("'h4rn'");
                return Ok(ok_output(if installed {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                let installed = spec.display().contains("'h4rn'");
                return Ok(ok_output(if installed { action.as_str() } else { "" }));
            }
            *recorded.borrow_mut() = Some(spec.clone());
            Ok(ok_output(""))
        };

        let stopped_legacy = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &run,
        )
        .expect("an older task that relied on the default directory is migrated");
        assert!(
            stopped_legacy,
            "the -NoStart migration removed the legacy task and stopped its daemon"
        );

        let prepare = prepare.borrow().clone().expect("the prepare step ran");
        let data_arg = prepare
            .args
            .iter()
            .position(|arg| arg == "-DataDir")
            .and_then(|index| prepare.args.get(index + 1))
            .map(String::as_str);
        assert_eq!(
            data_arg,
            Some(default_data.to_string_lossy().as_ref()),
            "the migrated task keeps the daemon's default data directory: {prepare:?}"
        );
    }

    #[test]
    fn a_1x_unit_or_launch_agent_is_used_until_rein_installs_its_own() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(systemd_unit_name_in(home, None), UNIT_NAME);
        assert_eq!(launchd_label_in(home), LAUNCHD_LABEL);

        let legacy_unit = systemd_unit_path_named(home, None, LEGACY_UNIT_NAME);
        std::fs::create_dir_all(legacy_unit.parent().unwrap()).unwrap();
        std::fs::write(&legacy_unit, "[Service]\n").unwrap();
        let legacy_plist = launchd_plist_path_named(home, LEGACY_LAUNCHD_LABEL);
        std::fs::create_dir_all(legacy_plist.parent().unwrap()).unwrap();
        std::fs::write(&legacy_plist, "<plist/>").unwrap();
        assert_eq!(systemd_unit_name_in(home, None), "h4rnd.service");
        assert_eq!(launchd_label_in(home), "dev.h4rn.h4rnd");

        // Once rein's own exists, it is the one managed.
        std::fs::write(systemd_unit_path_in(home, None), "[Service]\n").unwrap();
        std::fs::write(launchd_plist_path_in(home), "<plist/>").unwrap();
        assert_eq!(systemd_unit_name_in(home, None), UNIT_NAME);
        assert_eq!(launchd_label_in(home), LAUNCHD_LABEL);
    }

    #[test]
    fn a_1x_service_environment_still_names_the_bind_and_data_dir() {
        let variables = vec![
            (
                "H4RN_DATA_DIR".to_owned(),
                "/home/me/.local/share/h4rn".to_owned(),
            ),
            ("H4RN_BIND".to_owned(), "127.0.0.1:47800".to_owned()),
        ];
        assert_eq!(
            data_dir_in(&variables),
            Some(PathBuf::from("/home/me/.local/share/h4rn"))
        );
        assert_eq!(
            bind_in(variables.clone()).as_deref(),
            Some("127.0.0.1:47800")
        );
        let mut both = variables;
        both.push(("REIN_BIND".to_owned(), "127.0.0.1:47900".to_owned()));
        both.push(("REIN_DATA_DIR".to_owned(), "/srv/rein".to_owned()));
        assert_eq!(bind_in(both.clone()).as_deref(), Some("127.0.0.1:47900"));
        assert_eq!(data_dir_in(&both), Some(PathBuf::from("/srv/rein")));
    }

    /// `install_data_dir`'s inputs for a test: implicit, no services, no home.
    fn sources<'a>(configured: &'a Path, base: &'a Path) -> DataDirSources<'a> {
        DataDirSources {
            configured,
            explicit: false,
            legacy_service: None,
            installed_service: None,
            base,
            home: None,
            launchd: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_launch_agent_finds_1x_installer_data_no_plist_names() {
        // 1.3's `h4rnd service uninstall` removed its plist and kept the data.
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let new_default = base.path().join("rein");
        let (legacy, new) = crate::legacy::launchd_installer_dirs(home.path());
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("access_token"), "token").unwrap();
        let launch_agent = || {
            install_data_dir(DataDirSources {
                home: Some(home.path()),
                launchd: true,
                ..sources(&new_default, base.path())
            })
        };

        // Not a launch agent: the platform folder, as for any fresh install.
        assert_eq!(
            install_data_dir(DataDirSources {
                home: Some(home.path()),
                ..sources(&new_default, base.path())
            }),
            new_default
        );
        assert!(legacy.join("access_token").is_file());

        // A launch agent finds it, with the usual move and rollback link.
        assert_eq!(launch_agent(), new);
        assert_eq!(
            std::fs::read_to_string(new.join("access_token")).unwrap(),
            "token"
        );
        assert!(crate::legacy::is_rollback_link(&legacy, &new));
        // A retry (the agent was retired, the new one never written) finds
        // the folder already moved.
        assert_eq!(launch_agent(), new);

        // An empty platform folder (a fresh 2.0 start) does not hide it.
        std::fs::create_dir_all(&new_default).unwrap();
        assert_eq!(launch_agent(), new);

        // A platform folder with data wins and the other is left alone.
        std::fs::write(new_default.join("access_token"), "platform").unwrap();
        assert_eq!(launch_agent(), new_default);
        assert!(new.join("access_token").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_launch_agent_uses_the_platform_folder() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        // An empty 1.x installer folder is nothing to carry over.
        let (legacy, _) = crate::legacy::launchd_installer_dirs(home.path());
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(
            install_data_dir(DataDirSources {
                home: Some(home.path()),
                launchd: true,
                ..sources(&base.path().join("rein"), base.path())
            }),
            base.path().join("rein")
        );
        // 1.x data in the platform default moves there as usual.
        let platform_legacy = base.path().join("h4rn");
        std::fs::create_dir_all(&platform_legacy).unwrap();
        std::fs::write(platform_legacy.join("access_token"), "token").unwrap();
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            install_data_dir(DataDirSources {
                home: Some(other.path()),
                launchd: true,
                ..sources(&base.path().join("rein"), base.path())
            }),
            base.path().join("rein")
        );
        assert!(base.path().join("rein").join("access_token").is_file());
    }

    #[test]
    fn a_1x_service_that_used_the_default_folder_moves_with_it() {
        let base = tempfile::tempdir().unwrap();
        let legacy_default = base.path().join("h4rn");
        let new_default = base.path().join("rein");
        // An explicit custom folder always wins.
        assert_eq!(
            install_data_dir(DataDirSources {
                explicit: true,
                legacy_service: Some(legacy_default.clone()),
                ..sources(Path::new("/srv/custom"), base.path())
            }),
            PathBuf::from("/srv/custom")
        );
        // A 1.x service's custom folder is kept.
        assert_eq!(
            install_data_dir(DataDirSources {
                legacy_service: Some(PathBuf::from("/srv/h4rn-data")),
                ..sources(&new_default, base.path())
            }),
            PathBuf::from("/srv/h4rn-data")
        );
        // A 1.x service on the default folder: the folder moves to the rein name.
        std::fs::create_dir_all(&legacy_default).unwrap();
        std::fs::write(legacy_default.join("access_token"), "token").unwrap();
        assert_eq!(
            install_data_dir(DataDirSources {
                legacy_service: Some(legacy_default.clone()),
                ..sources(&legacy_default, base.path())
            }),
            new_default
        );
        assert_eq!(
            std::fs::read_to_string(new_default.join("access_token")).unwrap(),
            "token"
        );
    }

    #[test]
    fn an_explicit_default_data_dir_wins_over_a_1x_services_folder() {
        // `reind --data-dir %APPDATA%\rein service install` while h4rn's task
        // ran on D:\DaemonData: the named folder is the one the new task gets.
        let base = tempfile::tempdir().unwrap();
        let new_default = base.path().join("rein");
        let chosen = install_data_dir(DataDirSources {
            explicit: true,
            legacy_service: Some(PathBuf::from("D:\\DaemonData")),
            installed_service: Some(PathBuf::from("/srv/old")),
            ..sources(&new_default, base.path())
        });
        assert_eq!(chosen, new_default);
        // Not named: the 1.x task's folder is kept.
        assert_eq!(
            install_data_dir(DataDirSources {
                legacy_service: Some(PathBuf::from("D:\\DaemonData")),
                ..sources(&new_default, base.path())
            }),
            PathBuf::from("D:\\DaemonData")
        );
    }

    #[test]
    fn reinstalling_keeps_the_folder_the_rein_service_uses() {
        let base = tempfile::tempdir().unwrap();
        let new_default = base.path().join("rein");
        let current = PathBuf::from("/Users/a/.local/share/rein");
        assert_eq!(
            install_data_dir(DataDirSources {
                installed_service: Some(current.clone()),
                ..sources(&new_default, base.path())
            }),
            current
        );
        // A service on the default folder resolves the default as usual.
        assert_eq!(
            install_data_dir(DataDirSources {
                installed_service: Some(new_default.clone()),
                ..sources(&new_default, base.path())
            }),
            new_default
        );
    }

    /// A runner for `reind service install`'s look at 1.x's tasks: `tasks`
    /// maps installed task names to their `Execute<TAB>Arguments` output.
    fn legacy_task_runner(
        tasks: Vec<(&'static str, std::result::Result<String, &'static str>)>,
    ) -> impl Fn(&CommandSpec) -> Result<CommandOutput> {
        move |spec: &CommandSpec| -> Result<CommandOutput> {
            let shown = spec.display();
            let task = tasks
                .iter()
                .find(|(name, _)| shown.contains(&format!("'{name}'")));
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                return Ok(ok_output(if task.is_some() {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                return match task {
                    Some((_, Ok(action))) => Ok(ok_output(action)),
                    Some((_, Err(problem))) => Err(anyhow::anyhow!(*problem)),
                    None => Ok(ok_output("")),
                };
            }
            panic!("reading 1.x's task must not change anything: {shown}");
        }
    }

    #[test]
    fn service_install_keeps_a_1x_tasks_custom_data_dir() {
        // 1.3's install script registered `h4rnd.exe --data-dir <dir> serve`;
        // later 1.x launchers name it as `$d = '<dir>'`.
        let direct = "C:\\h4rn\\h4rnd.exe\t--data-dir \"D:\\h4rn data\" serve".to_owned();
        let run = legacy_task_runner(vec![("h4rn-alice", Ok(direct))]);
        let kept = legacy_windows_data_dir_with("rein-alice", true, &run).unwrap();
        assert_eq!(kept, Some(PathBuf::from("D:\\h4rn data")));
        // The new task gets it, unless an explicit --data-dir says otherwise.
        let base = tempfile::tempdir().unwrap();
        let new_default = base.path().join("rein");
        assert_eq!(
            install_data_dir(DataDirSources {
                legacy_service: kept.clone(),
                ..sources(&new_default, base.path())
            }),
            PathBuf::from("D:\\h4rn data")
        );
        assert_eq!(
            install_data_dir(DataDirSources {
                explicit: true,
                legacy_service: kept,
                ..sources(Path::new("E:\\chosen"), base.path())
            }),
            PathBuf::from("E:\\chosen")
        );

        let launcher = "powershell.exe\t-Command $b = 'C:\\h4rn\\h4rnd.exe'; \
                        $d = 'D:\\ReinData'; serve"
            .to_owned();
        let run = legacy_task_runner(vec![("h4rn", Ok(launcher))]);
        assert_eq!(
            legacy_windows_data_dir_with("rein-alice", true, &run).unwrap(),
            Some(PathBuf::from("D:\\ReinData"))
        );
    }

    #[test]
    fn service_install_uses_the_default_for_a_1x_task_without_a_data_dir() {
        let run = legacy_task_runner(vec![(
            "h4rn-alice",
            Ok("C:\\h4rn\\h4rnd.exe\tserve".to_owned()),
        )]);
        assert_eq!(
            legacy_windows_data_dir_with("rein-alice", true, &run).unwrap(),
            None
        );
        // No 1.x task at all.
        let run = legacy_task_runner(Vec::new());
        assert_eq!(
            legacy_windows_data_dir_with("rein-alice", true, &run).unwrap(),
            None
        );
    }

    #[test]
    fn service_install_refuses_when_a_1x_tasks_action_is_unreadable() {
        let run = legacy_task_runner(vec![("h4rn-alice", Err("PowerShell is not responding"))]);
        let error = legacy_windows_data_dir_with("rein-alice", true, &run)
            .expect_err("an unreadable action must not be replaced blind")
            .to_string();
        assert!(error.contains("h4rn-alice"), "{error}");
        assert!(error.contains("left in place"), "{error}");

        let run = legacy_task_runner(vec![("h4rn-alice", Ok("\t".to_owned()))]);
        assert!(legacy_windows_data_dir_with("rein-alice", true, &run).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_1x_install_sh_launch_agent_folder_follows_the_move() {
        // h4rn 1.x's install.sh named ~/.local/share/h4rn in its plist.
        let home = tempfile::tempdir().unwrap();
        let (legacy, new) = crate::legacy::launchd_installer_dirs(home.path());
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("access_token"), "token").unwrap();
        let base = tempfile::tempdir().unwrap();
        let new_default = base.path().join("rein");
        let launch_agent = |explicit, configured: &Path, legacy: &Path| {
            install_data_dir(DataDirSources {
                explicit,
                legacy_service: Some(legacy.to_path_buf()),
                home: Some(home.path()),
                ..sources(configured, base.path())
            })
        };

        let resolved = launch_agent(false, &new_default, &legacy);
        assert_eq!(resolved, new);
        assert_eq!(
            std::fs::read_to_string(new.join("access_token")).unwrap(),
            "token"
        );
        // The same rollback link as the default folder's move.
        assert!(crate::legacy::is_rollback_link(&legacy, &new));
        // An explicit --data-dir still wins.
        assert_eq!(
            launch_agent(true, Path::new("/srv/chosen"), &legacy),
            PathBuf::from("/srv/chosen")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_1x_launch_agent_folder_that_is_a_symlink_keeps_its_data() {
        // h4rn 1.x's ~/.local/share/h4rn pointing at another disk.
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("access_token"), "token").unwrap();
        let (legacy, new) = crate::legacy::launchd_installer_dirs(home.path());
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &legacy).unwrap();
        let base = tempfile::tempdir().unwrap();

        let resolved = install_data_dir(DataDirSources {
            legacy_service: Some(legacy.clone()),
            home: Some(home.path()),
            ..sources(&base.path().join("rein"), base.path())
        });
        // The link itself moves, so the data stays on the other disk and both
        // names reach it.
        assert_eq!(resolved, new);
        assert_eq!(
            std::fs::read_link(&new).unwrap(),
            elsewhere.path().to_path_buf()
        );
        assert_eq!(
            std::fs::read_to_string(new.join("access_token")).unwrap(),
            "token"
        );
        assert_eq!(
            std::fs::read_to_string(legacy.join("access_token")).unwrap(),
            "token"
        );
        assert!(crate::legacy::is_rollback_link(&legacy, &new));
    }

    #[test]
    fn a_1x_per_account_task_is_found_and_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("reind.exe");
        std::fs::write(&current, b"bin").unwrap();
        let default_data = Path::new(r"C:\Users\a\AppData\Roaming\rein");
        let prepare = std::rc::Rc::new(std::cell::RefCell::new(None::<CommandSpec>));
        let recorded = prepare.clone();
        let action = format!("{}\tserve", current.display());

        let run = move |spec: &CommandSpec| -> Result<CommandOutput> {
            if spec.args.iter().any(|arg| arg.contains("State=")) {
                // Only h4rn 1.x's per-account task exists.
                let installed = spec.display().contains("'h4rn-alice'");
                return Ok(ok_output(if installed {
                    "State=Ready\n"
                } else {
                    "State=missing\n"
                }));
            }
            if spec.args.iter().any(|arg| arg.contains("Actions")) {
                let installed = spec.display().contains("'h4rn-alice'");
                return Ok(ok_output(if installed { action.as_str() } else { "" }));
            }
            *recorded.borrow_mut() = Some(spec.clone());
            Ok(ok_output(""))
        };

        let stopped_legacy = prepare_replace_with(
            ServicePlatform::Windows,
            &current,
            "rein-alice",
            true,
            default_data,
            &run,
        )
        .expect("an older task that relied on the default directory is migrated");
        assert!(
            stopped_legacy,
            "the -NoStart migration removed the legacy task and stopped its daemon"
        );

        let prepare = prepare.borrow().clone().expect("the prepare step ran");
        let data_arg = prepare
            .args
            .iter()
            .position(|arg| arg == "-DataDir")
            .and_then(|index| prepare.args.get(index + 1))
            .map(String::as_str);
        assert_eq!(
            data_arg,
            Some(default_data.to_string_lossy().as_ref()),
            "the migrated task keeps the daemon's default data directory: {prepare:?}"
        );
    }

    #[test]
    fn the_windows_prepare_step_rewrites_the_action_without_starting_it() {
        let script = Path::new(r"C:\Users\a\AppData\Local\Temp\rein-service-1\install.ps1");
        let binary = Path::new(r"C:\Program Files\rein\reind.exe");
        let data = Path::new(r"C:\Users\a\AppData\Local\rein");
        let install = windows_install_command(script, binary, data, "rein-alice");
        assert!(!install.args.iter().any(|arg| arg == "-NoStart"));
        let prepare = windows_prepare_command(script, binary, data, "rein-alice");
        assert_eq!(prepare.args.last().map(String::as_str), Some("-NoStart"));
        assert_eq!(
            &prepare.args[..install.args.len()],
            &install.args[..],
            "the prepare step is the install action plus -NoStart"
        );
    }

    #[test]
    fn a_launchd_bind_argument_wins_over_its_environment() {
        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("dev.rein.reind.plist");
        std::fs::write(
            &plist,
            format!(
                "<dict>\n\
                 <key>ProgramArguments</key>\n<array>\n\
                 <string>/opt/reind/reind</string>\n\
                 <string>serve</string>\n\
                 <string>--bind</string>\n\
                 <string>127.0.0.1:48007</string>\n\
                 </array>\n\
                 <key>EnvironmentVariables</key>\n<dict>\n\
                 <key>REIN_BIND</key>\n<string>127.0.0.1:48008</string>\n\
                 </dict>\n</dict>\n{}",
                crate::service::LAUNCHD_LABEL
            ),
        )
        .unwrap();
        match launchd_target_from(&plist) {
            RegisteredTarget::Runs { binary, health, .. } => {
                assert_eq!(binary, PathBuf::from("/opt/reind/reind"));
                assert_eq!(health, "127.0.0.1:48007".parse::<SocketAddr>().unwrap());
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
    }

    #[test]
    fn a_launch_agent_names_the_data_folder_its_daemon_runs_with() {
        // `pair --ssh` writes the offer where the running daemon watches
        // (ADR-142): its `--data-dir`, else its REIN_DATA_DIR.
        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("dev.rein.reind.plist");
        let write = |arguments: &str| {
            std::fs::write(
                &plist,
                format!(
                    "<dict>\n\
                     <key>ProgramArguments</key>\n<array>\n\
                     <string>/opt/reind/reind</string>\n\
                     <string>serve</string>\n{arguments}\
                     </array>\n\
                     <key>EnvironmentVariables</key>\n<dict>\n\
                     <key>REIN_DATA_DIR</key>\n<string>/srv/rein-env</string>\n\
                     </dict>\n</dict>\n"
                ),
            )
            .unwrap();
        };
        let data_dir = || match launchd_target_from(&plist) {
            RegisteredTarget::Runs { data_dir, .. } => data_dir,
            other => panic!("expected a resolved service, got {other:?}"),
        };
        write("");
        assert_eq!(data_dir(), Some(PathBuf::from("/srv/rein-env")));
        write("<string>--data-dir</string>\n<string>/srv/rein-arg</string>\n");
        assert_eq!(data_dir(), Some(PathBuf::from("/srv/rein-arg")));
        assert_eq!(
            data_dir_argument(["serve", "--data-dir=/a", "--data-dir", "/b"]),
            Some(PathBuf::from("/b")),
            "the last one wins, as for --bind"
        );
    }

    #[test]
    fn a_windows_action_bind_wins_over_the_account_environment() {
        let action = windows_task_action(
            "C:\\rein\\reind.exe\t--bind 127.0.0.1:48011 --data-dir C:\\d serve\n",
        )
        .expect("the action names its binary");
        assert_eq!(
            bind_argument(action.arguments.split_whitespace()),
            Some("127.0.0.1:48011".to_owned())
        );
        assert_eq!(
            parse_windows_bind_env("User=127.0.0.1:48012\n"),
            Some("127.0.0.1:48012".to_owned())
        );
        assert_eq!(
            parse_windows_bind_env("Machine=127.0.0.1:48013\n"),
            Some("127.0.0.1:48013".to_owned())
        );
        assert_eq!(parse_windows_bind_env("Unset\n"), None);
        assert_eq!(
            bind_argument(
                ["--bind=127.0.0.1:48014", "--bind", "127.0.0.1:48015"].map(String::from)
            ),
            Some("127.0.0.1:48015".to_owned()),
            "the last flag wins"
        );
        assert_eq!(bind_argument(["serve"].map(String::from)), None);

        // The account environment is the next source when the action has no
        // `--bind`, and an unreadable one leaves the target unverified.
        let launcher = TaskAction {
            execute: "powershell.exe".to_owned(),
            arguments: "-NoProfile -Command $b = 'C:\\rein\\reind.exe'; & $b serve".to_owned(),
        };
        match windows_target_from_action(&launcher, || Ok(Some("127.0.0.1:48016".to_owned()))) {
            RegisteredTarget::Runs { binary, health, .. } => {
                assert_eq!(binary, PathBuf::from(r"C:\rein\reind.exe"));
                assert_eq!(health, "127.0.0.1:48016".parse::<SocketAddr>().unwrap());
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
        match windows_target_from_action(&launcher, || Err("access denied".to_owned())) {
            RegisteredTarget::Unverified { reason } => {
                assert!(reason.contains("access denied"), "{reason}");
            }
            other => panic!("an unreadable environment must fail closed, got {other:?}"),
        }
        // A `--bind` in the action is used without consulting the environment.
        let direct = TaskAction {
            execute: r"C:\rein\reind.exe".to_owned(),
            arguments: "--bind 127.0.0.1:48017 serve".to_owned(),
        };
        match windows_target_from_action(&direct, || panic!("must not read the environment")) {
            RegisteredTarget::Runs { health, .. } => {
                assert_eq!(health, "127.0.0.1:48017".parse::<SocketAddr>().unwrap());
            }
            other => panic!("expected a resolved service, got {other:?}"),
        }
    }
}
