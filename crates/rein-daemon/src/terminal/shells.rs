//! Shell detection for the terminal picker (ADR-063).
//!
//! The daemon reports the shells installed on its host so a client can open a
//! terminal in one of them. The host default (what `TerminalOpen` spawns when
//! `shell` is `None`) comes first with `default` set; every other shell
//! follows once, deduplicated by executable and by display name.
//!
//! Detection is split into pure functions that take their inputs (file
//! contents, environment values, an `exists` predicate) so both the Unix and
//! the Windows rules are unit tested on any platform. Only [`detect`] and its
//! `cfg` helpers touch the real system, and they never block the runtime.

use std::collections::HashSet;

use rein_protocol::TerminalShell;

/// A shell the host could run, before the default is chosen and duplicates
/// are dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Display name.
    pub name: String,
    /// Executable path.
    pub path: String,
    /// Arguments for the executable.
    pub args: Vec<String>,
}

impl Candidate {
    fn new(name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            args: Vec::new(),
        }
    }

    fn with_args(mut self, args: &[&str]) -> Self {
        self.args = args.iter().map(|arg| (*arg).to_owned()).collect();
        self
    }
}

/// Shells offered when they are on `PATH` but missing from `/etc/shells`.
const UNIX_PATH_SHELLS: [&str; 4] = ["fish", "nu", "pwsh", "xonsh"];

/// `/etc/shells` entries that are not a plain interactive shell: login
/// refusers, the restricted bash, git's command-only shell, and terminal
/// multiplexers that Debian registers there.
const NOT_SHELLS: [&str; 6] = ["nologin", "false", "rbash", "git-shell", "tmux", "screen"];

/// The short name of a shell executable: its file name without a trailing
/// `.exe`, for both `/` and `\` separated paths.
pub fn shell_name(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    let name = if lower.ends_with(".exe") && base.len() > 4 {
        &base[..base.len() - 4]
    } else {
        base
    };
    if name.is_empty() {
        path.trim().to_owned()
    } else {
        name.to_owned()
    }
}

/// A stable id for a display name: lowercase ASCII words joined by `-`.
pub fn slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            out.push(character.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "shell".to_owned()
    } else {
        out
    }
}

/// Paths listed in an `/etc/shells` file, in order, without comments, blank
/// lines, relative entries or the [`NOT_SHELLS`] entries.
pub fn parse_etc_shells(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| line.starts_with('/'))
        .filter(|line| !NOT_SHELLS.contains(&shell_name(line).as_str()))
        .map(ToOwned::to_owned)
        .collect()
}

/// Unix candidates: `/etc/shells` entries that exist, then the extra shells
/// found on `PATH`. Each is named after its executable.
///
/// A `PATH` hit under a relative entry (`./bin`) is made absolute against
/// `cwd`, the daemon's working directory, because the terminal starts in
/// another directory; it is not canonicalised, so the name it runs under is
/// kept. With no `cwd` such a hit is dropped.
pub fn unix_candidates(
    etc_shells: &str,
    cwd: Option<&str>,
    exists: impl Fn(&str) -> bool,
    on_path: impl Fn(&str) -> Option<String>,
) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = parse_etc_shells(etc_shells)
        .into_iter()
        .filter(|path| exists(path))
        .map(|path| Candidate::new(shell_name(&path), path))
        .collect();
    for binary in UNIX_PATH_SHELLS {
        if let Some(path) = on_path(binary).and_then(|path| unix_absolute(&path, cwd)) {
            candidates.push(Candidate::new(shell_name(&path), path));
        }
    }
    candidates
}

/// `path` joined onto `cwd` when it is relative, without its `.` parts;
/// `None` when it is relative and `cwd` is unknown or relative.
fn unix_absolute(path: &str, cwd: Option<&str>) -> Option<String> {
    if path.starts_with('/') {
        return Some(path.to_owned());
    }
    let cwd = cwd.filter(|cwd| cwd.starts_with('/'))?;
    let mut joined = cwd.trim_end_matches('/').to_owned();
    for part in path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
    {
        joined.push('/');
        joined.push_str(part);
    }
    Some(joined)
}

/// The Windows environment values detection reads.
#[derive(Clone, Debug, Default)]
pub struct WindowsEnv {
    /// `%ComSpec%`.
    pub comspec: Option<String>,
    /// `%SystemRoot%`.
    pub system_root: Option<String>,
    /// `%ProgramFiles%`.
    pub program_files: Option<String>,
    /// `%ProgramFiles(x86)%`.
    pub program_files_x86: Option<String>,
    /// `%LOCALAPPDATA%`, where Git's per-user installer puts `Programs\Git`.
    pub local_app_data: Option<String>,
    /// `%USERPROFILE%`, whose `scoop` folder is Scoop's default root.
    pub user_profile: Option<String>,
    /// `%SCOOP%`, Scoop's root when it was installed elsewhere.
    pub scoop: Option<String>,
    /// The `PATH` directories, in order. `pwsh.exe` is looked up there, and
    /// `git.exe`, which locates a Git for Windows install in any folder.
    pub path: Vec<String>,
}

/// The first `dir\file` that exists, for an exact file name such as
/// `pwsh.exe`, in `PATH` order.
///
/// Unlike a `PATHEXT` lookup, a `pwsh.cmd` or `git.cmd` wrapper never
/// matches: a batch file cannot be a PTY's process without `cmd`. Relative
/// directories are skipped, since the terminal starts in another folder.
pub fn find_on_windows_path(
    dirs: &[String],
    file: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    windows_path_hits(dirs, file, exists).next()
}

