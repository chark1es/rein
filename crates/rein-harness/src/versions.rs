//! Harness CLI versions, install detection and update execution.
//!
//! The four harness CLIs are npm-distributed tools with three different update
//! paths, so the daemon needs three facts per installation: the version the CLI
//! reports, the version the registry publishes, and *how* the copy on this host
//! was installed. Whoever installed a copy updates it: npm, bun, pnpm, Yarn 1
//! and Homebrew installs run through that package manager, everything else
//! through the CLI's own updater (ADR-043, ADR-161). Only what rein truly
//! cannot run is reported as a command to run by hand, with the reason.
//!
//! Everything here is pure or injectable: [`RegistryClient`] and
//! [`UpdateRunner`] are seams so tests never touch the network or a real global
//! CLI. The process runner uses no shell and passes arguments as an array.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use rein_protocol::{
    HarnessKind, HarnessManualReason, HarnessOutputStream, HarnessUpdateMethod, HarnessUpdateReason,
};
use tokio::io::{AsyncBufReadExt, BufReader};

/// How long a successful registry answer stays fresh.
pub const CACHE_TTL: Duration = Duration::from_secs(3 * 60 * 60);

/// How long an offline or failed registry answer is remembered before retrying.
///
/// Short on purpose: an all-unknown listing is what a person sees right after
/// reconnecting, and "Check again" should probe again soon instead of serving
/// the stale answers for minutes. Long enough that opening Settings repeatedly
/// does not hammer the registry.
pub const UNKNOWN_TTL: Duration = Duration::from_secs(30);

/// The public npm registry.
pub const NPM_REGISTRY: &str = "https://registry.npmjs.org";

/// How long a registry connection may take to open.
///
/// A black-holed network usually shows up as a connect that never completes, so
/// this is the socket-level guard that keeps a lookup from hanging.
pub const REGISTRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The total budget for one registry lookup, headers and body included.
///
/// Version checks are a convenience: when the network is missing or black-holed
/// the listing reports "unknown" rather than holding the daemon's request loop.
pub const REGISTRY_TIMEOUT: Duration = Duration::from_secs(4);

/// How long a CLI's `--version` may take before it is killed.
///
/// Detection runs on a blocking thread; a CLI that hangs (a wrapper waiting
/// on a network home, a binary mid-update) must not keep that thread or its
/// own process alive, so the child is killed with its process group and
/// reaped when this runs out.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a session start reuses the install it last found for a
/// harness, so starting threads does not run `--version` every time
/// (ADR-125). A CLI moved or deleted meanwhile is noticed at once (the path
/// is checked on every use); one updated in place reports its old version
/// for up to this long.
pub const START_DETECT_TTL: Duration = Duration::from_secs(60);

/// One remembered session-start install: the harness, when it was found
/// (`None` once forgotten), and the install.
type StartDetection = (
    HarnessKind,
    Option<std::time::Instant>,
    crate::HarnessInstall,
);

/// The last install each harness's session start found. An entry whose time
/// is `None` was forgotten (an update ran): it is no longer reused as is,
/// only as the fallback for a `--version` that timed out, since a CLI that was
/// there and answered is slow, not uninstalled.
static START_DETECTIONS: std::sync::Mutex<Vec<StartDetection>> = std::sync::Mutex::new(Vec::new());

/// How long a session start lets one CLI answer `--version`, uninterrupted.
///
/// Longer than [`VERSION_TIMEOUT`], which the background version listing
/// uses: a person is waiting on this answer, and a healthy shim that takes
/// nine seconds every time (a version manager on a slow disk, antivirus
/// scanning a first run) must still start, not fail every first send.
pub const START_VERSION_TIMEOUT: Duration = Duration::from_secs(30);

/// What a session start's look for a CLI found, with every candidate whose
/// `--version` timed out (see [`probe_first`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    /// The answer, as [`detect_first`] gives it.
    pub detection: crate::Detection,
    /// The candidates that were on disk but did not answer in time.
    pub timed_out: Vec<PathBuf>,
}

impl Probed {
    /// An answer with no timed-out candidate, for an adapter whose detection
    /// cannot tell one apart.
    pub fn plain(detection: crate::Detection) -> Self {
        Self {
            detection,
            timed_out: Vec::new(),
        }
    }
}

/// The install a session start uses: `explicit` when the adapter was given
/// one, else the one found within [`START_DETECT_TTL`] whose binary is still
/// there, else `detect` run now on a blocking thread (never on the async
/// workers it would stall), with [`START_VERSION_TIMEOUT`] per candidate.
///
/// A CLI that is on disk but did not answer `--version` even then is not
/// "not installed". When the install remembered for that harness is one of
/// the candidates that timed out just now, and its binary is still there,
/// the start uses it: that copy is slow, not gone. A remembered copy whose
/// own probe *failed* (it ran and exited without a version, or could not
/// start) is never launched just because another candidate was slow. An
/// entry forgotten after an update keeps its path but not its version: the
/// version reads as unknown, so a version gate (prompt suggestions, native
/// steering) stays off rather than trusting the pre-update number. With
/// nothing to fall back on the start fails with a "took too long" error the
/// person can retry, never [`crate::HarnessError::NotDetected`].
///
/// Only a found install is remembered; a missing CLI is looked for again.
pub async fn detect_for_start(
    kind: HarnessKind,
    explicit: Option<crate::HarnessInstall>,
    detect: fn(Duration) -> Probed,
) -> Result<crate::HarnessInstall, crate::HarnessError> {
    detect_for_start_within(kind, explicit, detect, START_VERSION_TIMEOUT).await
}

async fn detect_for_start_within(
    kind: HarnessKind,
    explicit: Option<crate::HarnessInstall>,
    detect: fn(Duration) -> Probed,
    budget: Duration,
) -> Result<crate::HarnessInstall, crate::HarnessError> {
    if let Some(install) = explicit {
        return Ok(install);
    }
    let fresh = start_detections()
        .iter()
        .find(|(cached, at, _)| {
            *cached == kind && at.is_some_and(|at| at.elapsed() < START_DETECT_TTL)
        })
        .map(|(_, _, install)| install.clone());
    if let Some(install) = fresh
        && is_file_off_runtime(&install).await
    {
        return Ok(install);
    }
    let probed = tokio::task::spawn_blocking(move || detect(budget))
        .await
        .unwrap_or_else(|_| Probed::plain(crate::Detection::Missing));
    match probed.detection {
        crate::Detection::Installed(install) => {
            let mut cache = start_detections();
            cache.retain(|(cached, _, _)| *cached != kind);
            cache.push((kind, Some(std::time::Instant::now()), install.clone()));
            Ok(install)
        }
        crate::Detection::Missing => {
            start_detections().retain(|(cached, _, _)| *cached != kind);
            Err(crate::HarnessError::NotDetected { kind })
        }
        crate::Detection::TimedOut => {
            // The entry is kept as it was: its time is not refreshed, so the
            // next start still asks the CLI for its version.
            let remembered = start_detections()
                .iter()
                .find(|(cached, _, _)| *cached == kind)
                .map(|(_, at, install)| (install.clone(), at.is_none()));
            if let Some((mut install, forgotten)) = remembered
                && probed.timed_out.contains(&install.path)
                && is_file_off_runtime(&install).await
            {
                if forgotten {
                    install.version = String::new();
                }
                tracing::info!(
                    ?kind,
                    forgotten,
                    "--version timed out; starting with the install found earlier"
                );
                return Ok(install);
            }
            Err(crate::HarnessError::Spawn {
                harness: kind,
                message: format!(
                    "the CLI is installed but did not report its version within {} s, so it \
                     may still be starting (a first run after an update, or a busy computer); \
                     try again",
                    budget.as_secs()
                ),
            })
        }
    }
}

fn start_detections() -> std::sync::MutexGuard<'static, Vec<StartDetection>> {
    START_DETECTIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn is_file_off_runtime(install: &crate::HarnessInstall) -> bool {
    let path = install.path.clone();
    tokio::task::spawn_blocking(move || path.is_file())
        .await
        .unwrap_or(false)
}

/// Forgets every install a session start remembered (an update just ran):
/// the next start asks each CLI for its version again. The old install is
/// kept only as the fallback for a `--version` that times out, and then with
/// its version unknown.
pub fn forget_start_detections() {
    for entry in start_detections().iter_mut() {
        entry.1 = None;
    }
}

/// Why a CLI's `--version` gave no output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionError {
    /// The CLI could not be started.
    NotStarted,
    /// It did not exit in time; it was killed. A slow CLI (a wrapper on a
    /// first run, a home folder on a slow share) is still installed.
    TimedOut,
}

/// The first of `candidates` on disk that reports a version through
/// `probe` (which answers `Ok(None)` for a CLI that ran but reported none).
/// When none does and one of them timed out, the answer is
/// [`crate::Detection::TimedOut`], not [`crate::Detection::Missing`].
pub fn detect_first(
    candidates: impl IntoIterator<Item = PathBuf>,
    probe: impl Fn(&Path) -> Result<Option<String>, VersionError>,
) -> crate::Detection {
    probe_first(candidates, probe).detection
}

/// [`detect_first`], also naming every candidate whose probe timed out, so a
/// session start can tell "this copy is slow" from "this copy failed".
pub fn probe_first(
    candidates: impl IntoIterator<Item = PathBuf>,
    probe: impl Fn(&Path) -> Result<Option<String>, VersionError>,
) -> Probed {
    let mut timed_out = Vec::new();
    for path in candidates {
        if !path.is_file() {
            continue;
        }
        match probe(&path) {
            Ok(Some(version)) => {
                return Probed {
                    detection: crate::Detection::Installed(crate::HarnessInstall { path, version }),
                    timed_out,
                };
            }
            Err(VersionError::TimedOut) => timed_out.push(path),
            Ok(None) | Err(VersionError::NotStarted) => {}
        }
    }
    Probed {
        detection: if timed_out.is_empty() {
            crate::Detection::Missing
        } else {
            crate::Detection::TimedOut
        },
        timed_out,
    }
}

/// Runs `command` (already carrying its `--version` argument) and answers
/// its output, or why there is none: it could not be started, or did not
/// exit within `timeout`.
///
/// The child runs in its own process group with its output going to
/// anonymous files, so nothing is left reading a pipe: on timeout the whole
/// group is killed and the child reaped before this returns. Blocking; call
/// it off the async runtime.
pub fn run_version(
    mut command: std::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, VersionError> {
    use std::io::{Read, Seek};
    let not_started = |_| VersionError::NotStarted;
    let mut stdout = tempfile::tempfile().map_err(not_started)?;
    let mut stderr = tempfile::tempfile().map_err(not_started)?;
    command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().map_err(not_started)?)
        .stderr(stderr.try_clone().map_err(not_started)?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(not_started)?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break None,
        }
    };
    let Some(status) = status else {
        crate::models::kill_tree(child.id());
        let _ = child.kill();
        // Reaped here, so no zombie outlives the detection.
        let _ = child.wait();
        return Err(VersionError::TimedOut);
    };
    let read = |file: &mut std::fs::File| {
        let mut bytes = Vec::new();
        let _ = file.rewind();
        let _ = file.read_to_end(&mut bytes);
        bytes
    };
    Ok(std::process::Output {
        status,
        stdout: read(&mut stdout),
        stderr: read(&mut stderr),
    })
}

/// The npm package that ships one harness CLI, when one exists.
///
/// Antigravity has no registry source; callers report its latest version as
/// unknown and do not offer an update.
pub fn npm_package(kind: HarnessKind) -> Option<&'static str> {
    match kind {
        HarnessKind::ClaudeCode => Some("@anthropic-ai/claude-code"),
        HarnessKind::Codex => Some("@openai/codex"),
        HarnessKind::Opencode => Some(OPENCODE_PACKAGE),
        HarnessKind::Antigravity | HarnessKind::Acp => None,
    }
}

/// Where OpenCode 2.x and later is published.
pub const OPENCODE_PACKAGE: &str = "@opencode/cli";

/// Where OpenCode 1.x was published. The package stopped at 1.19.6 when 2.0
/// moved to [`OPENCODE_PACKAGE`], so it never announces a 2.x release.
pub const OPENCODE_LEGACY_PACKAGE: &str = "opencode-ai";

/// The npm package whose `latest` tag answers "is there a newer version" for
/// one installation.
///
/// This is [`npm_package`] except for an OpenCode 1.x install: its updater
/// stays on the `opencode-ai` line, so the comparison does too. Everything
/// else, including 2.x, an unknown version and no install, follows the
/// current package.
pub fn registry_package(kind: HarnessKind, installed: Option<&str>) -> Option<&'static str> {
    if kind == HarnessKind::Opencode
        && installed
            .and_then(version_parts)
            .is_some_and(|(major, _, _)| major < 2)
    {
        return Some(OPENCODE_LEGACY_PACKAGE);
    }
    npm_package(kind)
}

/// The CLI's own self-update subcommand, when it has one.
pub fn self_update_args(kind: HarnessKind) -> Option<&'static [&'static str]> {
    match kind {
        HarnessKind::ClaudeCode => Some(&["update"]),
        HarnessKind::Codex => Some(&["update"]),
        HarnessKind::Opencode => Some(&["upgrade"]),
        HarnessKind::Antigravity | HarnessKind::Acp => None,
    }
}

