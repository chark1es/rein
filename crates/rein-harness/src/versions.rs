//! Harness CLI versions, install detection and update execution.
//!
//! The four harness CLIs are npm-distributed tools with three different update
//! paths, so the daemon needs three facts per installation: the version the CLI
//! reports, the version the registry publishes, and *how* the copy on this host
//! was installed. Detection is deliberately conservative — anything that looks
//! like Homebrew or a system package is reported as a command to run by hand
//! rather than updated behind the user's back (ADR-043).
//!
//! Everything here is pure or injectable: [`RegistryClient`] and
//! [`UpdateRunner`] are seams so tests never touch the network or a real global
//! CLI. The process runner uses no shell and passes arguments as an array.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use rein_protocol::{HarnessKind, HarnessOutputStream, HarnessUpdateMethod};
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

/// The last install each harness's session start found.
static START_DETECTIONS: std::sync::Mutex<
    Vec<(HarnessKind, std::time::Instant, crate::HarnessInstall)>,
> = std::sync::Mutex::new(Vec::new());

/// The install a session start uses: `explicit` when the adapter was given
/// one, else the one found within [`START_DETECT_TTL`] whose binary is still
/// there, else `detect` run now on a blocking thread, never on the async
/// workers it would stall for up to [`VERSION_TIMEOUT`] per candidate.
/// Only a found install is remembered; a missing CLI is looked for again.
pub async fn detect_for_start(
    kind: HarnessKind,
    explicit: Option<crate::HarnessInstall>,
    detect: fn() -> Option<crate::HarnessInstall>,
) -> Option<crate::HarnessInstall> {
    if explicit.is_some() {
        return explicit;
    }
    let lock = || {
        START_DETECTIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    let remembered = lock()
        .iter()
        .find(|(cached, at, _)| *cached == kind && at.elapsed() < START_DETECT_TTL)
        .map(|(_, _, install)| install.clone());
    if let Some(install) = remembered {
        let path = install.path.clone();
        let present = tokio::task::spawn_blocking(move || path.is_file())
            .await
            .unwrap_or(false);
        if present {
            return Some(install);
        }
    }
    let found = tokio::task::spawn_blocking(detect).await.ok().flatten();
    let mut cache = lock();
    cache.retain(|(cached, _, _)| *cached != kind);
    if let Some(install) = &found {
        cache.push((kind, std::time::Instant::now(), install.clone()));
    }
    found
}

/// Forgets every install a session start remembered (an update just ran).
pub fn forget_start_detections() {
    START_DETECTIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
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
    let mut timed_out = false;
    for path in candidates {
        if !path.is_file() {
            continue;
        }
        match probe(&path) {
            Ok(Some(version)) => {
                return crate::Detection::Installed(crate::HarnessInstall { path, version });
            }
            Err(VersionError::TimedOut) => timed_out = true,
            Ok(None) | Err(VersionError::NotStarted) => {}
        }
    }
    if timed_out {
        crate::Detection::TimedOut
    } else {
        crate::Detection::Missing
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
        }
    }
}

/// Who owns one installed copy of a harness CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
enum InstallOwner {
    Bun,
    Npm,
    Pnpm,
    Yarn,
    /// Homebrew, with the formula or cask name when the path names it.
    Homebrew(Option<String>),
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
            return InstallOwner::Homebrew(parts.get(index + 1).cloned());
        }
    }
    let path_text = path.to_string_lossy();
    if [
        "/opt/homebrew/",
        "/home/linuxbrew/.linuxbrew/",
        "/usr/local/Homebrew/",
    ]
    .iter()
    .any(|prefix| path_text.starts_with(prefix))
    {
        return InstallOwner::Homebrew(None);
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

    InstallOwner::SelfManaged
}

/// Decide how one detected CLI would be updated.
///
/// Whoever installed the copy updates it: bun and npm installs reinstall
/// through that package manager, pnpm, yarn and Homebrew installs get the
/// command to run by hand, and everything else (Claude's native build,
/// OpenCode's `curl` install, Codex's standalone installer) uses the CLI's own
/// updater. A CLI without one falls back to a command to run by hand.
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
        InstallOwner::Pnpm => HarnessUpdateMethod::Manual {
            command: format!("pnpm add -g {package}@latest"),
        },
        InstallOwner::Yarn => HarnessUpdateMethod::Manual {
            command: format!("yarn global add {package}@latest"),
        },
        InstallOwner::Homebrew(name) => HarnessUpdateMethod::Manual {
            command: format!(
                "brew upgrade {}",
                name.as_deref().unwrap_or(brew_name(kind))
            ),
        },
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
            // A distro package or a manual copy: name the command but never
            // run it.
            None => HarnessUpdateMethod::Manual {
                command: format!("npm i -g {package}@latest"),
            },
        },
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