/// Every `dir\file` that exists along `PATH`, in order, under the same
/// rules as [`find_on_windows_path`].
fn windows_path_hits<'a>(
    dirs: &'a [String],
    file: &'a str,
    exists: impl Fn(&str) -> bool + 'a,
) -> impl Iterator<Item = String> + 'a {
    dirs.iter()
        .map(|dir| dir.trim().trim_matches('"'))
        .filter(|dir| is_windows_absolute(dir))
        .map(move |dir| win_join(dir, &[file]))
        .filter(move |path| exists(path))
}

/// Whether `path` is `X:\...` or a `\\server\share` path.
fn is_windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    drive || path.starts_with(r"\\") || path.starts_with("//")
}

/// Where `wsl.exe` lives for `env`, when `%SystemRoot%` is known.
pub fn wsl_path(env: &WindowsEnv) -> Option<String> {
    env.system_root
        .as_deref()
        .map(|root| win_join(root, &["System32", "wsl.exe"]))
}

/// Windows candidates: Command Prompt, Windows PowerShell, PowerShell 7, Git
/// Bash and WSL, each only when its executable exists.
///
/// `wsl_distros` is `Some` with the distro names (see [`wsl_distros`]), or
/// `None` when listing timed out; a slow listing still offers a plain `WSL`
/// entry if `wsl.exe` exists.
pub fn windows_candidates(
    env: &WindowsEnv,
    exists: impl Fn(&str) -> bool,
    wsl_distros: Option<&[String]>,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let non_empty = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    let system_root = non_empty(&env.system_root);
    let program_files = non_empty(&env.program_files);

    let cmd = non_empty(&env.comspec).or_else(|| {
        system_root
            .as_deref()
            .map(|root| win_join(root, &["System32", "cmd.exe"]))
    });
    if let Some(cmd) = cmd.filter(|path| exists(path)) {
        candidates.push(Candidate::new("cmd", cmd));
    }

    if let Some(root) = system_root.as_deref() {
        let powershell = win_join(
            root,
            &["System32", "WindowsPowerShell", "v1.0", "powershell.exe"],
        );
        if exists(&powershell) {
            candidates.push(Candidate::new("PowerShell", powershell));
        }
    }

    let pwsh = find_on_windows_path(&env.path, "pwsh.exe", &exists).or_else(|| {
        program_files
            .as_deref()
            .map(|dir| win_join(dir, &["PowerShell", "7", "pwsh.exe"]))
            .filter(|path| exists(path))
    });
    if let Some(pwsh) = pwsh {
        candidates.push(Candidate::new("PowerShell 7", pwsh));
    }

    if let Some(bash) = git_bash_paths(env, &exists)
        .into_iter()
        .find(|path| !is_wsl_bash(path) && exists(path))
    {
        candidates.push(Candidate::new("Git Bash", bash).with_args(&["--login", "-i"]));
    }

    // Nushell, named as on Unix; only the exact `nu.exe` (see above).
    if let Some(nu) = find_on_windows_path(&env.path, "nu.exe", &exists) {
        candidates.push(Candidate::new("nu", nu));
    }

    if let Some(wsl) = wsl_path(env).filter(|path| exists(path)) {
        match wsl_distros {
            Some(distros) => {
                for distro in distros {
                    candidates.push(
                        Candidate::new(format!("{distro} (WSL)"), wsl.clone())
                            .with_args(&["-d", distro.as_str()]),
                    );
                }
            }
            None => candidates.push(Candidate::new("WSL", wsl)),
        }
    }
    candidates
}

/// Where Git Bash may be, most specific first: the installs that own a
/// `git.exe` on `PATH`, in `PATH` order (every one, since a shim such as
/// Scoop's `shims\git.exe` names no install), then the machine-wide installs,
/// then the per-user one, then Scoop's `apps\git\current` and
/// `apps\git-with-openssh\current` (under `%SCOOP%`, then
/// `%USERPROFILE%\scoop`). The caller takes the first that exists.
fn git_bash_paths(env: &WindowsEnv, exists: impl Fn(&str) -> bool) -> Vec<String> {
    let non_empty = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    let mut paths: Vec<String> = windows_path_hits(&env.path, "git.exe", exists)
        .filter_map(|git| git_root(&git))
        .map(|root| win_join(&root, &["bin", "bash.exe"]))
        .collect();
    for dir in [&env.program_files, &env.program_files_x86]
        .into_iter()
        .filter_map(non_empty)
    {
        paths.push(win_join(&dir, &["Git", "bin", "bash.exe"]));
    }
    if let Some(dir) = non_empty(&env.local_app_data) {
        paths.push(win_join(&dir, &["Programs", "Git", "bin", "bash.exe"]));
    }
    let scoop_roots = [
        non_empty(&env.scoop),
        non_empty(&env.user_profile).map(|dir| win_join(&dir, &["scoop"])),
    ];
    for root in scoop_roots.into_iter().flatten() {
        for app in ["git", "git-with-openssh"] {
            paths.push(win_join(
                &root,
                &["apps", app, "current", "bin", "bash.exe"],
            ));
        }
    }
    paths
}