/// Extracts a dotted version from a CLI's real `--version` output.
///
/// Accepted shapes, all seen in the wild:
/// `2.1.323 (Claude Code)`, `codex-cli 0.168.0`, `opencode v2.2.7`, `1.5.8`.
pub fn parse_version(text: &str) -> Option<String> {
    for line in text.lines() {
        for token in line.split(|character: char| {
            character.is_whitespace() || matches!(character, '(' | ')' | '[' | ']' | ',')
        }) {
            if let Some(version) = version_token(token) {
                return Some(version);
            }
        }
    }
    None
}

fn version_token(token: &str) -> Option<String> {
    let token = token.trim_matches(|character: char| {
        !character.is_ascii_alphanumeric() && !matches!(character, '.' | '-' | '+')
    });
    let token = token.strip_prefix('v').unwrap_or(token);
    let core = token.split(['-', '+']).next()?;
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    if !parts
        .iter()
        .all(|part| !part.is_empty() && part.chars().all(|character| character.is_ascii_digit()))
    {
        return None;
    }
    Some(core.to_string())
}

/// Compares two dotted versions, major/minor/patch only.
///
/// A prerelease suffix never wins against the same release, and unparsable
/// values are never newer.
pub fn is_newer(latest: &str, installed: &str) -> bool {
    match (version_parts(latest), version_parts(installed)) {
        (Some(latest), Some(installed)) => latest > installed,
        _ => false,
    }
}

/// Whether `installed` is `minimum` or newer. A version that does not parse
/// is not.
pub fn at_least(installed: &str, minimum: &str) -> bool {
    match (version_parts(installed), version_parts(minimum)) {
        (Some(installed), Some(minimum)) => installed >= minimum,
        _ => false,
    }
}

fn version_parts(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let patch = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Some((major, minor, patch))
}

/// What the CLI search reads from the environment.
///
/// Read once per detection by [`SearchEnv::from_env`]; tests build it by hand
/// so they never depend on the machine running them.
#[derive(Clone, Debug, Default)]
pub(crate) struct SearchEnv {
    /// Whether the paths are Windows ones.
    pub windows: bool,
    /// `PATH`, as the daemon was started with it.
    pub path: Option<std::ffi::OsString>,
    /// `$HOME` (Git Bash sets it on Windows too).
    pub home: Option<PathBuf>,
    /// `%USERPROFILE%`.
    pub user_profile: Option<PathBuf>,
    /// `%LOCALAPPDATA%`.
    pub local_app_data: Option<PathBuf>,
    /// `%APPDATA%`.
    pub app_data: Option<PathBuf>,
}

impl SearchEnv {
    /// This process's environment.
    pub(crate) fn from_env() -> Self {
        let dir = |key: &str| {
            std::env::var_os(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self {
            windows: cfg!(windows),
            path: std::env::var_os("PATH"),
            home: dir("HOME"),
            user_profile: dir("USERPROFILE"),
            local_app_data: dir("LOCALAPPDATA"),
            app_data: dir("APPDATA"),
        }
    }

    /// The person's home folders: `%USERPROFILE%` first on Windows (`$HOME`
    /// there is Git Bash's idea of it), `$HOME` first elsewhere.
    fn homes(&self) -> Vec<&PathBuf> {
        let order = if self.windows {
            [&self.user_profile, &self.home]
        } else {
            [&self.home, &self.user_profile]
        };
        order.into_iter().flatten().collect()
    }

    /// `%LOCALAPPDATA%`, else `%USERPROFILE%\AppData\Local`.
    fn local_app_data(&self) -> Option<PathBuf> {
        self.local_app_data.clone().or_else(|| {
            self.homes()
                .first()
                .map(|home| home.join("AppData").join("Local"))
        })
    }
}

/// Where `kind`'s vendor installer (the command
/// [`crate::setup::install_command`] runs) puts its CLI.
///
/// None of these installers changes the `PATH` of a daemon that is already
/// running, so a CLI the Welcome page just installed is only found if these
/// folders are searched by name (T3 Code's `vendorCliInstallDirectories`).
pub(crate) fn vendor_install_dirs(kind: HarnessKind, env: &SearchEnv) -> Vec<PathBuf> {
    let homes = env.homes();
    let under_homes = |parts: &[&str]| -> Vec<PathBuf> {
        homes
            .iter()
            .map(|home| {
                parts
                    .iter()
                    .fold((*home).clone(), |dir, part| dir.join(part))
            })
            .collect()
    };
    match (kind, env.windows) {
        // claude.ai/install.sh and install.ps1 link `claude` into ~/.local/bin.
        (HarnessKind::ClaudeCode, _) => under_homes(&[".local", "bin"]),
        // chatgpt.com/codex/install.ps1.
        (HarnessKind::Codex, true) => env
            .local_app_data()
            .map(|base| {
                base.join("Programs")
                    .join("OpenAI")
                    .join("Codex")
                    .join("bin")
            })
            .into_iter()
            .collect(),
        // antigravity.google/cli/install.ps1.
        (HarnessKind::Antigravity, true) => env
            .local_app_data()
            .map(|base| base.join("agy").join("bin"))
            .into_iter()
            .collect(),
        (HarnessKind::Codex | HarnessKind::Antigravity, false) => under_homes(&[".local", "bin"]),
        // opencode.ai/install puts it in ~/.opencode/bin; on Windows it is
        // `npm install -g`, found in %APPDATA%\npm below.
        (HarnessKind::Opencode, false) => under_homes(&[".opencode", "bin"]),
        (HarnessKind::Opencode, true) | (HarnessKind::Acp, _) => Vec::new(),
    }
}

/// Where to look for `kind`'s CLI, in the order a shell would.
pub(crate) fn install_search_dirs(kind: HarnessKind, home_suffixes: &[&str]) -> Vec<PathBuf> {
    search_dirs(kind, home_suffixes, &SearchEnv::from_env())
}

/// Where to look for `kind`'s CLI given `env`.
///
/// `PATH` first and in its own order, so the copy rein finds is the copy the
/// person runs; then where `kind`'s vendor installer puts it
/// ([`vendor_install_dirs`]), which a daemon started before the install has
/// not got on its `PATH`; then the per-user install locations under the home
/// directory (`home_suffixes`, which name each CLI's own installer directory)
/// for a daemon whose `PATH` is minimal; then the npm and system prefixes.
pub(crate) fn search_dirs(
    kind: HarnessKind,
    home_suffixes: &[&str],
    env: &SearchEnv,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Some(path) = &env.path {
        for entry in std::env::split_paths(path) {
            push(entry);
        }
    }
    for dir in vendor_install_dirs(kind, env) {
        push(dir);
    }
    for home in env.homes() {
        for suffix in home_suffixes {
            push(
                suffix
                    .split('/')
                    .fold(home.clone(), |dir, part| dir.join(part)),
            );
        }
    }
    if env.windows {
        for base in [&env.app_data, &env.local_app_data, &env.user_profile]
            .into_iter()
            .flatten()
        {
            push(base.join("npm"));
            push(base.join(".local").join("bin"));
        }
    } else {
        for prefix in [
            "/usr/local/bin",
            "/opt/homebrew/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/usr/bin",
            "/snap/bin",
        ] {
            push(PathBuf::from(prefix));
        }
    }
    dirs
}

/// The per-user directories that tell one install method from another.
///
/// Read from the environment once per detection; tests build it by hand so
/// they never depend on the machine running them.
#[derive(Clone, Debug, Default)]
struct InstallDirs {
    home: Option<PathBuf>,
    /// Where `bun add -g` links binaries (`$BUN_INSTALL/bin`, `~/.bun/bin`).
    bun_bin: Option<PathBuf>,
    /// Where `pnpm add -g` puts its shims (`$PNPM_HOME`).
    pnpm_home: Option<PathBuf>,
    /// `%APPDATA%`, home of npm's Windows shims.
    appdata: Option<PathBuf>,
    /// `PATH`, to find a package manager that is not beside the CLI.
    path: Option<OsString>,
    /// rein runs as root, which Homebrew refuses.
    root: bool,
    /// The folders a Homebrew install lives under (`/usr/local/Homebrew` is
    /// the repository of the `/usr/local` prefix).
    brew_prefixes: Vec<PathBuf>,
}

/// Where Homebrew installs on macOS and Linux.
fn default_brew_prefixes() -> Vec<PathBuf> {
    [
        "/opt/homebrew",
        "/home/linuxbrew/.linuxbrew",
        "/usr/local/Homebrew",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

impl InstallDirs {
    fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let bun_bin = std::env::var_os("BUN_INSTALL")
            .map(|install| PathBuf::from(install).join("bin"))
            .or_else(|| home.as_ref().map(|home| home.join(".bun").join("bin")));
        Self {
            bun_bin,
            pnpm_home: std::env::var_os("PNPM_HOME").map(PathBuf::from),
            appdata: std::env::var_os("APPDATA").map(PathBuf::from),
            home,
            path: std::env::var_os("PATH"),
            root: running_as_root(),
            brew_prefixes: default_brew_prefixes(),
        }
    }
}

/// Whether this process runs as root.
#[cfg(unix)]
fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes no arguments, reads process state and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

/// The program called `name` on `path`, as a shell would find it.
fn find_on_path(name: &str, path: Option<&OsString>) -> Option<PathBuf> {
    let files: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.cmd"), format!("{name}.exe")]
    } else {
        vec![name.to_string()]
    };
    std::env::split_paths(path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| files.iter().map(move |file| dir.join(file)))
        .find(|candidate| candidate.is_file())
}

/// Who owns one installed copy of a harness CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
enum InstallOwner {
    Bun,
    Npm,
    Pnpm,
    Yarn,
    /// Homebrew: the formula or cask name and the prefix when the path
    /// names them, and whether it is a cask.
    Homebrew {
        name: Option<String>,
        cask: bool,
        prefix: Option<PathBuf>,
    },
    /// The CLI's own installer (`curl … | sh`, Claude's native build, Codex's
    /// standalone installer) or a location nothing else claims.
    SelfManaged,
}

/// The Homebrew formula or cask a harness ships as, for paths that do not
/// name it (a `bin` link whose target could not be resolved).
fn brew_name(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::ClaudeCode => "claude-code",
        HarnessKind::Codex => "codex",
        _ => "opencode",
    }
}

/// Every npm package one harness has been published as, newest first.
fn known_packages(kind: HarnessKind) -> &'static [&'static str] {
    match kind {
        HarnessKind::ClaudeCode => &["@anthropic-ai/claude-code"],
        HarnessKind::Codex => &["@openai/codex"],
        HarnessKind::Opencode => &[OPENCODE_PACKAGE, OPENCODE_LEGACY_PACKAGE],
        HarnessKind::Antigravity | HarnessKind::Acp => &[],
    }
}

fn components(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect()
}

fn has_run(parts: &[String], run: &[&str]) -> bool {
    parts
        .windows(run.len())
        .any(|window| window.iter().zip(run).all(|(part, want)| part == want))
}

fn same_dir(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    canonical(left) == canonical(right)
}

/// The package a `node_modules` install belongs to, read from its path.
fn package_from_path(kind: HarnessKind, parts: &[String]) -> Option<&'static str> {
    known_packages(kind).iter().copied().find(|package| {
        let mut run = vec!["node_modules"];
        run.extend(package.split('/'));
        has_run(parts, &run)
    })
}

/// Decides who installed the copy at `path`.
///
/// `path` is where the CLI was found; its resolved target usually names the
/// package manager even when the link itself sits in a shared `bin`.
fn install_owner(path: &Path, dirs: &InstallDirs) -> InstallOwner {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let link = components(path);
    let target = components(&resolved);
    let parent = path.parent();
    let in_dir = |dir: &Option<PathBuf>| {
        dir.as_deref()
            .zip(parent)
            .is_some_and(|(dir, parent)| same_dir(parent, dir))
    };

    for parts in [&target, &link] {
        if let Some(index) = parts
            .iter()
            .position(|part| part == "Cellar" || part == "Caskroom")
        {
            return InstallOwner::Homebrew {
                name: parts.get(index + 1).cloned(),
                cask: parts[index] == "Caskroom",
                prefix: Some(parts[..index].iter().collect()),
            };
        }
    }
    if in_dir(&dirs.bun_bin) || has_run(&target, &[".bun", "install", "global"]) {
        return InstallOwner::Bun;
    }

    // Claude's own "local" install is an npm tree it manages itself.
    if let Some(home) = &dirs.home {
        let local = home.join(".claude").join("local");
        if path.starts_with(&local) || resolved.starts_with(&local) {
            return InstallOwner::SelfManaged;
        }
    }

    if in_dir(&dirs.pnpm_home)
        || target.iter().any(|part| part == ".pnpm")
        || link.iter().any(|part| part == "pnpm")
    {
        return InstallOwner::Pnpm;
    }

    if has_run(&target, &["yarn", "global"])
        || in_dir(
            &dirs
                .home
                .as_ref()
                .map(|home| home.join(".yarn").join("bin")),
        )
    {
        return InstallOwner::Yarn;
    }

    // npm's global tree is `<prefix>/lib/node_modules/<pkg>/...`, and every
    // npm shim resolves into it. `~/.local/bin/claude` does not.
    if in_dir(
        &dirs
            .home
            .as_ref()
            .map(|home| home.join(".npm-global").join("bin")),
    ) || (cfg!(windows) && in_dir(&dirs.appdata.as_ref().map(|appdata| appdata.join("npm"))))
        || target.iter().any(|part| part == "node_modules")
    {
        return InstallOwner::Npm;
    }

    // Only now a bare Homebrew prefix: `/opt/homebrew/bin` also holds npm's
    // global shims (Homebrew's node puts them there), and those resolved
    // into `node_modules` above (ADR-161). What is left there with no keg
    // in its path is a link whose target could not be read.
    if let Some(prefix) = dirs
        .brew_prefixes
        .iter()
        .find(|prefix| path.starts_with(prefix) && path != prefix.as_path())
    {
        // `/usr/local/Homebrew` is the repository; its prefix is `/usr/local`.
        let prefix = if prefix.file_name().is_some_and(|name| name == "Homebrew") {
            prefix.parent().unwrap_or(prefix)
        } else {
            prefix
        };
        return InstallOwner::Homebrew {
            name: None,
            cask: false,
            prefix: Some(prefix.to_path_buf()),
        };
    }

    InstallOwner::SelfManaged
}