/// The exact argv rein would run for one method, or `None` when it must not run
/// anything (manual and unknown methods).
///
/// `install` is the CLI's path; package managers are taken from beside it when
/// one is there.
pub fn update_command(
    method: &HarnessUpdateMethod,
    install: &Path,
) -> Option<(String, Vec<String>)> {
    match method {
        HarnessUpdateMethod::SelfUpdate { program, args, .. } => {
            Some((program.clone(), args.clone()))
        }
        HarnessUpdateMethod::Npm { package, .. } => Some((
            sibling_program(install, "npm"),
            vec![
                "i".to_string(),
                "-g".to_string(),
                format!("{package}@latest"),
            ],
        )),
        HarnessUpdateMethod::Bun { package, .. } => Some((
            sibling_program(install, "bun"),
            vec![
                "add".to_string(),
                "-g".to_string(),
                format!("{package}@latest"),
            ],
        )),
        HarnessUpdateMethod::Manual { .. } | HarnessUpdateMethod::Unavailable => None,
    }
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
    /// Runs `program` with `args` and calls `on_line` for every output line.
    ///
    /// Returns the process exit code. An unspawnable program is an error, never
    /// a silent success.
    async fn run(
        &self,
        program: &str,
        args: &[String],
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
        program: &str,
        args: &[String],
        on_line: &(dyn Fn(UpdateLine) + Send + Sync),
    ) -> Result<i32, String> {
        let mut command = std::process::Command::new(program);
        command
            .args(args)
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

    /// A session start probes `--version` once per TTL, not on every start,
    /// and never trusts a remembered binary that is gone.
    #[tokio::test]
    async fn a_session_start_reuses_its_detection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        static BINARY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        fn detect() -> Option<crate::HarnessInstall> {
            PROBES.fetch_add(1, Ordering::SeqCst);
            let path = BINARY.lock().unwrap().clone()?;
            path.is_file().then(|| crate::HarnessInstall {
                path,
                version: "1.0.0".into(),
            })
        }
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agent");
        std::fs::write(&binary, "").unwrap();
        *BINARY.lock().unwrap() = Some(binary.clone());
        // `Acp` has no built-in adapter, so no other test shares this slot.
        let kind = HarnessKind::Acp;
        for _ in 0..5 {
            let install = detect_for_start(kind, None, detect).await.expect("found");
            assert_eq!(install.path, binary);
        }
        assert_eq!(PROBES.load(Ordering::SeqCst), 1, "five starts, one probe");

        std::fs::remove_file(&binary).unwrap();
        assert!(detect_for_start(kind, None, detect).await.is_none());
        assert!(detect_for_start(kind, None, detect).await.is_none());
        assert_eq!(
            PROBES.load(Ordering::SeqCst),
            3,
            "a missing CLI is looked for again"
        );

        let explicit = crate::HarnessInstall {
            path: dir.path().join("given"),
            version: "2".into(),
        };
        assert_eq!(
            detect_for_start(kind, Some(explicit.clone()), detect).await,
            Some(explicit)
        );
        assert_eq!(PROBES.load(Ordering::SeqCst), 3);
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

    #[test]
    fn pnpm_and_yarn_installs_name_their_own_command() {
        let host = Host::new();
        let pnpm = host.file("home/.local/share/pnpm/codex");
        assert_eq!(
            host.method(HarnessKind::Codex, &pnpm, "0.168.0"),
            HarnessUpdateMethod::Manual {
                command: "pnpm add -g @openai/codex@latest".into(),
            }
        );
        let pnpm_store = host.file(
            "home/.local/share/pnpm/global/5/node_modules/.pnpm/x/node_modules/@opencode/cli/bin/opencode",
        );
        assert_eq!(
            host.method(HarnessKind::Opencode, &pnpm_store, "2.4.3"),
            HarnessUpdateMethod::Manual {
                command: "pnpm add -g @opencode/cli@latest".into(),
            }
        );
        let yarn =
            host.file("home/.config/yarn/global/node_modules/@anthropic-ai/claude-code/cli.js");
        assert_eq!(
            host.method(HarnessKind::ClaudeCode, &yarn, "2.1.0"),
            HarnessUpdateMethod::Manual {
                command: "yarn global add @anthropic-ai/claude-code@latest".into(),
            }
        );
    }

    #[test]
    fn homebrew_installs_name_the_formula_or_cask() {
        let host = Host::new();
        let cask = host.file("opt/homebrew/Caskroom/codex/0.172.0/codex");
        assert_eq!(
            host.method(HarnessKind::Codex, &cask, "0.172.0"),
            HarnessUpdateMethod::Manual {
                command: "brew upgrade codex".into(),
            }
        );
        let formula = host.file("usr/local/Cellar/opencode/2.4.3/bin/opencode");
        assert_eq!(
            host.method(HarnessKind::Opencode, &formula, "2.4.3"),
            HarnessUpdateMethod::Manual {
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
            HarnessUpdateMethod::Manual {
                command: "brew upgrade claude-code".into(),
            }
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
        if cfg!(unix) {
            assert_eq!(
                update_command(&method, &codex),
                Some((npm.display().to_string(), expected_args.clone()))
            );
        }
        // Nothing beside it: the one on PATH.
        assert_eq!(
            update_command(&method, Path::new("/nowhere/codex")),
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
            ),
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
                },
                Path::new("/nowhere/codex"),
            ),
            None
        );
        assert_eq!(
            update_command(&HarnessUpdateMethod::Unavailable, Path::new("/nowhere/agy")),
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
        let run = ProcessUpdateRunner.run("sh", &args, &on_line);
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