/// The Git for Windows root that holds `git`, when it sits where that
/// installer puts it: `<root>\cmd\git.exe`, `<root>\bin\git.exe` or
/// `<root>\mingw64\bin\git.exe`.
fn git_root(git: &str) -> Option<String> {
    let normalized = git.trim().replace('/', "\\");
    let mut parts: Vec<&str> = normalized.split('\\').collect();
    if !parts.pop()?.eq_ignore_ascii_case("git.exe") {
        return None;
    }
    let dir = parts.pop()?;
    if dir.eq_ignore_ascii_case("bin")
        && parts
            .last()
            .is_some_and(|parent| parent.eq_ignore_ascii_case("mingw64"))
    {
        parts.pop();
    } else if !dir.eq_ignore_ascii_case("cmd") && !dir.eq_ignore_ascii_case("bin") {
        return None;
    }
    let root = parts.join("\\");
    (!root.is_empty()).then_some(root)
}

/// Whether `path` is `System32\bash.exe`, the WSL launcher rather than Git
/// Bash.
fn is_wsl_bash(path: &str) -> bool {
    windows_path_key(path).ends_with("\\system32\\bash.exe")
}

/// How a `wsl.exe -l -q` run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WslListing {
    /// It did not answer in time; a cold WSL VM can be slow to start.
    TimedOut,
    /// It could not be started.
    Failed,
    /// It exited.
    Exited {
        /// Whether it exited with status 0.
        success: bool,
        /// What it wrote to stdout.
        stdout: Vec<u8>,
    },
}

/// The distros a listing offers, or `None` when the listing timed out and a
/// plain `WSL` entry stands in for them.
///
/// A listing that fails or exits non-zero (no distro installed, or the WSL
/// feature off) offers nothing: a plain `WSL` entry would only open an error.
pub fn wsl_distros(listing: WslListing) -> Option<Vec<String>> {
    match listing {
        WslListing::TimedOut => None,
        WslListing::Failed | WslListing::Exited { success: false, .. } => Some(Vec::new()),
        WslListing::Exited {
            success: true,
            stdout,
        } => Some(decode_wsl_list(&stdout)),
    }
}

/// Distro names from `wsl.exe -l -q` output.
///
/// `wsl.exe` writes UTF-16LE (with or without a BOM) unless `WSL_UTF8` is
/// set, in which case it writes UTF-8; both are accepted. Blank lines, NULs
/// and Docker Desktop's internal distros are dropped.
pub fn decode_wsl_list(bytes: &[u8]) -> Vec<String> {
    let text = if looks_like_utf16(bytes) {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.split(['\r', '\n'])
        .map(|line| line.replace(['\u{feff}', '\0'], "").trim().to_owned())
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with("docker-desktop"))
        .collect()
}

fn looks_like_utf16(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xfe]) || bytes.iter().skip(1).step_by(2).any(|byte| *byte == 0)
}

/// Joins Windows path segments onto `root` with `\`.
fn win_join(root: &str, segments: &[&str]) -> String {
    let mut path = root.trim_end_matches(['\\', '/']).to_owned();
    for segment in segments {
        path.push('\\');
        path.push_str(segment);
    }
    path
}

/// A case-insensitive key for a Windows path, so `C:\WINDOWS\system32` and
/// `c:/Windows/System32` compare equal.
pub fn windows_path_key(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}

/// Puts the default first and drops duplicates.
///
/// The default entry keeps `default_path` (what `TerminalOpen` spawns with no
/// `shell`) and no arguments. When an argument-less candidate is the same
/// invocation (by `canonical` path and its own file name, or by file name
/// alone when the default is a bare command like `pwsh`) the default borrows
/// its display name.
///
/// A later entry is a duplicate when it runs the same file under the same
/// name with the same arguments as one already offered, or when its display
/// name was already offered. The file name is part of the key because shells
/// change behaviour by `argv[0]`: `/bin/sh` and `/usr/bin/dash` can be one
/// file yet both are listed, while `/bin/bash` and `/usr/bin/bash` collapse.
pub fn finish(
    default_path: &str,
    candidates: Vec<Candidate>,
    canonical: impl Fn(&str) -> String,
) -> Vec<TerminalShell> {
    let invocation = |path: &str, args: &[String]| {
        (
            canonical(path),
            shell_name(path).to_lowercase(),
            args.to_vec(),
        )
    };
    let default_key = invocation(default_path, &[]);
    let bare = !default_path.contains(['/', '\\']);
    let default_name = shell_name(default_path);
    let matched = candidates.iter().find(|candidate| {
        candidate.args.is_empty()
            && (invocation(&candidate.path, &[]) == default_key
                || (bare && shell_name(&candidate.path).eq_ignore_ascii_case(&default_name)))
    });
    let mut ordered = vec![Candidate {
        name: matched.map_or(default_name, |candidate| candidate.name.clone()),
        path: default_path.to_owned(),
        args: Vec::new(),
    }];
    let matched_key = matched.map(|candidate| invocation(&candidate.path, &candidate.args));
    ordered.extend(candidates);

    let mut seen_invocations = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut shells = Vec::new();
    for (index, candidate) in ordered.into_iter().enumerate() {
        let key = invocation(&candidate.path, &candidate.args);
        let name_key = candidate.name.to_lowercase();
        let is_default_twin = index > 0 && matched_key.as_ref() == Some(&key);
        if is_default_twin || !seen_invocations.insert(key) || !seen_names.insert(name_key) {
            continue;
        }
        let base = slug(&candidate.name);
        let mut id = base.clone();
        let mut suffix = 2;
        while !seen_ids.insert(id.clone()) {
            id = format!("{base}-{suffix}");
            suffix += 1;
        }
        shells.push(TerminalShell {
            id,
            name: candidate.name,
            path: candidate.path,
            args: candidate.args,
            default: index == 0,
        });
    }
    shells
}