/// Decide how one detected CLI would be updated.
///
/// Whoever installed the copy updates it: bun, npm, pnpm, Yarn 1 and Homebrew
/// installs run through that package manager, and everything else (Claude's
/// native build, OpenCode's `curl` install, Codex's standalone installer)
/// uses the CLI's own updater (ADR-161). A CLI without one is reinstalled with
/// npm when this machine has npm. Only then, or for Homebrew under root, is it
/// a command to run by hand, with the reason.
///
/// `installed` is the version the CLI reported; it picks the npm package when
/// the path does not name one (OpenCode 1.x and 2.x ship as different
/// packages).
pub fn detect_update_method(
    kind: HarnessKind,
    path: &Path,
    installed: Option<&str>,
) -> HarnessUpdateMethod {
    detect_update_method_in(kind, path, installed, &InstallDirs::from_env())
}

fn detect_update_method_in(
    kind: HarnessKind,
    path: &Path,
    installed: Option<&str>,
    dirs: &InstallDirs,
) -> HarnessUpdateMethod {
    let Some(fallback_package) = registry_package(kind, installed) else {
        return HarnessUpdateMethod::Unavailable;
    };
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let package = package_from_path(kind, &components(&resolved)).unwrap_or(fallback_package);

    match install_owner(path, dirs) {
        InstallOwner::Bun => HarnessUpdateMethod::Bun {
            package: package.to_string(),
            command: format!("bun add -g {package}@latest"),
        },
        InstallOwner::Npm => HarnessUpdateMethod::Npm {
            package: package.to_string(),
            command: format!("npm i -g {package}@latest"),
        },
        InstallOwner::Pnpm => HarnessUpdateMethod::Pnpm {
            package: package.to_string(),
            command: format!("pnpm add -g {package}@latest"),
        },
        InstallOwner::Yarn => HarnessUpdateMethod::Yarn {
            package: package.to_string(),
            command: format!("yarn global add {package}@latest"),
        },
        InstallOwner::Homebrew { name, cask, .. } => {
            let name = name.unwrap_or_else(|| brew_name(kind).to_string());
            let command = if cask {
                format!("brew upgrade --cask {name}")
            } else {
                format!("brew upgrade {name}")
            };
            if dirs.root {
                // Homebrew stops at once under root ("Running Homebrew as
                // root is extremely dangerous"), so rein does not try.
                HarnessUpdateMethod::Manual {
                    command,
                    reason: Some(HarnessManualReason::HomebrewAsRoot),
                }
            } else {
                HarnessUpdateMethod::Homebrew {
                    name,
                    cask,
                    command,
                }
            }
        }
        InstallOwner::SelfManaged => match self_update_args(kind) {
            Some(args) => {
                let program = path.display().to_string();
                let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
                HarnessUpdateMethod::SelfUpdate {
                    command: format!("{program} {}", args.join(" ")),
                    program,
                    args,
                }
            }
            None => reinstall_with_npm(package, path, dirs),
        },
    }
}

/// A CLI with no updater of its own that nothing claims: npm reinstalls it
/// when this machine has npm (beside the CLI or on `PATH`), else the person
/// is told there is nothing here to update it with.
fn reinstall_with_npm(package: &str, path: &Path, dirs: &InstallDirs) -> HarnessUpdateMethod {
    let command = format!("npm i -g {package}@latest");
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let beside = path.parent().is_some_and(|dir| dir.join(npm).is_file());
    if beside || find_on_path("npm", dirs.path.as_ref()).is_some() {
        HarnessUpdateMethod::Npm {
            package: package.to_string(),
            command,
        }
    } else {
        HarnessUpdateMethod::Manual {
            command,
            reason: Some(HarnessManualReason::NoPackageManager),
        }
    }
}

/// The package manager next to the CLI, else the one on `PATH`.
///
/// A global npm install under nvm, fnm or volta keeps its own `npm` beside the
/// CLI, and a daemon started by launchd or systemd may not have that directory
/// on its `PATH`; the sibling is the copy that owns the install.
fn sibling_program(install: &Path, name: &str) -> String {
    let candidates: &[String] = if cfg!(windows) {
        &[format!("{name}.cmd"), format!("{name}.exe")]
    } else {
        &[name.to_string()]
    };
    install
        .parent()
        .into_iter()
        .flat_map(|dir| candidates.iter().map(move |file| dir.join(file)))
        .find(|candidate| candidate.is_file())
        .map(|candidate| candidate.display().to_string())
        .unwrap_or_else(|| name.to_string())
}

/// One command rein runs to update a harness CLI: no shell, arguments as an
/// array, with the variables and folder it needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCommand {
    /// The program, a path or a bare name looked up on `PATH`.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Variables set for it on top of the daemon's own environment.
    pub env: Vec<(String, String)>,
    /// The folder it runs in; `None` keeps the daemon's.
    pub cwd: Option<PathBuf>,
}

impl UpdateCommand {
    fn new(program: String, args: Vec<String>) -> Self {
        Self {
            program,
            args,
            env: Vec::new(),
            cwd: None,
        }
    }

    /// The command as a person would read it in the log.
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The package-manager variables every package-manager update gets: no
/// prompt, no colour codes in the log, and no update-check banner.
const QUIET_ENV: &[(&str, &str)] = &[
    ("NO_COLOR", "1"),
    ("npm_config_update_notifier", "false"),
    ("npm_config_fund", "false"),
    ("npm_config_audit", "false"),
    ("npm_config_yes", "true"),
];

/// What Homebrew needs to run unattended. `HOMEBREW_NO_AUTO_UPDATE` is left
/// alone on purpose: `brew upgrade` only sees a newer version after the
/// update it runs first (as T3 Code's runner does).
const HOMEBREW_ENV: &[(&str, &str)] = &[
    ("NONINTERACTIVE", "1"),
    ("HOMEBREW_NO_ENV_HINTS", "1"),
    ("HOMEBREW_NO_COLOR", "1"),
];

/// The curl settings rein gives Homebrew's downloads (ADR-227, t3code
/// #53561): give up on a connection that takes 30 s to open, or on a
/// transfer that moves less than 1 byte a second for 2 minutes. A stall limit,
/// not a time limit: a slow but moving download still finishes. curl then
/// fails, and Homebrew exits through its own error path with its locks
/// released, instead of rein having to kill it partway.
///
/// npm, pnpm and Yarn need nothing like it: each already ends a request that
/// does not answer (npm's `fetch-timeout` is 5 minutes by default, pnpm's
/// 1 minute, Yarn 1's `network-timeout` 30 s). rein does not lower npm's,
/// because it bounds the whole request, body included, and a large native
/// package on a slow link would then fail.
pub const HOMEBREW_CURLRC_CONTENTS: &str = "# Written by rein for Homebrew updates of agent tools.\n\
connect-timeout = 30\n\
speed-limit = 1\n\
speed-time = 120\n";

/// The file in rein's data folder that holds [`HOMEBREW_CURLRC_CONTENTS`].
pub const HOMEBREW_CURLRC_FILE: &str = "homebrew-curlrc";

/// Gives a Homebrew command curl's stall limits ([`HOMEBREW_CURLRC_CONTENTS`])
/// from rein's data folder `data_dir`.
///
/// A `HOMEBREW_CURLRC` the person set (inherited by the daemon as
/// `inherited`, or already on the command) is checked first: then nothing is
/// written anywhere, so rein never touches a file the person chose, even one
/// at the same path as its own. A relative `data_dir` is resolved against the
/// current folder, because Homebrew reads only an absolute path as a file.
pub fn with_homebrew_stall_limit(
    command: UpdateCommand,
    data_dir: &Path,
    inherited: Option<&std::ffi::OsStr>,
) -> std::io::Result<UpdateCommand> {
    if curlrc_set(&command, inherited) {
        return Ok(command);
    }
    let curlrc = homebrew_curlrc(data_dir)?;
    Ok(with_homebrew_curlrc(command, &curlrc, inherited))
}

/// Whether the person chose their own `HOMEBREW_CURLRC`.
fn curlrc_set(command: &UpdateCommand, inherited: Option<&std::ffi::OsStr>) -> bool {
    inherited.is_some() || command.env.iter().any(|(key, _)| key == "HOMEBREW_CURLRC")
}

/// Writes [`HOMEBREW_CURLRC_CONTENTS`] into `dir` unless it is already there,
/// atomically and readable only by its owner, and returns its absolute path.
/// One file, written once, rather than a temporary file per update.
pub fn homebrew_curlrc(dir: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write as _;

    let dir = std::path::absolute(dir)?;
    let dir = dir.as_path();
    let path = dir.join(HOMEBREW_CURLRC_FILE);
    if std::fs::read_to_string(&path).is_ok_and(|text| text == HOMEBREW_CURLRC_CONTENTS) {
        return Ok(path);
    }
    std::fs::create_dir_all(dir)?;
    let staged = dir.join(format!(
        ".{HOMEBREW_CURLRC_FILE}.{}.tmp",
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&staged)?;
    file.write_all(HOMEBREW_CURLRC_CONTENTS.as_bytes())?;
    file.sync_all()?;
    drop(file);
    if let Err(error) = std::fs::rename(&staged, &path) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(path)
}

/// Points a Homebrew command's curl at `curlrc` ([`homebrew_curlrc`]).
///
/// A `HOMEBREW_CURLRC` the daemon inherited (`inherited`) or the command
/// already sets is the person's own choice and is left alone, as is a
/// relative path, which Homebrew would not read as a file.
pub fn with_homebrew_curlrc(
    mut command: UpdateCommand,
    curlrc: &Path,
    inherited: Option<&std::ffi::OsStr>,
) -> UpdateCommand {
    if !curlrc_set(&command, inherited) && curlrc.is_absolute() {
        command
            .env
            .push(("HOMEBREW_CURLRC".to_string(), curlrc.display().to_string()));
    }
    command
}

fn with_env(mut command: UpdateCommand, vars: &[(&str, &str)]) -> UpdateCommand {
    command.env.extend(
        vars.iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
    );
    command
}

/// The person's home folder, where a package manager runs so a project's
/// `.npmrc`, `packageManager` pin or Yarn 2 setup in the daemon's own folder
/// does not choose its version or settings.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The pnpm home a shim sits in: pnpm 10 links global bins into the home
/// itself (`~/.local/share/pnpm`, `~/Library/pnpm`, `%LOCALAPPDATA%\pnpm`),
/// pnpm 11 into its `bin` folder.
fn pnpm_home_of_shim(install: &Path) -> Option<PathBuf> {
    let dir = install.parent()?;
    if dir.file_name()? == "pnpm" {
        return Some(dir.to_path_buf());
    }
    let home = dir.parent()?;
    (dir.file_name()? == "bin" && home.file_name()? == "pnpm").then(|| home.to_path_buf())
}

/// The variables a pnpm global add needs (ADR-161).
///
/// pnpm refuses a global add without a home ("no global bin directory"),
/// and checks that its global bin folder is on `PATH`
/// (`GLOBAL_BIN_DIR_NOT_IN_PATH`). That folder is the home itself up to
/// pnpm 10 and `PNPM_HOME/bin` from pnpm 11 on, so the version decides
/// which folder goes first on `PATH`, whether or not the daemon inherited
/// `PNPM_HOME`. The home is the inherited one, else the shim's.
pub fn pnpm_env(
    install: &Path,
    pnpm_version: Option<&str>,
    inherited_home: Option<&std::ffi::OsStr>,
    inherited_path: Option<&std::ffi::OsStr>,
) -> Vec<(String, String)> {
    let Some(home) = inherited_home
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| pnpm_home_of_shim(install))
    else {
        return Vec::new();
    };
    let eleven = pnpm_version.is_some_and(|version| at_least(version, "11.0.0"));
    let bin = if eleven {
        home.join("bin")
    } else {
        home.clone()
    };
    let mut dirs = vec![bin];
    if let Some(path) = inherited_path {
        dirs.extend(std::env::split_paths(path));
    }
    let mut env = vec![("PNPM_HOME".to_string(), home.display().to_string())];
    if let Ok(path) = std::env::join_paths(dirs) {
        env.push(("PATH".to_string(), path.to_string_lossy().into_owned()));
    }
    env
}

/// Sets `vars` on `command`, replacing a variable it already sets.
fn set_env(command: &mut UpdateCommand, vars: Vec<(String, String)>) {
    for (key, value) in vars {
        command.env.retain(|(existing, _)| *existing != key);
        command.env.push((key, value));
    }
}

/// The Homebrew prefix a CLI's path names, for that prefix's own `brew`.
fn brew_prefix(install: &Path) -> Option<PathBuf> {
    let resolved = install
        .canonicalize()
        .unwrap_or_else(|_| install.to_path_buf());
    for path in [&resolved, &install.to_path_buf()] {
        let parts = components(path);
        if let Some(index) = parts
            .iter()
            .position(|part| part == "Cellar" || part == "Caskroom")
        {
            return Some(parts[..index].iter().collect());
        }
    }
    let text = install.to_string_lossy();
    ["/opt/homebrew", "/home/linuxbrew/.linuxbrew", "/usr/local"]
        .iter()
        .find(|prefix| text.starts_with(&format!("{prefix}/")))
        .map(PathBuf::from)
}

/// The arguments of a pnpm global add.
///
/// `pin` is a version strictly newer than the installed one, read from the
/// registry after the update took the machine's slot (ADR-161); the caller
/// never passes an older or equal one. pnpm 11 resolves `@latest` to the
/// newest release older than its `minimumReleaseAge`, which can be older
/// than what is installed; a pin either installs the newer version or fails
/// with `NO_MATURE_MATCHING_VERSION`, which rein reports as "still needs an
/// update". pnpm 10 skips a package's build scripts unless they are allowed,
/// and the flag that allows them exists from 10.4 on.
pub fn pnpm_add_args(package: &str, pin: Option<&str>, pnpm_version: Option<&str>) -> Vec<String> {
    let mut args = vec!["add".to_string(), "-g".to_string()];
    if pnpm_version.is_some_and(|version| at_least(version, "10.4.0")) {
        args.push(format!("--allow-build={package}"));
    }
    args.push(format!("{package}@{}", pin.unwrap_or("latest")));
    args
}

/// The command rein would run for one method, or `None` when it must not run
/// anything (manual and unknown methods).
///
/// `install` is the CLI's path; package managers are taken from beside it when
/// one is there. `pin` is a version strictly newer than the installed one
/// (pnpm installs that exact version). A pnpm command still needs its version
/// read ([`with_pnpm_version`]) before it runs.
pub fn update_command(
    method: &HarnessUpdateMethod,
    install: &Path,
    pin: Option<&str>,
) -> Option<UpdateCommand> {
    let home = home_dir();
    let in_home = |mut command: UpdateCommand| {
        command.cwd = home.clone();
        with_env(command, QUIET_ENV)
    };
    match method {
        HarnessUpdateMethod::SelfUpdate { program, args, .. } => {
            Some(UpdateCommand::new(program.clone(), args.clone()))
        }
        HarnessUpdateMethod::Npm { package, .. } => Some(in_home(UpdateCommand::new(
            sibling_program(install, "npm"),
            vec![
                "i".to_string(),
                "-g".to_string(),
                format!("{package}@latest"),
            ],
        ))),
        HarnessUpdateMethod::Bun { package, .. } => Some(in_home(UpdateCommand::new(
            sibling_program(install, "bun"),
            vec![
                "add".to_string(),
                "-g".to_string(),
                format!("{package}@latest"),
            ],
        ))),
        HarnessUpdateMethod::Pnpm { package, .. } => {
            let mut command = in_home(UpdateCommand::new(
                sibling_program(install, "pnpm"),
                pnpm_add_args(package, pin, None),
            ));
            set_env(
                &mut command,
                pnpm_env(
                    install,
                    None,
                    std::env::var_os("PNPM_HOME").as_deref(),
                    std::env::var_os("PATH").as_deref(),
                ),
            );
            Some(command)
        }
        HarnessUpdateMethod::Yarn { package, .. } => Some(in_home(UpdateCommand::new(
            sibling_program(install, "yarn"),
            vec![
                "global".to_string(),
                "add".to_string(),
                format!("{package}@latest"),
            ],
        ))),
        HarnessUpdateMethod::Homebrew { name, cask, .. } => {
            // The `brew` of the prefix that owns the keg: another one on
            // `PATH` would not know it.
            let program = brew_prefix(install)
                .map(|prefix| prefix.join("bin").join("brew"))
                .filter(|brew| brew.is_file())
                .map(|brew| brew.display().to_string())
                .unwrap_or_else(|| "brew".to_string());
            let mut args = vec!["upgrade".to_string()];
            if *cask {
                args.push("--cask".to_string());
            }
            args.push(name.clone());
            let mut command = in_home(UpdateCommand::new(program, args));
            command = with_env(command, HOMEBREW_ENV);
            Some(command)
        }
        HarnessUpdateMethod::Manual { .. } | HarnessUpdateMethod::Unavailable => None,
    }
}

/// Adds what pnpm's version allows and needs to a pnpm command
/// ([`pnpm_add_args`], [`pnpm_env`]).
pub fn with_pnpm_version(
    mut command: UpdateCommand,
    method: &HarnessUpdateMethod,
    install: &Path,
    pin: Option<&str>,
    pnpm_version: Option<&str>,
) -> UpdateCommand {
    if let HarnessUpdateMethod::Pnpm { package, .. } = method {
        command.args = pnpm_add_args(package, pin, pnpm_version);
        set_env(
            &mut command,
            pnpm_env(
                install,
                pnpm_version,
                std::env::var_os("PNPM_HOME").as_deref(),
                std::env::var_os("PATH").as_deref(),
            ),
        );
    }
    command
}

/// The Homebrew command that reads the version its formula or cask would
/// install ([`parse_brew_info`]), with the same `brew` and variables as the
/// upgrade. It reads the local tap and never updates it.
pub fn brew_info_command(method: &HarnessUpdateMethod, install: &Path) -> Option<UpdateCommand> {
    let HarnessUpdateMethod::Homebrew { name, cask, .. } = method else {
        return None;
    };
    let mut command = update_command(method, install, None)?;
    command.args = vec![
        "info".to_string(),
        "--json=v2".to_string(),
        if *cask { "--cask" } else { "--formula" }.to_string(),
        name.clone(),
    ];
    set_env(
        &mut command,
        vec![("HOMEBREW_NO_AUTO_UPDATE".to_string(), "1".to_string())],
    );
    Some(command)
}

/// The version `brew info --json=v2` says its formula or cask installs.
pub fn parse_brew_info(json: &str, cask: bool) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let version = if cask {
        value.get("casks")?.get(0)?.get("version")?.as_str()?
    } else {
        value
            .get("formulae")?
            .get(0)?
            .get("versions")?
            .get("stable")?
            .as_str()?
    };
    // A cask version may carry a build after a comma.
    parse_version(version.split(',').next().unwrap_or(version))
}