/// Shells installed on this host, default first.
pub async fn detect() -> Vec<TerminalShell> {
    let default = super::default_shell();
    #[cfg(windows)]
    let wsl = windows::list_wsl_distros().await;
    let fallback = default.clone();
    let detected = tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            windows::detect_blocking(&default, wsl)
        }
        #[cfg(not(windows))]
        {
            unix::detect_blocking(&default)
        }
    })
    .await;
    detected.unwrap_or_else(|_| finish(&fallback, Vec::new(), ToOwned::to_owned))
}

/// The platform a shell's startup arguments are chosen for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// macOS.
    MacOs,
    /// Linux and other Unix hosts.
    OtherUnix,
    /// Windows.
    Windows,
}

impl Platform {
    /// The platform this daemon runs on.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::OtherUnix
        }
    }
}

/// The PowerShell statement that switches an interactive session to UTF-8.
///
/// A console starts with the OEM code page, so UTF-8 that PowerShell captures
/// from a native command (`$log = git log`) becomes mojibake (t3code #37376).
/// The encoding has no byte-order mark, which a native command would read as
/// part of its input.
const POWERSHELL_UTF8: &str = "[Console]::InputEncoding=[Console]::OutputEncoding=\
                               [Text.UTF8Encoding]::new($false);\
                               $OutputEncoding=[Console]::OutputEncoding";

/// Arguments for an interactive terminal of `shell` when the request names
/// none, so it starts the way the platform's own terminal starts it.
///
/// - macOS: bash and zsh start as login shells, as Terminal.app starts them,
///   so `~/.bash_profile` or `~/.zprofile` (Homebrew's `brew shellenv`, the
///   user's `PATH` and prompt) are read (t3code #22295).
/// - Windows: PowerShell and cmd switch the console to UTF-8 first
///   (t3code #37376); cmd with `chcp 65001`.
///
/// A request with its own arguments (a project action's command, or a shell
/// the picker lists with arguments, like Git Bash or a WSL distro) is used as
/// it is, so this applies only when the list is empty.
pub fn interactive_args(shell: &str, platform: Platform) -> Vec<String> {
    let name = shell_name(shell).to_ascii_lowercase();
    let owned = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect();
    match (platform, name.as_str()) {
        (Platform::MacOs, "bash" | "zsh") => owned(&["-l"]),
        (Platform::Windows, "powershell" | "pwsh") => {
            owned(&["-NoLogo", "-NoExit", "-Command", POWERSHELL_UTF8])
        }
        // Separate words with no space or quote, so the PTY never quotes
        // them and cmd's own quote rules never apply.
        (Platform::Windows, "cmd") => owned(&["/K", "chcp", "65001>nul"]),
        _ => Vec::new(),
    }
}

#[cfg(not(windows))]
mod unix {
    use std::path::Path;

    use super::{finish, unix_candidates};
    use rein_protocol::TerminalShell;

    pub(super) fn detect_blocking(default: &str) -> Vec<TerminalShell> {
        let etc_shells = std::fs::read_to_string("/etc/shells").unwrap_or_default();
        let cwd = std::env::current_dir()
            .ok()
            .map(|dir| dir.to_string_lossy().into_owned());
        let candidates = unix_candidates(&etc_shells, cwd.as_deref(), is_executable, |binary| {
            crate::doctor::find_in_path(binary).map(|path| path.to_string_lossy().into_owned())
        });
        finish(default, candidates, |path| {
            std::fs::canonicalize(path)
                .map(|resolved| resolved.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path.to_owned())
        })
    }

    fn is_executable(path: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(Path::new(path))
            .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
}

#[cfg(windows)]
mod windows {
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use super::{
        WindowsEnv, WslListing, finish, windows_candidates, windows_path_key, wsl_distros,
    };
    use rein_protocol::TerminalShell;

    /// How long `wsl.exe -l -q` may take before the entry falls back to a
    /// plain `WSL` item; a cold WSL VM can be slow to answer.
    const WSL_LIST_TIMEOUT: Duration = Duration::from_secs(2);

    /// Keeps `wsl.exe` from flashing a console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn env() -> WindowsEnv {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        WindowsEnv {
            comspec: var("ComSpec"),
            system_root: var("SystemRoot"),
            program_files: var("ProgramFiles"),
            program_files_x86: var("ProgramFiles(x86)"),
            local_app_data: var("LOCALAPPDATA"),
            user_profile: var("USERPROFILE"),
            scoop: var("SCOOP"),
            path: std::env::var_os("PATH")
                .map(|path| {
                    std::env::split_paths(&path)
                        .map(|dir| dir.to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Distro names, or `None` when `wsl.exe` is missing or too slow (see
    /// [`wsl_distros`]).
    pub(super) async fn list_wsl_distros() -> Option<Vec<String>> {
        let wsl = super::wsl_path(&env())?;
        if !Path::new(&wsl).is_file() {
            return None;
        }
        let mut command = tokio::process::Command::new(&wsl);
        command
            .args(["-l", "-q"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW);
        let listing = match tokio::time::timeout(WSL_LIST_TIMEOUT, command.output()).await {
            Err(_) => WslListing::TimedOut,
            Ok(Err(_)) => WslListing::Failed,
            Ok(Ok(output)) => WslListing::Exited {
                success: output.status.success(),
                stdout: output.stdout,
            },
        };
        wsl_distros(listing)
    }

    pub(super) fn detect_blocking(default: &str, wsl: Option<Vec<String>>) -> Vec<TerminalShell> {
        let candidates =
            windows_candidates(&env(), |path| Path::new(path).is_file(), wsl.as_deref());
        finish(default, candidates, windows_path_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(shells: &[TerminalShell]) -> Vec<&str> {
        shells.iter().map(|shell| shell.name.as_str()).collect()
    }

    #[test]
    fn shell_name_handles_both_separators_and_exe() {
        assert_eq!(shell_name("/bin/zsh"), "zsh");
        assert_eq!(shell_name(r"C:\WINDOWS\system32\cmd.exe"), "cmd");
        assert_eq!(shell_name("pwsh.EXE"), "pwsh");
        assert_eq!(shell_name("/usr/local/bin/fish"), "fish");
        assert_eq!(shell_name("bash"), "bash");
    }

    #[test]
    fn slug_is_stable_and_ascii() {
        assert_eq!(slug("Ubuntu-22.04 (WSL)"), "ubuntu-22-04-wsl");
        assert_eq!(slug("PowerShell 7"), "powershell-7");
        assert_eq!(slug("zsh"), "zsh");
        assert_eq!(slug("()"), "shell");
    }

    #[test]
    fn etc_shells_skips_comments_blanks_and_placeholders() {
        let contents = "# /etc/shells: valid login shells\n\n/bin/sh\n/bin/bash  # trailing\n\
                        /usr/bin/bash\n/usr/sbin/nologin\n/bin/false\nrelative/zsh\n  /bin/zsh\n\
                        /bin/rbash\n/usr/bin/tmux\n/usr/bin/screen\n/usr/bin/git-shell\n";
        assert_eq!(
            parse_etc_shells(contents),
            vec!["/bin/sh", "/bin/bash", "/usr/bin/bash", "/bin/zsh"]
        );
    }

    #[test]
    fn unix_candidates_skip_missing_and_add_path_shells() {
        let contents = "/bin/sh\n/bin/bash\n/bin/tcsh\n";
        let candidates = unix_candidates(
            contents,
            None,
            |path| path != "/bin/tcsh",
            |binary| (binary == "fish").then(|| "/usr/local/bin/fish".to_owned()),
        );
        let paths: Vec<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, vec!["/bin/sh", "/bin/bash", "/usr/local/bin/fish"]);
        assert_eq!(candidates[2].name, "fish");
    }

    #[test]
    fn unix_path_hits_under_a_relative_entry_become_absolute() {
        // PATH=./user-bin:bin: the hits are relative to the daemon's cwd.
        let on_path = |binary: &str| match binary {
            "fish" => Some("./user-bin/fish".to_owned()),
            "nu" => Some("bin/nu".to_owned()),
            "pwsh" => Some("/opt/pwsh/pwsh".to_owned()),
            _ => None,
        };
        let candidates = unix_candidates("", Some("/srv/rein/"), |_| true, on_path);
        let paths: Vec<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/srv/rein/user-bin/fish",
                "/srv/rein/bin/nu",
                "/opt/pwsh/pwsh"
            ]
        );
        // Not canonicalised: a link keeps the name it is run under.
        assert_eq!(
            unix_absolute("../sh", Some("/srv")).as_deref(),
            Some("/srv/../sh")
        );

        // Without a known cwd a relative hit is dropped, never kept relative.
        let candidates = unix_candidates("", None, |_| true, on_path);
        let paths: Vec<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, vec!["/opt/pwsh/pwsh"]);
        assert_eq!(unix_absolute("bin/nu", Some("relative")), None);
    }

    #[test]
    fn unix_default_comes_first_and_duplicates_collapse() {
        let contents = "/bin/sh\n/bin/bash\n/usr/bin/bash\n/bin/zsh\n/usr/bin/zsh\n";
        let candidates = unix_candidates(contents, None, |_| true, |_| None);
        // Merged /usr: /bin is a link to /usr/bin.
        let canonical = |path: &str| {
            path.replacen("/bin/", "/usr/bin/", 1)
                .replace("/usr/usr/", "/usr/")
        };
        let shells = finish("/usr/bin/zsh", candidates, canonical);
        assert_eq!(names(&shells), vec!["zsh", "sh", "bash"]);
        assert!(shells[0].default);
        assert_eq!(shells[0].path, "/usr/bin/zsh");
        assert!(shells[1..].iter().all(|shell| !shell.default));
        // Same name, different real file: still shown once.
        let shells = finish(
            "/bin/bash",
            vec![Candidate::new("bash", "/opt/homebrew/bin/bash")],
            ToOwned::to_owned,
        );
        assert_eq!(names(&shells), vec!["bash"]);
        assert_eq!(shells[0].path, "/bin/bash");
    }

    #[test]
    fn one_file_under_two_names_is_listed_twice() {
        // Debian: /bin/sh is a link to dash, and sh and dash behave
        // differently by argv[0], so both are offered.
        let contents = "/bin/sh\n/usr/bin/dash\n/bin/bash\n/usr/bin/bash\n";
        let candidates = unix_candidates(contents, None, |_| true, |_| None);
        let canonical = |path: &str| match path {
            "/bin/sh" | "/usr/bin/dash" => "/usr/bin/dash".to_owned(),
            "/bin/bash" | "/usr/bin/bash" => "/usr/bin/bash".to_owned(),
            other => other.to_owned(),
        };
        let shells = finish("/bin/sh", candidates, canonical);
        // The default is shown as sh, not borrowed from dash.
        assert_eq!(names(&shells), vec!["sh", "dash", "bash"]);
        assert!(shells[0].default);
        assert_eq!(shells[0].path, "/bin/sh");
        assert_eq!(shells[1].path, "/usr/bin/dash");
        // bash under two directories is one shell.
        assert_eq!(shells[2].path, "/bin/bash");

        // A default of dash borrows dash's name and leaves sh listed.
        let candidates = unix_candidates(contents, None, |_| true, |_| None);
        let shells = finish("/usr/bin/dash", candidates, canonical);
        assert_eq!(names(&shells), vec!["dash", "sh", "bash"]);
    }

    #[test]
    fn default_not_in_candidates_is_still_offered() {
        let shells = finish(
            "/opt/shells/elvish",
            vec![Candidate::new("sh", "/bin/sh")],
            ToOwned::to_owned,
        );
        assert_eq!(names(&shells), vec!["elvish", "sh"]);
        assert_eq!(shells[0].id, "elvish");
        assert!(shells[0].default);
    }

    fn windows_env() -> WindowsEnv {
        WindowsEnv {
            comspec: Some(r"C:\WINDOWS\system32\cmd.exe".into()),
            system_root: Some(r"C:\WINDOWS".into()),
            program_files: Some(r"C:\Program Files".into()),
            ..WindowsEnv::default()
        }
    }

    #[test]
    fn windows_offers_every_installed_shell() {
        let installed = [
            r"C:\WINDOWS\system32\cmd.exe",
            r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\WINDOWS\System32\wsl.exe",
        ];
        let distros = vec!["Ubuntu".to_owned(), "Debian".to_owned()];
        let candidates = windows_candidates(
            &windows_env(),
            |path| installed.contains(&path),
            Some(&distros),
        );
        let shells = finish(r"C:\WINDOWS\system32\cmd.exe", candidates, windows_path_key);
        assert_eq!(
            names(&shells),
            vec![
                "cmd",
                "PowerShell",
                "PowerShell 7",
                "Git Bash",
                "Ubuntu (WSL)",
                "Debian (WSL)"
            ]
        );
        assert!(shells[0].default);
        assert_eq!(shells[3].args, vec!["--login", "-i"]);
        assert_eq!(shells[4].path, r"C:\WINDOWS\System32\wsl.exe");
        assert_eq!(shells[4].args, vec!["-d", "Ubuntu"]);
        assert_eq!(shells[4].id, "ubuntu-wsl");
    }

    #[test]
    fn windows_skips_missing_shells_and_falls_back_to_plain_wsl() {
        let installed = [
            r"C:\WINDOWS\system32\cmd.exe",
            r"C:\WINDOWS\System32\wsl.exe",
        ];
        let candidates = windows_candidates(&windows_env(), |path| installed.contains(&path), None);
        let shells = finish(r"C:\WINDOWS\system32\cmd.exe", candidates, windows_path_key);
        assert_eq!(names(&shells), vec!["cmd", "WSL"]);
        assert!(shells[1].args.is_empty());

        // Listing worked but no distro is installed: no WSL entry.
        let candidates =
            windows_candidates(&windows_env(), |path| installed.contains(&path), Some(&[]));
        assert_eq!(candidates.len(), 1);
    }

    #[test]
    fn windows_prefers_pwsh_on_path_and_matches_a_bare_default() {
        let env = WindowsEnv {
            comspec: None,
            system_root: None,
            program_files: Some(r"C:\Program Files".into()),
            path: vec![r"C:\Tools".into()],
            ..WindowsEnv::default()
        };
        let candidates = windows_candidates(&env, |_| true, None);
        assert_eq!(candidates[0].path, r"C:\Tools\pwsh.exe");
        // The daemon's fallback default is the bare command `pwsh`.
        let shells = finish("pwsh", candidates, windows_path_key);
        // Everything "exists" here, so C:\Tools\nu.exe is offered too.
        assert_eq!(names(&shells), vec!["PowerShell 7", "Git Bash", "nu"]);
        assert_eq!(shells[0].path, "pwsh");
        assert!(shells[0].default);
    }

    #[test]
    fn windows_skips_cmd_wrappers_on_path() {
        // A shim folder first on PATH holds pwsh.cmd and git.cmd; the real
        // executables are further along or in their install folders.
        let env = WindowsEnv {
            path: vec![
                r"C:\Users\ada\shims".into(),
                r"relative\bin".into(),
                r"D:\Git\cmd".into(),
            ],
            ..windows_env()
        };
        let installed = [
            r"C:\Users\ada\shims\pwsh.cmd",
            r"C:\Users\ada\shims\git.cmd",
            r"relative\bin\pwsh.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"D:\Git\cmd\git.exe",
            r"D:\Git\bin\bash.exe",
        ];
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        let paths: Vec<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                r"D:\Git\bin\bash.exe"
            ]
        );

        assert_eq!(
            find_on_windows_path(&env.path, "git.exe", |path| installed.contains(&path)),
            Some(r"D:\Git\cmd\git.exe".to_owned())
        );
        assert!(is_windows_absolute(r"\\server\share\bin"));
        assert!(is_windows_absolute("C:/Tools"));
        assert!(!is_windows_absolute(r"C:Tools"));
        assert!(!is_windows_absolute(""));
    }

    #[test]
    fn windows_finds_git_bash_from_git_on_path() {
        let env = WindowsEnv {
            path: vec![r"D:\Tools\Git\cmd".into()],
            ..windows_env()
        };
        let installed = [
            r"C:\WINDOWS\system32\cmd.exe",
            r"D:\Tools\Git\cmd\git.exe",
            r"D:\Tools\Git\bin\bash.exe",
        ];
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        let shells = finish(r"C:\WINDOWS\system32\cmd.exe", candidates, windows_path_key);
        assert_eq!(names(&shells), vec!["cmd", "Git Bash"]);
        assert_eq!(shells[1].path, r"D:\Tools\Git\bin\bash.exe");
        assert_eq!(shells[1].args, vec!["--login", "-i"]);

        // git.exe under bin\ or mingw64\bin\ names the same root.
        assert_eq!(
            git_root(r"D:\Tools\Git\bin\git.exe").as_deref(),
            Some(r"D:\Tools\Git")
        );
        assert_eq!(
            git_root(r"D:\Tools\Git\mingw64\bin\git.exe").as_deref(),
            Some(r"D:\Tools\Git")
        );
        assert_eq!(
            git_root("D:/Tools/Git/cmd/git.exe").as_deref(),
            Some(r"D:\Tools\Git")
        );
        // Anywhere else, git.exe says nothing about where bash is.
        assert_eq!(git_root(r"C:\scoop\shims\git.exe"), None);
        assert_eq!(git_root(r"cmd\git.exe"), None);
    }

    #[test]
    fn windows_looks_past_a_git_shim_on_path() {
        // Scoop's shim comes first on PATH and names no Git install; the
        // portable Git further along does.
        let env = WindowsEnv {
            path: vec![r"C:\scoop\shims".into(), r"D:\PortableGit\cmd".into()],
            ..windows_env()
        };
        let installed = [
            r"C:\scoop\shims\git.exe",
            r"D:\PortableGit\cmd\git.exe",
            r"D:\PortableGit\bin\bash.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ];
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name, "Git Bash");
        assert_eq!(candidates[0].path, r"D:\PortableGit\bin\bash.exe");

        // A git.exe whose install has no bash.exe falls through to the
        // standard location.
        let installed = [
            r"C:\scoop\shims\git.exe",
            r"D:\PortableGit\cmd\git.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ];
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        assert_eq!(candidates[0].path, r"C:\Program Files\Git\bin\bash.exe");
    }

    #[test]
    fn windows_offers_nushell_from_path() {
        let env = WindowsEnv {
            path: vec![
                r"C:\Users\ada\shims".into(),
                r"C:\Users\ada\.cargo\bin".into(),
                r"C:\Program Files\nu\bin".into(),
            ],
            ..windows_env()
        };
        // A nu.cmd shim is skipped; the first real nu.exe is offered as on Unix.
        let installed = [
            r"C:\WINDOWS\system32\cmd.exe",
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Users\ada\shims\nu.cmd",
            r"C:\Users\ada\.cargo\bin\nu.exe",
            r"C:\Program Files\nu\bin\nu.exe",
        ];
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        let shells = finish(r"C:\WINDOWS\system32\cmd.exe", candidates, windows_path_key);
        assert_eq!(names(&shells), vec!["cmd", "Git Bash", "nu"]);
        assert_eq!(shells[2].path, r"C:\Users\ada\.cargo\bin\nu.exe");
        assert!(shells[2].args.is_empty());

        // Nushell as the default (a bare `nu`) is listed once.
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        let shells = finish("nu", candidates, windows_path_key);
        assert_eq!(names(&shells), vec!["nu", "cmd", "Git Bash"]);
    }

    #[test]
    fn windows_finds_a_scoop_only_git_bash() {
        // Only Scoop's shim is on PATH; bash lives in Scoop's app folder.
        let env = WindowsEnv {
            path: vec![r"C:\Users\ada\scoop\shims".into()],
            user_profile: Some(r"C:\Users\ada".into()),
            ..windows_env()
        };
        let bash = r"C:\Users\ada\scoop\apps\git\current\bin\bash.exe";
        let installed = [r"C:\Users\ada\scoop\shims\git.exe", bash];
        let candidates = windows_candidates(&env, |path| installed.contains(&path), None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name, "Git Bash");
        assert_eq!(candidates[0].path, bash);

        // A custom %SCOOP% root is checked before the default one.
        let env = WindowsEnv {
            scoop: Some(r"D:\scoop".into()),
            ..env
        };
        let custom = r"D:\scoop\apps\git\current\bin\bash.exe";
        let candidates = windows_candidates(&env, |path| path == custom || path == bash, None);
        assert_eq!(candidates[0].path, custom);

        // Scoop's git-with-openssh package, checked after its git package.
        let openssh = r"D:\scoop\apps\git-with-openssh\current\bin\bash.exe";
        let candidates = windows_candidates(&env, |path| path == openssh, None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].path, openssh);
        let candidates = windows_candidates(&env, |path| path == openssh || path == custom, None);
        assert_eq!(candidates[0].path, custom);
    }

    #[test]
    fn windows_finds_a_per_user_or_x86_git_bash() {
        let per_user = WindowsEnv {
            local_app_data: Some(r"C:\Users\ada\AppData\Local".into()),
            ..windows_env()
        };
        let bash = r"C:\Users\ada\AppData\Local\Programs\Git\bin\bash.exe";
        let candidates = windows_candidates(&per_user, |path| path == bash, None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name, "Git Bash");
        assert_eq!(candidates[0].path, bash);
        assert_eq!(candidates[0].args, vec!["--login", "-i"]);

        let x86 = WindowsEnv {
            program_files_x86: Some(r"C:\Program Files (x86)".into()),
            ..windows_env()
        };
        let bash = r"C:\Program Files (x86)\Git\bin\bash.exe";
        let candidates = windows_candidates(&x86, |path| path == bash, None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].path, bash);
    }