/// The package manager an update method runs, as a person names it.
fn manager_name(method: &HarnessUpdateMethod) -> &'static str {
    match method {
        HarnessUpdateMethod::Npm { .. } => "npm",
        HarnessUpdateMethod::Bun { .. } => "bun",
        HarnessUpdateMethod::Pnpm { .. } => "pnpm",
        HarnessUpdateMethod::Yarn { .. } => "Yarn",
        HarnessUpdateMethod::Homebrew { .. } => "Homebrew",
        _ => "the updater",
    }
}

/// Why a failed update failed, read from its output (ADR-161).
///
/// `None` when the output names no cause rein knows; the exit code then
/// stands alone and the log has the rest. rein never retries with `sudo`: a
/// global folder owned by another user is reported as such.
pub fn failure_reason(
    method: &HarnessUpdateMethod,
    output: &[String],
) -> Option<HarnessUpdateReason> {
    let text = output.join("\n").to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if has(&["running homebrew as root"]) {
        return Some(HarnessUpdateReason::HomebrewAsRoot);
    }
    if has(&[
        "a password is required",
        "a terminal is required to read the password",
        "sudo: no tty present",
    ]) {
        return Some(HarnessUpdateReason::PasswordPrompt);
    }
    if matches!(method, HarnessUpdateMethod::Yarn { .. })
        && has(&[
            "unknown syntax error",
            "usage error",
            "command not found: global",
        ])
    {
        return Some(HarnessUpdateReason::YarnBerry);
    }
    if has(&["no_mature_matching_version", "minimumreleaseage constraint"]) {
        return Some(HarnessUpdateReason::PnpmReleaseAge);
    }
    if has(&["global_bin_dir_not_in_path", "global bin directory"])
        && has(&["is not in path", "not_in_path"])
    {
        return Some(HarnessUpdateReason::PnpmBinNotOnPath);
    }
    if has(&[
        "err_pnpm_no_global_bin_dir",
        "unable to find the global bin directory",
    ]) {
        return Some(HarnessUpdateReason::PnpmNoGlobalBin);
    }
    if has(&[
        "eacces",
        "eperm",
        "permission denied",
        "operation not permitted",
        "access is denied",
        "is not writable",
        "pnpm_dir_not_writable",
    ]) {
        return Some(HarnessUpdateReason::PermissionDenied);
    }
    if has(&[
        "enotfound",
        "etimedout",
        "esockettimedout",
        "err_socket_timeout",
        "network timeout",
        // npm's registry fetcher giving up on a stalled tarball (ADR-227).
        "eidletimeout",
        "idle timeout reached",
        "econnreset",
        "eai_again",
        "getaddrinfo",
        "could not resolve host",
        "network is unreachable",
        // curl giving up on a stalled download (ADR-227): exit 28.
        "curl: (28)",
        "operation too slow",
        "operation timed out",
        "connection timed out",
    ]) {
        return Some(HarnessUpdateReason::RegistryUnreachable);
    }
    None
}

/// rein's English sentence for `reason`, for the daemon's own `message`
/// and log; a client words the code itself.
pub fn reason_text(
    harness: &str,
    method: &HarnessUpdateMethod,
    reason: HarnessUpdateReason,
) -> String {
    let manager = manager_name(method);
    match reason {
        HarnessUpdateReason::HomebrewAsRoot => "Homebrew does not run as root, and rein runs as root on this machine. Run rein as your own user to update it from here.".to_string(),
        HarnessUpdateReason::PasswordPrompt => format!(
            "The update asked for an administrator password, and rein does not use sudo. Reinstall {harness} so that your own user owns it."
        ),
        HarnessUpdateReason::YarnBerry => format!(
            "This machine's yarn is Yarn 2 or later, which has no global installs. Put Yarn 1 on rein's PATH, or reinstall {harness} with npm."
        ),
        HarnessUpdateReason::PnpmReleaseAge => "pnpm installs a release only once it is older than its minimumReleaseAge, and this one is newer. Try again later.".to_string(),
        HarnessUpdateReason::PnpmBinNotOnPath => "pnpm 11 keeps global commands in PNPM_HOME/bin, which is not on the PATH rein runs with. Run `pnpm setup` once as the user rein runs as, then restart rein.".to_string(),
        HarnessUpdateReason::PnpmNoGlobalBin => "pnpm has no global bin folder for rein. Run `pnpm setup` once as the user rein runs as, then try again.".to_string(),
        HarnessUpdateReason::PermissionDenied => format!(
            "{manager} could not write to its global folder (permission denied). It likely belongs to another user, such as root, and rein does not use sudo. Give your user that folder, or reinstall {harness} without sudo."
        ),
        HarnessUpdateReason::RegistryUnreachable => "The package registry could not be reached. Check this machine's network, then try again.".to_string(),
        HarnessUpdateReason::LatestUnknown => format!(
            "rein could not read the newest {harness} from the package registry, so it could not check that the update moves forward. Try again in a moment."
        ),
        HarnessUpdateReason::Downgraded => format!(
            "{manager} left an older {harness} than was installed. Update it again, or reinstall it."
        ),
        HarnessUpdateReason::HomebrewBehind => format!(
            "Homebrew has no newer {harness} yet; it often follows npm by a few days."
        ),
        HarnessUpdateReason::TimedOut => format!("The {harness} update ran too long, so rein stopped it."),
        HarnessUpdateReason::TurnRunning => format!("{harness} is working on a turn."),
        HarnessUpdateReason::NotRunnable => format!("rein cannot update {harness} on this machine."),
    }
}

/// Why a failed update failed, in plain words ([`failure_reason`],
/// [`reason_text`]).
pub fn explain_failure(
    harness: &str,
    method: &HarnessUpdateMethod,
    output: &[String],
) -> Option<String> {
    failure_reason(method, output).map(|reason| reason_text(harness, method, reason))
}

/// One line of update output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateLine {
    /// Which stream the line came from.
    pub stream: HarnessOutputStream,
    /// The line without its terminator.
    pub text: String,
}

/// Reads the newest version of one npm package.
#[async_trait]
pub trait RegistryClient: Send + Sync {
    /// The published version, or `None` when offline or the package is unknown.
    async fn latest(&self, package: &str) -> Option<String>;
}

/// The public npm registry over HTTPS.
pub struct NpmRegistry {
    http: reqwest::Client,
    base: String,
}

impl NpmRegistry {
    /// A client against the public registry.
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(REGISTRY_CONNECT_TIMEOUT)
                .timeout(REGISTRY_TIMEOUT)
                .build()
                .unwrap_or_default(),
            base: NPM_REGISTRY.to_string(),
        }
    }

    /// A client against another registry, for self-hosting and tests.
    pub fn with_base(base: impl Into<String>) -> Self {
        let mut registry = Self::new();
        registry.base = base.into().trim_end_matches('/').to_string();
        registry
    }
}

impl Default for NpmRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl RegistryClient for NpmRegistry {
    async fn latest(&self, package: &str) -> Option<String> {
        // Scoped packages keep their `@` and encode the slash, exactly as
        // `npm view` does.
        let encoded = package.replace('/', "%2F");
        let response = self
            .http
            .get(format!("{}/{encoded}/latest", self.base))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        parse_registry_latest(&response.text().await.ok()?)
    }
}

/// Extracts `version` from an npm `/<package>/latest` document.
pub fn parse_registry_latest(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    parse_version(value.get("version")?.as_str()?)
}

/// Runs one update command and reports each line as it arrives.
#[async_trait]
pub trait UpdateRunner: Send + Sync {
    /// Runs `command` and calls `on_line` for every output line.
    ///
    /// Returns the process exit code. An unspawnable program is an error, never
    /// a silent success.
    async fn run(
        &self,
        command: &UpdateCommand,
        on_line: &(dyn Fn(UpdateLine) + Send + Sync),
    ) -> Result<i32, String>;
}

/// The real process runner: no shell, arguments as an array.
///
/// The command leads its own process tree (a process group, or a job object
/// on Windows): dropping the run before it ends, as the daemon's install
/// timeout does, ends the package manager and everything it started.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessUpdateRunner;

#[async_trait]
impl UpdateRunner for ProcessUpdateRunner {
    async fn run(
        &self,
        update: &UpdateCommand,
        on_line: &(dyn Fn(UpdateLine) + Send + Sync),
    ) -> Result<i32, String> {
        let program = update.program.as_str();
        let mut command = std::process::Command::new(program);
        command.args(&update.args).envs(
            update
                .env
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
        if let Some(cwd) = update.cwd.as_ref().filter(|cwd| cwd.is_dir()) {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Killed with its whole tree when this future is dropped early.
        let (mut child, mut tree) = crate::models::spawn_tree(command)
            .map_err(|error| format!("could not run {program}: {error}"))?;

        let mut stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| "the update command has no stdout".to_string())?,
        )
        .lines();
        let mut stderr = BufReader::new(
            child
                .stderr
                .take()
                .ok_or_else(|| "the update command has no stderr".to_string())?,
        )
        .lines();

        let mut stdout_done = false;
        let mut stderr_done = false;
        while !stdout_done || !stderr_done {
            tokio::select! {
                line = stdout.next_line(), if !stdout_done => match line {
                    Ok(Some(text)) => on_line(UpdateLine { stream: HarnessOutputStream::Stdout, text }),
                    Ok(None) => stdout_done = true,
                    Err(error) => {
                        on_line(UpdateLine {
                            stream: HarnessOutputStream::Stderr,
                            text: format!("could not read stdout: {error}"),
                        });
                        stdout_done = true;
                    }
                },
                line = stderr.next_line(), if !stderr_done => match line {
                    Ok(Some(text)) => on_line(UpdateLine { stream: HarnessOutputStream::Stderr, text }),
                    Ok(None) => stderr_done = true,
                    Err(error) => {
                        on_line(UpdateLine {
                            stream: HarnessOutputStream::Stderr,
                            text: format!("could not read stderr: {error}"),
                        });
                        stderr_done = true;
                    }
                },
            }
        }

        let status = child
            .wait()
            .await
            .map_err(|error| format!("could not wait for {program}: {error}"))?;
        // It ended by itself: leave anything it started on purpose.
        tree.exited();
        Ok(status.code().unwrap_or(-1))
    }
}

#[cfg(test)]
mod tests {

    /// The session-start tests share the `Acp` slot of the start cache
    /// (`Acp` has no built-in adapter, so no adapter test uses it); they take
    /// turns and each starts from an empty slot.
    static START_SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn clear_start_slot(kind: HarnessKind) {
        start_detections().retain(|(cached, _, _)| *cached != kind);
    }

    /// A fake detection: `BINARY` answers `VERSION` unless it is gone.
    fn installed_or_missing(path: Option<PathBuf>, version: &str) -> Probed {
        match path {
            Some(path) if path.is_file() => {
                Probed::plain(crate::Detection::Installed(crate::HarnessInstall {
                    path,
                    version: version.into(),
                }))
            }
            _ => Probed::plain(crate::Detection::Missing),
        }
    }

    /// A session start probes `--version` once per TTL, not on every start,
    /// and never trusts a remembered binary that is gone.
    #[tokio::test]
    async fn a_session_start_reuses_its_detection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        static BINARY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        fn detect(_budget: Duration) -> Probed {
            PROBES.fetch_add(1, Ordering::SeqCst);
            installed_or_missing(BINARY.lock().unwrap().clone(), "1.0.0")
        }
        let _slot = START_SLOT.lock().await;
        let kind = HarnessKind::Acp;
        clear_start_slot(kind);
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agent");
        std::fs::write(&binary, "").unwrap();
        *BINARY.lock().unwrap() = Some(binary.clone());
        for _ in 0..5 {
            let install = detect_for_start(kind, None, detect).await.expect("found");
            assert_eq!(install.path, binary);
        }
        assert_eq!(PROBES.load(Ordering::SeqCst), 1, "five starts, one probe");