    #[test]
    fn windows_never_offers_the_wsl_bash_launcher_as_git_bash() {
        // Only System32's bash.exe (the WSL launcher) exists, and git.exe on
        // PATH is a shim: no Git Bash entry.
        let env = WindowsEnv {
            path: vec![r"C:\scoop\shims".into()],
            program_files_x86: Some(r"C:\Program Files (x86)".into()),
            local_app_data: Some(r"C:\Users\ada\AppData\Local".into()),
            ..windows_env()
        };
        let launcher = r"C:\WINDOWS\System32\bash.exe";
        let exists = |path: &str| path == launcher || path == r"C:\scoop\shims\git.exe";
        assert!(windows_candidates(&env, exists, None).is_empty());
        assert!(
            git_bash_paths(&env, exists)
                .iter()
                .all(|path| !is_wsl_bash(path))
        );
        assert!(is_wsl_bash(r"c:/windows/system32/BASH.EXE"));
        assert!(!is_wsl_bash(r"C:\Program Files\Git\bin\bash.exe"));
    }

    #[test]
    fn windows_paths_compare_case_insensitively() {
        let candidates = vec![Candidate::new("cmd", r"c:/windows/System32/CMD.EXE")];
        let shells = finish(r"C:\WINDOWS\system32\cmd.exe", candidates, windows_path_key);
        assert_eq!(shells.len(), 1);
        assert_eq!(shells[0].path, r"C:\WINDOWS\system32\cmd.exe");
    }