        std::fs::remove_file(&binary).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                detect_for_start(kind, None, detect).await,
                Err(crate::HarnessError::NotDetected { .. })
            ));
        }
        assert_eq!(
            PROBES.load(Ordering::SeqCst),
            3,
            "a vanished binary is re-detected, and a miss is not cached"
        );

        let explicit = crate::HarnessInstall {
            path: PathBuf::from("/explicit"),
            version: "2".into(),
        };
        assert_eq!(
            detect_for_start(kind, Some(explicit.clone()), detect)
                .await
                .expect("given"),
            explicit
        );
        assert_eq!(PROBES.load(Ordering::SeqCst), 3);
        clear_start_slot(kind);
    }

    /// A CLI that answered once and then misses the `--version` deadline (an
    /// update being scanned, a loaded machine) still starts with the install
    /// found earlier, because that very copy timed out; after an update the
    /// remembered version is unknown, so a version gate stays off.
    #[tokio::test]
    async fn a_slow_version_at_start_reuses_the_last_install() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        static SLOW: AtomicBool = AtomicBool::new(false);
        static BINARY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        fn detect(_budget: Duration) -> Probed {
            PROBES.fetch_add(1, Ordering::SeqCst);
            let path = BINARY.lock().unwrap().clone().expect("binary");
            if SLOW.load(Ordering::SeqCst) {
                return Probed {
                    detection: crate::Detection::TimedOut,
                    timed_out: vec![path],
                };
            }
            installed_or_missing(Some(path), "99.0.0")
        }
        let _slot = START_SLOT.lock().await;
        let kind = HarnessKind::Acp;
        clear_start_slot(kind);
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agent");
        std::fs::write(&binary, "").unwrap();
        *BINARY.lock().unwrap() = Some(binary.clone());

        let found = detect_for_start(kind, None, detect).await.expect("found");
        assert!(crate::prompt_suggestions::version_supported(
            HarnessKind::ClaudeCode,
            &found.version
        ));
        // An update ran: the next start must ask again, and the CLI is slow.
        forget_start_detections();
        SLOW.store(true, Ordering::SeqCst);
        let before = PROBES.load(Ordering::SeqCst);
        let install = detect_for_start(kind, None, detect)
            .await
            .expect("a slow CLI is not missing");
        assert_eq!(install.path, found.path);
        assert_eq!(install.version, "", "the pre-update version is not trusted");
        assert!(
            !crate::prompt_suggestions::version_supported(
                HarnessKind::ClaudeCode,
                &install.version
            ),
            "a version gate reads an unknown version as too old"
        );
        assert_eq!(PROBES.load(Ordering::SeqCst), before + 1, "asked once");
        // Still slow: the fallback's time was not refreshed, so it asks again.
        detect_for_start(kind, None, detect).await.expect("again");
        assert_eq!(PROBES.load(Ordering::SeqCst), before + 2);

        // A fallback whose binary is gone is not used.
        std::fs::remove_file(&binary).unwrap();
        assert!(matches!(
            detect_for_start(kind, None, detect).await,
            Err(crate::HarnessError::Spawn { .. })
        ));
        SLOW.store(false, Ordering::SeqCst);
        clear_start_slot(kind);
    }

    /// Two installs: the remembered copy A now fails its probe while copy B
    /// times out. The start must not launch A because B was slow; when A
    /// itself is the slow one, A is used.
    #[tokio::test]
    async fn only_the_copy_that_timed_out_stands_in() {
        use std::sync::atomic::{AtomicU8, Ordering};
        // 0: A answers; 1: A fails, B times out; 2: A times out.
        static MODE: AtomicU8 = AtomicU8::new(0);
        static PATHS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
        fn detect(_budget: Duration) -> Probed {
            let paths = PATHS.lock().unwrap().clone();
            let (a, b) = (paths[0].clone(), paths[1].clone());
            probe_first(paths, |path| match MODE.load(Ordering::SeqCst) {
                0 => Ok(Some("1.0.0".into())),
                1 if path == a => Ok(None),
                1 if path == b => Err(VersionError::TimedOut),
                _ if path == a => Err(VersionError::TimedOut),
                _ => Err(VersionError::NotStarted),
            })
        }
        let _slot = START_SLOT.lock().await;
        let kind = HarnessKind::Acp;
        clear_start_slot(kind);
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        *PATHS.lock().unwrap() = vec![a.clone(), b.clone()];

        MODE.store(0, Ordering::SeqCst);
        assert_eq!(
            detect_for_start(kind, None, detect).await.expect("A").path,
            a
        );
        forget_start_detections();

        MODE.store(1, Ordering::SeqCst);
        let error = detect_for_start(kind, None, detect)
            .await
            .expect_err("A failed its own probe");
        assert!(
            matches!(error, crate::HarnessError::Spawn { .. }),
            "{error:?}"
        );

        MODE.store(2, Ordering::SeqCst);
        assert_eq!(
            detect_for_start(kind, None, detect)
                .await
                .expect("A is slow, not broken")
                .path,
            a
        );
        clear_start_slot(kind);
    }

    /// The start probe runs one uninterrupted `--version` with the longer
    /// budget, so a shim that takes longer than the listing's deadline every
    /// time still starts; a real slow child shows the deadline is the one
    /// given.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_start_probe_gets_one_long_uninterrupted_budget() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        static BINARY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        assert!(START_VERSION_TIMEOUT > VERSION_TIMEOUT + Duration::from_secs(10));
        // A shim that needs 9 s on every call: the listing's 8 s misses it.
        fn nine_second_shim(budget: Duration) -> Probed {
            PROBES.fetch_add(1, Ordering::SeqCst);
            let path = BINARY.lock().unwrap().clone().expect("binary");
            probe_first([path], |_| {
                if budget >= Duration::from_secs(9) {
                    Ok(Some("1.0.0".into()))
                } else {
                    Err(VersionError::TimedOut)
                }
            })
        }
        // A real child that takes 400 ms to answer.
        fn slow_child(budget: Duration) -> Probed {
            let path = BINARY.lock().unwrap().clone().expect("binary");
            probe_first([path], |_| {
                let mut command = std::process::Command::new("sh");
                command.args(["-c", "sleep 0.4; echo 'agent 1.2.3'"]);
                let output = run_version(command, budget)?;
                Ok(parse_version(&String::from_utf8_lossy(&output.stdout)))
            })
        }
        let _slot = START_SLOT.lock().await;
        let kind = HarnessKind::Acp;
        clear_start_slot(kind);
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agent");
        std::fs::write(&binary, "").unwrap();
        *BINARY.lock().unwrap() = Some(binary.clone());

        assert_eq!(
            nine_second_shim(VERSION_TIMEOUT).detection,
            crate::Detection::TimedOut
        );
        let install = detect_for_start(kind, None, nine_second_shim)
            .await
            .expect("the start's budget covers a 9 s shim");
        assert_eq!(install.path, binary);
        assert_eq!(PROBES.load(Ordering::SeqCst), 2, "one start probe, not two");
        clear_start_slot(kind);

        let error = detect_for_start_within(kind, None, slow_child, Duration::from_millis(100))
            .await
            .expect_err("100 ms is too short");
        assert!(
            matches!(error, crate::HarnessError::Spawn { .. }),
            "{error:?}"
        );
        let install = detect_for_start_within(kind, None, slow_child, Duration::from_secs(5))
            .await
            .expect("answers within the budget");
        assert_eq!(install.version, "1.2.3");
        clear_start_slot(kind);
    }

    /// A CLI that never answered in time, with nothing to fall back on, is
    /// reported as slow ("try again") after one probe, never as "not
    /// installed".
    #[tokio::test]
    async fn a_slow_version_with_no_earlier_install_is_not_missing() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        fn detect(_budget: Duration) -> Probed {
            PROBES.fetch_add(1, Ordering::SeqCst);
            Probed {
                detection: crate::Detection::TimedOut,
                timed_out: vec![PathBuf::from("/nowhere/agent")],
            }
        }
        let _slot = START_SLOT.lock().await;
        let kind = HarnessKind::Acp;
        clear_start_slot(kind);
        let error = detect_for_start(kind, None, detect)
            .await
            .expect_err("nothing answered");
        match error {
            crate::HarnessError::Spawn { message, .. } => {
                assert!(message.contains("try again"), "{message}");
            }
            other => panic!("expected a slow-start error, got {other:?}"),
        }
        assert_eq!(PROBES.load(Ordering::SeqCst), 1, "one long probe");
    }
    use super::*;

    fn windows_env(local_app_data: bool) -> SearchEnv {
        let profile = PathBuf::from(r"C:\Users\me");
        SearchEnv {
            windows: true,
            // A daemon started before the install: its PATH names none of
            // the new folders.
            path: Some(std::ffi::OsString::from("/system32")),
            // Windows has no HOME unless Git Bash set it.
            home: None,
            local_app_data: local_app_data.then(|| profile.join("AppData").join("Local")),
            app_data: Some(profile.join("AppData").join("Roaming")),
            user_profile: Some(profile),
        }
    }

    #[test]
    fn a_cli_the_vendor_installer_just_put_in_place_is_searched_for_on_windows() {
        let env = windows_env(true);
        let local = PathBuf::from(r"C:\Users\me").join("AppData").join("Local");
        let codex = search_dirs(HarnessKind::Codex, &[".local/bin"], &env);
        assert!(
            codex.contains(
                &local
                    .join("Programs")
                    .join("OpenAI")
                    .join("Codex")
                    .join("bin")
            ),
            "{codex:?}"
        );
        let agy = search_dirs(HarnessKind::Antigravity, &[".local/bin"], &env);
        assert!(agy.contains(&local.join("agy").join("bin")), "{agy:?}");
        // Claude's installer uses %USERPROFILE%\.local\bin, with HOME unset.
        let claude = search_dirs(HarnessKind::ClaudeCode, &[], &env);
        assert!(
            claude.contains(&PathBuf::from(r"C:\Users\me").join(".local").join("bin")),
            "{claude:?}"
        );
        // OpenCode installs with npm there: %APPDATA%\npm.
        let opencode = search_dirs(HarnessKind::Opencode, &[], &env);
        assert!(
            opencode.contains(
                &PathBuf::from(r"C:\Users\me")
                    .join("AppData")
                    .join("Roaming")
                    .join("npm")
            ),
            "{opencode:?}"
        );
        // PATH still comes first, so the copy the person runs wins.
        assert_eq!(codex.first(), Some(&PathBuf::from("/system32")));
    }

    #[test]
    fn without_localappdata_the_profile_s_local_folder_is_used() {
        let env = windows_env(false);
        let dirs = vendor_install_dirs(HarnessKind::Codex, &env);
        assert_eq!(
            dirs,
            vec![
                PathBuf::from(r"C:\Users\me")
                    .join("AppData")
                    .join("Local")
                    .join("Programs")
                    .join("OpenAI")
                    .join("Codex")
                    .join("bin")
            ]
        );
    }

    #[test]
    fn on_macos_and_linux_the_installers_folders_are_searched_too() {
        let env = SearchEnv {
            windows: false,
            path: Some(std::ffi::OsString::from("/usr/bin")),
            home: Some(PathBuf::from("/home/me")),
            ..SearchEnv::default()
        };
        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Antigravity,
        ] {
            assert_eq!(
                vendor_install_dirs(kind, &env),
                vec![PathBuf::from("/home/me/.local/bin")],
                "{kind:?}"
            );
        }
        assert_eq!(
            vendor_install_dirs(HarnessKind::Opencode, &env),
            vec![PathBuf::from("/home/me/.opencode/bin")]
        );
        let dirs = search_dirs(HarnessKind::Antigravity, &["bin"], &env);
        assert_eq!(
            dirs[..3],
            [
                PathBuf::from("/usr/bin"),
                PathBuf::from("/home/me/.local/bin"),
                PathBuf::from("/home/me/bin"),
            ]
        );
        // Listed once, though PATH named it too.
        assert_eq!(
            dirs.iter()
                .filter(|dir| dir.as_path() == Path::new("/usr/bin"))
                .count(),
            1
        );
    }

    #[test]
    fn a_version_probe_answers_its_output() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "echo 'codex-cli 1.2.3'"]);
        let output = run_version(command, Duration::from_secs(5)).expect("output");
        assert!(output.status.success());
        assert_eq!(
            parse_version(&String::from_utf8_lossy(&output.stdout)),
            Some("1.2.3".into())
        );
    }

    /// Whether process `pid` still exists (a zombie counts).
    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_version_probe_is_killed_and_reaped_with_its_children() {
        let dir = tempfile::tempdir().expect("dir");
        let pids = dir.path().join("pids");
        // A wrapper that starts a child of its own and waits on it: both
        // must be gone once the probe gives up.
        let script = format!("sleep 30 & echo $$ $! > '{}'; wait", pids.display());
        let mut command = std::process::Command::new("sh");
        command.args(["-c", &script]);
        let started = std::time::Instant::now();
        assert_eq!(
            run_version(command, Duration::from_millis(300)).err(),
            Some(VersionError::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let text = std::fs::read_to_string(&pids).expect("pids");
        let ids: Vec<i32> = text
            .split_whitespace()
            .map(|pid| pid.parse().expect("pid"))
            .collect();
        assert_eq!(ids.len(), 2);
        // The wrapper was reaped by the probe; its child, killed with the
        // group, is reaped by init shortly after.
        assert!(!alive(ids[0]), "the wrapper was not reaped");
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while alive(ids[1]) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(ids[1]), "the wrapper's child outlived the probe");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_too_slow_to_answer_is_not_reported_missing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            path
        };
        let slow = script("slow", "sleep 5; echo 'codex-cli 1.0.0'");
        let good = script("good", "echo 'codex-cli 1.2.3'");
        let broken = script("broken", "exit 1");
        let absent = dir.path().join("absent");
        let probe = |path: &Path| {
            let output = run_version(std::process::Command::new(path), Duration::from_millis(300))?;
            Ok(output
                .status
                .success()
                .then(|| parse_version(&String::from_utf8_lossy(&output.stdout)))
                .flatten())
        };
        assert_eq!(
            detect_first([absent.clone(), slow.clone()], probe),
            crate::Detection::TimedOut
        );
        // Another copy that answers wins over the slow one.
        assert_eq!(
            detect_first([slow, good.clone()], probe),
            crate::Detection::Installed(crate::HarnessInstall {
                path: good,
                version: "1.2.3".into(),
            })
        );
        // Not there, or there and broken: missing.
        assert_eq!(
            detect_first([absent, broken], probe),
            crate::Detection::Missing
        );
    }

    /// The real `--version` output of each CLI on a development machine.
    #[test]
    fn parses_each_real_version_banner() {
        assert_eq!(
            parse_version("2.1.323 (Claude Code)").as_deref(),
            Some("2.1.323")
        );
        assert_eq!(
            parse_version("codex-cli 0.168.0").as_deref(),
            Some("0.168.0")
        );
        assert_eq!(parse_version("opencode v2.2.7").as_deref(), Some("2.2.7"));
        assert_eq!(parse_version("1.5.8").as_deref(), Some("1.5.8"));
    }

    #[test]
    fn ignores_output_without_a_version() {
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("error: unknown option"), None);
        assert_eq!(parse_version("build 2026"), None);
        assert_eq!(parse_version("version 3").as_deref(), None);
    }

    #[test]
    fn compares_dotted_versions() {
        assert!(is_newer("2.2.7", "2.2.6"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("2.2.7", "2.2.7"));
        assert!(!is_newer("unknown", "2.2.7"));
        assert!(!is_newer("2.2.7", "not a version"));
    }

    /// A scratch home with the usual per-user install directories.
    struct Host {
        root: tempfile::TempDir,
        dirs: InstallDirs,
    }

    impl Host {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("tempdir");
            let home = root.path().join("home");
            let dirs = InstallDirs {
                bun_bin: Some(home.join(".bun").join("bin")),
                pnpm_home: Some(home.join(".local").join("share").join("pnpm")),
                appdata: None,
                home: Some(home),
                path: None,
                root: false,
                brew_prefixes: {
                    let mut prefixes = default_brew_prefixes();
                    prefixes.push(root.path().join("opt").join("homebrew"));
                    prefixes
                },
            };
            Self { root, dirs }
        }

        fn home(&self) -> PathBuf {
            self.dirs.home.clone().expect("home")
        }

        /// Writes an empty file at `relative` under the scratch root.
        fn file(&self, relative: &str) -> PathBuf {
            let path = self.root.path().join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create tree");
            std::fs::write(&path, b"").expect("write file");
            path
        }

        /// Links `link` to `target`, both under the scratch root.
        #[cfg(unix)]
        fn link(&self, link: &str, target: &Path) -> PathBuf {
            let path = self.root.path().join(link);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create tree");
            std::os::unix::fs::symlink(target, &path).expect("symlink");
            path
        }

        fn method(&self, kind: HarnessKind, path: &Path, installed: &str) -> HarnessUpdateMethod {
            detect_update_method_in(kind, path, Some(installed), &self.dirs)
        }
    }

    fn self_update(path: &Path, arg: &str) -> HarnessUpdateMethod {
        let program = path.display().to_string();
        HarnessUpdateMethod::SelfUpdate {
            command: format!("{program} {arg}"),
            program,
            args: vec![arg.to_string()],
        }
    }

    #[test]
    fn native_and_curl_installs_use_the_clis_own_updater() {
        let host = Host::new();
        // Claude's native build, OpenCode's `curl | bash` install and Codex's
        // standalone installer all live outside any package manager.
        let claude = host.file("home/.local/share/claude/versions/2.1.333");
        let opencode = host.file("home/.opencode/bin/opencode");
        let codex = host.file("home/.codex/packages/standalone/bin/codex");
        let claude_local = host.file("home/.claude/local/node_modules/.bin/claude");
        for (kind, path, arg) in [
            (HarnessKind::ClaudeCode, &claude, "update"),
            (HarnessKind::ClaudeCode, &claude_local, "update"),
            (HarnessKind::Opencode, &opencode, "upgrade"),
            (HarnessKind::Codex, &codex, "update"),
        ] {
            assert_eq!(
                host.method(kind, path, "2.0.0"),
                self_update(path, arg),
                "{path:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_native_link_in_local_bin_is_self_managed() {
        let host = Host::new();
        let target = host.file("home/.local/share/claude/versions/2.1.333");
        let link = host.link("home/.local/bin/claude", &target);
        assert_eq!(
            host.method(HarnessKind::ClaudeCode, &link, "2.1.333"),
            self_update(&link, "update")
        );
    }

    #[test]
    fn bun_global_binaries_use_bun() {
        let host = Host::new();
        // OpenCode's bin can be a wrapper script rather than a link, so the
        // package comes from the version: 2.x is `@opencode/cli`.
        let opencode = host.file("home/.bun/bin/opencode");
        assert_eq!(
            host.method(HarnessKind::Opencode, &opencode, "2.4.3"),
            HarnessUpdateMethod::Bun {
                package: "@opencode/cli".into(),
                command: "bun add -g @opencode/cli@latest".into(),
            }
        );
        let claude = host.file("home/.bun/bin/claude");
        assert_eq!(
            host.method(HarnessKind::ClaudeCode, &claude, "2.1.0"),
            HarnessUpdateMethod::Bun {
                package: "@anthropic-ai/claude-code".into(),
                command: "bun add -g @anthropic-ai/claude-code@latest".into(),
            }
        );
    }

    #[test]
    fn a_bun_tree_outside_the_bin_dir_is_still_bun() {
        let host = Host::new();
        let codex = host.file("home/.bun/install/global/node_modules/@openai/codex/bin/codex.js");
        assert_eq!(
            host.method(HarnessKind::Codex, &codex, "0.172.0"),
            HarnessUpdateMethod::Bun {
                package: "@openai/codex".into(),
                command: "bun add -g @openai/codex@latest".into(),
            }
        );
    }

    #[test]
    fn node_modules_installs_use_npm_with_the_package_they_came_from() {
        let host = Host::new();
        let codex = host.file("nvm/versions/node/v24/lib/node_modules/@openai/codex/bin/codex.js");
        assert_eq!(
            host.method(HarnessKind::Codex, &codex, "0.168.0"),
            HarnessUpdateMethod::Npm {
                package: "@openai/codex".into(),
                command: "npm i -g @openai/codex@latest".into(),
            }
        );
        // An OpenCode 1.x npm install updates the package it came from.
        let legacy = host.file("usr/lib/node_modules/opencode-ai/bin/opencode");
        assert_eq!(
            host.method(HarnessKind::Opencode, &legacy, "1.19.2"),
            HarnessUpdateMethod::Npm {
                package: "opencode-ai".into(),
                command: "npm i -g opencode-ai@latest".into(),
            }
        );
        let current = host.file("usr/lib/node_modules/@opencode/cli/bin/opencode.exe");
        assert_eq!(
            host.method(HarnessKind::Opencode, &current, "2.4.3"),
            HarnessUpdateMethod::Npm {
                package: "@opencode/cli".into(),
                command: "npm i -g @opencode/cli@latest".into(),
            }
        );
        let npm_global = host.home().join(".npm-global").join("bin").join("claude");
        std::fs::create_dir_all(npm_global.parent().expect("parent")).expect("create");
        std::fs::write(&npm_global, b"").expect("write");
        assert!(matches!(
            host.method(HarnessKind::ClaudeCode, &npm_global, "2.1.0"),
            HarnessUpdateMethod::Npm { .. }
        ));
    }

    /// ADR-161: rein runs these itself; before, they were shown as a
    /// command to copy into a terminal.
    #[test]
    fn pnpm_and_yarn_installs_update_through_their_own_manager() {
        let host = Host::new();
        let pnpm = host.file("home/.local/share/pnpm/codex");
        assert_eq!(
            host.method(HarnessKind::Codex, &pnpm, "0.168.0"),
            HarnessUpdateMethod::Pnpm {
                package: "@openai/codex".into(),
                command: "pnpm add -g @openai/codex@latest".into(),
            }
        );
        let pnpm_store = host.file(
            "home/.local/share/pnpm/global/5/node_modules/.pnpm/x/node_modules/@opencode/cli/bin/opencode",
        );
        assert_eq!(
            host.method(HarnessKind::Opencode, &pnpm_store, "2.4.3"),
            HarnessUpdateMethod::Pnpm {
                package: "@opencode/cli".into(),
                command: "pnpm add -g @opencode/cli@latest".into(),
            }
        );
        let yarn =
            host.file("home/.config/yarn/global/node_modules/@anthropic-ai/claude-code/cli.js");
        assert_eq!(
            host.method(HarnessKind::ClaudeCode, &yarn, "2.1.0"),
            HarnessUpdateMethod::Yarn {
                package: "@anthropic-ai/claude-code".into(),
                command: "yarn global add @anthropic-ai/claude-code@latest".into(),
            }
        );
    }

    #[test]
    fn homebrew_installs_upgrade_the_formula_or_cask() {
        let host = Host::new();
        let cask = host.file("opt/homebrew/Caskroom/codex/0.172.0/codex");
        assert_eq!(
            host.method(HarnessKind::Codex, &cask, "0.172.0"),
            HarnessUpdateMethod::Homebrew {
                name: "codex".into(),
                cask: true,
                command: "brew upgrade --cask codex".into(),
            }
        );
        let formula = host.file("usr/local/Cellar/opencode/2.4.3/bin/opencode");
        assert_eq!(
            host.method(HarnessKind::Opencode, &formula, "2.4.3"),
            HarnessUpdateMethod::Homebrew {
                name: "opencode".into(),
                cask: false,
                command: "brew upgrade opencode".into(),
            }
        );
        assert_eq!(
            detect_update_method_in(
                HarnessKind::ClaudeCode,
                Path::new("/opt/homebrew/bin/claude"),
                Some("2.1.0"),
                &host.dirs,
            ),
            HarnessUpdateMethod::Homebrew {
                name: "claude-code".into(),
                cask: false,
                command: "brew upgrade claude-code".into(),
            }
        );
    }

    /// `/opt/homebrew/bin` also holds npm's global shims (Homebrew's node
    /// links them there). One that resolves into `node_modules` is npm's,
    /// not a formula's: `brew upgrade codex` would update another copy or
    /// fail (ADR-161).
    #[cfg(unix)]
    #[test]
    fn an_npm_shim_under_a_homebrew_prefix_is_npm() {
        let host = Host::new();
        let target = host.file("opt/homebrew/lib/node_modules/@openai/codex/bin/codex.js");
        let shim = host.link("opt/homebrew/bin/codex", &target);
        assert_eq!(
            host.method(HarnessKind::Codex, &shim, "0.172.0"),
            HarnessUpdateMethod::Npm {
                package: "@openai/codex".into(),
                command: "npm i -g @openai/codex@latest".into(),
            }
        );
        // A keg still wins, and a link nothing resolves stays Homebrew's.
        let keg = host.file("opt/homebrew/Cellar/codex/0.172.0/bin/codex");
        let link = host.link("opt/homebrew/bin/codex-keg", &keg);
        assert!(matches!(
            host.method(HarnessKind::Codex, &link, "0.172.0"),
            HarnessUpdateMethod::Homebrew { cask: false, .. }
        ));
        let dangling = host
            .root
            .path()
            .join("opt")
            .join("homebrew")
            .join("bin")
            .join("claude");
        assert!(matches!(
            host.method(HarnessKind::ClaudeCode, &dangling, "2.1.0"),
            HarnessUpdateMethod::Homebrew { .. }
        ));
    }

    /// pnpm 11 checks that `PNPM_HOME/bin` is on `PATH`; pnpm 10 links into
    /// the home itself. The probed version picks the folder, with the home
    /// from the daemon or from where the shim is (ADR-161).
    #[test]
    fn pnpm_gets_its_home_and_the_bin_folder_its_version_checks() {
        let env_of = |vars: Vec<(String, String)>, key: &str| {
            vars.into_iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
        };
        let first_on_path = |vars: Vec<(String, String)>| {
            env_of(vars, "PATH").map(|path| {
                std::env::split_paths(&OsString::from(path))
                    .next()
                    .expect("one folder")
            })
        };
        let home = Path::new("/home/me/.local/share/pnpm");
        let inherited_path = OsString::from(home.as_os_str());
        // A pnpm 10 shim in the home, pnpm now 11, no PNPM_HOME inherited.
        let v10_shim = home.join("codex");
        assert_eq!(
            first_on_path(pnpm_env(&v10_shim, Some("11.28.12"), None, None)),
            Some(home.join("bin"))
        );
        assert_eq!(
            env_of(
                pnpm_env(&v10_shim, Some("11.28.12"), None, None),
                "PNPM_HOME"
            ),
            Some(home.display().to_string())
        );
        // The same with PNPM_HOME and only the home on PATH inherited.
        let vars = pnpm_env(
            &v10_shim,
            Some("11.0.0"),
            Some(home.as_os_str()),
            Some(&inherited_path),
        );
        assert_eq!(first_on_path(vars.clone()), Some(home.join("bin")));
        assert!(
            env_of(vars, "PATH")
                .unwrap()
                .contains(&home.display().to_string())
        );
        // pnpm 10 keeps the home itself.
        assert_eq!(
            first_on_path(pnpm_env(&v10_shim, Some("10.6.0"), None, None)),
            Some(home.to_path_buf())
        );
        // A pnpm 11 shim in `…/pnpm/bin` with nothing inherited.
        let v11_shim = home.join("bin").join("codex");
        assert_eq!(
            env_of(pnpm_env(&v11_shim, Some("11.1.0"), None, None), "PNPM_HOME"),
            Some(home.display().to_string())
        );
        assert_eq!(
            first_on_path(pnpm_env(&v11_shim, Some("11.1.0"), None, None)),
            Some(home.join("bin"))
        );
        // No home to be found: nothing set.
        assert!(pnpm_env(Path::new("/usr/bin/codex"), Some("11.1.0"), None, None).is_empty());
    }

    #[test]
    fn brew_says_what_its_formula_or_cask_would_install() {
        let formula = HarnessUpdateMethod::Homebrew {
            name: "codex".into(),
            cask: false,
            command: String::new(),
        };
        let command = brew_info_command(&formula, Path::new("/nowhere/codex")).expect("a brew row");
        assert_eq!(command.args, ["info", "--json=v2", "--formula", "codex"]);
        assert!(
            command
                .env
                .contains(&("HOMEBREW_NO_AUTO_UPDATE".into(), "1".into()))
        );
        assert_eq!(
            parse_brew_info(
                r#"{"formulae":[{"name":"codex","versions":{"stable":"0.171.0"}}],"casks":[]}"#,
                false
            )
            .as_deref(),
            Some("0.171.0")
        );
        assert_eq!(
            parse_brew_info(
                r#"{"formulae":[],"casks":[{"token":"codex","version":"0.172.0,abc"}]}"#,
                true
            )
            .as_deref(),
            Some("0.172.0")
        );
        assert_eq!(parse_brew_info("not json", false), None);
        let npm = HarnessUpdateMethod::Npm {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        assert!(brew_info_command(&npm, Path::new("/nowhere/codex")).is_none());
    }

    /// Homebrew stops at once under root, so rein says why instead of
    /// running it.
    #[test]
    fn homebrew_under_root_is_manual_with_its_reason() {
        let mut host = Host::new();
        host.dirs.root = true;
        let formula = host.file("usr/local/Cellar/opencode/2.4.3/bin/opencode");
        assert_eq!(
            host.method(HarnessKind::Opencode, &formula, "2.4.3"),
            HarnessUpdateMethod::Manual {
                command: "brew upgrade opencode".into(),
                reason: Some(HarnessManualReason::HomebrewAsRoot),
            }
        );
    }

    #[test]
    fn an_unclaimed_cli_without_an_updater_reinstalls_with_npm_when_there_is_one() {
        let mut host = Host::new();
        let cli = host.file("opt/tools/agent");
        assert_eq!(
            reinstall_with_npm("@openai/codex", &cli, &host.dirs),
            HarnessUpdateMethod::Manual {
                command: "npm i -g @openai/codex@latest".into(),
                reason: Some(HarnessManualReason::NoPackageManager),
            }
        );
        let npm = host.file(if cfg!(windows) {
            "node/bin/npm.cmd"
        } else {
            "node/bin/npm"
        });
        host.dirs.path = Some(npm.parent().expect("bin").as_os_str().to_owned());
        assert_eq!(
            reinstall_with_npm("@openai/codex", &cli, &host.dirs),
            HarnessUpdateMethod::Npm {
                package: "@openai/codex".into(),
                command: "npm i -g @openai/codex@latest".into(),
            }
        );
    }

    #[test]
    fn pnpm_names_the_exact_latest_and_allows_builds_from_10_4() {
        assert_eq!(
            pnpm_add_args("@openai/codex", Some("0.180.0"), Some("10.4.1")),
            [
                "add",
                "-g",
                "--allow-build=@openai/codex",
                "@openai/codex@0.180.0"
            ]
        );
        assert_eq!(
            pnpm_add_args("@openai/codex", None, Some("9.15.0")),
            ["add", "-g", "@openai/codex@latest"]
        );
        assert_eq!(
            pnpm_add_args("@openai/codex", Some("0.180.0"), None),
            ["add", "-g", "@openai/codex@0.180.0"]
        );
    }

    #[test]
    fn package_manager_commands_run_unattended_from_home() {
        let host = Host::new();
        let pnpm_shim = host.file("home/.local/share/pnpm/codex");
        let pnpm = HarnessUpdateMethod::Pnpm {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        let command = update_command(&pnpm, &pnpm_shim, Some("0.180.0")).expect("runnable");
        assert_eq!(command.program, "pnpm");
        assert_eq!(command.args, ["add", "-g", "@openai/codex@0.180.0"]);
        assert_eq!(command.cwd, home_dir());
        assert!(command.env.contains(&("NO_COLOR".into(), "1".into())));
        if std::env::var_os("PNPM_HOME").is_none() {
            // A daemon started without PNPM_HOME gets the shim's folder.
            let home = pnpm_shim.parent().expect("pnpm home").display().to_string();
            assert!(
                command.env.contains(&("PNPM_HOME".into(), home)),
                "{command:?}"
            );
        }
        let with_version =
            with_pnpm_version(command, &pnpm, &pnpm_shim, Some("0.180.0"), Some("10.6.0"));
        assert_eq!(
            with_version.args,
            [
                "add",
                "-g",
                "--allow-build=@openai/codex",
                "@openai/codex@0.180.0"
            ]
        );

        let yarn = HarnessUpdateMethod::Yarn {
            package: "@anthropic-ai/claude-code".into(),
            command: String::new(),
        };
        let command = update_command(&yarn, Path::new("/nowhere/claude"), None).expect("runnable");
        assert_eq!(
            (command.program.as_str(), command.args.as_slice()),
            (
                "yarn",
                ["global", "add", "@anthropic-ai/claude-code@latest"]
                    .map(String::from)
                    .as_slice()
            )
        );

        let cask = host.file("opt/homebrew/Caskroom/codex/0.172.0/codex");
        let brew = host.file("opt/homebrew/bin/brew");
        let homebrew = HarnessUpdateMethod::Homebrew {
            name: "codex".into(),
            cask: true,
            command: String::new(),
        };
        let command = update_command(&homebrew, &cask, None).expect("runnable");
        // The `brew` of the prefix that owns the keg.
        assert_eq!(command.program, brew.display().to_string());
        assert_eq!(command.args, ["upgrade", "--cask", "codex"]);
        assert!(command.env.contains(&("NONINTERACTIVE".into(), "1".into())));
        assert!(
            !command
                .env
                .iter()
                .any(|(key, _)| key == "HOMEBREW_NO_AUTO_UPDATE"),
            "brew upgrade must see the new version"
        );
        let formula = HarnessUpdateMethod::Homebrew {
            name: "opencode".into(),
            cask: false,
            command: String::new(),
        };
        let command =
            update_command(&formula, Path::new("/nowhere/opencode"), None).expect("runnable");
        assert_eq!(
            (command.program.as_str(), command.args.as_slice()),
            (
                "brew",
                ["upgrade".to_string(), "opencode".to_string()].as_slice()
            )
        );
    }

    #[test]
    fn failures_are_explained_in_plain_words() {
        let npm = HarnessUpdateMethod::Npm {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        let lines = |text: &str| text.lines().map(String::from).collect::<Vec<_>>();
        let denied = explain_failure(
            "Codex",
            &npm,
            &lines("npm error code EACCES\nnpm error syscall mkdir\nnpm error path /usr/lib/node_modules/@openai"),
        )
        .expect("explained");
        assert!(denied.contains("permission denied"), "{denied}");
        assert!(denied.contains("does not use sudo"), "{denied}");

        let yarn = HarnessUpdateMethod::Yarn {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        let berry = explain_failure(
            "Codex",
            &yarn,
            &lines("Usage Error: Couldn't find a script named \"global\"."),
        )
        .expect("explained");
        assert!(berry.contains("Yarn 2 or later"), "{berry}");
        // The same words from another manager are not about Yarn.
        assert!(explain_failure("Codex", &npm, &lines("Usage Error: nope")).is_none());

        let pnpm = HarnessUpdateMethod::Pnpm {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        let bin = explain_failure(
            "Codex",
            &pnpm,
            &lines(" ERR_PNPM_NO_GLOBAL_BIN_DIR  Unable to find the global bin directory"),
        )
        .expect("explained");
        assert!(bin.contains("pnpm setup"), "{bin}");

        let brew = HarnessUpdateMethod::Homebrew {
            name: "codex".into(),
            cask: true,
            command: String::new(),
        };
        let root = explain_failure(
            "Codex",
            &brew,
            &lines(
                "Error: Running Homebrew as root is extremely dangerous and no longer supported.",
            ),
        )
        .expect("explained");
        assert!(root.contains("root"), "{root}");
        let sudo = explain_failure(
            "Codex",
            &brew,
            &lines("sudo: a terminal is required to read the password; either use the -S option"),
        )
        .expect("explained");
        assert!(sudo.contains("does not use sudo"), "{sudo}");
        let offline =
            explain_failure("Codex", &npm, &lines("npm error code ENOTFOUND")).expect("explained");
        assert!(offline.contains("network"), "{offline}");
        assert!(explain_failure("Codex", &npm, &lines("npm error something new")).is_none());

        // pnpm 11's own words, from its source.
        assert_eq!(
            failure_reason(
                &pnpm,
                &lines(
                    " ERR_PNPM_GLOBAL_BIN_DIR_NOT_IN_PATH  The configured global bin directory \"/home/me/.local/share/pnpm/bin\" is not in PATH"
                )
            ),
            Some(HarnessUpdateReason::PnpmBinNotOnPath)
        );
        assert_eq!(
            failure_reason(
                &pnpm,
                &lines(
                    " ERR_PNPM_NO_MATURE_MATCHING_VERSION  1 version does not meet the minimumReleaseAge constraint:"
                )
            ),
            Some(HarnessUpdateReason::PnpmReleaseAge)
        );
        assert_eq!(
            failure_reason(&npm, &lines("npm error code EACCES")),
            Some(HarnessUpdateReason::PermissionDenied)
        );
    }

    #[test]
    fn a_stalled_download_is_reported_as_a_network_failure() {
        let npm = HarnessUpdateMethod::Npm {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        let brew = HarnessUpdateMethod::Homebrew {
            name: "codex".into(),
            cask: false,
            command: String::new(),
        };
        let lines = |text: &str| vec![text.to_string()];
        for (method, line) in [
            (
                &brew,
                "curl: (28) Operation too slow. Less than 1 bytes/sec transferred the last 120 seconds",
            ),
            (
                &brew,
                "curl: (28) Connection timed out after 30001 milliseconds",
            ),
            (&npm, "npm error code ESOCKETTIMEDOUT"),
            (
                &npm,
                "npm error network timeout at: https://registry.npmjs.org/@openai%2fcodex",
            ),
            (&npm, "npm error code ERR_SOCKET_TIMEOUT"),
            // npm 11's fetcher on a tarball that stopped mid-body.
            (&npm, "npm error code EIDLETIMEOUT"),
            (
                &npm,
                "npm error Idle timeout reached for host `registry.npmjs.org:443`",
            ),
        ] {
            assert_eq!(
                failure_reason(method, &lines(line)),
                Some(HarnessUpdateReason::RegistryUnreachable),
                "{line}"
            );
        }
    }

    #[test]
    fn homebrew_downloads_get_a_stall_limit_unless_the_person_set_their_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let curlrc = homebrew_curlrc(dir.path()).expect("written");
        assert_eq!(curlrc, dir.path().join(HOMEBREW_CURLRC_FILE));
        let text = std::fs::read_to_string(&curlrc).expect("read");
        assert!(text.contains("speed-limit = 1"), "{text}");
        assert!(text.contains("speed-time = 120"), "{text}");
        assert!(text.contains("connect-timeout = 30"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&curlrc)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "owner only: {mode:o}");
        }
        // Written once: a second update finds it as it is.
        assert_eq!(homebrew_curlrc(dir.path()).expect("again"), curlrc);
        // An outdated file is brought up to date.
        std::fs::write(&curlrc, "speed-time = 9999\n").expect("stale");
        homebrew_curlrc(dir.path()).expect("rewritten");
        assert_eq!(
            std::fs::read_to_string(&curlrc).expect("read"),
            HOMEBREW_CURLRC_CONTENTS
        );

        let brew = HarnessUpdateMethod::Homebrew {
            name: "codex".into(),
            cask: false,
            command: String::new(),
        };
        let command = update_command(&brew, Path::new("/opt/homebrew/bin/codex"), None)
            .expect("a brew command");
        let env = |command: &UpdateCommand| {
            command
                .env
                .iter()
                .filter(|(key, _)| key == "HOMEBREW_CURLRC")
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        };
        let limited = with_homebrew_curlrc(command.clone(), &curlrc, None);
        assert_eq!(env(&limited), vec![curlrc.display().to_string()]);
        // The person's own HOMEBREW_CURLRC wins.
        let theirs = with_homebrew_curlrc(
            command.clone(),
            &curlrc,
            Some(std::ffi::OsStr::new("/home/me/.curlrc")),
        );
        assert!(env(&theirs).is_empty());
        // Applied twice, it is still set once.
        assert_eq!(env(&with_homebrew_curlrc(limited, &curlrc, None)).len(), 1);
        // Homebrew reads only an absolute path as a file.
        assert!(env(&with_homebrew_curlrc(command, Path::new("curlrc"), None)).is_empty());
    }

    fn brew_upgrade() -> UpdateCommand {
        let brew = HarnessUpdateMethod::Homebrew {
            name: "codex".into(),
            cask: false,
            command: String::new(),
        };
        update_command(&brew, Path::new("/opt/homebrew/bin/codex"), None).expect("a brew command")
    }

    /// A `HOMEBREW_CURLRC` the person set is checked before anything is
    /// written: rein never overwrites it, even at the path rein would use.
    #[test]
    fn a_curlrc_the_person_set_is_never_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theirs = dir.path().join(HOMEBREW_CURLRC_FILE);
        std::fs::write(&theirs, "proxy = http://their-proxy:3128\n").expect("theirs");
        let command =
            with_homebrew_stall_limit(brew_upgrade(), dir.path(), Some(theirs.as_os_str()))
                .expect("left alone");
        assert!(
            !command.env.iter().any(|(key, _)| key == "HOMEBREW_CURLRC"),
            "{:?}",
            command.env
        );
        assert_eq!(
            std::fs::read_to_string(&theirs).expect("read"),
            "proxy = http://their-proxy:3128\n",
            "the person's file is untouched"
        );

        // Set on the command itself: the same.
        let other = tempfile::tempdir().expect("tempdir");
        let mut set = brew_upgrade();
        set.env
            .push(("HOMEBREW_CURLRC".into(), theirs.display().to_string()));
        let command = with_homebrew_stall_limit(set, other.path(), None).expect("left alone");
        assert_eq!(
            command
                .env
                .iter()
                .filter(|(key, _)| key == "HOMEBREW_CURLRC")
                .count(),
            1
        );
        assert!(
            !other.path().join(HOMEBREW_CURLRC_FILE).exists(),
            "nothing written"
        );

        // Not set: rein's own file, written and named.
        let command = with_homebrew_stall_limit(brew_upgrade(), other.path(), None).expect("set");
        let written = other.path().join(HOMEBREW_CURLRC_FILE);
        assert!(
            command
                .env
                .contains(&("HOMEBREW_CURLRC".to_string(), written.display().to_string())),
            "{:?}",
            command.env
        );
        assert_eq!(
            std::fs::read_to_string(&written).expect("written"),
            HOMEBREW_CURLRC_CONTENTS
        );
    }

    /// A relative data folder (`reind --data-dir data`) still gives Homebrew
    /// its limits: the path is made absolute, which Homebrew reads as a file.
    #[cfg(unix)]
    #[test]
    fn a_relative_data_folder_still_gets_the_stall_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = std::env::current_dir().expect("cwd");
        // The same folder, spelled relative to the current one.
        let ups = cwd.components().count().saturating_sub(1);
        let mut relative = PathBuf::new();
        for _ in 0..ups {
            relative.push("..");
        }
        relative.push(dir.path().strip_prefix("/").expect("absolute"));
        assert!(relative.is_relative());

        let command = with_homebrew_stall_limit(brew_upgrade(), &relative, None).expect("set");
        let value = command
            .env
            .iter()
            .find(|(key, _)| key == "HOMEBREW_CURLRC")
            .map(|(_, value)| PathBuf::from(value))
            .expect("the stall limit is not silently dropped");
        assert!(value.is_absolute(), "{}", value.display());
        assert_eq!(
            std::fs::canonicalize(&value).expect("exists"),
            std::fs::canonicalize(dir.path().join(HOMEBREW_CURLRC_FILE)).expect("written")
        );
    }

    #[test]
    fn an_unrecognised_install_uses_the_clis_own_updater() {
        let host = Host::new();
        let path = Path::new("/usr/local/bin/codex");
        assert_eq!(
            host.method(HarnessKind::Codex, path, "0.172.0"),
            self_update(path, "update")
        );
    }

    #[test]
    fn package_managers_run_from_beside_the_cli() {
        let host = Host::new();
        let codex = host.file("nvm/versions/node/v24/bin/codex");
        let npm = host.file("nvm/versions/node/v24/bin/npm");
        let method = HarnessUpdateMethod::Npm {
            package: "@openai/codex".into(),
            command: String::new(),
        };
        let expected_args = vec![
            "i".to_string(),
            "-g".to_string(),
            "@openai/codex@latest".to_string(),
        ];
        let argv = |install: &Path| {
            update_command(&method, install, None).map(|command| (command.program, command.args))
        };
        if cfg!(unix) {
            assert_eq!(
                argv(&codex),
                Some((npm.display().to_string(), expected_args.clone()))
            );
        }
        // Nothing beside it: the one on PATH.
        assert_eq!(
            argv(Path::new("/nowhere/codex")),
            Some(("npm".to_string(), expected_args))
        );
    }

    #[test]
    fn opencode_2_is_checked_against_its_current_package() {
        // `opencode-ai` froze at 1.19.6 while 2.x shipped as `@opencode/cli`:
        // comparing a 2.x install with it reported "up to date" forever.
        for installed in [Some("2.0.23"), Some("2.4.3"), Some("garbage"), None] {
            assert_eq!(
                registry_package(HarnessKind::Opencode, installed),
                Some("@opencode/cli"),
                "{installed:?}"
            );
        }
        assert_eq!(
            registry_package(HarnessKind::Opencode, Some("1.19.2")),
            Some("opencode-ai")
        );
        assert_eq!(
            registry_package(HarnessKind::Codex, Some("1.0.0")),
            Some("@openai/codex")
        );
        assert_eq!(
            registry_package(HarnessKind::Antigravity, Some("1.5.8")),
            None
        );
    }

    #[test]
    fn antigravity_has_no_update_source() {
        assert_eq!(
            detect_update_method(
                HarnessKind::Antigravity,
                Path::new("/usr/local/bin/agy"),
                None
            ),
            HarnessUpdateMethod::Unavailable
        );
        assert_eq!(npm_package(HarnessKind::Antigravity), None);
    }

    #[test]
    fn update_commands_pass_arguments_as_an_array() {
        assert_eq!(
            update_command(
                &HarnessUpdateMethod::Npm {
                    package: "@opencode/cli".into(),
                    command: String::new(),
                },
                Path::new("/nowhere/opencode"),
                Some("2.4.3"),
            )
            .map(|command| (command.program, command.args)),
            Some((
                "npm".to_string(),
                vec![
                    "i".to_string(),
                    "-g".to_string(),
                    "@opencode/cli@latest".to_string()
                ]
            ))
        );
        assert_eq!(
            update_command(
                &HarnessUpdateMethod::Manual {
                    command: "npm i -g @openai/codex@latest".into(),
                    reason: None,
                },
                Path::new("/nowhere/codex"),
                None,
            ),
            None
        );
        assert_eq!(
            update_command(
                &HarnessUpdateMethod::Unavailable,
                Path::new("/nowhere/agy"),
                None
            ),
            None
        );
    }

    #[test]
    fn parses_a_registry_document() {
        assert_eq!(
            parse_registry_latest(r#"{"name":"@opencode/cli","version":"2.2.7"}"#).as_deref(),
            Some("2.2.7")
        );
        assert_eq!(
            parse_registry_latest(r#"{"dist-tags":{"latest":"2.2.7"}}"#),
            None
        );
        assert_eq!(parse_registry_latest("not json"), None);
        assert_eq!(parse_registry_latest(""), None);
    }

    /// An install dropped before it ends (the daemon's time limit) takes
    /// everything it started with it, not only the package manager.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_update_ends_its_whole_tree() {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = lines.clone();
        let on_line = move |line: UpdateLine| seen.lock().expect("lines").push(line.text);
        let args = vec!["-c".to_string(), "sleep 30 & echo $!; wait".to_string()];
        let command = UpdateCommand::new("sh".to_string(), args);
        let run = ProcessUpdateRunner.run(&command, &on_line);
        let outcome = tokio::time::timeout(Duration::from_millis(500), run).await;
        assert!(outcome.is_err(), "the run should still be going");
        let grandchild: i32 = lines.lock().expect("lines")[0]
            .trim()
            .parse()
            .expect("sleep's pid");
        for _ in 0..100 {
            if !alive(grandchild) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the install's child {grandchild} outlived the dropped run");
    }
}