    fn utf16(text: &str, bom: bool) -> Vec<u8> {
        let mut bytes = if bom { vec![0xff, 0xfe] } else { Vec::new() };
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn wsl_list_decodes_utf16_with_and_without_bom() {
        let output = "Ubuntu-22.04\r\n\r\ndocker-desktop\r\nDebian\r\n\0";
        assert_eq!(
            decode_wsl_list(&utf16(output, true)),
            vec!["Ubuntu-22.04", "Debian"]
        );
        assert_eq!(
            decode_wsl_list(&utf16(output, false)),
            vec!["Ubuntu-22.04", "Debian"]
        );
    }

    #[test]
    fn only_a_slow_wsl_listing_falls_back_to_a_plain_entry() {
        assert_eq!(wsl_distros(WslListing::TimedOut), None);
        // No distro installed, or the WSL feature off: wsl.exe exits non-zero.
        let off = WslListing::Exited {
            success: false,
            stdout: utf16(
                "Windows Subsystem for Linux has no installed distributions.",
                true,
            ),
        };
        assert_eq!(wsl_distros(off), Some(Vec::new()));
        assert_eq!(wsl_distros(WslListing::Failed), Some(Vec::new()));
        let listed = WslListing::Exited {
            success: true,
            stdout: utf16("Ubuntu\r\n", true),
        };
        assert_eq!(wsl_distros(listed), Some(vec!["Ubuntu".to_owned()]));

        // What each outcome offers once wsl.exe exists.
        let wsl = r"C:\WINDOWS\System32\wsl.exe";
        let offered = |listing| {
            let distros = wsl_distros(listing);
            windows_candidates(&windows_env(), |path| path == wsl, distros.as_deref())
                .into_iter()
                .map(|candidate| candidate.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(offered(WslListing::TimedOut), vec!["WSL"]);
        assert!(offered(WslListing::Failed).is_empty());
    }

    #[test]
    fn wsl_list_accepts_utf8_and_empty_output() {
        assert_eq!(decode_wsl_list(b"Ubuntu\nArch\n"), vec!["Ubuntu", "Arch"]);
        assert!(decode_wsl_list(&[]).is_empty());
        assert!(decode_wsl_list(&utf16("\r\n", true)).is_empty());
    }

    #[test]
    fn macos_bash_and_zsh_start_as_login_shells() {
        for shell in ["/bin/bash", "/bin/zsh", "/opt/homebrew/bin/bash", "zsh"] {
            assert_eq!(interactive_args(shell, Platform::MacOs), ["-l"], "{shell}");
        }
        for shell in ["/bin/sh", "/opt/homebrew/bin/fish", "/usr/local/bin/nu"] {
            assert!(
                interactive_args(shell, Platform::MacOs).is_empty(),
                "{shell}"
            );
        }
        for shell in ["/bin/bash", "/usr/bin/zsh"] {
            assert!(
                interactive_args(shell, Platform::OtherUnix).is_empty(),
                "Linux terminals keep interactive non-login shells: {shell}"
            );
        }
    }

    #[test]
    fn windows_powershell_and_cmd_switch_to_utf8() {
        for shell in [
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            "pwsh",
        ] {
            let args = interactive_args(shell, Platform::Windows);
            assert_eq!(args[..3], ["-NoLogo", "-NoExit", "-Command"], "{shell}");
            assert!(args[3].contains("[Console]::OutputEncoding"), "{shell}");
            assert!(args[3].contains("$OutputEncoding"), "{shell}");
            assert!(
                !args[3].contains([' ', '"']),
                "the command is one word the PTY never quotes"
            );
        }
        assert_eq!(
            interactive_args(r"C:\Windows\system32\cmd.exe", Platform::Windows),
            ["/K", "chcp", "65001>nul"]
        );
        assert!(
            interactive_args(r"C:\Program Files\Git\bin\bash.exe", Platform::Windows).is_empty()
        );
        assert!(interactive_args(r"C:\Windows\System32\wsl.exe", Platform::Windows).is_empty());
    }
}
