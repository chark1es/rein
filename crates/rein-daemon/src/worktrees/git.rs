//! Blocking git helpers for worktree tracking.
//!
//! Every function here shells out to `git` and blocks. Callers on the async
//! runtime must run them inside `tokio::task::spawn_blocking`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;

use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

mod add;
mod held;
mod index_refresh;
mod repack;

pub(crate) use add::{
    CheckoutAt, add_worktree, add_worktree_of, checkout_at, common_of, is_unreadable, led_to,
    names, populate_worktree, run_new_worktree_hooks,
};
pub(crate) use held::{
    HeldEnvironment, environment as held_environment, hold, is_held, is_marked, registration_of,
    release, released,
};
#[cfg(test)]
pub(crate) use index_refresh::hold_swaps;
pub(crate) use index_refresh::{
    IndexBackup, NO_HOOKS, ReadIndex, Restore, content_changes, index_path, private_index,
    refresh_new_checkout, refreshed_index,
};
pub(crate) use repack::repack_fetched_objects_when_due;

/// Deadline for every git call the observation watcher makes.
///
/// Observation runs on the same loop as every thread's events, so one wedged
/// repository must not stall it: a call that outlives this is killed and that
/// event's work dropped. One event as a whole gets no longer either.
pub const OBSERVATION_GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Keys whose string values are whole paths (they may contain spaces).
const PATH_KEYS: &[&str] = &[
    "cwd",
    "workdir",
    "path",
    "file_path",
    "notebook_path",
    "filePath",
    "directory",
    "dir",
];

/// Most candidates one tool call can contribute.
const MAX_CANDIDATES: usize = 64;

/// Longest string scanned for path tokens.
const MAX_SCAN_BYTES: usize = 16 * 1024;

/// One linked worktree reported by `git worktree list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitWorktree {
    /// Normalised absolute path.
    pub path: PathBuf,
    /// Checked-out branch; `None` for a detached HEAD.
    pub branch: Option<String>,
}

/// What a registration's `HEAD` names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Head {
    /// A branch, by short name (`refs/heads/` stripped).
    Branch(String),
    /// A detached commit.
    Detached(String),
    /// `HEAD` could not be read or parsed (or the registration is a bare
    /// repository's). Never read as "nothing to protect".
    Unknown,
}

/// One worktree registration as `git worktree list --porcelain -z` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    /// Normalised absolute path.
    pub path: PathBuf,
    /// What the registration's `HEAD` names.
    pub head: Head,
    /// Git considers the registration stale because the directory is gone.
    pub prunable: bool,
    /// The registration is locked (`git worktree lock`).
    pub locked: bool,
    /// The registration is a bare repository's main one (porcelain `bare`).
    /// It has no working tree and never holds a branch checked out.
    pub bare: bool,
}

/// One read of every worktree registration of a repository.
///
/// `complete` is false when some registration could not be read: an admin
/// entry under `<common>/worktrees` whose `gitdir` is not a readable regular
/// file, or one that the answer does not represent (git's `-z` silently omits
/// an admin entry whose `gitdir` it cannot read).
/// A snapshot that is not complete never proves that something is absent: a
/// missing registration may be exactly the unreadable one.
///
/// It also carries where each linked registration's admin dir is (see
/// [`AdminDirs`]), read in the same pass, so a clear never walks
/// `<common>/worktrees` again to find one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationSnapshot {
    /// Every registration that could be read, main worktree included.
    pub registrations: Vec<Registration>,
    /// Whether every registration could be read.
    pub complete: bool,
    /// The admin dirs found while taking this snapshot.
    pub admins: AdminDirs,
}

/// Where the admin dirs (`<common>/worktrees/<id>`) of a snapshot's linked
/// registrations are, as the snapshot read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminDirs {
    /// Every admin dir whose `gitdir` could be read, by the checkout path it
    /// names (normalised as registration paths are). `complete` is false when
    /// some admin entry could not be read: a path missing from the map may be
    /// exactly that entry's.
    Read {
        /// Admin dirs by checkout path.
        by_checkout: HashMap<PathBuf, Vec<PathBuf>>,
        /// Whether every admin entry could be read.
        complete: bool,
    },
    /// The deadline passed while enumerating them; holds the
    /// `git timed out after Ns` message.
    TimedOut(String),
    /// `<common>/worktrees` could not be listed.
    Unreadable,
}

/// Why [`RegistrationSnapshot::admin_dirs`] has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminLookup {
    /// Every admin entry was read and none names the checkout.
    NotFound,
    /// The enumeration ran out of time; holds the timeout message.
    TimedOut(String),
    /// The enumeration could not read everything, and nothing that was read
    /// names the checkout.
    Unreadable,
}

impl RegistrationSnapshot {
    /// The admin dirs whose `gitdir` names `checkout` (a normalised
    /// registration path), as this snapshot read them. Never empty when `Ok`.
    ///
    /// A timed-out enumeration never answers, even for a path it did read:
    /// a second admin dir naming the same checkout may be the one it missed.
    pub fn admin_dirs(&self, checkout: &Path) -> Result<&[PathBuf], AdminLookup> {
        match &self.admins {
            AdminDirs::Read {
                by_checkout,
                complete,
            } => match by_checkout.get(checkout) {
                Some(admins) if !admins.is_empty() => Ok(admins),
                _ if *complete => Err(AdminLookup::NotFound),
                _ => Err(AdminLookup::Unreadable),
            },
            AdminDirs::TimedOut(message) => Err(AdminLookup::TimedOut(message.clone())),
            AdminDirs::Unreadable => Err(AdminLookup::Unreadable),
        }
    }
}

impl std::ops::Deref for RegistrationSnapshot {
    type Target = [Registration];

    fn deref(&self) -> &[Registration] {
        &self.registrations
    }
}

impl Registration {
    /// The checked-out branch by short name; `None` when detached or unknown.
    pub fn branch(&self) -> Option<&str> {
        match &self.head {
            Head::Branch(branch) => Some(branch),
            Head::Detached(_) | Head::Unknown => None,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only: the git program this thread runs instead of `git`.
    pub static GIT_PROGRAM: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    /// Test-only: read registrations from git's metadata on this thread, as
    /// for a git that rejects `worktree list -z`.
    pub static FORCE_METADATA_FALLBACK: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test-only: treat every checkout as on a different filesystem from its
    /// admin dir on this thread.
    pub static FORCE_FOREIGN_FILESYSTEM: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test-only: probe every filesystem as lacking executable bits and
    /// symlinks on this thread.
    pub static FORCE_NO_MODE_SUPPORT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test-only: the mode probe sees a filesystem that ignores chmod and
    /// reports `0777` (WSL drvfs, FAT) on this thread.
    pub static FORCE_SYNTHESIZED_MODE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test-only: the symlink probe fails with this errno on this thread.
    pub static FORCE_SYMLINK_ERRNO: std::cell::Cell<Option<i32>> =
        const { std::cell::Cell::new(None) };
}

/// The git the daemon runs for its own work (ADR-194): the real binary behind
/// Git for Windows' launcher or the macOS xcrun shim where there is one, else
/// `git` from `PATH`. Agents and terminals keep their own `PATH` lookup.
#[cfg(test)]
pub(crate) fn program() -> std::ffi::OsString {
    GIT_PROGRAM
        .with(|program| program.borrow().clone())
        .map_or_else(real_program, PathBuf::into_os_string)
}

/// See the test build's [`program`].
#[cfg(not(test))]
pub(crate) fn program() -> std::ffi::OsString {
    real_program()
}

/// The resolved git, looked up once and again only if it disappears (a Git or
/// Xcode upgrade that moved it).
fn real_program() -> std::ffi::OsString {
    static RESOLVED: std::sync::Mutex<Option<Option<PathBuf>>> = std::sync::Mutex::new(None);
    let mut slot = RESOLVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match &*slot {
        // `None` inside: plain `git` from PATH, which needs no check.
        Some(None) => return "git".into(),
        Some(Some(path)) if path.is_file() => return path.clone().into_os_string(),
        _ => {}
    }
    let found = resolve_real_git();
    *slot = Some(found.clone());
    found.map_or_else(|| "git".into(), PathBuf::into_os_string)
}

/// Where the real git is, when `PATH`'s git is a known launcher or shim.
#[cfg(windows)]
fn resolve_real_git() -> Option<PathBuf> {
    let found = find_on_path("git.exe")?;
    let msystem = std::env::var_os("MSYSTEM").is_some_and(|value| !value.is_empty());
    Some(git_for_windows_binary(&found, msystem, Path::is_file).unwrap_or(found))
}

/// Where the real git is, when `PATH`'s git is a known launcher or shim.
#[cfg(target_os = "macos")]
fn resolve_real_git() -> Option<PathBuf> {
    macos_real_git(find_on_path("git").as_deref(), xcrun_git, Path::is_file)
}

/// Where the real git is, when `PATH`'s git is a known launcher or shim.
#[cfg(not(any(windows, target_os = "macos")))]
fn resolve_real_git() -> Option<PathBuf> {
    None
}

/// The first `name` in a `PATH` directory.
#[cfg(any(windows, target_os = "macos"))]
fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Git for Windows' builds, newest layout first: 2.56 moved x64 from mingw64
/// to ucrt64; ARM64 lives in clangarm64 and 32-bit in mingw32.
#[cfg(any(windows, test))]
const GIT_FOR_WINDOWS_BUILDS: [&str; 4] = ["ucrt64", "clangarm64", "mingw64", "mingw32"];

/// The `git.exe` Git for Windows' launcher would start.
///
/// The installer puts only `<Git>\cmd\git.exe` on PATH (a portable build has
/// `<Git>\bin\git.exe`). Each is a launcher that starts the real
/// `<Git>\<build>\bin\git.exe`: a second process for every git call, and a
/// kernel token leaked per launch that slows process creation machine-wide
/// (t3code #17707). The real binary sets `HOME` itself and adds its own
/// folders to `PATH` for hooks, `sh`, ssh and credential helpers, but only
/// when `MSYSTEM` is unset, so with `MSYSTEM` set the launcher stays. `None`
/// for any other layout (Scoop and Chocolatey shims, a custom build).
#[cfg(any(windows, test))]
fn git_for_windows_binary(
    launcher: &Path,
    msystem: bool,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if msystem
        || !launcher
            .file_name()?
            .to_string_lossy()
            .eq_ignore_ascii_case("git.exe")
    {
        return None;
    }
    let folder = launcher.parent()?;
    let folder_name = folder.file_name()?.to_string_lossy();
    if !folder_name.eq_ignore_ascii_case("cmd") && !folder_name.eq_ignore_ascii_case("bin") {
        return None;
    }
    let root = folder.parent()?;
    GIT_FOR_WINDOWS_BUILDS
        .iter()
        .map(|build| root.join(build).join("bin").join("git.exe"))
        .find(|candidate| is_file(candidate))
}

/// macOS's `/usr/bin/git` is an xcrun shim that looks up the developer
/// directory on every run (~8 ms a spawn against under 3 for the git behind
/// it; t3code #22759). Only the shim is replaced: a git someone put first on
/// PATH (Homebrew, Nix) keeps winning.
#[cfg(any(target_os = "macos", test))]
fn macos_real_git(
    path_git: Option<&Path>,
    locate: impl FnOnce() -> Option<PathBuf>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if path_git != Some(Path::new("/usr/bin/git")) {
        return None;
    }
    locate().filter(|located| located.is_absolute() && is_file(located))
}

/// `xcrun --find git`, which honours `DEVELOPER_DIR` and `xcode-select` as the
/// shim does. Bounded, so a first-run Xcode prompt cannot hold git up.
#[cfg(target_os = "macos")]
fn xcrun_git() -> Option<PathBuf> {
    let finished = crate::process_tree::run_bounded(
        Command::new("/usr/bin/xcrun").args(["--find", "git"]),
        None,
        Duration::from_secs(5),
        spawn,
    )
    .ok()?;
    finished
        .status
        .success()
        .then(|| path_output(finished.stdout).ok())
        .flatten()
}

#[cfg(test)]
fn forced_metadata_fallback() -> bool {
    FORCE_METADATA_FALLBACK.with(std::cell::Cell::get)
}

#[cfg(not(test))]
const fn forced_metadata_fallback() -> bool {
    false
}

/// Variables that make git write traces to stderr (or elsewhere).
///
/// Several lookups read any stderr output on success as "inconclusive" (a
/// broken-ref warning), so trace noise inherited from the daemon's environment
/// must never reach them.
const TRACE_VARS: &[&str] = &[
    "GIT_TRACE",
    "GIT_TRACE2",
    "GIT_TRACE2_EVENT",
    "GIT_TRACE2_PERF",
    "GIT_TRACE_PACKET",
    "GIT_TRACE_PERFORMANCE",
    "GIT_TRACE_SETUP",
    "GIT_TRACE_REFS",
    "GIT_TRACE_FSMONITOR",
    "GIT_TRACE_SHALLOW",
    "GIT_CURL_VERBOSE",
];

/// Variables that point git at a repository, index or object store other than
/// the one each call names with `-C`/`--git-dir`.
///
/// A daemon started from a hook, a wrapper or `git rebase --exec` can inherit
/// them; an inherited `GIT_INDEX_FILE` would make the staged-work check read a
/// clean index while the registration's own index holds staged changes.
pub(crate) const LOCATION_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// Config overrides for every git call that decides whether work would be
/// lost (`status`, `ls-files -v`, `worktree remove`).
///
/// A filesystem monitor (`core.fsmonitor`) or the untracked cache lets git
/// skip looking at files it was told have not changed. A hook that reports
/// nothing, or a stale cache, would then hide an edit or a new file, so these
/// calls always look at the disk themselves. Reduced stat checks
/// (`core.trustctime=false`, `core.checkStat=minimal`) would likewise let a
/// same-size edit that kept its indexed mtime read as clean, so the full stat
/// comparison is forced. `core.ignoreCase=true` on a case-sensitive
/// filesystem would make an untracked `README` beside a tracked `readme`
/// invisible, so case is always significant here (on a case-insensitive
/// filesystem this can only over-report, which skips). `-c` reaches the
/// `git status` that `git worktree remove` runs in a child process too.
pub const SAFETY_CONFIG: [&str; 10] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "core.trustctime=true",
    "-c",
    "core.checkStat=default",
    "-c",
    "core.ignoreCase=false",
];

/// Strips inherited variables that would redirect git or add noise, and sets
/// the ones every tracker call relies on. Also used for the subagent worktree
/// commands, which must target the repository they name.
pub(crate) fn sanitize(command: &mut Command) {
    // Read-only inspection must never wait on the index lock or a prompt.
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        // A replacement ref (`refs/replace/*`) can make history look like it
        // contains a commit it does not: an unmerged branch would pass the
        // ancestry check and a detached commit would look reachable.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        // Grafts (`<common>/info/grafts`, or an inherited `GIT_GRAFT_FILE`)
        // rewrite parent links the same way and are honoured regardless of
        // `GIT_NO_REPLACE_OBJECTS`; point git at an empty graft file.
        .env("GIT_GRAFT_FILE", EMPTY_FILE)
        // Git's messages are parsed (push classification, URL redaction, the
        // tracker's error triage) and localized catalogs change their quotes,
        // spacing and words, so every call speaks the C locale.
        .env("LC_ALL", "C")
        .env("LANG", "C");
    command.env_remove("LANGUAGE");
    for name in TRACE_VARS.iter().chain(LOCATION_VARS).chain(
        [
            "GIT_REPLACE_REF_BASE",
            // Inherited `-c` / `GIT_CONFIG_KEY_n` config, and redirected
            // global/system config files. The safety-relevant keys are forced
            // with `-c` and would win anyway, but a redirected global config
            // can set keys we do not force (`core.excludesFile` hiding every
            // untracked file); dropping these leaves git reading the user's
            // normal configuration, as for a daemon started normally.
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ]
        .iter(),
    ) {
        command.env_remove(name);
    }
}

/// A path that always reads as an empty file.
#[cfg(not(windows))]
const EMPTY_FILE: &str = "/dev/null";
#[cfg(windows)]
const EMPTY_FILE: &str = "NUL";

/// A `git -C <dir>` as the daemon runs it. In a checkout of a stranger's code
/// it runs nothing of that checkout ([`held`], ADR-266), so every git with a
/// folder is built here or by [`read_command`].
pub(crate) fn command(dir: &Path) -> Command {
    let mut command = plain_command(dir);
    held::guard(&mut command, dir);
    command
}

/// [`command`] without the look whether `dir` is held.
fn plain_command(dir: &Path) -> Command {
    let mut command = git_command();
    command.arg("-C").arg(dir);
    command
}

/// [`command`] in `dir` for a git that works on the checkout at `checkout`
/// (`worktree remove`), which may be held when `dir` is not.
fn command_on(dir: &Path, checkout: &Path) -> Command {
    let mut command = command(dir);
    held::guard(&mut command, checkout);
    command
}

/// A `git` command that ignores inherited repository-location variables. It
/// names no folder: [`command`] does.
///
/// Its stdin is empty unless the caller pipes one: git must never inherit
/// the daemon's own stdin, which is the desktop app's control channel
/// (ADR-099).
///
/// Every daemon git built here carries [`NO_MONITOR_CONFIG`], so no status,
/// diff, commit-input read, thread move or subagent finalize can run a
/// repository's own filesystem-monitor command.
///
/// It also carries [`NO_AUTO_MAINTENANCE_CONFIG`]: no daemon fetch, commit or
/// worktree add starts Git's own `gc --auto` in someone's repository.
fn git_command() -> Command {
    let mut command = Command::new(program());
    sanitize(&mut command);
    command
        .stdin(Stdio::null())
        .args(NO_MONITOR_CONFIG)
        .args(NO_AUTO_MAINTENANCE_CONFIG);
    command
}

/// Config for every daemon git ([`git_command`]): never start Git's automatic
/// maintenance (t3code #41200, ADR-207). A failing `gc --auto` (a repository
/// with missing objects, say) reruns after every fetch and leaves a full-size
/// `tmp_pack_*` behind each time, and a gc rein starts competes with the
/// agent's own git for `gc.pid` and the ref locks, at the moment rein creates
/// the worktree that agent is about to use. The person's and the agents' own
/// git still run it; what rein's fetches add is packed by
/// [`repack_fetched_objects_when_due`].
pub(crate) const NO_AUTO_MAINTENANCE_CONFIG: [&str; 4] =
    ["-c", "gc.auto=0", "-c", "maintenance.auto=false"];

/// Config for every daemon git, whichever constructor built it
/// ([`git_command`], [`command`], [`read_command`]): a repository's own
/// `core.fsmonitor` is a command git runs on each `status`, `diff` and
/// `ls-files`, so opening a folder unpacked from an archive or a shared drive
/// would run whatever its `.git/config` names (t3code #1873). Neither setting
/// changes what git reports, only how it finds out, so reads still agree with
/// the terminal. [`SAFETY_CONFIG`] repeats them; a repeat is harmless.
pub(crate) const NO_MONITOR_CONFIG: [&str; 4] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.untrackedCache=false",
];

/// A plain read-only `git` for the editor and review features, which must
/// agree with what the person's own terminal shows: no forced safety config
/// or C locale, just an empty stdin (ADR-099), no prompt, and no optional
/// locks, so a status never takes `index.lock` from the person's own git.
/// The one config it forces ([`NO_MONITOR_CONFIG`]) keeps the repository from
/// running its own filesystem-monitor command.
pub(crate) fn read_command(dir: &Path) -> Command {
    let mut command = Command::new(program());
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .args(NO_MONITOR_CONFIG)
        .arg("-C")
        .arg(dir);
    held::guard(&mut command, dir);
    command
}

/// [`run_raw_command_with_input`] for a [`read_command`] (or any prepared git
/// command): `Ok(stdout)` on success, `Err` with git's message, or the
/// timeout message ([`timed_out`]) once `limit` passed.
pub(crate) fn run_command(command: &mut Command, limit: Duration) -> Result<Vec<u8>, String> {
    let (status, stdout, stderr) = run_raw_command_with_input(command, None, limit)?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(failure_message(status, &stderr))
    }
}

/// Spawns a [`read_command`] as a [`crate::process_tree::ChildTree`] for a
/// caller that streams its output (a large listing, a `cat-file` batch).
/// The caller arms a [`crate::process_tree::ChildTree::watchdog`].
pub(crate) fn spawn_tree(command: &mut Command) -> std::io::Result<crate::process_tree::ChildTree> {
    crate::process_tree::ChildTree::spawn(command, spawn)
}

/// Whether `path` is inside a git work tree. Bounded by
/// [`OBSERVATION_GIT_TIMEOUT`]: a wedged checkout reads as "not a repository"
/// instead of holding a settings save or a subagent start forever.
pub(crate) fn is_git_repo(path: &Path) -> bool {
    run_raw(
        path,
        ["rev-parse", "--is-inside-work-tree"],
        observation_timeout(),
    )
    .is_ok_and(|(status, _, _)| status.success())
}

/// `ETXTBSY`: the program file is still open for writing somewhere.
///
/// Another thread that forks while a freshly written executable is open (a
/// test's fake git, a git being upgraded in place) briefly holds its write
/// descriptor until it execs, and `exec` of that file fails in that window.
const ETXTBSY: i32 = 26;

/// How many times a spawn that hit [`ETXTBSY`] is tried in all.
const SPAWN_ATTEMPTS: u32 = 5;

/// Test-only: the arguments and directory of every git process spawned, so a
/// test can count the ones that touched its own scratch repositories while
/// other tests run in parallel (the budgets in `docs/performance.md`).
#[cfg(test)]
static SPAWN_LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Test-only: how many git processes named a path under `root` (as an
/// argument or their working directory).
#[cfg(test)]
pub(crate) fn spawns_under(root: &Path) -> usize {
    let root = root.to_string_lossy().into_owned();
    SPAWN_LOG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .filter(|line| line.contains(&root))
        .count()
}

#[cfg(test)]
pub(crate) fn invocations(root: &Path) -> Vec<String> {
    let root = root.to_string_lossy();
    SPAWN_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|line| line.contains(root.as_ref()))
        .cloned()
        .collect()
}

#[cfg(test)]
fn log_spawn(command: &Command) {
    let mut line = command
        .get_current_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    for arg in command.get_args() {
        line.push('\0');
        line.push_str(&arg.to_string_lossy());
    }
    SPAWN_LOG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(line);
}

/// Spawns `command`, retrying a few times with a short sleep on [`ETXTBSY`].
pub(crate) fn spawn(command: &mut Command) -> std::io::Result<std::process::Child> {
    #[cfg(test)]
    log_spawn(command);
    let mut attempt = 1;
    loop {
        match command.spawn() {
            Err(error)
                if cfg!(unix)
                    && error.raw_os_error() == Some(ETXTBSY)
                    && attempt < SPAWN_ATTEMPTS =>
            {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10 * u64::from(attempt)));
            }
            result => return result,
        }
    }
}

/// Runs git in `dir`, returning trimmed stdout or trimmed stderr on failure.
#[cfg(test)]
pub fn run<I, S>(dir: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = spawn(
        command(dir)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .and_then(std::process::Child::wait_with_output)
    .map_err(|error| format!("could not run git: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        Err(if stderr.is_empty() {
            format!("git exited with {}", output.status)
        } else {
            stderr.to_owned()
        })
    }
}

/// Runs git in `dir`, killing it once `limit` has passed.
///
/// Clearing must not hang on a wedged checkout (an unresponsive filesystem, a
/// stale index lock): each command gets its own deadline and a timed-out child
/// is killed, so the rest of the clear can go on and report a skip. The error
/// for a deadline is `git timed out after Ns`; [`timed_out`] recognises it.
pub fn run_with_timeout<I, S>(dir: &Path, args: I, limit: Duration) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let stdout = run_bytes_with_timeout(dir, args, limit)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// [`run_with_timeout`], keeping stdout exactly as git wrote it.
///
/// Porcelain output with `-z` is NUL-delimited and may hold path bytes that are
/// not valid UTF-8; trimming or lossily decoding it would merge or damage
/// records, so those callers use this and parse the bytes.
pub fn run_bytes_with_timeout<I, S>(dir: &Path, args: I, limit: Duration) -> Result<Vec<u8>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let (status, stdout, stderr) = run_raw(dir, args, limit)?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(failure_message(status, &stderr))
    }
}

/// [`run_with_timeout`] in `dir` for a git that works on the checkout at
/// `checkout` as well, whose code may be held when `dir` is not.
pub(crate) fn run_on_checkout<I, S>(
    dir: &Path,
    checkout: &Path,
    args: I,
    limit: Duration,
) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = run_raw_command(command_on(dir, checkout).args(args), limit)?;
    into_text(output)
}

/// [`run_bytes_with_timeout`] with `GIT_INDEX_FILE` pointed at a scratch index.
///
/// The checkpoint capture stages the whole worktree in a copy of the real
/// index, and the working-tree reads go through a refreshed private copy
/// ([`refreshed_index`]), so the checkout's own index and lock are never
/// touched.
pub(crate) fn run_bytes_with_index(
    dir: &Path,
    index: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<Vec<u8>, String> {
    run_bytes_with_index_input(dir, index, args, None, limit)
}

/// [`run_bytes_with_index`] with bytes handed to the child's stdin.
fn run_bytes_with_index_input(
    dir: &Path,
    index: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    limit: Duration,
) -> Result<Vec<u8>, String> {
    let mut command = command(dir);
    // rein's own copy: `update-index` would run `post-index-change` for it.
    command
        .env("GIT_INDEX_FILE", index)
        .args(["-c", NO_HOOKS])
        .args(args);
    let (status, stdout, stderr) = run_raw_command_with_input(&mut command, input, limit)?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(failure_message(status, &stderr))
    }
}

/// Git's trimmed stderr, or its exit status when stderr is empty.
pub(crate) fn failure_message(status: ExitStatus, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        format!("git exited with {status}")
    } else {
        stderr.to_owned()
    }
}

/// Runs git with a deadline and returns its exit status, stdout and stderr.
///
/// `Err` only when git could not be run or the deadline passed.
fn run_raw<I, S>(
    dir: &Path,
    args: I,
    limit: Duration,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = command(dir);
    command.args(args);
    run_raw_command(&mut command, limit)
}

/// [`run_raw`] for a caller that prepared the command itself (an extra
/// environment variable, say), keeping the same deadline and pipe draining.
fn run_raw_command(
    command: &mut Command,
    limit: Duration,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    run_raw_command_with_input(command, None, limit)
}

/// [`run_raw_command`] with bytes handed to the child's stdin.
///
/// A [`crate::process_tree::run_bounded`] call: its own process group or job,
/// so a timeout ends the real `git.exe` behind Git for Windows' launcher too,
/// and never the daemon's own stdin (ADR-099).
pub(crate) fn run_raw_command_with_input(
    command: &mut Command,
    input: Option<&[u8]>,
    limit: Duration,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    use crate::process_tree::{RunError, run_bounded};
    match run_bounded(command, input, limit, spawn) {
        Ok(finished) => Ok((finished.status, finished.stdout, finished.stderr)),
        Err(RunError::Spawn(error) | RunError::Wait(error)) => {
            Err(format!("could not run git: {error}"))
        }
        // A pipe a descendant held past the output wait leaves the answer
        // incomplete: a read must never parse it, so it stays a timeout.
        Err(RunError::TimedOut | RunError::OutputHeld(_)) => Err(timeout_message(limit)),
        // A bounded run has no cancel flag.
        Err(RunError::Cancelled) => Err(CANCELLED.to_owned()),
    }
}

/// The error of a long write ended by its [`crate::process_tree::Cancel`].
const CANCELLED: &str = "git was cancelled";

/// Whether an error from [`run_long_write`] means its cancel ended it.
pub(crate) fn cancelled(error: &str) -> bool {
    error == CANCELLED
}

/// Runs a prepared git that is a long local write running the repository's
/// own code (a checkout's hook and LFS smudge, a submodule update, a commit's
/// hooks, a worktree removal): no deadline but `ceiling`
/// ([`crate::process_tree::LONG_WRITE_CEILING`]), and ended at once when
/// `cancel` is set (ADR-208). `Err` names the cancel ([`cancelled`]), the
/// ceiling ([`timed_out`]) or a failed start.
pub(crate) fn run_long_write(
    command: &mut Command,
    cancel: &crate::process_tree::Cancel,
    ceiling: Duration,
) -> Result<RawOutput, String> {
    run_long_write_with_input(command, None, cancel, ceiling)
}

/// [`run_long_write`] with bytes handed to the child's stdin (pathspecs a
/// command reads with `--pathspec-from-file=-`).
pub(crate) fn run_long_write_with_input(
    command: &mut Command,
    input: Option<&[u8]>,
    cancel: &crate::process_tree::Cancel,
    ceiling: Duration,
) -> Result<RawOutput, String> {
    run_observed_write(command, input, cancel, ceiling, || {})
}

/// Record the actual child start. A wait or process registration failure
/// afterwards cannot establish that a network write never happened.
pub(crate) fn run_observed_write(
    command: &mut Command,
    input: Option<&[u8]>,
    cancel: &crate::process_tree::Cancel,
    ceiling: Duration,
    mut started: impl FnMut(),
) -> Result<RawOutput, String> {
    use crate::process_tree::{RunError, run_cancellable};
    match run_cancellable(command, input, ceiling, cancel, |command| {
        let child = spawn(command)?;
        started();
        Ok(child)
    }) {
        Ok(finished) => Ok((finished.status, finished.stdout, finished.stderr)),
        Err(RunError::Spawn(error) | RunError::Wait(error)) => {
            Err(format!("could not run git: {error}"))
        }
        Err(RunError::TimedOut) => Err(timeout_message(ceiling)),
        Err(RunError::Cancelled) => Err(CANCELLED.to_owned()),
        // git finished; only a process its hook started still holds the
        // output. A write that succeeded did happen, so its result stands
        // (its output is what was lost); a failure says what held it.
        Err(RunError::OutputHeld(status)) if status.success() => {
            tracing::warn!(
                "git finished, but a process its hook started still holds its output; \
                 continuing without that output"
            );
            Ok((status, Vec::new(), Vec::new()))
        }
        Err(RunError::OutputHeld(status)) => {
            Err(format!("{OUTPUT_HELD} (git exited with {status})"))
        }
    }
}

/// The start of the error of a long write that failed while a process its
/// hook started still held git's output open.
const OUTPUT_HELD: &str = "a process the project's hook started kept git's output open";

/// Whether an error from [`run_long_write`] is a failure whose output a
/// hook's leftover process held ([`OUTPUT_HELD`]).
pub(crate) fn output_held(error: &str) -> bool {
    error.starts_with(OUTPUT_HELD)
}

/// A `git -C <dir>` with the daemon's usual environment, for a caller that
/// adds its own arguments ([`run_long_write`]).
pub(crate) fn command_in(dir: &Path) -> Command {
    command(dir)
}

/// Runs git for one path-valued answer (`rev-parse --show-toplevel` and the
/// like), keeping the path byte-exact.
///
/// Only the single trailing newline git adds is stripped, never other
/// whitespace, so a directory named `checkout ` stays distinct from
/// `checkout`. Output that is not valid UTF-8 is an error rather than a lossy
/// path: the protocol carries paths as strings, so such a path is skipped.
pub fn run_path_with_timeout<I, S>(dir: &Path, args: I, limit: Duration) -> Result<PathBuf, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    path_output(run_bytes_with_timeout(dir, args, limit)?)
}

/// `git log` for a caller that parses what it prints. With
/// `log.showSignature=true` git writes each signature check to stdout before
/// the commit (t3code #29124), and `i18n.logOutputEncoding` picks bytes the
/// caller would decode as UTF-8.
pub(crate) const LOG: [&str; 3] = ["log", "--no-show-signature", "--encoding=UTF-8"];

/// The branch checked out in `dir`, unborn branches included; `None` for a
/// detached `HEAD`. An error when git could not say (a timeout keeps
/// [`timed_out`]'s message).
///
/// Never `symbolic-ref --short`: beside a tag of the same name that prints
/// `heads/<branch>`, which is not the branch's name (t3code #24258).
pub(crate) fn current_branch(dir: &Path, limit: Duration) -> Result<Option<String>, String> {
    let (status, stdout, stderr) = run_raw(dir, ["symbolic-ref", "--quiet", "HEAD"], limit)?;
    match status.code() {
        Some(0) => Ok(branch_of_ref(&String::from_utf8_lossy(&stdout))),
        // `--quiet` answers a detached `HEAD` with this status alone.
        Some(1) => Ok(None),
        _ => Err(failure_message(status, &stderr)),
    }
}

/// The branch a full ref names (`refs/heads/main` is `main`), trimmed;
/// `None` for anything that is not a branch.
pub(crate) fn branch_of_ref(reference: &str) -> Option<String> {
    reference
        .trim()
        .strip_prefix("refs/heads/")
        .filter(|branch| !branch.is_empty())
        .map(ToOwned::to_owned)
}

/// A path from git's stdout: one trailing newline stripped, UTF-8 required.
fn path_output(mut bytes: Vec<u8>) -> Result<PathBuf, String> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|_| "git printed a path that is not valid UTF-8".to_owned())
}

fn timeout_message(limit: Duration) -> String {
    format!("git timed out after {}s", limit.as_secs())
}

/// Whether an error from [`run_with_timeout`] means the child was killed.
pub fn timed_out(error: &str) -> bool {
    error.starts_with("git timed out after ")
}

/// A lock a failed git run named (ADR-194).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldLock {
    /// The lock file as git printed it (`…/index.lock`, `.git/config.lock`),
    /// or the ref's name when `ref_changed`.
    pub(crate) path: String,
    /// Another git changed the ref between this git reading it and updating
    /// it. No lock file is held: a rerun simply reads the new value.
    pub(crate) ref_changed: bool,
}

impl HeldLock {
    fn file(path: String) -> Self {
        Self {
            path,
            ref_changed: false,
        }
    }

    fn changed_ref(name: String) -> Self {
        Self {
            path: name,
            ref_changed: true,
        }
    }
}

/// What a git failure says another git holds (ADR-194).
///
/// Recognises `Unable to create '<path>.lock': File exists` (the index,
/// `packed-refs`, a ref), `could not lock config file <path>: File exists`
/// (reported as `<path>.lock`, the file actually held), and two ref races:
/// `cannot lock ref '<ref>': is at … but expected …` and git 2.53's
/// `fetching ref <ref> failed: incorrect old value provided`. A permission
/// error or a `refs/a` versus `refs/a/b` clash is not a lock and is not
/// reported. Lines from the remote (`remote: …`) describe its own locks and are
/// skipped. Git speaks the C locale here ([`sanitize`]).
pub(crate) fn lock_failure(stderr: &str) -> Option<HeldLock> {
    stderr.lines().find_map(lock_in_line)
}

/// [`lock_failure`] for git's first line only, after any `hint:` advice.
///
/// A command that runs hooks (`commit`, `push`) prints their output before its
/// own error, and a hook that itself tripped over a lock (often the very lock
/// its parent git holds) is the hook's failure, not a lock to wait out. Git
/// can print advice before refusing: git 2.56 warns that the grafts file
/// [`sanitize`] points at is deprecated on every run.
pub(crate) fn leading_lock_failure(stderr: &str) -> Option<HeldLock> {
    stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("hint:"))
        .and_then(lock_in_line)
}

fn lock_in_line(line: &str) -> Option<HeldLock> {
    let line = line.trim();
    if line.starts_with("remote:") {
        return None;
    }
    if let Some(at) = line.find("Unable to create ") {
        let rest = &line[at + "Unable to create ".len()..];
        return quoted(rest, ": File exists")
            .filter(|path| path.ends_with(".lock"))
            .map(HeldLock::file);
    }
    if let Some(at) = line.find("could not lock config file ") {
        let rest = &line[at + "could not lock config file ".len()..];
        if let Some((path, why)) = rest.rsplit_once(": ")
            && why.starts_with("File exists")
        {
            return Some(HeldLock::file(format!("{}.lock", path.trim())));
        }
    }
    if let Some(at) = line.find("cannot lock ref ") {
        let rest = &line[at + "cannot lock ref ".len()..];
        if rest.contains(" but expected ") {
            return quoted(rest, ": ").map(HeldLock::changed_ref);
        }
    }
    if let Some(rest) = line.strip_prefix("error: fetching ref ")
        && rest.ends_with("failed: incorrect old value provided")
    {
        return rest
            .split_whitespace()
            .next()
            .map(|name| HeldLock::changed_ref(name.to_owned()));
    }
    None
}

/// A ref a fetch found already created when it went to create it: another
/// fetch created the same remote-tracking ref first. Git 2.47 says
/// `cannot lock ref '<ref>': reference already exists`, git 2.53
/// `fetching ref <ref> failed: reference already exists`.
///
/// Only a fetch reads it as a race, and only for one rerun: anywhere else (an
/// `update-ref` that must create) it is a real collision, and a fetch whose
/// rerun meets it again fails with it.
fn fetch_ref_created_meanwhile(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.trim();
        !line.starts_with("remote:")
            && ((line.contains("cannot lock ref '")
                && line.ends_with("': reference already exists"))
                || (line.starts_with("error: fetching ref ")
                    && line.ends_with("failed: reference already exists")))
    })
}

/// Git prints apostrophes in paths verbatim. Only the closing quote
/// immediately before the diagnostic ends the path or ref.
fn quoted(text: &str, diagnostic: &str) -> Option<String> {
    let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let (name, reason) = text[1..].rsplit_once(quote)?;
    (!name.is_empty() && reason.starts_with(diagnostic)).then(|| name.to_owned())
}

/// What one git run printed and how it ended.
pub(crate) type RawOutput = (ExitStatus, Vec<u8>, Vec<u8>);

/// The exit code git's `die()` uses. A failing hook makes `commit` and `push`
/// exit 1 whatever the hook printed or returned, so 128 with a lock on the
/// first line is git's own refusal.
const GIT_DIED: i32 = 128;

/// A failed run that names a lock anywhere in its stderr, for `git add`.
pub(crate) fn failed_on_lock((status, _, stderr): &RawOutput) -> Option<HeldLock> {
    if status.success() {
        return None;
    }
    lock_failure(&String::from_utf8_lossy(stderr))
}

/// Git registers submodules before checkout. Require the config error
/// immediately before the fatal registration error. A lock elsewhere in
/// the output could come from a checkout that must never be replayed.
pub(crate) fn submodule_registration_lock((status, _, stderr): &RawOutput) -> Option<HeldLock> {
    if status.code() != Some(GIT_DIED) {
        return None;
    }
    let stderr = String::from_utf8_lossy(stderr);
    let mut lines = stderr.trim_end().lines().rev();
    let fatal = lines.next()?;
    if !fatal.starts_with("fatal: Failed to register url for submodule path ")
        && !fatal.starts_with("fatal: Failed to register update mode for submodule path ")
        && !fatal.starts_with("fatal: Failed to register submodule ")
    {
        return None;
    }
    let path = lines
        .next()?
        .strip_prefix("error: could not lock config file ")?
        .strip_suffix(": File exists")?;
    Some(HeldLock::file(format!("{path}.lock")))
}

/// A run git itself abandoned because of a lock: it died (exit 128) and the
/// first thing it printed names the lock. A hook's output, even one that
/// starts with a lock message, never matches.
pub(crate) fn died_on_lock((status, _, stderr): &RawOutput) -> Option<HeldLock> {
    if status.code() != Some(GIT_DIED) {
        return None;
    }
    leading_lock_failure(&String::from_utf8_lossy(stderr))
}

/// [`died_on_lock`] for this worktree's own index lock only, the one
/// `git commit` takes before any hook runs: rerunning such a commit repeats
/// nothing. `index` is the worktree's index file
/// (`rev-parse --path-format=absolute --git-path index`).
///
/// Only git's direct `fatal: Unable to create '<index>.lock': File exists`
/// counts. A ref lock is taken after the hooks ran, and git reports it nested
/// (`fatal: cannot lock ref 'HEAD': Unable to create '…/refs/heads/feature/
/// search-index.lock': File exists`): that failure is reported, not retried,
/// however the branch is named.
pub(crate) fn died_on_index_lock(output: &RawOutput, index: &Path) -> Option<HeldLock> {
    let (status, _, stderr) = output;
    if status.code() != Some(GIT_DIED) {
        return None;
    }
    let stderr = String::from_utf8_lossy(stderr);
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("hint:"))?;
    let rest = line.strip_prefix("fatal: Unable to create ")?;
    quoted(rest, ": File exists")
        .filter(|path| is_lock_of(path, index))
        .map(HeldLock::file)
}

/// Whether `printed`, a lock path as git printed it, is `<target>.lock`. Git
/// prints the lock's absolute path without resolving symlinks, while
/// `rev-parse --path-format=absolute` resolves them, so the folders are also
/// compared after resolving.
fn is_lock_of(printed: &str, target: &Path) -> bool {
    let Some(stem) = printed.strip_suffix(".lock").map(Path::new) else {
        return false;
    };
    if stem == target {
        return true;
    }
    if stem.file_name().is_none() || stem.file_name() != target.file_name() {
        return false;
    }
    match (stem.parent(), target.parent()) {
        (Some(printed_dir), Some(target_dir)) => {
            match (printed_dir.canonicalize(), target_dir.canonicalize()) {
                (Ok(printed_dir), Ok(target_dir)) => printed_dir == target_dir,
                _ => false,
            }
        }
        _ => false,
    }
}

/// How many more times a git write that found a lock held is tried.
const LOCK_RETRIES: u32 = 5;

/// The pause before each of those tries: most locks belong to an agent's own
/// git, which finishes within a few hundred milliseconds.
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(100);

/// The budget of a git write that waits out a held lock (ADR-194): up to
/// [`LOCK_RETRIES`] more tries, [`LOCK_RETRY_DELAY`] apart, all inside one
/// deadline. The caller runs the command, so it can check before each rerun
/// that what it is about to write is still what it checked the first time.
pub(crate) struct LockRetry {
    deadline: Instant,
    retries: u32,
}

impl LockRetry {
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            deadline: Instant::now() + limit,
            retries: 0,
        }
    }

    /// The time left for the next run.
    pub(crate) fn remaining(&self) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1))
    }

    /// Whether a run that found a lock `held` is tried again. When it is, the
    /// pause has already passed when this returns.
    pub(crate) fn again(&mut self, held: bool) -> bool {
        if !held
            || self.retries >= LOCK_RETRIES
            || self.deadline.saturating_duration_since(Instant::now()) <= LOCK_RETRY_DELAY
        {
            return false;
        }
        self.retries += 1;
        std::thread::sleep(LOCK_RETRY_DELAY);
        true
    }
}

/// Runs a long git write ([`run_long_write`]), trying again while `retry_on`
/// finds a lock it may wait out (ADR-194). For writes that need no check
/// between tries. The tries share `ceiling`, and `cancel` ends the one
/// running. Returns the last run as it ended; a lock still held is never
/// removed, only reported.
pub(crate) fn run_long_write_command(
    mut make: impl FnMut() -> Command,
    retry_on: fn(&RawOutput) -> Option<HeldLock>,
    cancel: &crate::process_tree::Cancel,
    ceiling: Duration,
) -> Result<RawOutput, String> {
    let mut retry = LockRetry::new(ceiling);
    loop {
        let output = run_long_write(&mut make(), cancel, retry.remaining())?;
        if !retry.again(retry_on(&output).is_some()) {
            return Ok(output);
        }
    }
}

/// The stall limit for network git: a transfer below 1000 bytes a second for
/// 30 seconds is abandoned instead of holding its whole deadline on a dead
/// socket (t3code #57500). A slow but live remote can trip it too, so a read
/// that failed this way is retried once without it.
const STALL_LIMIT: [&str; 4] = [
    "-c",
    "http.lowSpeedLimit=1000",
    "-c",
    "http.lowSpeedTime=30",
];

/// ssh for network git when nobody chose one: never prompts (a passphrase or
/// an unknown host key fails at once instead of waiting on a terminal nobody
/// watches) and gives up on an unreachable host after 10 seconds.
const BATCH_SSH: &str = "ssh -o BatchMode=yes -o ConnectTimeout=10";

/// A `git -C <dir>` for talking to a remote (`ls-remote`, `fetch`, `push`,
/// `submodule update`) that never waits on a person or a stalled transfer
/// (ADR-194), as rein-skills' clones already run.
///
/// - [`STALL_LIMIT`] when `stall_limit` is set;
/// - `GIT_ASKPASS` set but empty: git asks a credential helper as usual, but
///   never falls back to `core.askPass` or `SSH_ASKPASS` (a desktop's GUI
///   prompt), and with `GIT_TERMINAL_PROMPT=0` it fails with "could not read
///   Username" instead of waiting;
/// - [`BATCH_SSH`] when `default_ssh` ([`uses_default_ssh`], asked once per
///   operation): someone's own ssh wins.
pub(crate) fn network_command(dir: &Path, stall_limit: bool, default_ssh: bool) -> Command {
    let mut command = command(dir);
    if stall_limit {
        command.args(STALL_LIMIT);
    }
    command
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never");
    if default_ssh {
        command.env("GIT_SSH_COMMAND", BATCH_SSH);
    }
    command
}

/// Whether network git in `dir` would run plain `ssh`: no `GIT_SSH_COMMAND`
/// or `GIT_SSH` in the daemon's environment and no `core.sshCommand` in the
/// repository's config (`GIT_SSH_COMMAND` would override it). One git call:
/// ask it once per operation, not per try.
pub(crate) fn uses_default_ssh(dir: &Path) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    !set("GIT_SSH_COMMAND") && !set("GIT_SSH") && ssh_config_is_default(dir)
}

fn ssh_config_is_default(dir: &Path) -> bool {
    // Exit 1 means unset; any other failure keeps rein's ssh as well.
    run_with_timeout(
        dir,
        ["config", "--get", "core.sshCommand"],
        observation_timeout(),
    )
    .map_or(true, |value| value.is_empty())
}

/// Whether a failed network read is worth one more run: it lost a race for a
/// remote-tracking ref (another fetch, maybe an agent's, updated or created
/// it at the same time) or its HTTP(S) transfer stalled or dropped (t3code
/// #19411, #57500). A refused connection or an HTTP status is not retried.
pub(crate) fn fetch_worth_retrying(stderr: &str) -> bool {
    lock_failure(stderr).is_some()
        || fetch_ref_created_meanwhile(stderr)
        || add::record_half_written(stderr)
        || transfer_dropped(stderr)
}

/// curl's codes for a transfer that stalled or broke off: 16 (HTTP/2
/// framing), 18 (partial file), 28 (timed out, the stall limit), 52 (empty
/// reply), 55 and 56 (send and receive failures), 92 (HTTP/2 stream). An
/// HTTP status (22) or a refused connection (7) is an answer, not a drop.
const DROPPED_TRANSFER_CODES: [&str; 7] = ["16", "18", "28", "52", "55", "56", "92"];

/// Whether an HTTP(S) transfer stalled (the stall limit fired) or dropped.
pub(crate) fn transfer_dropped(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("error: RPC failed; curl ") {
            let code = rest.split_whitespace().next().unwrap_or_default();
            return DROPPED_TRANSFER_CODES.contains(&code);
        }
        if let Some(url) = line.strip_prefix("fatal: unable to access '")
            && let Some((_, diagnostic)) = url.rsplit_once("': ")
        {
            return diagnostic.starts_with("Operation too slow")
                || diagnostic == "Recv failure: Connection reset by peer";
        }
        // OpenSSH includes the peer and numeric port. Do not match a host,
        // remote message or a URL that happens to contain the diagnostic.
        line.strip_prefix("Connection reset by ")
            .and_then(|rest| rest.rsplit_once(" port "))
            .is_some_and(|(peer, port)| {
                !peer.is_empty()
                    && !peer.contains(char::is_whitespace)
                    && port.parse::<u16>().is_ok()
            })
    })
}

/// A finished run as [`run_with_timeout`] answers it: trimmed stdout on
/// success, git's message otherwise.
pub(crate) fn into_text((status, stdout, stderr): RawOutput) -> Result<String, String> {
    if status.success() {
        Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
    } else {
        Err(failure_message(status, &stderr))
    }
}

/// Runs a network git that is safe to repeat in `dir`, with the stall limit,
/// and once more without it when [`fetch_worth_retrying`] says a rerun can
/// succeed. Both runs together stay inside `limit`.
///
/// Only for runs whose repetition changes nothing a person relies on:
/// `ls-remote`, a fetch into one remote-tracking ref, and the dry-run push
/// (`--dry-run --no-verify`: no hook, nothing sent). A real push is never
/// repeated.
pub(crate) fn run_network_read(
    dir: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<RawOutput, String> {
    run_network_read_with_ssh(dir, args, limit, uses_default_ssh, || Ok(()))
}

pub(crate) fn run_network_read_with_ssh(
    dir: &Path,
    args: &[&str],
    limit: Duration,
    choose_ssh: impl FnOnce(&Path) -> bool,
    before_spawn: impl Fn() -> Result<(), String>,
) -> Result<RawOutput, String> {
    let deadline = Instant::now() + limit;
    let default_ssh = choose_ssh(dir);
    let run = |stall| {
        before_spawn()?;
        crate::server::check_effect().map_err(|e| e.message)?;
        run_raw_command(
            network_command(dir, stall, default_ssh).args(args),
            deadline.saturating_duration_since(Instant::now()),
        )
    };
    let first = run(true)?;
    let (status, _, stderr) = &first;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if status.success()
        || remaining.is_zero()
        || !fetch_worth_retrying(&String::from_utf8_lossy(stderr))
    {
        return Ok(first);
    }
    run(false)
}

/// Runs a network git exactly once: a real push. Rerunning one after a
/// dropped transfer would resolve its branch again (an agent may have moved
/// it meanwhile), run the pre-push hook again, and could publish a commit
/// nobody asked to push; the caller reports the uncertain outcome instead.
#[cfg(all(test, unix))]
pub(crate) fn run_network_once(
    dir: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<RawOutput, String> {
    let mut command = network_command(dir, true, uses_default_ssh(dir));
    crate::server::check_effect().map_err(|e| e.message)?;
    run_raw_command(command.args(args), limit)
}

/// Whether a git command exits successfully.
#[cfg(test)]
pub fn succeeds<I, S>(dir: &Path, args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    spawn(
        command(dir)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .and_then(|mut child| child.wait())
    .is_ok_and(|status| status.success())
}

/// Normalises a path for comparison.
///
/// The path is canonicalised exactly as written first, so a `..` after a
/// symlink means what the filesystem says it means: `link -> checkout/subdir`
/// makes `link/..` the checkout, not the symlink's parent directory. Only when
/// the path does not exist is the longest existing ancestor canonicalised (as
/// written, again without interpreting `..` first) and `.`/`..` folded lexically
/// in the unresolved suffix.
pub fn norm(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return strip_verbatim(canonical);
    }
    let components: Vec<Component<'_>> = path.components().collect();
    for split in (0..components.len()).rev() {
        let mut prefix = PathBuf::new();
        for component in &components[..split] {
            prefix.push(component.as_os_str());
        }
        let Ok(canonical) = std::fs::canonicalize(&prefix) else {
            continue;
        };
        let mut out = canonical;
        for component in &components[split..] {
            out.push(component.as_os_str());
        }
        return strip_verbatim(fold(out));
    }
    fold(path.to_path_buf())
}

/// [`norm`], except that a final component that is a symlink is not followed.
///
/// Registration paths are compared exactly with the path a clear acts on, so a
/// registered path that has since been replaced by a symlink must keep its own
/// name instead of turning into the symlink's target (which may well be another
/// registered worktree). The parent is still normalised.
pub fn norm_listed(path: &Path) -> PathBuf {
    let is_symlink = path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    match (is_symlink, path.parent(), path.file_name()) {
        (true, Some(parent), Some(name)) => norm(parent).join(name),
        _ => norm(path),
    }
}

/// Folds `.` and `..` lexically, without consulting the filesystem.
pub(crate) fn fold(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Drops the Windows `\\?\` verbatim prefix canonicalisation adds.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path,
    }
}

/// The repository root of the repository containing `workspace`: its main
/// worktree, or for a bare repository the repository directory itself (the
/// common dir), which is where git commands about its linked worktrees run.
///
/// Bareness is git's answer (see [`is_bare`]), never the directory's name. A
/// non-bare repository whose common dir is not named `.git` (a
/// `--separate-git-dir` repository, a submodule) and a non-repository are
/// `None`. Bounded by [`OBSERVATION_GIT_TIMEOUT`] per git call because the
/// observation watcher calls it.
pub(crate) fn repo_of(workspace: &Path) -> Option<PathBuf> {
    repo_of_with(workspace, &CommonDirs::default())
}

/// [`repo_of`], asking whether the common dir is bare through `commons` (so a
/// listing asks once per common dir).
pub(crate) fn repo_of_with(workspace: &Path, commons: &CommonDirs) -> Option<PathBuf> {
    let common = observed_path(workspace, "--git-common-dir")?;
    let common = norm(&workspace.join(common));
    let bare = commons.is_bare(&common, OBSERVATION_GIT_TIMEOUT).ok()?;
    repo_at(common, bare)
}

/// [`repo_of`] for a caller that must not take a git that did not answer for
/// a checkout without a repository of its own.
pub(crate) fn find_repo_of(workspace: &Path, limit: Duration) -> Result<Option<PathBuf>, String> {
    let common = common_dir(workspace, limit)?;
    let bare = is_bare(&common, limit)?;
    Ok(repo_at(common, bare))
}

/// The repository whose common dir is `common`.
fn repo_at(common: PathBuf, bare: bool) -> Option<PathBuf> {
    if bare {
        return Some(common);
    }
    if common.file_name()? == ".git" {
        common.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

/// What git's config in `dir` says for `key`, `None` when it is not set or
/// empty. An error when git could not say.
pub(super) fn config_value(
    dir: &Path,
    key: &str,
    limit: Duration,
) -> Result<Option<String>, String> {
    let (status, stdout, stderr) = run_raw(dir, ["config", "--get", key], limit)?;
    if status.success() {
        let value = String::from_utf8_lossy(&stdout).trim().to_owned();
        return Ok(Some(value).filter(|value| !value.is_empty()));
    }
    // It exits 1 for a key that is not set.
    if status.code() == Some(1) && stderr.is_empty() {
        return Ok(None);
    }
    Err(failure_message(status, &stderr))
}

/// `path` as one word of a command that a person copies into a terminal: a POSIX
/// shell's, or PowerShell on Windows, where nothing in single quotes counts but
/// the quote itself.
pub(crate) fn shell_word(path: &Path) -> String {
    let text = path.display().to_string();
    let plain =
        |c: char| c.is_alphanumeric() || "/._-+=:@".contains(c) || (cfg!(windows) && c == '\\');
    if !text.is_empty() && !text.starts_with(['-', '@']) && text.chars().all(plain) {
        return text;
    }
    let quote = if cfg!(windows) { "''" } else { r"'\''" };
    format!("'{}'", text.replace('\'', quote))
}

/// The repository facts one containment decision may trust.
pub(crate) struct Layout {
    /// The common git directory.
    pub common: PathBuf,
    /// The real main working tree, never the metadata directory.
    pub main: PathBuf,
    /// Every registration, complete or not.
    pub snapshot: RegistrationSnapshot,
}

/// One complete, cross-checked view of the repository containing `workspace`.
///
/// Containment decisions use this rather than taking separate snapshots:
/// `complete` is false when an admin entry could not be read, so a missing
/// sibling can never be mistaken for an absent one.
///
/// The main checkout is never guessed. It is `core.worktree`, the workspace
/// itself when its `.git` file points at the common dir, a nearby directory
/// whose `.git` does, or a registration whose own `.git` proves it. A
/// registration alone proves nothing: `git worktree list` reports the metadata
/// directory as the main entry of a `--separate-git-dir` repository, and a
/// linked worktree is registered too. When none of those resolves, this is an
/// error rather than the first non-bare registration, because a checkout
/// placed against the wrong folder could land inside the real main checkout.
pub(crate) fn layout(workspace: &Path) -> Result<Layout, String> {
    let common = common_dir(workspace, OBSERVATION_GIT_TIMEOUT)?;
    let snapshot = registrations_in(
        workspace,
        &common,
        OBSERVATION_GIT_TIMEOUT,
        &CommonDirs::default(),
    )?;
    if !snapshot.complete {
        return Err("git could not read every worktree registration of this repository".to_owned());
    }
    let main = if let Some(repo) = repo_of(workspace).filter(|repo| {
        // `repo_of` answers a bare repository with its common dir itself,
        // which is git's fact rather than an inference. Any other answer is
        // the parent of a common dir named `.git`, which a metadata directory
        // can carry while the real checkout lives elsewhere, so it counts
        // only when that folder proves it holds the working tree.
        *repo == common
            || holds_working_tree(repo, workspace, &common, &snapshot, OBSERVATION_GIT_TIMEOUT)
    }) {
        repo
    } else if let Some(worktree) = core_worktree(&common, OBSERVATION_GIT_TIMEOUT)? {
        worktree
    } else if gitdir_points_at(workspace, &common) {
        // The main checkout of a `--separate-git-dir` repository (or a
        // submodule) is the directory whose `.git` file names the common dir.
        workspace.to_path_buf()
    } else if let Some(found) = find_checkout_pointing_at(&common) {
        found
    } else if let Some(registered) = snapshot
        .iter()
        .filter(|registration| !registration.bare && registration.path != common)
        .find(|registration| gitdir_points_at(&registration.path, &common))
        .map(|registration| registration.path.clone())
    {
        // A registration counts only when its own `.git` still points at this
        // common dir, which a linked worktree's never does.
        registered
    } else {
        return Err("the project's main checkout could not be found".to_owned());
    };
    Ok(Layout {
        common,
        main: norm(&main),
        snapshot,
    })
}

/// Whether `candidate` really holds the working tree of the repository whose
/// common dir is `common`.
///
/// [`repo_of`] infers a non-bare repository's main checkout as the parent of a
/// common dir named `.git`, and `git worktree list` reports a
/// `--separate-git-dir` repository's metadata directory the same way. A
/// metadata directory is not a working tree, so the inference counts only when
/// the workspace is itself the main checkout (a shortcut), or `core.worktree`
/// is unset and the candidate holds the working tree: its `.git` resolves to
/// the common dir, or a tracked path exists there as the candidate's own file.
/// A linked worktree nested inside its own main checkout passes on the tracked
/// path; a metadata parent with a linked worktree below it does not, because
/// the tracked name resolves into that worktree.
fn holds_working_tree(
    candidate: &Path,
    workspace: &Path,
    common: &Path,
    snapshot: &RegistrationSnapshot,
    limit: Duration,
) -> bool {
    // Being inside the candidate proves nothing by itself: a linked worktree
    // can sit inside the metadata directory's parent, which `repo_of` names
    // after the common dir's `.git`. The workspace being the main worktree
    // (its own git dir is the common dir; a linked worktree's is its admin
    // dir) is a shortcut; otherwise the candidate still has to prove it holds
    // the working tree below, which a linked worktree nested in its own main
    // checkout (`repo/.worktrees/one`) does and a metadata parent does not.
    if norm(workspace).starts_with(norm(candidate)) && workspace_is_main(workspace, common, limit) {
        return true;
    }
    match core_worktree(common, limit) {
        // Unset: the `.git` name is all the inference had, so the folder
        // itself has to prove it holds the checkout.
        Ok(None) => {}
        // Set (or unreadable): the repository names its own working tree, and
        // an inferred parent must never override it.
        Ok(Some(_)) | Err(_) => return false,
    }
    // Only a `.git` *file* proves a checkout whose git directory lives
    // elsewhere. A `.git` directory equal to the common dir proves nothing:
    // the parent of a metadata dir named `.git` has exactly that shape too.
    if gitdir_points_at(candidate, common) {
        return true;
    }
    tracked_path_exists(candidate, workspace, snapshot, common, limit)
}

/// Whether `workspace` is the repository's main worktree: its own git dir is
/// the common dir rather than an admin dir under `<common>/worktrees`.
fn workspace_is_main(workspace: &Path, common: &Path, limit: Duration) -> bool {
    match run_path_with_timeout(workspace, ["rev-parse", "--git-dir"], limit) {
        Ok(git_dir) => norm(&workspace.join(git_dir)) == norm(common),
        Err(_) => false,
    }
}

/// Whether a path tracked by the repository's `HEAD` exists in `candidate` as
/// the candidate's own file.
///
/// The last proof that a folder holds a working tree: a metadata directory
/// named `.git` holds none of the repository's files beside its git directory.
/// A tracked name can also resolve into a checkout that merely sits below the
/// candidate: with the metadata dir at `meta/.git` and a linked worktree at
/// `meta/docs`, the tracked `docs/README.md` is the worktree's own
/// `meta/docs/README.md`. Such a match says nothing about the candidate, so a
/// name counts only when it resolves inside the candidate and outside the
/// workspace and every registered worktree that lies strictly below the
/// candidate. The candidate itself, and a worktree that contains it, are not
/// excluded: its own tracked files still prove it, as for a linked worktree
/// nested inside its main checkout (`repo/.worktrees/one`) or a main checkout
/// moved inside its own linked worktree.
fn tracked_path_exists(
    candidate: &Path,
    workspace: &Path,
    snapshot: &RegistrationSnapshot,
    common: &Path,
    limit: Duration,
) -> bool {
    let Ok(listing) = run_bytes_with_timeout(
        common,
        ["--git-dir=.", "ls-tree", "-r", "-z", "--name-only", "HEAD"],
        limit,
    ) else {
        return false;
    };
    let candidate = norm(candidate);
    let workspace = norm(workspace);
    // Only a worktree strictly below the candidate can lend it a file. The
    // candidate itself and any worktree that contains it (a main checkout
    // moved inside its own linked worktree) are not excluded, or the
    // candidate's own tree could never count. Registration paths are already
    // normalised as listings are (see `norm_listed`).
    let below_candidate = |path: &Path| path != candidate && path.starts_with(&candidate);
    let excluded: Vec<&Path> = std::iter::once(workspace.as_path())
        .chain(
            snapshot
                .iter()
                .map(|registration| registration.path.as_path()),
        )
        .filter(|path| below_candidate(path))
        .collect();
    listing.split(|byte| *byte == 0).any(|name| {
        let Ok(name) = std::str::from_utf8(name) else {
            return false;
        };
        if name.is_empty() {
            return false;
        }
        let path = candidate.join(name);
        if !path.exists() {
            return false;
        }
        // Resolve the match before asking where it lives, so a symlink cannot
        // smuggle a link to another checkout in as the candidate's own file.
        let resolved = norm(&path);
        resolved.starts_with(&candidate)
            && !excluded.iter().any(|other| resolved.starts_with(other))
    })
}

/// Whether `checkout/.git` is a file whose target is `common`.
fn gitdir_points_at(checkout: &Path, common: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(checkout.join(".git")) else {
        return false;
    };
    let Some(target) = text.trim().strip_prefix("gitdir:") else {
        return false;
    };
    let target = Path::new(target.trim());
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        checkout.join(target)
    };
    norm(&target) == norm(common)
}

/// A nearby directory whose `.git` file points at `common`.
///
/// This covers the main checkout of a `--separate-git-dir` repository when the
/// caller started in a linked worktree and `core.worktree` is unset. Only
/// immediate children of the metadata directory's parent are considered, and
/// a candidate must still exist as a directory.
fn find_checkout_pointing_at(common: &Path) -> Option<PathBuf> {
    let parent = common.parent()?;
    for entry in std::fs::read_dir(parent).ok()?.flatten() {
        let path = entry.path();
        if path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            && gitdir_points_at(&path, common)
        {
            return Some(path);
        }
    }
    None
}

/// Whether the repository whose common dir is `common` is bare, as git
/// itself answers (`git --git-dir=<common> rev-parse --is-bare-repository`).
///
/// `Err` when git fails, times out, or answers anything but `true`/`false`.
pub(crate) fn is_bare(common: &Path, limit: Duration) -> Result<bool, String> {
    let answer = run_with_timeout(
        common,
        ["--git-dir=.", "rev-parse", "--is-bare-repository"],
        limit,
    )?;
    match answer.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "git could not tell whether the repository is bare: {other}"
        )),
    }
}

/// The `core.worktree` of the repository whose common dir is `common`,
/// resolved against it when relative and normalised; `None` when unset.
fn core_worktree(common: &Path, limit: Duration) -> Result<Option<PathBuf>, String> {
    let (status, stdout, stderr) = run_raw(
        common,
        ["--git-dir=.", "config", "--get", "core.worktree"],
        limit,
    )?;
    if status.success() {
        let value = path_output(stdout)?;
        return Ok((!value.as_os_str().is_empty()).then(|| norm(&common.join(value))));
    }
    // `git config --get` exits 1 for a key that is not set.
    if status.code() == Some(1) && stderr.is_empty() {
        return Ok(None);
    }
    Err(failure_message(status, &stderr))
}

/// One `rev-parse` path for the observation watcher, byte-exact and bounded by
/// [`OBSERVATION_GIT_TIMEOUT`]; `None` when git fails or the path is not UTF-8.
fn observed_path(workspace: &Path, flag: &str) -> Option<PathBuf> {
    match run_path_with_timeout(workspace, ["rev-parse", flag], OBSERVATION_GIT_TIMEOUT) {
        Ok(path) => (!path.as_os_str().is_empty()).then_some(path),
        Err(error) => {
            if timed_out(&error) {
                tracing::debug!(
                    %error,
                    workspace = %workspace.display(),
                    flag,
                    "git path lookup timed out"
                );
            }
            None
        }
    }
}

/// The common git directory of `repo`, normalised.
///
/// Bounded by the caller's deadline because clearing uses it to inspect the
/// worktree admin directories for an in-progress rebase or bisect.
pub fn common_dir(repo: &Path, limit: Duration) -> Result<PathBuf, String> {
    let common = run_path_with_timeout(repo, ["rev-parse", "--git-common-dir"], limit)?;
    Ok(norm(&repo.join(common)))
}

/// Common dirs resolved once per repository, for one clear or one listing.
///
/// Every registration snapshot cross-checks git's answer against the admin
/// entries under the common dir, and clearing inspects those admin entries
/// too; resolving it with `rev-parse --git-common-dir` for every snapshot
/// would cost one git spawn each. Whether each common dir is bare (see
/// [`is_bare`]) is kept next to it, for [`repo_of_with`] and the metadata
/// fallback. Only successful lookups are kept, so a timeout is retried by the
/// next caller.
#[derive(Debug, Default)]
pub struct CommonDirs(std::sync::Mutex<CommonCache>);

/// What [`CommonDirs`] has learned so far.
#[derive(Debug, Default)]
pub struct CommonCache {
    /// Common dir by repository.
    dirs: HashMap<PathBuf, PathBuf>,
    /// Bareness by common dir.
    bare: HashMap<PathBuf, bool>,
}

impl CommonDirs {
    /// The common dir of `repo`, asking git (bounded by `limit`) only the
    /// first time.
    pub fn get(&self, repo: &Path, limit: Duration) -> Result<PathBuf, String> {
        if let Some(common) = self.lock().dirs.get(repo) {
            return Ok(common.clone());
        }
        let common = common_dir(repo, limit)?;
        self.lock().dirs.insert(repo.to_path_buf(), common.clone());
        Ok(common)
    }

    /// Whether the repository whose common dir is `common` is bare (see
    /// [`is_bare`]), asking git (bounded by `limit`) only the first time.
    pub fn is_bare(&self, common: &Path, limit: Duration) -> Result<bool, String> {
        if let Some(bare) = self.lock().bare.get(common) {
            return Ok(*bare);
        }
        let bare = is_bare(common, limit)?;
        self.lock().bare.insert(common.to_path_buf(), bare);
        Ok(bare)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CommonCache> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The top level of the checkout containing `workspace`, normalised.
///
/// Bounded by [`OBSERVATION_GIT_TIMEOUT`] because the observation watcher
/// calls it.
pub fn toplevel(workspace: &Path) -> Option<PathBuf> {
    observed_path(workspace, "--show-toplevel").map(|top| norm(&top))
}

/// [`toplevel`] with the git call killed after `limit`, for a caller under
/// its own deadline.
pub fn toplevel_within(workspace: &Path, limit: Duration) -> Option<PathBuf> {
    run_path_with_timeout(workspace, ["rev-parse", "--show-toplevel"], limit)
        .ok()
        .filter(|top| !top.as_os_str().is_empty())
        .map(|top| norm(&top))
}

/// Whether `workspace` is a linked worktree rather than a main checkout.
///
/// The two directories are asked for separately so each path is read
/// byte-exact; a combined answer would have to be split on newlines.
pub fn is_linked_worktree(workspace: &Path) -> bool {
    // Both in one call when the answer is unambiguous (two lines).
    let Ok(answer) = run_bytes_with_timeout(
        workspace,
        ["rev-parse", "--git-dir", "--git-common-dir"],
        OBSERVATION_GIT_TIMEOUT,
    ) else {
        // Not a repository (or no answer): asking separately fails the same.
        return false;
    };
    let combined = Some(answer).and_then(|mut bytes| {
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        let text = String::from_utf8(bytes).ok()?;
        let (dir, common) = text.split_once('\n')?;
        (!common.contains('\n')).then(|| (PathBuf::from(dir), PathBuf::from(common)))
    });
    let (dir, common) = match combined {
        Some(found) => found,
        None => {
            let (Some(dir), Some(common)) = (
                observed_path(workspace, "--git-dir"),
                observed_path(workspace, "--git-common-dir"),
            ) else {
                return false;
            };
            (dir, common)
        }
    };
    norm(&workspace.join(dir)) != norm(&workspace.join(common))
}

/// The top level of the checkout at `workspace` when it is a linked
/// worktree, else `None`: [`is_linked_worktree`] then [`toplevel`], asked of
/// git in one call (ADR-125).
///
/// The three paths come back one per line. A path holding a newline would
/// make that ambiguous, so any answer that is not exactly three lines (or a
/// failure, as in a bare repository, which has no top level) is asked again
/// the separate, byte-exact way.
pub fn linked_toplevel(workspace: &Path) -> Option<PathBuf> {
    let combined = run_bytes_with_timeout(
        workspace,
        [
            "rev-parse",
            "--git-dir",
            "--git-common-dir",
            "--show-toplevel",
        ],
        OBSERVATION_GIT_TIMEOUT,
    )
    .ok()
    .and_then(|mut bytes| {
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        let text = String::from_utf8(bytes).ok()?;
        let lines: Vec<&str> = text.split('\n').collect();
        match lines.as_slice() {
            [dir, common, top] => Some((
                PathBuf::from(dir),
                PathBuf::from(common),
                PathBuf::from(top),
            )),
            _ => None,
        }
    });
    match combined {
        Some((dir, common, top)) => {
            (norm(&workspace.join(dir)) != norm(&workspace.join(common))).then(|| norm(&top))
        }
        None => is_linked_worktree(workspace)
            .then(|| toplevel(workspace))
            .flatten(),
    }
}

/// One complete pre-turn checkpoint of a worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The tree of the whole worktree, as a git tree hash.
    pub tree: String,
    /// Repository-relative paths (or folders, with a trailing `/`) git ignored
    /// when the tree was taken, sorted.
    ///
    /// Ignored content is outside the tree by design, so its absence from the
    /// tree says nothing about whether it existed. Recording what was ignored
    /// keeps a restore from deleting it on the tree's word.
    pub ignored: Vec<String>,
}

/// Most ignored paths one checkpoint records.
///
/// Past this the listing is not complete, and a restore cannot tell an ignored
/// path from one the tree simply never saw, so the checkpoint is refused.
pub const MAX_CHECKPOINT_IGNORED: usize = 10_000;

/// How long the pre-prompt checkpoint may take before the prompt is sent
/// without it (ADR-223). t3code bounds its baseline capture the same way
/// (#34849): a person's message never waits on a slow checkout for long.
pub const CHECKPOINT_BUDGET: Duration = Duration::from_secs(5);

/// The reason a turn records when its checkpoint ran out of time; the restore
/// names it.
pub const CAPTURE_TOO_SLOW: &str = "capturing this checkout's files took longer than a message waits for, so it was sent without a file checkpoint";

/// Why a capture under a deadline gave no checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    /// The checkpoint cannot be complete; the reason names why.
    Incomplete(String),
    /// The capture did not finish before its deadline.
    TooSlow,
}

/// The time one capture may spend: an optional overall deadline, and the most
/// any one git call may take.
#[derive(Clone, Copy, Debug)]
struct Bound {
    deadline: Option<Instant>,
    /// The most one git call may take; [`observation_timeout`] when `None`.
    step: Option<Duration>,
}

impl Bound {
    /// No overall deadline: each git call keeps its own.
    const NONE: Self = Self {
        deadline: None,
        step: None,
    };

    /// The limit for the next git call, or the too-slow reason once the
    /// deadline has passed.
    fn limit(self) -> Result<Duration, String> {
        let step = self.step.unwrap_or_else(observation_timeout);
        match self.deadline {
            None => Ok(step),
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    Err(CAPTURE_TOO_SLOW.to_owned())
                } else {
                    Ok(left.min(step))
                }
            }
        }
    }

    /// Whether the overall deadline has passed.
    fn expired(self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// The reason for a git call killed after `limit`.
    fn too_slow(self, limit: Duration) -> String {
        if self.deadline.is_some() {
            CAPTURE_TOO_SLOW.to_owned()
        } else {
            format!(
                "git took longer than {}s to read this checkout's files",
                limit.as_secs().max(1)
            )
        }
    }
}

/// The whole worktree at this instant, as a checkpoint.
///
/// The tree is built with plumbing in a fresh scratch index (see
/// [`worktree_tree`]), so it covers every tracked file and every untracked file
/// git does not ignore, keeps git's modes (the executable bit, a symlink's
/// target) and already records a rename as the old path restored plus the new
/// path removed. The real index and its lock are never touched. `Ok(None)` when
/// the repository has no commit yet or git fails: such a turn has no complete
/// checkpoint to rewind to.
///
/// No attribute source can convert the stored bytes: not `.gitattributes`, not
/// `.git/info/attributes`, and not the global `core.attributesFile`. A clean
/// filter and `core.autocrlf` never run either. `Err` names why a checkpoint
/// cannot be complete — more ignored paths than [`MAX_CHECKPOINT_IGNORED`], a
/// file that is there but cannot be read, a folder git could not open (its
/// untracked files would go unlisted), a worktree git cannot list, or git
/// taking too long — and the caller records that reason so a restore refuses
/// with it.
///
/// Ignored files are outside the tree by design (they are build output, not
/// work), so the checkpoint records which ignored paths were present (see
/// [`Checkpoint::ignored`]). A restore never touches those paths. The daemon
/// itself always captures under a deadline ([`checkpoint_commit_within`]).
#[cfg(test)]
pub fn checkpoint_commit(workspace: &Path) -> Result<Option<Checkpoint>, String> {
    capture_checkpoint(workspace, Bound::NONE)
}

/// [`checkpoint_commit`] that gives up at `deadline` (ADR-223).
///
/// Every git call it makes is killed at the deadline at the latest, so it
/// returns soon after it. Any failure once the deadline has passed is
/// [`CaptureError::TooSlow`]. The files hashed before then are remembered, so
/// the next capture of the same checkout starts further on.
pub fn checkpoint_commit_within(
    workspace: &Path,
    deadline: Instant,
) -> Result<Option<Checkpoint>, CaptureError> {
    let bound = Bound {
        deadline: Some(deadline),
        step: None,
    };
    match capture_checkpoint(workspace, bound) {
        Ok(Some(checkpoint)) => Ok(Some(checkpoint)),
        _ if bound.expired() => Err(CaptureError::TooSlow),
        Ok(None) => Ok(None),
        Err(reason) => Err(CaptureError::Incomplete(reason)),
    }
}

/// How long a warm-up may hash after a capture ran out of time.
const WARM_LIMIT: Duration = Duration::from_secs(120);

/// Most warm-ups running at once, machine-wide (one per checkout).
const WARM_AT_ONCE: usize = 2;

/// The checkouts being warmed up now.
static WARMING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Hashes the files of a checkout whose capture ran out of time into the
/// checkpoint cache, without recording a checkpoint (t3code #54601).
///
/// A large checkout would otherwise time out on every message: each capture
/// starts from the same cold cache. One warm-up per checkout and at most
/// [`WARM_AT_ONCE`] at a time, each bounded by [`WARM_LIMIT`]. Blocking; run it
/// on the blocking pool after the prompt has gone.
pub fn warm_checkpoint_cache(workspace: &Path) -> bool {
    let Some(repo) = toplevel(workspace) else {
        return false;
    };
    {
        let mut warming = WARMING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if warming.len() >= WARM_AT_ONCE || warming.contains(&repo) {
            return false;
        }
        warming.push(repo.clone());
    }
    struct Release(PathBuf);
    impl Drop for Release {
        fn drop(&mut self) {
            WARMING
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|repo| *repo != self.0);
        }
    }
    let _release = Release(repo.clone());
    let bound = Bound {
        deadline: Some(Instant::now() + WARM_LIMIT),
        step: Some(WARM_LIMIT),
    };
    match worktree_tree(&repo, bound) {
        Ok(tree) => tree.is_some(),
        Err(error) => {
            tracing::debug!(%error, "the checkpoint warm-up stopped early");
            false
        }
    }
}

/// [`checkpoint_commit`] under `bound`.
fn capture_checkpoint(workspace: &Path, bound: Bound) -> Result<Option<Checkpoint>, String> {
    if run_with_timeout(workspace, ["rev-parse", "HEAD"], bound.limit()?)
        .ok()
        .filter(|head| !head.is_empty())
        .is_none()
    {
        return Ok(None);
    }
    let Some(repo) =
        run_path_with_timeout(workspace, ["rev-parse", "--show-toplevel"], bound.limit()?)
            .ok()
            .filter(|top| !top.as_os_str().is_empty())
            .map(|top| norm(&top))
    else {
        return Ok(None);
    };
    // A file that is there but cannot be read, or a folder git could not
    // list, makes the checkpoint incomplete: recording what is inside as
    // absent would let a restore delete it.
    let Some(tree) = worktree_tree(&repo, bound)? else {
        return Ok(None);
    };
    let ignored = ignored_paths(workspace, bound)
        .map_err(|error| format!("git could not list this checkout's ignored paths: {error}"))?;
    Ok(Some(Checkpoint { tree, ignored }))
}

/// The tree of the whole worktree at `repo` as it is now, written with
/// plumbing into a fresh scratch index.
///
/// Every path is hashed with `hash-object --no-filters` and entered with
/// `update-index --index-info`, so the stored bytes are exactly the bytes on
/// disk whatever the attributes say. The checkpoint and the restore plan both
/// use this one builder, so the plan compares two trees made the same way and
/// never reads the working tree through git's conversion rules.
///
/// Only files the checkpoint cache cannot vouch for are hashed (see
/// [`StatKey`]): regular files in `--stdin-paths` batches, symlink targets in
/// one more batch, and a path that protocol cannot carry (one with a newline,
/// or starting with a quote) on its own. `Ok(None)` when the tree could not be
/// written. `Err` when git could not list the whole worktree (a folder it
/// could not open), when a path that is still there could not be read
/// (leaving it out would record it as absent, and a restore would then delete
/// it), or when git ran out of time. The reason names the path and is the
/// caller's to place in time.
fn worktree_tree(repo: &Path, bound: Bound) -> Result<Option<String>, String> {
    let mut learned = Learned::new(repo);
    let (status, listed, stderr) = run_raw(
        repo,
        [
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--full-name",
        ],
        bound.limit()?,
    )?;
    if !status.success() {
        return Err(failure_message(status, &stderr));
    }
    // `ls-files` warns and still exits 0 when it cannot open a folder (or a
    // folder's `.gitignore`), and the untracked files inside are simply not
    // listed. A tree without them would record them as absent.
    if let Some(reason) = unlisted_folder(&stderr) {
        return Err(reason);
    }
    let paths = nul_paths(&listed)?;
    // `core.filemode=false` makes git ignore the executable bit; the tree must
    // record what git would have recorded.
    let filemode = run_with_timeout(repo, ["config", "--bool", "core.filemode"], bound.limit()?)
        .map_or(true, |value| value != "false");
    let indexed = indexed_gitlinks(repo, bound.limit()?)?;
    let known = learned.known();
    let unique: std::collections::BTreeSet<&str> = paths.iter().map(String::as_str).collect();
    let mut entries: Vec<(&str, u32, String)> = Vec::with_capacity(unique.len());
    // What the cache cannot vouch for, to hash below.
    let mut files: Vec<(&str, u32, StatKey)> = Vec::new();
    let mut links: Vec<(&str, Vec<u8>, StatKey)> = Vec::new();
    // What the cache names, once git confirms it still has the blob.
    let mut reused: Vec<Reused<'_>> = Vec::new();
    for path in unique {
        // `ls-files` names an untracked nested repository with a trailing
        // slash; the tree entry is the repository itself.
        let tree_path = path.strip_suffix('/').unwrap_or(path);
        if tree_path.is_empty() {
            continue;
        }
        let absolute = repo.join(tree_path);
        // A path that disappeared while the tree was being built is left out:
        // `git add -A` would have recorded it as removed. Any other error (a
        // folder on the way that cannot be searched) leaves the path's state
        // unknown, and recording it as absent would let a restore delete it.
        let meta = match absolute.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if is_absent(&error) => continue,
            Err(error) => return Err(format!("{tree_path} could not be read: {error}")),
        };
        if meta.file_type().is_symlink() {
            let target = match std::fs::read_link(&absolute) {
                Ok(target) => path_to_bytes(&target),
                Err(error) if is_absent(&error) => continue,
                Err(error) => return Err(format!("{tree_path} could not be read: {error}")),
            };
            let key = StatKey::of(&meta);
            match known_blob(&known, tree_path, key) {
                Some(object) => reused.push((tree_path, MODE_SYMLINK, key, object, Some(target))),
                None => links.push((tree_path, target, key)),
            }
        } else if meta.is_file() {
            let mode = if filemode && is_executable(&meta) {
                MODE_EXECUTABLE
            } else {
                0o100644
            };
            let key = StatKey::of(&meta);
            match known_blob(&known, tree_path, key) {
                Some(object) => reused.push((tree_path, mode, key, object, None)),
                None => files.push((tree_path, mode, key)),
            }
        } else if meta.is_dir() {
            if let Some(object) = gitlink_object(&absolute, tree_path, &indexed, bound) {
                entries.push((tree_path, MODE_GITLINK, object));
            }
        }
    }
    drop(known);
    // A remembered blob is reused only while git still has it: once nothing
    // references it (its turn was pruned), gc may have removed it.
    let present = present_objects(repo, reused.iter().map(|entry| entry.3.as_str()), bound)?;
    for (path, mode, key, object, target) in reused {
        if present.contains(object.as_str()) {
            learned.learn(path, key, &object);
            entries.push((path, mode, object));
        } else if let Some(target) = target {
            links.push((path, target, key));
        } else {
            files.push((path, mode, key));
        }
    }
    let Ok(scratch) = tempfile::Builder::new()
        .prefix("rein-checkpoint-")
        .tempdir()
    else {
        return Ok(None);
    };
    for ((path, _, key), object) in
        links
            .iter()
            .zip(hash_links(repo, scratch.path(), &links, bound)?)
    {
        learned.learn(path, *key, &object);
        entries.push((path, MODE_SYMLINK, object));
    }
    let objects = hash_files(repo, &files, bound, &mut learned)?;
    for ((path, mode, _), object) in files.iter().zip(objects) {
        if let Some(object) = object {
            entries.push((path, *mode, object));
        }
    }
    // Every listed path is now remembered or was left out on purpose, so the
    // cache can forget paths that are gone.
    learned.complete = true;
    let mut index_info = Vec::new();
    for (path, mode, object) in &entries {
        index_info.extend_from_slice(format!("{mode:o} {object}\t").as_bytes());
        index_info.extend_from_slice(path.as_bytes());
        index_info.push(0);
    }
    let staged = scratch.path().join("index");
    if run_bytes_with_index_input(
        repo,
        &staged,
        &["update-index", "-z", "--index-info"],
        Some(&index_info),
        bound.limit()?,
    )
    .is_err()
    {
        return Ok(None);
    }
    let Ok(tree) = run_bytes_with_index(repo, &staged, &["write-tree"], bound.limit()?) else {
        return Ok(None);
    };
    let Ok(tree) = String::from_utf8(tree) else {
        return Ok(None);
    };
    let tree = tree.trim().to_owned();
    Ok((!tree.is_empty()).then_some(tree))
}

/// A path the cache vouched for: its tree path, mode, stat data, remembered
/// blob, and a symlink's target (to hash again if git lost the blob).
type Reused<'a> = (&'a str, u32, StatKey, String, Option<Vec<u8>>);

/// How far a file's timestamps must predate a capture before the checkpoint
/// cache trusts its stat data: coarse timestamps (FAT keeps two seconds) round
/// a write made just after a hash down to before it (git's "racy" rule).
const RACY_MARGIN: Duration = Duration::from_secs(2);

/// Checkouts whose blobs are remembered, least recently used dropped first.
const CACHED_REPOS: usize = 32;

/// Most paths remembered across all checkouts (about 200 bytes each).
const CACHED_PATHS: usize = 400_000;

/// The stat data the checkpoint cache keys a blob by.
///
/// The checkpoint stores raw bytes (`--no-filters`), so a blob id depends on
/// the bytes alone: no attribute, filter or config change can make a
/// remembered id wrong. Only a change to the file can, and that changes its
/// size, modification time or (on Unix) its inode change time, which the
/// kernel sets on every write, even one that restores an old mtime. A file
/// whose timestamps fall within [`RACY_MARGIN`] of the capture that hashed it
/// is never remembered, so a write in the same timestamp tick cannot hide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatKey {
    len: u64,
    modified: Option<SystemTime>,
    changed: Option<SystemTime>,
    inode: u64,
    device: u64,
}

impl StatKey {
    #[cfg(unix)]
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        let changed = u64::try_from(meta.ctime())
            .ok()
            .zip(u32::try_from(meta.ctime_nsec()).ok())
            .and_then(|(seconds, nanos)| {
                SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
            });
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            changed,
            inode: meta.ino(),
            device: meta.dev(),
        }
    }

    #[cfg(not(unix))]
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            changed: meta.created().ok(),
            inode: 0,
            device: 0,
        }
    }

    /// Whether these timestamps are old enough, at `started`, to be trusted
    /// later: older than the capture by at least [`RACY_MARGIN`].
    fn settled(&self, started: SystemTime) -> bool {
        let old = |time: Option<SystemTime>| {
            time.and_then(|time| time.checked_add(RACY_MARGIN))
                .is_some_and(|time| time <= started)
        };
        old(self.modified) && (cfg!(not(unix)) || old(self.changed))
    }
}

/// Blob ids by repository-relative path, with the stat data they were hashed
/// at.
type Blobs = HashMap<String, (StatKey, String)>;

/// The checkpoint cache: each checkout's [`Blobs`], kept in memory only (a
/// restart hashes once more).
#[derive(Default)]
struct BlobCache {
    tick: u64,
    repos: HashMap<PathBuf, (u64, Arc<Blobs>)>,
}

static BLOB_CACHE: std::sync::LazyLock<Mutex<BlobCache>> = std::sync::LazyLock::new(Mutex::default);

fn blob_cache() -> std::sync::MutexGuard<'static, BlobCache> {
    BLOB_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl BlobCache {
    fn get(&mut self, repo: &Path) -> Arc<Blobs> {
        self.tick += 1;
        let tick = self.tick;
        self.repos
            .get_mut(repo)
            .map(|(used, blobs)| {
                *used = tick;
                Arc::clone(blobs)
            })
            .unwrap_or_default()
    }

    /// Keeps what one capture learned: all of it in place of the old entry
    /// when the capture saw every path, else on top of the old entry.
    fn store(&mut self, repo: &Path, learned: Blobs, complete: bool) {
        self.tick += 1;
        let blobs = if complete {
            learned
        } else if learned.is_empty() {
            return;
        } else {
            let mut merged = self
                .repos
                .get(repo)
                .map(|(_, blobs)| Blobs::clone(blobs))
                .unwrap_or_default();
            merged.extend(learned);
            merged
        };
        if blobs.is_empty() {
            self.repos.remove(repo);
            return;
        }
        self.repos
            .insert(repo.to_path_buf(), (self.tick, Arc::new(blobs)));
        loop {
            let total: usize = self.repos.values().map(|(_, blobs)| blobs.len()).sum();
            if self.repos.len() <= CACHED_REPOS && total <= CACHED_PATHS {
                break;
            }
            let Some(oldest) = self
                .repos
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(repo, _)| repo.clone())
            else {
                break;
            };
            self.repos.remove(&oldest);
        }
    }
}

/// The blob the cache remembers for `path`, when its stat data is unchanged.
fn known_blob(known: &Blobs, path: &str, key: StatKey) -> Option<String> {
    known
        .get(path)
        .filter(|(remembered, _)| *remembered == key)
        .map(|(_, object)| object.clone())
}

/// What one tree build learned, handed to the cache when the build ends, on
/// every path out of it: a capture that ran out of time still keeps the files
/// it hashed, so the next one starts further on (t3code #54601).
struct Learned<'a> {
    repo: &'a Path,
    /// When the build started; see [`StatKey::settled`].
    started: SystemTime,
    blobs: Blobs,
    /// Whether every listed path was seen, so paths not learned are gone.
    complete: bool,
}

impl<'a> Learned<'a> {
    fn new(repo: &'a Path) -> Self {
        Self {
            repo,
            started: SystemTime::now(),
            blobs: Blobs::new(),
            complete: false,
        }
    }

    fn known(&self) -> Arc<Blobs> {
        blob_cache().get(self.repo)
    }

    fn learn(&mut self, path: &str, key: StatKey, object: &str) {
        if key.settled(self.started) && self.blobs.len() < CACHED_PATHS {
            self.blobs.insert(path.to_owned(), (key, object.to_owned()));
        }
    }
}

impl Drop for Learned<'_> {
    fn drop(&mut self) {
        let blobs = std::mem::take(&mut self.blobs);
        blob_cache().store(self.repo, blobs, self.complete);
    }
}

/// The ids among `objects` that git has as blobs, asked in one
/// `cat-file --batch-check`. Empty when git could not answer, so every file is
/// hashed again; `Err` only when the capture ran out of time.
fn present_objects<'a>(
    repo: &Path,
    objects: impl Iterator<Item = &'a str>,
    bound: Bound,
) -> Result<HashSet<String>, String> {
    let unique: std::collections::BTreeSet<&str> = objects.collect();
    if unique.is_empty() {
        return Ok(HashSet::new());
    }
    let mut input = Vec::new();
    for object in unique {
        input.extend_from_slice(object.as_bytes());
        input.push(b'\n');
    }
    let limit = bound.limit()?;
    let mut command = command(repo);
    command.args(["cat-file", "--batch-check"]);
    match run_raw_command_with_input(&mut command, Some(&input), limit) {
        Err(error) if timed_out(&error) => Err(bound.too_slow(limit)),
        Ok((status, stdout, _)) if status.success() => Ok(String::from_utf8_lossy(&stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(' ');
                let object = fields.next()?;
                (fields.next() == Some("blob")).then(|| object.to_owned())
            })
            .collect()),
        _ => Ok(HashSet::new()),
    }
}

/// Whether `hash-object --stdin-paths` reads `path` unchanged: not one with a
/// newline, one starting with a quote (which it would unquote), or one with a
/// carriage return (git's line reader drops a trailing `\r`, so `a.txt\r`
/// would be hashed as `a.txt`).
fn by_line(path: &str) -> bool {
    !path.contains(['\n', '\r']) && !path.starts_with('"')
}

/// Most paths one `hash-object --stdin-paths` batch is given: a batch that
/// runs out of time loses only its own work.
const HASH_CHUNK_PATHS: usize = 2_000;

/// Most bytes one batch is given, by the listed sizes.
const HASH_CHUNK_BYTES: u64 = 128 * 1024 * 1024;

/// Most files of a failed batch that are hashed one process each. Past this
/// the checkpoint is incomplete instead: thousands of processes would hold the
/// message for minutes.
const PER_FILE_FALLBACK: usize = 64;

/// One blob id per file, in order, each hashed with no conversion or filter.
///
/// Files go to `hash-object --stdin-paths` in batches of at most
/// [`HASH_CHUNK_PATHS`] paths or [`HASH_CHUNK_BYTES`]; each batch's ids are
/// learned at once. A path the line protocol would change (see [`by_line`]) is
/// hashed by itself. A batch that runs out of time ends the capture: it never
/// falls back to one process per file. A batch that fails is retried without
/// the files gone since the listing (`git add -A` would record them removed);
/// one still there but unreadable is an `Err` naming it, so the checkpoint is
/// incomplete instead of wrong. Only a small failed batch falls back to one
/// process per file.
fn hash_files(
    repo: &Path,
    files: &[(&str, u32, StatKey)],
    bound: Bound,
    learned: &mut Learned<'_>,
) -> Result<Vec<Option<String>>, String> {
    let mut objects = vec![None; files.len()];
    let mut chunk = Vec::new();
    let mut bytes = 0u64;
    for (index, (path, _, key)) in files.iter().enumerate() {
        if !by_line(path) {
            continue;
        }
        if !chunk.is_empty()
            && (chunk.len() >= HASH_CHUNK_PATHS || bytes.saturating_add(key.len) > HASH_CHUNK_BYTES)
        {
            hash_chunk(repo, files, &chunk, bound, learned, &mut objects)?;
            chunk.clear();
            bytes = 0;
        }
        chunk.push(index);
        bytes = bytes.saturating_add(key.len);
    }
    if !chunk.is_empty() {
        hash_chunk(repo, files, &chunk, bound, learned, &mut objects)?;
    }
    for (index, (path, _, _)) in files.iter().enumerate() {
        if !by_line(path) {
            objects[index] = hash_one_file(repo, path, bound)?;
        }
    }
    Ok(objects)
}

/// Hashes the files at `chunk` (indexes into `files`) into `objects`.
fn hash_chunk(
    repo: &Path,
    files: &[(&str, u32, StatKey)],
    chunk: &[usize],
    bound: Bound,
    learned: &mut Learned<'_>,
    objects: &mut [Option<String>],
) -> Result<(), String> {
    let mut store = |chunk: &[usize], ids: Vec<String>| {
        for (&index, object) in chunk.iter().zip(ids) {
            let (path, _, key) = files[index];
            learned.learn(path, key, &object);
            objects[index] = Some(object);
        }
    };
    let paths: Vec<&str> = chunk.iter().map(|&index| files[index].0).collect();
    let failure = match hash_batch(repo, &paths, bound)? {
        Ok(ids) => {
            store(chunk, ids);
            return Ok(());
        }
        Err(failure) => failure,
    };
    // An unreadable file is the usual reason a batch fails, and a file gone
    // since the listing the other. Opening each file names the first without
    // one `hash-object` per file, and leaves the second out.
    let mut readable = Vec::with_capacity(chunk.len());
    for &index in chunk {
        if still_readable(repo, files[index].0)? {
            readable.push(index);
        }
    }
    if readable.is_empty() {
        return Ok(());
    }
    if readable.len() < chunk.len() {
        let paths: Vec<&str> = readable.iter().map(|&index| files[index].0).collect();
        if let Ok(ids) = hash_batch(repo, &paths, bound)? {
            store(&readable, ids);
            return Ok(());
        }
    }
    if readable.len() > PER_FILE_FALLBACK {
        return Err(format!(
            "git could not read this checkout's files: {failure}"
        ));
    }
    for index in readable {
        objects[index] = hash_one_file(repo, files[index].0, bound)?;
    }
    Ok(())
}

/// One `hash-object -w --no-filters --stdin-paths` over `paths`: the ids in
/// order, or why git failed. The outer `Err` is the capture running out of
/// time, which ends it.
fn hash_batch(
    repo: &Path,
    paths: &[&str],
    bound: Bound,
) -> Result<Result<Vec<String>, String>, String> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(b'\n');
    }
    let limit = bound.limit()?;
    let mut command = command(repo);
    command.args(["hash-object", "-w", "--no-filters", "--stdin-paths"]);
    let (status, stdout, stderr) =
        match run_raw_command_with_input(&mut command, Some(&input), limit) {
            Ok(output) => output,
            Err(error) if timed_out(&error) => return Err(bound.too_slow(limit)),
            Err(error) => return Ok(Err(error)),
        };
    if !status.success() {
        return Ok(Err(failure_message(status, &stderr)));
    }
    let objects: Vec<String> = String::from_utf8_lossy(&stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    if objects.len() == paths.len() && objects.iter().all(|object| is_object_id(object)) {
        Ok(Ok(objects))
    } else {
        Ok(Err("git hash-object gave an unexpected answer".to_owned()))
    }
}

/// One blob id per symlink target, in order, hashed in one batch.
///
/// `hash-object` reads a path's content and would follow a link, so each
/// target's bytes are written to a scratch file first. A scratch path the line
/// protocol cannot carry, or a failed batch, falls back to one process per
/// target only for a few of them.
fn hash_links(
    repo: &Path,
    scratch: &Path,
    links: &[(&str, Vec<u8>, StatKey)],
    bound: Bound,
) -> Result<Vec<String>, String> {
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let mut staged = Vec::with_capacity(links.len());
    for (index, (path, target, _)) in links.iter().enumerate() {
        let file = scratch.join(format!("link-{index}"));
        std::fs::write(&file, target)
            .map_err(|error| format!("{path} could not be recorded: {error}"))?;
        staged.push(file);
    }
    let paths: Option<Vec<&str>> = staged
        .iter()
        .map(|file| file.to_str().filter(|path| by_line(path)))
        .collect();
    let failure = match paths {
        Some(paths) => match hash_batch(repo, &paths, bound)? {
            Ok(ids) => return Ok(ids),
            Err(failure) => failure,
        },
        None => "the scratch folder's path cannot be given to git by line".to_owned(),
    };
    if links.len() > PER_FILE_FALLBACK {
        return Err(format!(
            "git could not record this checkout's symbolic links: {failure}"
        ));
    }
    links
        .iter()
        .map(|(path, target, _)| {
            hash_bytes(repo, target, bound)
                .map_err(|error| format!("{path} could not be recorded: {error}"))
        })
        .collect()
}

/// Whether an I/O error means the path is simply not there: it was removed, or
/// a folder on the way became a file.
fn is_absent(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// The reason a worktree listing is incomplete, from `ls-files`' stderr.
///
/// Git exits 0 after `could not open directory 'x/'` (the untracked files in
/// `x/` are not listed) and after `unable to access 'x/.gitignore'` (what that
/// folder ignores is unknown). Either way the listing cannot be trusted to name
/// every file, so the folder is named and the tree is not written. Git runs
/// with `LC_ALL=C` (see [`sanitize`]), so the wording is stable.
fn unlisted_folder(stderr: &[u8]) -> Option<String> {
    let stderr = String::from_utf8_lossy(stderr);
    stderr.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix("warning: ").unwrap_or(line);
        if let Some(rest) = rest.strip_prefix("could not open directory '") {
            let (folder, cause) = rest.rsplit_once("': ").unwrap_or((rest, "unknown error"));
            Some(format!(
                "git could not open the folder {folder}, so the files in it could not be listed: {cause}"
            ))
        } else if let Some(rest) = rest.strip_prefix("unable to access '") {
            let (file, cause) = rest.rsplit_once("': ").unwrap_or((rest, "unknown error"));
            Some(format!(
                "git could not read {file}, so which files it ignores is unknown: {cause}"
            ))
        } else {
            None
        }
    })
}

/// The gitlink a folder in the worktree stands for, if any.
///
/// A folder is its own repository only when `rev-parse --show-toplevel` run
/// inside it names the folder itself; an uninitialised submodule is an empty
/// folder, and git run there walks up to the parent repository. Then the real
/// index's gitlink is the pointer, as `git add -A` would keep it. A plain
/// folder with neither is not a tree entry.
fn gitlink_object(
    absolute: &Path,
    tree_path: &str,
    indexed: &HashMap<String, String>,
    bound: Bound,
) -> Option<String> {
    let own_repository = bound
        .limit()
        .ok()
        .and_then(|limit| {
            run_path_with_timeout(absolute, ["rev-parse", "--show-toplevel"], limit).ok()
        })
        .filter(|top| !top.as_os_str().is_empty())
        .is_some_and(|top| norm(&top) == norm(absolute));
    if own_repository {
        if let Some(head) = bound
            .limit()
            .ok()
            .and_then(|limit| run_with_timeout(absolute, ["rev-parse", "HEAD"], limit).ok())
        {
            if is_object_id(&head) {
                return Some(head);
            }
        }
    }
    indexed.get(tree_path).cloned()
}

/// One file's blob id, hashed by its own `hash-object` process: `Ok(None)` when
/// the file is gone, `Err` when it is there but could not be hashed.
fn hash_one_file(repo: &Path, path: &str, bound: Bound) -> Result<Option<String>, String> {
    if !still_readable(repo, path)? {
        return Ok(None);
    }
    let limit = bound.limit()?;
    let error = match run_with_timeout(
        repo,
        ["hash-object", "-w", "--no-filters", "--", path],
        limit,
    ) {
        Ok(object) if is_object_id(&object) => return Ok(Some(object)),
        Ok(object) => format!("git printed {object:?} instead of an object id"),
        Err(error) if timed_out(&error) => return Err(bound.too_slow(limit)),
        Err(error) => error,
    };
    if still_readable(repo, path)? {
        Err(format!("{path} could not be read: {error}"))
    } else {
        Ok(None)
    }
}

/// Whether a file the listing named can still be opened: `Ok(false)` when it
/// is gone, `Err` naming it when it is there but cannot be read.
///
/// The open never follows a symlink and never blocks: a file swapped for a
/// link, or for a FIFO with no writer, while the tree was being built is
/// reported at once instead of followed or waited on forever.
fn still_readable(repo: &Path, path: &str) -> Result<bool, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(repo.join(path)) {
        Ok(file) => file,
        Err(error) if is_absent(&error) => return Ok(false),
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(format!(
                "{path} became a symbolic link while it was being read"
            ));
        }
        Err(error) => return Err(format!("{path} could not be read: {error}")),
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(format!(
            "{path} stopped being a regular file while it was being read"
        )),
        Err(error) => Err(format!("{path} could not be read: {error}")),
    }
}

/// A blob written from `bytes` with no conversion or filter.
fn hash_bytes(repo: &Path, bytes: &[u8], bound: Bound) -> Result<String, String> {
    let limit = bound.limit()?;
    let mut command = command(repo);
    command.args(["hash-object", "-w", "--no-filters", "--stdin"]);
    let (status, stdout, stderr) =
        match run_raw_command_with_input(&mut command, Some(bytes), limit) {
            Ok(output) => output,
            Err(error) if timed_out(&error) => return Err(bound.too_slow(limit)),
            Err(error) => return Err(error),
        };
    if !status.success() {
        return Err(failure_message(status, &stderr));
    }
    String::from_utf8(stdout)
        .map(|object| object.trim().to_owned())
        .map_err(|_| "git printed an object id that is not valid UTF-8".to_owned())
}

/// Points the ref `name` at a checkpoint tree in `repo`'s repository, so
/// `git gc` keeps the tree and its blobs (ADR-223). Refs may name a tree;
/// `git log --all` and the other history views skip one. The namespace
/// (`refs/rein/`) is outside branches, tags and remotes, so the default fetch
/// and push refspecs skip it; `git push --mirror`, `git clone --mirror` and a
/// `refs/*` refspec do carry it, and with it the contents of the untracked
/// files the checkpoint holds. Linked worktrees share the repository's refs.
pub(crate) fn keep_checkpoint_ref(repo: &Path, name: &str, tree: &str) -> Result<(), String> {
    if !is_object_id(tree) {
        return Err(format!("{tree:?} is not an object id"));
    }
    // rein's own ref: no `reference-transaction` hook for it.
    let args = ["-c", NO_HOOKS, "update-ref", name, tree];
    run_bytes_with_timeout(repo, args, OBSERVATION_GIT_TIMEOUT).map(drop)
}

/// The checkpoint refs under `prefix` (one install's folder below
/// `refs/rein/checkpoints/`) in the repository whose common git directory is
/// `git_dir`, with the object each names.
pub(crate) fn checkpoint_refs(
    git_dir: &Path,
    prefix: &str,
) -> Result<Vec<(String, String)>, String> {
    if !prefix.starts_with("refs/rein/checkpoints/") || !prefix.ends_with('/') {
        return Err(format!("{prefix:?} is not a checkpoint ref folder"));
    }
    let mut command = git_command();
    command.arg("--git-dir").arg(git_dir).args([
        "for-each-ref",
        "--format=%(refname) %(objectname)",
        prefix,
    ]);
    let listed = run_command(&mut command, OBSERVATION_GIT_TIMEOUT)?;
    Ok(String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(|line| {
            let (name, object) = line.rsplit_once(' ')?;
            Some((name.to_owned(), object.to_owned()))
        })
        .collect())
}

/// Deletes checkpoint refs in one `update-ref --stdin` transaction, each only
/// while it still names the object it was listed with.
pub(crate) fn drop_checkpoint_refs(
    git_dir: &Path,
    refs: &[(String, String)],
) -> Result<(), String> {
    let mut input = Vec::new();
    for (name, object) in refs {
        if !name.starts_with("refs/rein/checkpoints/") || name.contains(['\n', ' ']) {
            continue;
        }
        input.extend_from_slice(format!("delete {name} {object}\n").as_bytes());
    }
    if input.is_empty() {
        return Ok(());
    }
    let mut command = git_command();
    command
        .args(["-c", NO_HOOKS])
        .arg("--git-dir")
        .arg(git_dir)
        .args(["update-ref", "--stdin"]);
    let (status, _, stderr) =
        run_raw_command_with_input(&mut command, Some(&input), OBSERVATION_GIT_TIMEOUT)?;
    if status.success() {
        Ok(())
    } else {
        Err(failure_message(status, &stderr))
    }
}

/// A path's bytes, as git stores a symlink's target.
fn path_to_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

/// Repository-relative paths git ignores in this worktree, sorted.
///
/// `--directory` collapses an ignored folder to one entry ending in `/`, so a
/// build directory with thousands of objects costs one line. Names only: the
/// checkpoint must not depend on reading the ignored content. Past
/// [`MAX_CHECKPOINT_IGNORED`] the listing is refused: a partial one cannot tell
/// a missing ignored path from one that was never listed. So is one where git
/// could not open a folder: a fully ignored folder is listed without being
/// opened, but one that also holds tracked files is walked, and the ignored
/// files inside would go unrecorded (see [`unlisted_folder`]).
fn ignored_paths(workspace: &Path, bound: Bound) -> Result<Vec<String>, String> {
    let (status, raw, stderr) = run_raw(
        workspace,
        [
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--full-name",
        ],
        bound.limit()?,
    )?;
    if !status.success() {
        return Err(failure_message(status, &stderr));
    }
    if let Some(reason) = unlisted_folder(&stderr) {
        return Err(reason);
    }
    let mut paths = nul_paths(&raw)?;
    if paths.len() > MAX_CHECKPOINT_IGNORED {
        return Err(format!(
            "this checkout has {} ignored paths, more than the {MAX_CHECKPOINT_IGNORED} a checkpoint records, so this message's files cannot be restored",
            paths.len()
        ));
    }
    paths.sort();
    Ok(paths)
}

/// How one path stood at a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointValue {
    /// A regular file with these bytes and this executable bit.
    File {
        /// The bytes the file held.
        bytes: Vec<u8>,
        /// Whether git recorded the file as executable.
        executable: bool,
    },
    /// A symbolic link to this target.
    Symlink {
        /// The link's target, exactly as git stored it.
        target: PathBuf,
    },
}

/// One path the restore must put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointChange {
    /// Path relative to the repository root, as git prints it.
    pub path: String,
    /// The checkpoint's state; `None` removes the path, which did not exist
    /// then.
    pub value: Option<CheckpointValue>,
}

/// Git's file-mode bits that a restore has to carry.
const MODE_EXECUTABLE: u32 = 0o100755;
const MODE_SYMLINK: u32 = 0o120000;
const MODE_GITLINK: u32 = 0o160000;

/// One entry of the checkpoint tree.
struct TreeEntry {
    object: String,
    mode: u32,
}

/// Every path where the worktree differs from `checkpoint`, with the
/// checkpoint's own state.
///
/// The plan is relative to the repository root, as git prints paths. A path
/// present now but absent from the tree is a deletion; a blob the object store
/// cannot hand back is an error, never a deletion. Paths are compared by
/// content, so a file that was changed and then changed back is not in the
/// plan at all.
pub fn checkpoint_changes(
    workspace: &Path,
    checkpoint: &str,
) -> Result<Vec<CheckpointChange>, String> {
    let repo = toplevel(workspace)
        .ok_or_else(|| format!("{} is not inside a git worktree", workspace.display()))?;
    // The worktree as it is now, built by the same attribute-free plumbing as
    // the checkpoint. `git diff <checkpoint>` would read the working tree
    // through `.git/info/attributes` and the global `core.attributesFile`, so
    // a turn that only changed a file's line endings could look unchanged.
    // Two trees built the same way are compared by their raw bytes.
    // A reason from this tree is about the worktree now, not the checkpoint.
    let now = worktree_tree(&repo, Bound::NONE)
        .map_err(|error| format!("the worktree as it is now: {error}"))?
        .ok_or_else(|| "git could not record the worktree as it is now".to_owned())?;
    // Rename detection would report a staged rename as only its new path, and
    // restoring that path would delete the file without putting the old one
    // back. Asking for every path on both sides undoes a rename as the old path
    // restored plus the new path removed.
    let changed = run_bytes_with_timeout(
        &repo,
        [
            "diff-tree",
            "-r",
            "--no-renames",
            "-z",
            checkpoint,
            &now,
            "--",
        ],
        OBSERVATION_GIT_TIMEOUT,
    )?;
    // An untracked nested repository is a gitlink in both trees that the real
    // index does not have. It is not the person's work and cannot be put back,
    // so it stays out of the plan: a gitlink the real index does name still
    // refuses, because its pointer really did change.
    let indexed = indexed_gitlinks(&repo, OBSERVATION_GIT_TIMEOUT)?;
    let mut plan: BTreeMap<String, Option<CheckpointValue>> = BTreeMap::new();
    for change in raw_tree_changes(&changed)? {
        let untracked_gitlink =
            |mode: u32| mode == MODE_GITLINK && !indexed.contains_key(&change.path);
        if untracked_gitlink(change.before.mode) || untracked_gitlink(change.after_mode) {
            continue;
        }
        let value = if change.before.mode == 0 {
            None
        } else {
            Some(checkpoint_value(&repo, &change.path, &change.before)?)
        };
        plan.insert(change.path, value);
    }
    Ok(plan
        .into_iter()
        .map(|(path, value)| CheckpointChange { path, value })
        .collect())
}

/// One path `diff-tree` reported between the checkpoint and the worktree now.
struct TreeChange {
    path: String,
    /// The checkpoint's entry; mode 0 when the path was absent then.
    before: TreeEntry,
    /// The mode now; 0 when the path is gone.
    after_mode: u32,
}

/// Parses `diff-tree -r -z` raw output: `:<old mode> <new mode> <old id> <new
/// id> <status>` then the path, each ending in NUL.
fn raw_tree_changes(raw: &[u8]) -> Result<Vec<TreeChange>, String> {
    let mut changes = Vec::new();
    let mut fields = raw.split(|byte| *byte == 0);
    while let Some(header) = fields.next() {
        if header.is_empty() {
            continue;
        }
        let header = std::str::from_utf8(header)
            .map_err(|_| "git diff-tree printed a header that is not valid UTF-8".to_owned())?;
        let mut parts = header.trim_start_matches(':').split(' ');
        let mut mode = || {
            parts
                .next()
                .and_then(|mode| u32::from_str_radix(mode, 8).ok())
                .ok_or_else(|| format!("git diff-tree printed an unreadable record: {header}"))
        };
        let before_mode = mode()?;
        let after_mode = mode()?;
        let before_object = parts
            .next()
            .ok_or_else(|| format!("git diff-tree printed an unreadable record: {header}"))?;
        let path = fields
            .next()
            .filter(|path| !path.is_empty())
            .ok_or_else(|| "git diff-tree printed a record without a path".to_owned())?;
        let path = std::str::from_utf8(path).map_err(|_| {
            "a changed path is not valid UTF-8, so it cannot be restored".to_owned()
        })?;
        changes.push(TreeChange {
            path: path.to_owned(),
            before: TreeEntry {
                object: before_object.to_owned(),
                mode: before_mode,
            },
            after_mode,
        });
    }
    Ok(changes)
}

/// The gitlinks the checkout's real index records, by repository-relative
/// path, with the commit each points at.
///
/// Only these are submodules the person really has. A nested repository the
/// turn happens to contain is a gitlink in the trees only, and the restore
/// leaves it alone instead of refusing. The pointer is also what a checkpoint
/// records for an uninitialised submodule, whose empty folder has no HEAD.
fn indexed_gitlinks(repo: &Path, limit: Duration) -> Result<HashMap<String, String>, String> {
    let raw = run_bytes_with_timeout(repo, ["ls-files", "-s", "-z", "--full-name"], limit)?;
    let mut links = HashMap::new();
    for record in raw.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err("git ls-files printed a record without a path".to_owned());
        };
        let header = std::str::from_utf8(&record[..tab])
            .map_err(|_| "git ls-files printed a mode that is not valid UTF-8".to_owned())?;
        let mut fields = header.split(' ');
        if fields.next() != Some("160000") {
            continue;
        }
        let object = fields
            .next()
            .ok_or_else(|| "git ls-files printed a gitlink without an object id".to_owned())?;
        let path = std::str::from_utf8(&record[tab + 1..])
            .map_err(|_| "an indexed path is not valid UTF-8".to_owned())?
            .to_owned();
        links.insert(path, object.to_owned());
    }
    Ok(links)
}

/// The checkpoint's state for one tree entry.
///
/// Every blob is read raw. The checkpoint was taken without conversion or
/// filters, so the stored object is exactly what was on disk: a CRLF file's
/// CRLF and a filtered file's working-tree bytes. Reading it back raw and
/// writing it raw gives the same bytes, whatever the attributes say now.
fn checkpoint_value(
    workspace: &Path,
    path: &str,
    entry: &TreeEntry,
) -> Result<CheckpointValue, String> {
    if entry.mode == MODE_GITLINK {
        return Err(format!(
            "{path} is a submodule, and a submodule pointer cannot be put back"
        ));
    }
    let bytes = run_bytes_with_timeout(
        workspace,
        ["cat-file", "blob", &entry.object],
        OBSERVATION_GIT_TIMEOUT,
    )
    .map_err(|error| format!("could not read {path} from the checkpoint: {error}"))?;
    if entry.mode == MODE_SYMLINK {
        return Ok(CheckpointValue::Symlink {
            target: bytes_to_path(bytes)?,
        });
    }
    Ok(CheckpointValue::File {
        bytes,
        executable: entry.mode == MODE_EXECUTABLE,
    })
}

/// Whether git records the file on disk as executable: the owner's execute
/// bit, as git itself tests it, never a group or other bit.
#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

/// Whether the file on disk is executable.
#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// The path bytes git stored for a symlink, as a path this platform can make.
fn bytes_to_path(bytes: Vec<u8>) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|_| "a symlink target in the checkpoint is not valid UTF-8".to_owned())
    }
}

/// NUL-separated git paths, refusing a path the protocol cannot carry.
fn nul_paths(raw: &[u8]) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    for bytes in raw.split(|byte| *byte == 0) {
        if bytes.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(bytes).map_err(|_| {
            "a changed path is not valid UTF-8, so it cannot be restored".to_owned()
        })?;
        paths.push(path.to_owned());
    }
    Ok(paths)
}

/// The exact registration of `workspace` inside its repository, when it is a
/// linked worktree.
///
/// Both paths are kept: a moved worktree that left a different checkout at the
/// old path has a different git dir even when its common dir is unchanged.
pub fn linked_identity(workspace: &Path) -> Option<crate::journal::WorktreeIdentity> {
    let (dir, common) = (
        observed_path(workspace, "--git-dir")?,
        observed_path(workspace, "--git-common-dir")?,
    );
    let git_dir = norm(&workspace.join(dir));
    let common_dir = norm(&workspace.join(common));
    (git_dir != common_dir).then(|| crate::journal::WorktreeIdentity {
        git_dir: git_dir.display().to_string(),
        common_dir: common_dir.display().to_string(),
    })
}

/// Linked worktrees of `repo`, excluding its main worktree.
///
/// Registrations whose path is not valid UTF-8 are skipped: the protocol
/// carries paths as strings, so offering one would mean offering a lossy path
/// that can never name the directory it came from.
pub fn list_worktrees(repo: &Path) -> Result<Vec<GitWorktree>, String> {
    list_worktrees_with(repo, &CommonDirs::default())
}

/// [`list_worktrees`], resolving the common dir through `commons`.
pub fn list_worktrees_with(repo: &Path, commons: &CommonDirs) -> Result<Vec<GitWorktree>, String> {
    let main = norm(repo);
    let common = commons.get(repo, OBSERVATION_GIT_TIMEOUT)?;
    Ok(
        registrations_in(repo, &common, OBSERVATION_GIT_TIMEOUT, commons)?
            .registrations
            .into_iter()
            .filter(|registration| registration.path != main)
            .filter(|registration| registration.path.to_str().is_some())
            .map(|registration| GitWorktree {
                branch: registration.branch().map(str::to_owned),
                path: registration.path,
            })
            .collect(),
    )
}

/// Every worktree registration of `repo`, main checkout included, resolving
/// its common dir first (see [`registrations_in`]).
pub fn registrations(repo: &Path) -> Result<RegistrationSnapshot, String> {
    let common = common_dir(repo, OBSERVATION_GIT_TIMEOUT)?;
    registrations_in(
        repo,
        &common,
        OBSERVATION_GIT_TIMEOUT,
        &CommonDirs::default(),
    )
}

/// Whether `git worktree list --porcelain -z` works in this process.
///
/// The answer cannot change while the daemon runs, so the first call records
/// it: after that, a repository with an old git never pays for the failed `-z`
/// probe again.
const PORCELAIN_Z_UNKNOWN: u8 = 0;
const PORCELAIN_Z_WORKS: u8 = 1;
const PORCELAIN_Z_UNSUPPORTED: u8 = 2;
static PORCELAIN_Z: AtomicU8 = AtomicU8::new(PORCELAIN_Z_UNKNOWN);

/// Every worktree registration of `repo`, whose common dir is `common`.
///
/// Callers that take several snapshots of one repository resolve the common
/// dir (and its bareness) once (see [`CommonDirs`]).
///
/// `-z` (git 2.36+) is used when available. An older git rejects the switch,
/// and then git's own registration metadata is read instead (see
/// [`metadata_registrations`]); which form works is cached for the rest
/// of the process. Either way the admin entries are enumerated once, and the
/// snapshot carries the checkout→admin dir mapping built from them (see
/// [`AdminDirs`]). Bounded by `limit` overall.
///
/// A worktree another git is adding (or removing) right now can make one read
/// incomplete: its record is written file by file, and git's own list and the
/// look at the records are two moments. Every reader of registrations comes
/// through here, so it is read again for half a second at most, and only
/// while that is what the gap looks like ([`being_written`]). A record that
/// stays unreadable leaves the snapshot incomplete, as ever.
pub fn registrations_in(
    repo: &Path,
    common: &Path,
    limit: Duration,
    commons: &CommonDirs,
) -> Result<RegistrationSnapshot, String> {
    let deadline = Instant::now() + limit;
    let mut tries = 1;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let read = registrations_once(repo, common, left, limit, commons)?;
        if read.gaps.is_empty()
            || tries >= add::RECORD_TRIES
            || Instant::now() + add::RECORD_PAUSE >= deadline
            || !(add::registering(common) || read.gaps.iter().any(|admin| being_written(admin)))
        {
            return Ok(read.snapshot);
        }
        tries += 1;
        std::thread::sleep(add::RECORD_PAUSE);
    }
}

/// The first worktree registered inside `path` in the repository `common`, with
/// its folder there or not, from git's records alone. One that cannot be read
/// may be it, so that is an error, after the same wait for one that is being
/// written as in [`registrations_in`].
pub(crate) fn registered_inside(
    common: &Path,
    path: &Path,
    limit: Duration,
) -> Result<Option<PathBuf>, String> {
    let deadline = Instant::now() + limit;
    let mut tries = 1;
    loop {
        let scan = admin_entries(common, deadline)?;
        let inside = |listed: &Path| listed != path && listed.starts_with(path);
        if let Some(entry) = scan.entries.iter().find(|entry| inside(&entry.listed)) {
            return Ok(Some(entry.listed.clone()));
        }
        if scan.complete {
            return Ok(None);
        }
        if scan.timed_out
            || tries >= add::RECORD_TRIES
            || !(add::registering(common) || scan.unread.iter().any(|admin| being_written(admin)))
        {
            return Err(super::INCOMPLETE_SNAPSHOT.to_owned());
        }
        tries += 1;
        std::thread::sleep(add::RECORD_PAUSE);
    }
}

/// How long ago a record can have changed and still be one that is being
/// written: git needs moments, a loaded computer a little more.
const RECORD_FRESH: Duration = Duration::from_secs(5);

/// Whether the record `admin`, which one read could not account for, changed
/// just now or is gone since.
fn being_written(admin: &Path) -> bool {
    match admin.symlink_metadata().and_then(|meta| meta.modified()) {
        // A time ahead of the clock is a write of this moment, too.
        Ok(at) => at.elapsed().map_or(true, |age| age < RECORD_FRESH),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// One read of the registrations.
struct RegistrationsRead {
    snapshot: RegistrationSnapshot,
    /// The records that keep the snapshot from being complete, where a record
    /// is what does.
    gaps: Vec<PathBuf>,
}

/// One try of [`registrations_in`], with `left` of its `limit`.
fn registrations_once(
    repo: &Path,
    common: &Path,
    left: Duration,
    limit: Duration,
    commons: &CommonDirs,
) -> Result<RegistrationsRead, String> {
    let deadline = Instant::now() + left;
    if forced_metadata_fallback() || PORCELAIN_Z.load(Ordering::Relaxed) == PORCELAIN_Z_UNSUPPORTED
    {
        return metadata_registrations(common, deadline, limit, commons);
    }
    match porcelain_z(repo, left)? {
        // Git exits 0 even when it skipped an admin entry it could not read,
        // so the answer is complete only if it represents every admin entry.
        Some(registrations) => {
            PORCELAIN_Z.store(PORCELAIN_Z_WORKS, Ordering::Relaxed);
            let scan = admin_entries(common, deadline);
            let complete =
                represents_every_admin_entry(scan.as_ref().ok(), &registrations, deadline);
            let gaps = match &scan {
                Ok(scan) if !complete => scan.gaps(&registrations),
                _ => Vec::new(),
            };
            Ok(RegistrationsRead {
                snapshot: RegistrationSnapshot {
                    registrations,
                    complete,
                    admins: admin_dirs(scan, limit),
                },
                gaps,
            })
        }
        None => {
            PORCELAIN_Z.store(PORCELAIN_Z_UNSUPPORTED, Ordering::Relaxed);
            metadata_registrations(common, deadline, limit, commons)
        }
    }
}

/// The checkout→admin dir mapping from one enumeration of the admin entries.
fn admin_dirs(scan: Result<AdminScan, String>, limit: Duration) -> AdminDirs {
    let Ok(scan) = scan else {
        return AdminDirs::Unreadable;
    };
    if scan.timed_out {
        return AdminDirs::TimedOut(timeout_message(limit));
    }
    let mut by_checkout: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for entry in scan.entries {
        by_checkout
            .entry(entry.listed)
            .or_default()
            .push(entry.admin);
    }
    AdminDirs::Read {
        by_checkout,
        complete: scan.complete,
    }
}

/// Whether a successful `-z` answer names a registration for every admin
/// entry under `<common>/worktrees`.
///
/// Git skips an admin entry whose `gitdir` it cannot read (empty, say) and
/// still exits 0, so its answer alone never proves absence. Each admin entry
/// is matched by the checkout path its `gitdir` names; an entry whose `gitdir`
/// cannot be read as a regular file, an entry that is not a plain directory
/// (checked without following symlinks), an entry the answer does not name,
/// an admin directory that cannot be listed, and running out of time (checked
/// while enumerating and again for every entry while matching) all make the
/// snapshot incomplete. Stray plain files and admin directories without any
/// `gitdir` hold no registration, as for git (see [`admin_entries`]). The
/// answer's paths are indexed once, so matching is linear in the entries.
/// `scan` is `None` when the admin directory could not be listed.
fn represents_every_admin_entry(
    scan: Option<&AdminScan>,
    registrations: &[Registration],
    deadline: Instant,
) -> bool {
    let Some(scan) = scan else {
        return false;
    };
    if !scan.complete {
        return false;
    }
    let listed: HashSet<&Path> = registrations
        .iter()
        .map(|registration| registration.path.as_path())
        .collect();
    for entry in &scan.entries {
        if Instant::now() >= deadline {
            return false;
        }
        if !listed.contains(entry.listed.as_path()) {
            return false;
        }
    }
    true
}

/// One `<common>/worktrees/<id>` admin directory whose `gitdir` was read.
struct AdminEntry {
    /// The admin directory itself.
    admin: PathBuf,
    /// The checkout the `gitdir` names, not yet normalised (see
    /// [`checkout_of_gitdir`]).
    checkout: PathBuf,
    /// `checkout` normalised as registration paths are (see [`norm_listed`]).
    listed: PathBuf,
}

/// One enumeration of `<common>/worktrees`.
struct AdminScan {
    /// Every admin entry whose `gitdir` could be read.
    entries: Vec<AdminEntry>,
    /// Whether every admin entry could be read (false after a timeout too).
    complete: bool,
    /// The admin entries that could not be read.
    unread: Vec<PathBuf>,
    /// Whether the deadline cut the enumeration short.
    timed_out: bool,
}

impl AdminScan {
    /// The records `registrations` does not account for.
    fn gaps(&self, registrations: &[Registration]) -> Vec<PathBuf> {
        let listed: HashSet<&Path> = registrations
            .iter()
            .map(|registration| registration.path.as_path())
            .collect();
        let unlisted = self
            .entries
            .iter()
            .filter(|entry| !listed.contains(entry.listed.as_path()))
            .map(|entry| entry.admin.clone());
        self.unread.iter().cloned().chain(unlisted).collect()
    }
}

/// The checkout a registration's `gitdir` target names, as git derives it:
/// the target with a trailing `.git` component stripped when it has one, the
/// target itself otherwise.
fn checkout_of_gitdir(gitdir: PathBuf) -> PathBuf {
    if gitdir.file_name().is_some_and(|name| name == ".git")
        && let Some(parent) = gitdir.parent()
    {
        return parent.to_path_buf();
    }
    gitdir
}

/// Every admin directory under `<common>/worktrees` with a readable `gitdir`,
/// and whether every one could be read.
///
/// Bounded by `deadline`, checked per entry (before its checkout path is
/// normalised); running out of time stops the enumeration and reports it
/// incomplete and timed out. A stray plain file, or an admin
/// directory without any `gitdir`, holds no registration and is skipped as git
/// skips it. An entry that is neither a directory nor a plain file (checked
/// without following symlinks), or whose `gitdir` exists but cannot be read
/// as a regular file of at most [`MAX_METADATA_BYTES`] (a symlink to one is
/// followed, as git follows it) or is empty, makes the answer incomplete: its
/// registration is unknown. The checkout is derived like git does (see
/// [`checkout_of_gitdir`]). `Err` only when the directory itself cannot be
/// listed.
fn admin_entries(common: &Path, deadline: Instant) -> Result<AdminScan, String> {
    let admin_root = common.join("worktrees");
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(&admin_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AdminScan {
                entries: found,
                complete: true,
                unread: Vec::new(),
                timed_out: false,
            });
        }
        Err(error) => return Err(format!("could not read {}: {error}", admin_root.display())),
    };
    let mut unread = Vec::new();
    for entry in entries {
        if Instant::now() >= deadline {
            return Ok(AdminScan {
                entries: found,
                complete: false,
                unread,
                timed_out: true,
            });
        }
        let admin = entry
            .map_err(|error| format!("could not read {}: {error}", admin_root.display()))?
            .path();
        match admin.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            // A stray file holds no registration; git skips it too.
            Ok(meta) if meta.is_file() => continue,
            // A symlink, a FIFO, or an entry that vanished mid-read: unknown.
            _ => {
                unread.push(admin);
                continue;
            }
        }
        let gitdir_file = admin.join("gitdir");
        match gitdir_file.symlink_metadata() {
            Ok(_) => {}
            // No `gitdir` at all: git cannot list it either.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                unread.push(admin);
                continue;
            }
        }
        // A real `gitdir` file is one short line. One that cannot be read as a
        // regular file of at most 4 KiB is never followed, and its
        // registration is unknown.
        let Some(bytes) = read_bounded_following(&gitdir_file) else {
            unread.push(admin);
            continue;
        };
        let gitdir = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        if gitdir.is_empty() {
            unread.push(admin);
            continue;
        }
        // Relative `gitdir` files (newer git's `worktree.useRelativePaths`)
        // are relative to the admin directory; an absolute one replaces it.
        let checkout = checkout_of_gitdir(admin.join(path_from_bytes(gitdir)));
        let listed = norm_listed(&checkout);
        found.push(AdminEntry {
            admin,
            checkout,
            listed,
        });
    }
    Ok(AdminScan {
        entries: found,
        complete: unread.is_empty(),
        unread,
        timed_out: false,
    })
}

/// `git worktree list --porcelain -z`, parsed; `Ok(None)` when this git
/// rejects `-z`.
pub(crate) fn porcelain_z(
    repo: &Path,
    limit: Duration,
) -> Result<Option<Vec<Registration>>, String> {
    let deadline = Instant::now() + limit;
    add::past_half_written(|| {
        let (status, stdout, stderr) = run_raw(
            repo,
            ["worktree", "list", "--porcelain", "-z"],
            deadline.saturating_duration_since(Instant::now()),
        )?;
        if status.success() {
            return Ok(Some(parse_registrations(&stdout)));
        }
        let message = failure_message(status, &stderr);
        if unsupported_porcelain_z(status.code(), &message) {
            Ok(None)
        } else {
            Err(message)
        }
    })
}

/// Whether a failed `-z` call means the installed git predates 2.36.
///
/// Only an `unknown switch`/`unknown option` error naming `z`, or exit status
/// 129 (git's usage exit) with `worktree` in the usage text, counts. A bare
/// `usage:` from anything else, a timeout or a repository error is not a
/// fallback signal.
fn unsupported_porcelain_z(code: Option<i32>, stderr: &str) -> bool {
    let names_z = stderr.lines().any(|line| {
        (line.contains("unknown switch") || line.contains("unknown option"))
            && (line.contains("`z'") || line.contains("'z'"))
    });
    names_z || (code == Some(129) && stderr.contains("worktree"))
}

/// [`metadata_registrations`] for `repo`, resolving its common dir first.
#[cfg(test)]
pub(crate) fn registrations_from_metadata(
    repo: &Path,
    limit: Duration,
) -> Result<RegistrationSnapshot, String> {
    let deadline = Instant::now() + limit;
    let common = common_dir(repo, limit)?;
    metadata_registrations(&common, deadline, limit, &CommonDirs::default())
        .map(|read| read.snapshot)
}

/// Every registration, read from git's metadata rather than parsed output.
///
/// The fallback for a git older than 2.36, and byte-exact on every version:
/// `<common>/worktrees/<id>/gitdir` holds the absolute path of the linked
/// worktree's `.git` file (only the final newline is stripped; the worktree is
/// that path with a trailing `.git` component stripped, as git derives it),
/// `<id>/HEAD` is `ref: refs/heads/<b>` or a detached object id, a
/// `<id>/locked` entry of any kind (checked without following symlinks)
/// marks a lock, and a checkout path that is not a real directory (checked
/// without following symlinks: a symlink there is not a live checkout) makes
/// the registration prunable. Whether the repository is bare is git's answer
/// (see [`is_bare`], asked once per common dir through `commons`), never the
/// common dir's name. For a bare one the main
/// registration is `<common>` itself with an unknown `HEAD` and `bare` set, as
/// `-z` reports it (`bare`, no branch). For a non-bare one it is the parent of
/// a common dir named `.git`; otherwise (`--separate-git-dir`) it is
/// `core.worktree` when set, and when not, no main registration is made and the
/// snapshot is incomplete. A non-bare main registration's `HEAD` is
/// `<common>/HEAD`. Only regular files are read (see [`read_bounded`]); `gitdir` and
/// `HEAD` may be symlinks to a regular file, as git itself reads them. A
/// `HEAD` that cannot be read or parsed, or that names the all-zero object id,
/// is [`Head::Unknown`]. Admin entries are enumerated by [`admin_entries`],
/// bounded by `deadline`. An admin entry
/// whose `gitdir` exists but cannot be read that way (not a regular file,
/// oversized, unreadable, empty), or an admin entry that is neither a
/// directory nor a plain file, makes the snapshot incomplete: its
/// registration may be the one a caller is looking for. An admin entry
/// without any `gitdir`, or a plain file there, is skipped as git skips it.
/// Paths are kept byte-exact, valid UTF-8 or not, exactly as the `-z` parser
/// keeps them: containment, the exact-registration lookup and branch
/// occupancy must see every registration. Only what goes over the protocol is
/// filtered to UTF-8.
fn metadata_registrations(
    common: &Path,
    deadline: Instant,
    limit: Duration,
    commons: &CommonDirs,
) -> Result<RegistrationsRead, String> {
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut registrations = Vec::new();
    let mut main_known = true;
    if commons.is_bare(common, left())? {
        // A bare repository: `-z` lists the repository directory itself.
        registrations.push(Registration {
            path: common.to_path_buf(),
            head: Head::Unknown,
            prunable: false,
            locked: false,
            bare: true,
        });
    } else {
        let main = match common.parent() {
            Some(parent) if common.file_name().is_some_and(|name| name == ".git") => {
                Some(norm(parent))
            }
            // `--separate-git-dir`: the common dir says nothing about where
            // the main worktree is, unless `core.worktree` does.
            _ => core_worktree(common, left())?,
        };
        match main {
            Some(path) => registrations.push(Registration {
                path,
                head: read_head(&common.join("HEAD")),
                prunable: false,
                locked: false,
                bare: false,
            }),
            None => main_known = false,
        }
    }
    let scan = admin_entries(common, deadline)?;
    let complete = scan.complete && main_known;
    for entry in &scan.entries {
        let AdminEntry {
            admin,
            checkout,
            listed,
        } = entry;
        // A symlink (or anything else that is not a real directory) where the
        // checkout was is not a live checkout: never follow it to decide.
        let prunable = !checkout.symlink_metadata().is_ok_and(|meta| meta.is_dir());
        registrations.push(Registration {
            path: listed.clone(),
            head: read_head(&admin.join("HEAD")),
            prunable,
            // Presence alone locks, so a dangling symlink named `locked` is a
            // lock too.
            locked: admin.join("locked").symlink_metadata().is_ok(),
            bare: false,
        });
    }
    Ok(RegistrationsRead {
        gaps: scan.unread.clone(),
        snapshot: RegistrationSnapshot {
            registrations,
            complete,
            admins: admin_dirs(Ok(scan), limit),
        },
    })
}

/// Largest git metadata file (`gitdir`, `HEAD`, a `.git` file) ever read.
const MAX_METADATA_BYTES: u64 = 4 * 1024;

/// Reads at most [`MAX_METADATA_BYTES`] of a small git metadata file, never
/// following a symlink.
///
/// `None` when the file cannot be read, is larger than that, or is not a
/// regular file: such a file is never one git wrote, and reading it whole is
/// never needed to refuse it. See [`read_metadata`].
pub(crate) fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    read_metadata(path, false, MAX_METADATA_BYTES)
}

/// [`read_bounded`], following a symlink whose target is a regular file.
///
/// For `gitdir` and `HEAD`, which git itself reads through a symlink.
pub(crate) fn read_bounded_following(path: &Path) -> Option<Vec<u8>> {
    read_metadata(path, true, MAX_METADATA_BYTES)
}

/// Follow a shared Git config only to a bounded regular file. Cleanup
/// uses `read_bounded` instead, as a link proves no ownership.
pub(crate) fn read_config(path: &Path) -> Option<Vec<u8>> {
    read_metadata(path, true, 1024 * 1024)
}

/// Reads a small regular file without ever blocking in `open`.
///
/// The type is checked first (following symlinks only when `follow`), so a
/// FIFO, a device or a refused symlink is normally never opened. That check
/// and the open are separate steps, though, so on Unix the open itself also
/// cannot block or follow what it must not: it uses `O_NONBLOCK` (a FIFO swapped
/// in meanwhile opens at once instead of waiting for a writer) and, when not
/// `follow`, `O_NOFOLLOW`. The opened descriptor is then checked again and
/// anything that is not a regular file is refused before a byte is read.
pub(crate) fn read_metadata(path: &Path, follow: bool, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let meta = if follow {
        path.metadata()
    } else {
        path.symlink_metadata()
    };
    if !meta.is_ok_and(|meta| meta.file_type().is_file()) {
        return None;
    }
    let file = open_nonblocking(path, follow).ok()?;
    if !file.metadata().is_ok_and(|meta| meta.file_type().is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// Opens `path` read-only with `O_NONBLOCK`, plus `O_NOFOLLOW` unless
/// `follow`.
#[cfg(unix)]
fn open_nonblocking(path: &Path, follow: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut flags = libc::O_NONBLOCK;
    if !follow {
        flags |= libc::O_NOFOLLOW;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
}

/// Opens `path` read-only; other platforms have no FIFOs to block on.
#[cfg(not(unix))]
fn open_nonblocking(path: &Path, _follow: bool) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// Reads a `HEAD` file (a symlink to a regular file is followed, as git does).
/// Unreadable, oversized or unparseable is [`Head::Unknown`].
pub(crate) fn read_head(path: &Path) -> Head {
    let Some(text) = read_bounded_following(path).and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return Head::Unknown;
    };
    let text = text.trim();
    match text.strip_prefix("ref: ") {
        Some(reference) if !reference.is_empty() => Head::Branch(
            reference
                .strip_prefix("refs/heads/")
                .unwrap_or(reference)
                .to_owned(),
        ),
        Some(_) => Head::Unknown,
        None if is_object_id(text) && !is_null_object_id(text) => Head::Detached(text.to_owned()),
        None => Head::Unknown,
    }
}

/// Whether `text` is the all-zero object id, of any length.
///
/// Git prints it for a detached `HEAD` it could not resolve; it never names a
/// commit, so it is never "detached at a commit some ref reaches".
fn is_null_object_id(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte == b'0')
}

/// Whether `text` is a full SHA-1 or SHA-256 object id.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Parses `git worktree list --porcelain -z` output.
///
/// Fields are NUL-separated and an empty field ends a record. The path is taken
/// as bytes, so a directory name holding a newline or invalid UTF-8 is still
/// one path rather than two lines, and is kept as is (never filtered); only
/// the non-Unix fallback decodes lossily.
/// A record with neither `branch` nor `detached` (and a detached one whose
/// `HEAD` is missing, not a full SHA-1 or SHA-256 hex object id, or the
/// all-zero id) has an unknown `HEAD`. A `bare`
/// field marks a bare repository's main registration.
pub fn parse_registrations(out: &[u8]) -> Vec<Registration> {
    /// One record while its fields are read.
    struct Partial {
        path: PathBuf,
        branch: Option<String>,
        sha: Option<String>,
        detached: bool,
        prunable: bool,
        locked: bool,
        bare: bool,
    }
    impl Partial {
        fn finish(self) -> Registration {
            let head = match (self.branch, self.sha, self.detached) {
                (Some(branch), _, _) => Head::Branch(branch),
                (None, Some(sha), true) if is_object_id(&sha) && !is_null_object_id(&sha) => {
                    Head::Detached(sha)
                }
                _ => Head::Unknown,
            };
            Registration {
                path: self.path,
                head,
                prunable: self.prunable,
                locked: self.locked,
                bare: self.bare,
            }
        }
    }

    let mut registrations = Vec::new();
    let mut current: Option<Partial> = None;
    for field in out.split(|byte| *byte == 0) {
        if field.is_empty() {
            if let Some(partial) = current.take() {
                registrations.push(partial.finish());
            }
            continue;
        }
        if let Some(value) = field.strip_prefix(b"worktree ") {
            // A field may only start a record, but flushing here also keeps a
            // malformed stream from merging two worktrees into one.
            if let Some(partial) = current.take() {
                registrations.push(partial.finish());
            }
            current = Some(Partial {
                path: norm_listed(&path_from_bytes(value)),
                branch: None,
                sha: None,
                detached: false,
                prunable: false,
                locked: false,
                bare: false,
            });
            continue;
        }
        let Some(partial) = current.as_mut() else {
            continue;
        };
        if let Some(value) = field.strip_prefix(b"branch ") {
            let value = String::from_utf8_lossy(value);
            partial.branch = Some(
                value
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&value)
                    .to_owned(),
            );
        } else if let Some(value) = field.strip_prefix(b"HEAD ") {
            partial.sha = Some(String::from_utf8_lossy(value).trim().to_owned());
        } else if field == b"detached" {
            partial.detached = true;
        } else if field == b"bare" {
            partial.bare = true;
        } else if field.starts_with(b"prunable") {
            partial.prunable = true;
        } else if field == b"locked" || field.starts_with(b"locked ") {
            partial.locked = true;
        }
    }
    if let Some(partial) = current.take() {
        registrations.push(partial.finish());
    }
    registrations
}

/// Where a nested `.git` file points: its `gitdir:` target, resolved against
/// the file's own directory when relative. `None` when the file cannot be read,
/// is not a gitfile, or is larger than [`MAX_METADATA_BYTES`] (a real gitfile
/// is one short line; reading a huge one is never needed to refuse it).
pub fn gitfile_target(file: &Path) -> Option<PathBuf> {
    target_in(file, &read_bounded(file)?)
}

/// Where the gitfile `file` that holds `bytes` points.
fn target_in(file: &Path, bytes: &[u8]) -> Option<PathBuf> {
    let mut target = bytes.strip_prefix(b"gitdir: ")?;
    while let Some(rest) = target
        .strip_suffix(b"\n")
        .or_else(|| target.strip_suffix(b"\r"))
    {
        target = rest;
    }
    if target.is_empty() {
        return None;
    }
    Some(norm(&file.parent()?.join(path_from_bytes(target))))
}

/// The first file in the checkout at `worktree` that git hides from `status`.
///
/// `git ls-files -v` tags an assume-unchanged entry with a lowercase letter
/// and a skip-worktree entry with `S`; an edit to either never shows up as
/// uncommitted. An assume-unchanged entry always counts: git does not look at
/// the file at all, so even its deletion is hidden. A skip-worktree entry
/// counts only when its file is on disk, so a sparse checkout's absent files do
/// not. Runs with [`SAFETY_CONFIG`]; bounded by `limit`.
pub fn hidden_file(worktree: &Path, limit: Duration) -> Result<Option<PathBuf>, String> {
    let args = SAFETY_CONFIG.into_iter().chain(["ls-files", "-v", "-z"]);
    let out = run_bytes_with_timeout(worktree, args, limit)?;
    Ok(hidden_in(&out, worktree))
}

/// The file [`hidden_file`] looks for, from `ls-files -v -z` output.
pub(crate) fn hidden_in(out: &[u8], worktree: &Path) -> Option<PathBuf> {
    for record in out.split(|byte| *byte == 0) {
        let [tag, b' ', name @ ..] = record else {
            continue;
        };
        let file = worktree.join(path_from_bytes(name));
        if tag.is_ascii_lowercase() || (*tag == b'S' && file.symlink_metadata().is_ok()) {
            return Some(file);
        }
    }
    None
}

/// Whether the index in the linked registration's admin dir `admin` matches
/// `treeish` (the registration's detached commit, or `refs/heads/<branch>`).
///
/// For a registration whose checkout directory is gone: git skips its own
/// cleanliness check then, and removing the registration deletes the admin dir
/// and the index with it, so anything staged there would be lost. Runs
/// `git -C <admin> --git-dir=. diff-index --cached --quiet
/// --ignore-submodules=none <treeish> --`, bounded by `limit` (trace and
/// location variables stripped like every call here); a staged submodule update
/// counts even when the submodule is configured `ignore = all`. `Ok(true)` when
/// git exits 0, or when there is no `index` file at all (nothing is staged);
/// `Ok(false)` when it exits 1. Anything else (an index that is not a regular
/// file or cannot be checked, a tree-ish that does not resolve, such as an
/// unborn branch, any other failure) is `Err`, never "clean"; a timeout is the
/// usual `git timed out after Ns` error.
pub fn index_matches(admin: &Path, treeish: &str, limit: Duration) -> Result<bool, String> {
    match admin.join("index").symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err("the index is not a regular file".into()),
        Err(error) => return Err(format!("could not check the index: {error}")),
    }
    let (status, _, stderr) = run_raw(
        admin,
        [
            "--git-dir=.",
            "diff-index",
            "--cached",
            "--quiet",
            // A staged submodule update counts even when the submodule is
            // configured `ignore = all`.
            "--ignore-submodules=none",
            treeish,
            "--",
        ],
        limit,
    )?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failure_message(status, &stderr)),
    }
}

/// Every gitlink (mode `160000`, a submodule) in the index of the checkout at
/// `worktree`, as paths relative to it. Bounded by `limit`.
pub fn gitlinks(worktree: &Path, limit: Duration) -> Result<HashSet<PathBuf>, String> {
    let out = run_bytes_with_timeout(worktree, ["ls-files", "-s", "-z"], limit)?;
    Ok(parse_gitlinks(&out))
}

/// A path from the raw bytes git printed.
#[cfg(unix)]
pub(crate) fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
}

/// A path from the raw bytes git printed; other platforms decode lossily.
#[cfg(not(unix))]
pub(crate) fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Worktrees present in `after` but not in `before`.
pub fn new_worktrees(before: &[GitWorktree], after: &[GitWorktree]) -> Vec<GitWorktree> {
    after
        .iter()
        .filter(|worktree| before.iter().all(|old| old.path != worktree.path))
        .cloned()
        .collect()
}

/// Whether `refs/heads/<branch>` exists in `repo`.
#[cfg(test)]
pub fn branch_exists(repo: &Path, branch: &str) -> bool {
    succeeds(
        repo,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
}

/// Every branch under `refs/heads/rein/` in `repo`, by short name.
///
/// One `for-each-ref` answers for all of a repository's owned branches, which
/// beats a `rev-parse --verify` per subagent. Full ref names are requested so a
/// same-named tag cannot hide a branch; the `refs/heads/` prefix is then
/// stripped.
///
/// `Err` when git fails or warns on stderr (a broken ref is skipped with a
/// warning, not reported as a failure): a partial answer must never make a
/// listed branch look deleted. Bounded by [`OBSERVATION_GIT_TIMEOUT`].
pub fn rein_branches(repo: &Path) -> Result<HashSet<String>, String> {
    rein_branch_tips(repo).map(|tips| tips.into_keys().collect())
}

/// [`rein_branches`], each with the commit it is at.
pub fn rein_branch_tips(repo: &Path) -> Result<HashMap<String, String>, String> {
    // Branches a 1.x daemon created are listed too (ADR-066).
    let legacy = format!("refs/heads/{}", rein_protocol::legacy::LEGACY_BRANCH_PREFIX);
    let (out, stderr) = run_capture_with_timeout(
        repo,
        [
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads/rein/",
            legacy.as_str(),
        ],
        OBSERVATION_GIT_TIMEOUT,
    )?;
    if !stderr.is_empty() {
        return Err(stderr);
    }
    Ok(out
        .lines()
        .filter_map(|line| {
            let (commit, name) = line.trim().split_once(' ')?;
            let name = name.strip_prefix("refs/heads/")?;
            Some((name.to_owned(), commit.to_owned()))
        })
        .collect())
}

/// [`run_with_timeout`], also returning git's trimmed stderr on success.
///
/// Some commands (`for-each-ref` over a broken ref) succeed while warning
/// that they skipped something; callers that must not read a skip as absence
/// look at the stderr.
pub fn run_capture_with_timeout<I, S>(
    dir: &Path,
    args: I,
    limit: Duration,
) -> Result<(String, String), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let (status, stdout, stderr) = run_raw(dir, args, limit)?;
    if !status.success() {
        return Err(failure_message(status, &stderr));
    }
    Ok((
        String::from_utf8_lossy(&stdout).trim().to_owned(),
        String::from_utf8_lossy(&stderr).trim().to_owned(),
    ))
}

/// `git status --porcelain` in `worktree`, as clearing's dirty check runs it.
///
/// Untracked files always count, whatever the user's `status.showUntrackedFiles`
/// config says, and submodules are inspected rather than skipped: a file the
/// user asked git to hide from `status` is still work that removing the
/// checkout would lose. Runs with [`SAFETY_CONFIG`]; bounded by `limit`.
pub fn status(worktree: &Path, limit: Duration) -> Result<String, String> {
    let args = SAFETY_CONFIG
        .into_iter()
        .chain(mode_config(worktree).iter().copied())
        .chain([
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ]);
    run_with_timeout(worktree, args, limit)
}

/// A git that works on the checkout at `worktree` through the admin dir
/// `admin` named outright (`--git-dir`, `--work-tree`), never through the
/// checkout's own `.git` file: after a clear moved the checkout aside, a
/// relative link there (git 2.48's `worktree.useRelativePaths`) would resolve
/// from the wrong folder, and a file swapped in could name another
/// repository (ADR-208).
fn admin_command(admin: &Path, worktree: &Path) -> Command {
    let mut git_dir = std::ffi::OsString::from("--git-dir=");
    git_dir.push(admin);
    let mut work_tree = std::ffi::OsString::from("--work-tree=");
    work_tree.push(worktree);
    let mut command = command(worktree);
    // Moved aside, the checkout's own link may no longer lead to its record.
    if held::is_marked(admin) {
        held::guard_always(&mut command, worktree, Some(admin));
    }
    command.arg(git_dir).arg(work_tree);
    command
}

/// Runs a git read on the checkout at `worktree` through its admin dir
/// ([`admin_command`]) with [`SAFETY_CONFIG`], and with `index` in place of the
/// checkout's own when one is given.
pub(crate) fn run_through(
    admin: &Path,
    worktree: &Path,
    index: Option<&Path>,
    args: &[&str],
    limit: Duration,
) -> Result<Vec<u8>, String> {
    let mut command = admin_command(admin, worktree);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    command
        .args(SAFETY_CONFIG)
        .args(mode_config_for(worktree, admin))
        .args(args);
    let (status, stdout, stderr) = run_raw_command(&mut command, limit)?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(failure_message(status, &stderr))
    }
}

/// The submodules in `ls-files -s -z` output: each one's path in the checkout
/// and the commit the index pins it to.
pub(crate) fn pinned_submodules(out: &[u8]) -> Vec<(PathBuf, String)> {
    out.split(|byte| *byte == 0)
        .filter_map(|record| {
            // `<mode> <object> <stage>\t<path>`
            let tab = record.iter().position(|byte| *byte == b'\t')?;
            let pinned = record[..tab].strip_prefix(b"160000 ")?;
            let pinned = pinned.split(|byte| *byte == b' ').next()?;
            Some((
                path_from_bytes(&record[tab + 1..]),
                String::from_utf8_lossy(pinned).into_owned(),
            ))
        })
        .collect()
}

/// The gitlink paths in `ls-files -s -z` output.
fn parse_gitlinks(out: &[u8]) -> HashSet<PathBuf> {
    out.split(|byte| *byte == 0)
        .filter_map(|record| {
            // `<mode> <object> <stage>\t<path>`
            let tab = record.iter().position(|byte| *byte == b'\t')?;
            let (meta, name) = (&record[..tab], &record[tab + 1..]);
            meta.starts_with(b"160000 ").then(|| path_from_bytes(name))
        })
        .collect()
}

/// Forces git to compare executable bits and symlinks.
#[cfg(unix)]
const FULL_MODES: [&str; 4] = ["-c", "core.fileMode=true", "-c", "core.symlinks=true"];
#[cfg(unix)]
const FILE_MODE_ONLY: [&str; 2] = ["-c", "core.fileMode=true"];
const SYMLINKS_ONLY: [&str; 2] = ["-c", "core.symlinks=true"];

/// Extra config for the checks on `checkout` (the dirty check and git's
/// removal backstop).
///
/// `core.fileMode` and `core.symlinks` are probed by git once, for the
/// filesystem the repository was created on, shared by every linked worktree,
/// and can also be set by hand. A checkout whose filesystem supports executable
/// bits or symlinks while the setting says it does not would hide a `chmod +x`
/// or a symlink replaced by a plain file. So each comparison is forced wherever
/// the checkout's filesystem actually supports it: always for a checkout on a
/// different filesystem from its admin dir, and otherwise as a fresh probe in
/// the admin dir (same filesystem) finds. A probe that cannot run forces both,
/// which can only over-report and skip. A filesystem that genuinely lacks the
/// feature keeps git's `false`, so ordinary clears still work there.
#[cfg(unix)]
pub fn mode_config(checkout: &Path) -> &'static [&'static str] {
    let admin = gitfile_target(&checkout.join(".git")).unwrap_or_else(|| checkout.join(".git"));
    mode_config_for(checkout, &admin)
}

/// [`mode_config`] for a checkout whose admin dir is already known (a
/// checkout just moved aside, whose own `.git` file may hold a relative link
/// that no longer resolves from where it is now).
#[cfg(unix)]
pub fn mode_config_for(checkout: &Path, admin: &Path) -> &'static [&'static str] {
    if foreign_filesystem(checkout, admin) {
        return &FULL_MODES;
    }
    match mode_support(admin) {
        (true, true) => &FULL_MODES,
        (true, false) => &FILE_MODE_ONLY,
        (false, true) => &SYMLINKS_ONLY,
        (false, false) => &[],
    }
}

/// Non-Unix: there is no stable volume id to compare, so the symlink comparison
/// is always forced (it can only over-report, for repositories that track
/// symlinks). `core.fileMode` keeps git's probe: Windows filesystems have no
/// executable bits, and forcing it would mark every file changed.
#[cfg(not(unix))]
pub fn mode_config(_checkout: &Path) -> &'static [&'static str] {
    &SYMLINKS_ONLY
}

/// See the Unix [`mode_config_for`]; [`mode_config`] here too.
#[cfg(not(unix))]
pub fn mode_config_for(checkout: &Path, _admin: &Path) -> &'static [&'static str] {
    mode_config(checkout)
}

#[cfg(unix)]
fn foreign_filesystem(checkout: &Path, admin: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    #[cfg(test)]
    if FORCE_FOREIGN_FILESYSTEM.with(std::cell::Cell::get) {
        return true;
    }
    match (checkout.metadata(), admin.metadata()) {
        (Ok(checkout), Ok(admin)) => checkout.dev() != admin.dev(),
        _ => true,
    }
}

/// Whether the filesystem holding `admin` keeps executable bits and symlinks,
/// probed like `git init` does (a scratch file and a scratch symlink in the git
/// directory, never in the working tree) and cached per admin dir. A probe that
/// cannot run answers "supported", so the comparison is forced.
#[cfg(unix)]
fn mode_support(admin: &Path) -> (bool, bool) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    #[cfg(test)]
    if FORCE_NO_MODE_SUPPORT.with(std::cell::Cell::get) {
        return (false, false);
    }
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (bool, bool)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(found) = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(admin)
    {
        return *found;
    }
    let (exec, symlinks) = probe_mode_support(admin);
    // Only a probe that established both answers is cached. An inconclusive
    // one (a read-only admin dir, a full disk) is answered as "supported" so
    // the comparison is forced, and is asked again next time: a transient
    // failure must never become a lasting "unsupported".
    let found = (exec.unwrap_or(true), symlinks.unwrap_or(true));
    if exec.is_some() && symlinks.is_some() {
        cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(admin.to_path_buf(), found);
    }
    found
}

/// Probes executable bits and symlinks in `admin`. `None` means the probe
/// could not establish the answer.
///
/// Like `git init`, the executable bit must actually toggle: a filesystem that
/// ignores `chmod` and reports a synthesised `0777` (WSL drvfs without
/// `metadata`, FAT) lacks executable bits even though every file looks
/// executable. A symlink failure means "unsupported" only for the errors a
/// filesystem without symlinks returns, after a plain file could be written in
/// the same place; anything else is inconclusive.
#[cfg(unix)]
fn probe_mode_support(admin: &Path) -> (Option<bool>, Option<bool>) {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let file = admin.join(format!("rein-mode-probe-{stamp}"));
    // `create_new`: a stale entry of the same name (a crashed probe whose pid
    // was reused) is never truncated or followed; it makes the probe
    // inconclusive instead.
    let wrote_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .is_ok();
    let exec = wrote_file
        .then(|| -> std::io::Result<bool> {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
            let off = probe_mode(&file)? & 0o111 == 0;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
            let on = probe_mode(&file)? & 0o111 != 0;
            Ok(off && on)
        })
        .and_then(Result::ok);
    let _ = std::fs::remove_file(&file);
    let link = admin.join(format!("rein-link-probe-{stamp}"));
    let symlinks = match probe_symlink(&link) {
        Ok(()) => match link.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => Some(true),
            _ => None,
        },
        // The filesystem demonstrably takes files here but refuses symlinks.
        Err(error) if wrote_file && symlinks_unsupported(&error) => Some(false),
        // A full disk, a quota, a permission problem: proves nothing.
        Err(_) => None,
    };
    let _ = std::fs::remove_file(&link);
    (exec, symlinks)
}

/// The errors a filesystem without symlink support returns from `symlink(2)`.
///
/// `EPERM` is deliberately not among them: a filesystem without symlinks can
/// return it, but so can a security policy denying `symlinkat` on one that
/// stores symlinks fine, and treating that as "unsupported" would switch the
/// symlink comparison off. It is inconclusive (forced, not cached), so on a
/// FAT-like filesystem a repository that tracks symlinks needs "Remove anyway".
#[cfg(unix)]
fn symlinks_unsupported(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(code) if code == libc::ENOSYS || code == libc::EOPNOTSUPP)
        || error.kind() == std::io::ErrorKind::Unsupported
}

/// The probe file's mode (a test can simulate a filesystem that ignores chmod).
#[cfg(unix)]
fn probe_mode(file: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;
    #[cfg(test)]
    if FORCE_SYNTHESIZED_MODE.with(std::cell::Cell::get) {
        return Ok(0o100777);
    }
    Ok(std::fs::metadata(file)?.permissions().mode())
}

/// Creates the probe symlink (a test can inject the error it fails with).
#[cfg(unix)]
fn probe_symlink(link: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(errno) = FORCE_SYMLINK_ERRNO.with(std::cell::Cell::get) {
        return Err(std::io::Error::from_raw_os_error(errno));
    }
    std::os::unix::fs::symlink("rein-probe-target", link)
}

#[cfg(test)]
thread_local! {
    /// Test-only: a shorter observation deadline for [`is_dirty`] on this
    /// thread.
    pub static OBSERVATION_LIMIT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// [`OBSERVATION_GIT_TIMEOUT`], or a test's shorter one.
pub(crate) fn observation_timeout() -> Duration {
    #[cfg(test)]
    if let Some(limit) = OBSERVATION_LIMIT.with(std::cell::Cell::get) {
        return limit;
    }
    OBSERVATION_GIT_TIMEOUT
}

/// Whether the worktree has uncommitted changes (see [`status`]); `None` when
/// git failed or outlived [`OBSERVATION_GIT_TIMEOUT`].
pub fn is_dirty(worktree: &Path) -> Option<bool> {
    status(worktree, observation_timeout())
        .ok()
        .map(|out| !out.is_empty())
}

/// Whether `token` starts like an absolute path on Unix or Windows.
fn looks_absolute(token: &str) -> bool {
    if token.starts_with('/') {
        return token.len() > 1;
    }
    let bytes = token.as_bytes();
    bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn clean_token(token: &str) -> &str {
    let token = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ';' | ',' | '(' | ')'));
    // `--flag=/path` and `VAR=/path`.
    match token.split_once('=') {
        Some((_, value)) if looks_absolute(value) => value,
        _ => token,
    }
}

fn collect(value: &Value, key: Option<&str>, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            if out.len() >= MAX_CANDIDATES {
                return;
            }
            if key.is_some_and(|key| PATH_KEYS.contains(&key)) {
                let whole = text.trim();
                if looks_absolute(whole) {
                    out.push(whole.to_owned());
                    return;
                }
            }
            let mut end = text.len().min(MAX_SCAN_BYTES);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            for token in text[..end].split_whitespace() {
                let token = clean_token(token);
                if looks_absolute(token) && out.len() < MAX_CANDIDATES {
                    out.push(token.to_owned());
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect(item, key, out)),
        Value::Object(map) => map
            .iter()
            .for_each(|(key, item)| collect(item, Some(key), out)),
        _ => {}
    }
}

/// Absolute-path candidates found in a tool call's input JSON.
///
/// String values of well-known path keys are taken whole; every other string
/// (a shell command, say) is split on whitespace and quotes. Order is kept and
/// duplicates dropped.
pub fn path_candidates(input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect(input, None, &mut out);
    let mut seen = std::collections::HashSet::new();
    out.retain(|candidate| seen.insert(candidate.clone()));
    out
}

/// Whether any string in the input mentions `worktree` (a `git worktree` call).
pub fn mentions_worktree(input: &Value) -> bool {
    match input {
        Value::String(text) => text.contains("worktree"),
        Value::Array(items) => items.iter().any(mentions_worktree),
        Value::Object(map) => map.values().any(mentions_worktree),
        _ => false,
    }
}

#[cfg(all(test, unix))]
mod still_readable_tests {
    use super::still_readable;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::Duration;

    fn mkfifo(path: &Path) {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path for this call.
        let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(made, 0, "mkfifo: {}", std::io::Error::last_os_error());
    }

    /// `still_readable(repo, path)` on its own thread, which must answer within
    /// a few seconds: a blocking open would never come back.
    fn answer_promptly(repo: &Path, path: &str) -> Result<bool, String> {
        let (repo, path) = (repo.to_owned(), path.to_owned());
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(still_readable(&repo, &path));
        });
        receive
            .recv_timeout(Duration::from_secs(5))
            .expect("still_readable must not block on a FIFO")
    }

    #[test]
    fn a_fifo_or_a_link_to_one_is_reported_at_once_and_never_waited_on() {
        let dir = tempfile::tempdir().unwrap();
        mkfifo(&dir.path().join("pipe"));
        std::os::unix::fs::symlink("pipe", dir.path().join("link")).unwrap();

        let linked = answer_promptly(dir.path(), "link").expect_err("a link is not followed");
        assert!(linked.contains("link"), "{linked}");
        assert!(linked.contains("symbolic link"), "{linked}");

        let pipe = answer_promptly(dir.path(), "pipe").expect_err("a FIFO is not a file");
        assert!(pipe.contains("pipe"), "{pipe}");
        assert!(pipe.contains("regular file"), "{pipe}");
    }

    #[test]
    fn a_regular_file_is_readable_and_a_missing_one_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        assert_eq!(still_readable(dir.path(), "a.txt"), Ok(true));
        assert_eq!(still_readable(dir.path(), "missing.txt"), Ok(false));
        // A folder on the way that is now a file: the path is gone too.
        assert_eq!(still_readable(dir.path(), "a.txt/inner"), Ok(false));
    }
}

#[cfg(test)]
mod lock_and_network_tests {
    use super::*;

    fn path(lock: Option<HeldLock>) -> Option<String> {
        lock.map(|lock| lock.path)
    }

    #[test]
    fn a_held_lock_is_recognised_and_named() {
        let index = "fatal: Unable to create '/repo/.git/index.lock': File exists.\n\nAnother git process seems to be running in this repository, e.g.";
        assert_eq!(
            lock_failure(index),
            Some(HeldLock::file("/repo/.git/index.lock".into()))
        );
        assert_eq!(
            path(leading_lock_failure(index)).as_deref(),
            Some("/repo/.git/index.lock")
        );
        // The file held is `config.lock`, never the config itself.
        assert_eq!(
            lock_failure("error: could not lock config file .git/config: File exists"),
            Some(HeldLock::file(".git/config.lock".into()))
        );
        assert_eq!(
            lock_failure(
                "error: update_ref failed for ref 'HEAD': cannot lock ref 'HEAD': Unable to create '/r/.git/HEAD.lock': File exists."
            ),
            Some(HeldLock::file("/r/.git/HEAD.lock".into()))
        );
    }

    #[test]
    fn a_ref_changed_by_another_git_is_not_a_held_file() {
        assert_eq!(
            lock_failure(
                "error: cannot lock ref 'refs/remotes/origin/main': is at 1111 but expected 2222"
            ),
            Some(HeldLock::changed_ref("refs/remotes/origin/main".into()))
        );
        assert_eq!(
            lock_failure(
                "error: fetching ref refs/remotes/origin/main failed: incorrect old value provided"
            ),
            Some(HeldLock::changed_ref("refs/remotes/origin/main".into()))
        );
    }

    #[test]
    fn other_failures_are_not_locks() {
        for stderr in [
            "error: could not lock config file .git/config: Permission denied",
            "error: cannot lock ref 'refs/heads/a/b': 'refs/heads/a' exists; cannot create 'refs/heads/a/b'",
            "remote: error: cannot lock ref 'refs/heads/main': is at 1 but expected 2",
            "fatal: Unable to create '/repo/.git/index.lock': Permission denied",
            "fatal: Unable to create '/repo/File exists/.git/index.lock': Permission denied",
            // A ref that must be created and already is: a real collision
            // everywhere but a fetch's one rerun.
            "fatal: cannot lock ref 'refs/heads/topic': reference already exists",
            "fatal: not a git repository",
            "",
        ] {
            assert_eq!(lock_failure(stderr), None, "{stderr}");
        }
    }

    #[test]
    fn a_hooks_own_lock_trouble_is_not_the_commands() {
        let hook = "running tests...\nfatal: Unable to create '/repo/.git/index.lock': File exists.\nhusky - pre-commit hook exited with code 128";
        assert!(lock_failure(hook).is_some());
        assert_eq!(leading_lock_failure(hook), None);
    }

    /// An exit status with `code`, as git's `waitpid` would report it.
    fn exited(code: i32) -> ExitStatus {
        #[cfg(unix)]
        {
            std::os::unix::process::ExitStatusExt::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            std::os::windows::process::ExitStatusExt::from_raw(code as u32)
        }
    }

    #[test]
    fn a_config_lock_outside_submodule_registration_is_not_retried() {
        let stderr = b"error: could not lock config file .git/config: File exists\n\
                       fatal: Unable to checkout 'abc' in submodule path 'sub'";
        assert_eq!(
            submodule_registration_lock(&(exited(128), Vec::new(), stderr.to_vec())),
            None
        );
    }

    #[test]
    fn an_apostrophe_in_the_index_lock_path_is_preserved() {
        let stderr = "fatal: Unable to create '/repo/O'Brien/.git/index.lock': File exists.";
        let output = (exited(128), Vec::new(), stderr.as_bytes().to_vec());
        let expected = Some(HeldLock::file("/repo/O'Brien/.git/index.lock".into()));
        assert_eq!(lock_failure(stderr), expected);
        assert_eq!(
            died_on_index_lock(&output, Path::new("/repo/O'Brien/.git/index")),
            expected
        );
    }

    #[test]
    fn only_git_dying_on_a_lock_counts_not_a_hook_that_printed_one() {
        let index = b"fatal: Unable to create '/r/.git/index.lock': File exists.\n".to_vec();
        let config = b"error: could not lock config file .git/config: File exists\n".to_vec();
        let index_file = Path::new("/r/.git/index");
        let died_on_index_lock = |output: &RawOutput| super::died_on_index_lock(output, index_file);
        // git's own refusal: exit 128, the lock first.
        let died = (exited(128), Vec::new(), index.clone());
        assert!(died_on_lock(&died).is_some());
        assert!(died_on_index_lock(&died).is_some());
        // Another repository's index, or a branch whose name ends in
        // `index`, is not this worktree's index lock. Git 2.47 reports a held
        // branch ref lock nested in `cannot lock ref`, after hooks ran.
        for stderr in [
            "fatal: Unable to create '/elsewhere/.git/index.lock': File exists.",
            "fatal: Unable to create '/r/.git/refs/heads/feature/search-index.lock': File exists.",
            "fatal: cannot lock ref 'HEAD': Unable to create '/r/.git/refs/heads/feature/search-index.lock': File exists.",
            "fatal: cannot lock ref 'HEAD': Unable to create '/r/.git/index.lock': File exists.",
        ] {
            let ref_died = (exited(128), Vec::new(), stderr.as_bytes().to_vec());
            assert_eq!(died_on_index_lock(&ref_died), None, "{stderr}");
        }
        // Git 2.56 gives advice about the grafts file first.
        let mut advised =
            b"hint: Support for <GIT_DIR>/info/grafts is deprecated\nhint:\n".to_vec();
        advised.extend_from_slice(&index);
        assert!(died_on_index_lock(&(exited(128), Vec::new(), advised)).is_some());
        // A failing hook makes commit and push exit 1, whatever it printed
        // first: neither retried nor reported as a lock.
        for stderr in [index, config.clone()] {
            let hook = (exited(1), Vec::new(), stderr);
            assert_eq!(died_on_lock(&hook), None);
            assert_eq!(died_on_index_lock(&hook), None);
        }
        // A config lock is not the index lock commit takes before hooks.
        let config_died = (exited(128), Vec::new(), config);
        assert!(died_on_lock(&config_died).is_some());
        assert_eq!(died_on_index_lock(&config_died), None);
        // A ref lock is taken after the hooks ran: reported, not retried.
        let head = (
            exited(128),
            Vec::new(),
            b"fatal: cannot lock ref 'HEAD': is at 1 but expected 2\n".to_vec(),
        );
        assert!(died_on_lock(&head).is_some_and(|lock| lock.ref_changed));
        assert_eq!(died_on_index_lock(&head), None);
    }

    #[test]
    fn a_stalled_or_raced_fetch_is_worth_one_more_try() {
        assert!(fetch_worth_retrying(
            "error: RPC failed; curl 28 Operation too slow. Less than 1000 bytes/sec transferred the last 30 seconds"
        ));
        assert!(fetch_worth_retrying(
            "error: RPC failed; curl 56 GnuTLS recv error (-9): A TLS packet with unexpected length was received."
        ));
        assert!(fetch_worth_retrying(
            "fatal: unable to access 'https://example.invalid/r.git/': Operation too slow. Less than 1000 bytes/sec transferred the last 30 seconds"
        ));
        assert!(fetch_worth_retrying(
            "error: cannot lock ref 'refs/remotes/origin/main': is at 1 but expected 2"
        ));
        // git 2.47 and 2.53 when another fetch created the ref first.
        assert!(fetch_worth_retrying(
            "error: cannot lock ref 'refs/remotes/origin/topic': reference already exists"
        ));
        assert!(fetch_worth_retrying(
            "error: fetching ref refs/remotes/origin/topic failed: reference already exists"
        ));
        assert!(!fetch_worth_retrying(
            "fatal: unable to access 'https://example.invalid/r.git/': Could not resolve host: example.invalid"
        ));
        assert!(!fetch_worth_retrying(
            "fatal: Authentication failed for 'https://example.invalid/r.git/'"
        ));
        // An HTTP status is the server's answer, not a dropped transfer.
        assert!(!fetch_worth_retrying(
            "error: RPC failed; curl 22 The requested URL returned error: 500"
        ));
        assert!(!transfer_dropped(
            "error: RPC failed; curl 22 The requested URL returned error: 413"
        ));
        assert!(!fetch_worth_retrying(
            "error: cannot lock ref 'refs/remotes/origin/a/b': 'refs/remotes/origin/a' exists; cannot create 'refs/remotes/origin/a/b'"
        ));
    }

    #[test]
    fn git_for_windows_runs_the_real_binary_behind_its_launcher() {
        let root = Path::new("/c/Program Files/Git");
        let real = root.join("ucrt64/bin/git.exe");
        let only_real = |path: &Path| path == real;
        for launcher in ["cmd/git.exe", "bin/git.exe", "CMD/GIT.EXE"] {
            assert_eq!(
                git_for_windows_binary(&root.join(launcher), false, only_real),
                Some(real.clone()),
                "{launcher}"
            );
        }
        // An older x64 layout.
        let mingw = root.join("mingw64/bin/git.exe");
        assert_eq!(
            git_for_windows_binary(&root.join("cmd/git.exe"), false, |path: &Path| path
                == mingw),
            Some(mingw.clone())
        );
        // MSYSTEM set: the real git would not add its folders to PATH, so
        // hooks could not find `sh`; the launcher stays.
        assert_eq!(
            git_for_windows_binary(&root.join("cmd/git.exe"), true, only_real),
            None
        );
        // Unknown layouts are left alone.
        assert_eq!(
            git_for_windows_binary(Path::new("/scoop/shims/git.exe"), false, |_: &Path| true),
            None
        );
        assert_eq!(
            git_for_windows_binary(&root.join("cmd/git.exe"), false, |_: &Path| false),
            None
        );
    }

    #[test]
    fn macos_skips_only_the_xcrun_shim() {
        let xcode = PathBuf::from("/Applications/Xcode.app/Contents/Developer/usr/bin/git");
        let found = || Some(xcode.clone());
        let exists = |_: &Path| true;
        assert_eq!(
            macos_real_git(Some(Path::new("/usr/bin/git")), found, exists),
            Some(xcode.clone())
        );
        // A git someone put first on PATH keeps winning, and xcrun never runs.
        assert_eq!(
            macos_real_git(
                Some(Path::new("/opt/homebrew/bin/git")),
                || panic!("xcrun ran"),
                exists
            ),
            None
        );
        // A failed or relative lookup keeps plain `git`.
        assert_eq!(
            macos_real_git(Some(Path::new("/usr/bin/git")), || None, exists),
            None
        );
        assert_eq!(
            macos_real_git(
                Some(Path::new("/usr/bin/git")),
                || Some(PathBuf::from("git")),
                exists
            ),
            None
        );
    }

    #[test]
    fn network_git_has_a_stall_limit_and_never_prompts_over_ssh() {
        let dir = tempfile::tempdir().expect("dir");
        assert_eq!(run(dir.path(), ["init", "-q"]), Ok(String::new()));
        let command = network_command(dir.path(), true, true);
        let args: Vec<_> = command.get_args().collect();
        assert!(
            args.windows(4).any(|window| window == STALL_LIMIT),
            "{args:?}"
        );
        let envs: HashMap<_, _> = command.get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("GIT_SSH_COMMAND")),
            Some(&Some(OsStr::new(BATCH_SSH)))
        );
        assert_eq!(
            envs.get(OsStr::new("GIT_ASKPASS")),
            Some(&Some(OsStr::new("")))
        );
        // The retry drops the stall limit.
        let retry = network_command(dir.path(), false, true);
        assert!(!retry.get_args().any(|arg| arg == "http.lowSpeedLimit=1000"));

        // Someone's own ssh wins.
        assert_eq!(
            run(
                dir.path(),
                ["config", "core.sshCommand", "ssh -i ~/.ssh/work"]
            ),
            Ok(String::new())
        );
        let default_ssh = ssh_config_is_default(dir.path());
        assert!(!default_ssh, "core.sshCommand is kept");
        let own = network_command(dir.path(), true, default_ssh);
        assert!(
            !own.get_envs()
                .any(|(name, _)| name == OsStr::new("GIT_SSH_COMMAND")),
            "core.sshCommand is kept"
        );
    }
}

#[cfg(all(test, unix))]
pub(crate) mod network_unix_tests {
    use super::*;

    /// A script that records it ran, standing in for an askpass program.
    fn marker_script(dir: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let marker = dir.join("asked");
        let script = dir.join("askpass.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\n: > '{}'\necho secret\n", marker.display()),
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (script, marker)
    }

    /// Network git never hands a credential question to a desktop's askpass
    /// program (`SSH_ASKPASS`, `core.askPass`): it fails at once instead.
    #[test]
    fn network_git_never_asks_a_person_for_a_credential() {
        let dir = tempfile::tempdir().expect("dir");
        let (script, marker) = marker_script(dir.path());
        let ask = |mut command: Command| {
            command.env("SSH_ASKPASS", &script).args([
                "-c",
                "credential.helper=",
                "credential",
                "fill",
            ]);
            run_raw_command_with_input(
                &mut command,
                Some(b"protocol=https\nhost=example.invalid\n\n"),
                Duration::from_secs(20),
            )
            .expect("ran")
        };
        // The plain command, as ls-remote and fetch ran before, asks.
        let mut plain = command(dir.path());
        plain.env_remove("GIT_ASKPASS");
        let (status, _, _) = ask(plain);
        assert!(status.success());
        assert!(marker.exists(), "the stand-in askpass ran");
        std::fs::remove_file(&marker).expect("reset");

        let (status, _, stderr) = ask(network_command(dir.path(), true, true));
        assert!(!status.success());
        assert!(
            String::from_utf8_lossy(&stderr).contains("could not read Username"),
            "{}",
            String::from_utf8_lossy(&stderr)
        );
        assert!(!marker.exists(), "no askpass ran");
    }

    /// A fake git: answers `config --get core.sshCommand` as unset (logging
    /// the question to `ssh-asked`), logs every other call to `calls`, and
    /// fails the first `fail` of them with `stderr` and exit `code`.
    pub(crate) fn fake_git(dir: &Path, fail: usize, code: i32, stderr: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let fake = dir.join("git");
        let calls = dir.join("calls");
        let asked = dir.join("ssh-asked");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\ncase \"$*\" in *'config --get core.sshCommand'*) echo x >> '{asked}'; exit 1;; esac\n\
                 echo \"$*\" >> '{calls}'\n\
                 if [ $(wc -l < '{calls}') -le {fail} ]; then echo \"{stderr}\" >&2; exit {code}; fi\nexit 0\n",
                calls = calls.display(),
                asked = asked.display(),
            ),
        )
        .expect("fake git");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        fake
    }

    /// The calls [`fake_git`] logged in `dir`, and how often it was asked
    /// for `core.sshCommand`.
    pub(crate) fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn ssh_asked(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("ssh-asked"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    pub(crate) fn with_git<T>(fake: PathBuf, work: impl FnOnce() -> T) -> T {
        GIT_PROGRAM.with(|slot| *slot.borrow_mut() = Some(fake));
        let result = work();
        GIT_PROGRAM.with(|slot| *slot.borrow_mut() = None);
        result
    }

    fn fetch(dir: &Path) -> RawOutput {
        // Ask only the fake git, regardless of the caller's SSH environment.
        run_network_read_with_ssh(
            dir,
            &["fetch", "origin"],
            Duration::from_secs(20),
            |dir| {
                let default_ssh = ssh_config_is_default(dir);
                assert!(default_ssh, "the fake git has no core.sshCommand");
                default_ssh
            },
            || Ok(()),
        )
        .expect("ran")
    }

    #[test]
    fn a_fetch_that_lost_a_ref_race_runs_once_more_without_the_stall_limit() {
        let dir = tempfile::tempdir().expect("dir");
        let fake = fake_git(
            dir.path(),
            1,
            1,
            "error: cannot lock ref 'refs/remotes/origin/main': is at 1 but expected 2",
        );
        let (status, _, _) = with_git(fake, || fetch(dir.path()));
        assert!(status.success());
        let calls = calls(dir.path());
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].contains("http.lowSpeedLimit=1000"), "{calls:?}");
        assert!(!calls[1].contains("http.lowSpeedLimit"), "{calls:?}");
        // Which ssh to use is decided once for both runs.
        assert_eq!(ssh_asked(dir.path()), 1);
    }

    /// Git 2.47's spelling when another fetch created the tracking ref first.
    #[test]
    fn a_fetch_whose_ref_was_created_meanwhile_runs_once_more() {
        let dir = tempfile::tempdir().expect("dir");
        let raced = "error: cannot lock ref 'refs/remotes/origin/topic': reference already exists";
        let fake = fake_git(dir.path(), 1, 1, raced);
        let (status, _, _) = with_git(fake, || fetch(dir.path()));
        assert!(status.success());
        assert_eq!(calls(dir.path()).len(), 2);

        // A collision that stays is reported after that one rerun.
        let stuck = tempfile::tempdir().expect("dir");
        let fake = fake_git(stuck.path(), 100, 1, raced);
        let (status, _, stderr) = with_git(fake, || fetch(stuck.path()));
        assert!(!status.success());
        assert!(String::from_utf8_lossy(&stderr).contains("reference already exists"));
        assert_eq!(calls(stuck.path()).len(), 2);

        // A `refs/a` against `refs/a/b` clash is never rerun.
        let clash = tempfile::tempdir().expect("dir");
        let fake = fake_git(
            clash.path(),
            100,
            1,
            "error: cannot lock ref 'refs/remotes/origin/a/b': 'refs/remotes/origin/a' exists; cannot create 'refs/remotes/origin/a/b'",
        );
        let (status, _, _) = with_git(fake, || fetch(clash.path()));
        assert!(!status.success());
        assert_eq!(calls(clash.path()).len(), 1);
    }

    #[test]
    fn a_connection_reset_during_a_fetch_gets_only_one_retry() {
        for message in [
            "fatal: unable to access 'https://example.invalid/r.git/': Recv failure: Connection reset by peer",
            "Connection reset by 2001:db8::1 port 22",
        ] {
            for failures in [1, 2] {
                let dir = tempfile::tempdir().unwrap();
                let fake = fake_git(dir.path(), failures, 1, message);
                let (status, _, _) = with_git(fake, || fetch(dir.path()));
                assert_eq!(status.success(), failures == 1);
                assert_eq!(calls(dir.path()).len(), 2);
            }
        }
    }

    #[test]
    fn a_fetch_that_failed_for_another_reason_is_not_retried() {
        for stderr in [
            "fatal: Authentication failed",
            "fatal: unable to access 'https://example.invalid/: Operation too slow': SSL certificate problem",
            "fatal: unable to access 'https://example.invalid/Recv failure: Connection reset by peer': Could not resolve host",
            "Host key verification failed.",
            "ssh: connect to host example.invalid port 22: Connection refused",
            "error: RPC failed; curl 22 The requested URL returned error: 500",
        ] {
            let dir = tempfile::tempdir().expect("dir");
            let fake = fake_git(dir.path(), 1, 1, stderr);
            let (status, _, _) = with_git(fake, || fetch(dir.path()));
            assert!(!status.success(), "{stderr}");
            assert_eq!(calls(dir.path()).len(), 1, "{stderr}");
        }
    }

    /// A real push is never repeated, even after a dropped transfer: a rerun
    /// would resolve the branch again and run the pre-push hook again.
    #[test]
    fn a_push_whose_transfer_dropped_runs_once() {
        let dir = tempfile::tempdir().expect("dir");
        let fake = fake_git(
            dir.path(),
            1,
            1,
            "error: RPC failed; curl 28 Operation too slow. Less than 1000 bytes/sec transferred the last 30 seconds",
        );
        let (status, _, stderr) = with_git(fake, || {
            run_network_once(
                dir.path(),
                &[
                    "push",
                    "--porcelain",
                    "--",
                    "origin",
                    "refs/heads/main:refs/heads/main",
                ],
                Duration::from_secs(20),
            )
        })
        .expect("ran");
        assert!(!status.success());
        assert!(transfer_dropped(&String::from_utf8_lossy(&stderr)));
        assert_eq!(calls(dir.path()).len(), 1);
    }

    fn submodule_update(dir: &Path) -> RawOutput {
        run_long_write_command(
            || {
                let mut command = command(dir);
                command.args(["submodule", "update", "--init"]);
                command
            },
            submodule_registration_lock,
            &crate::process_tree::Cancel::new(),
            Duration::from_secs(20),
        )
        .expect("ran")
    }

    #[test]
    fn submodule_registration_retries_while_config_is_locked_then_reports_it() {
        let dir = tempfile::tempdir().expect("dir");
        let locked = "error: could not lock config file .git/config: File exists\n\
                      fatal: Failed to register url for submodule path 'sub'";
        let fake = fake_git(dir.path(), 2, 128, locked);
        let (status, _, _) = with_git(fake, || submodule_update(dir.path()));
        assert!(status.success(), "the third try got the lock");
        assert_eq!(calls(dir.path()).len(), 3);

        let held = tempfile::tempdir().expect("dir");
        let fake = fake_git(held.path(), 100, 128, locked);
        let output = with_git(fake, || submodule_update(held.path()));
        assert!(!output.0.success());
        assert_eq!(
            submodule_registration_lock(&output)
                .map(|lock| lock.path)
                .as_deref(),
            Some(".git/config.lock")
        );
        assert_eq!(calls(held.path()).len(), 1 + LOCK_RETRIES as usize);
    }
}

#[cfg(test)]
mod checkpoint_capture_tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        run(repo, args).unwrap_or_else(|error| panic!("git {args:?}: {error}"))
    }

    /// A committed repository with `untracked` untracked files spread over a
    /// few folders.
    fn repo(untracked: usize) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "rein test"]);
        std::fs::write(repo.join("tracked.txt"), "tracked\n").expect("write");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "fixture"]);
        for index in 0..untracked {
            let folder = repo.join(format!("dir{}", index % 4));
            std::fs::create_dir_all(&folder).expect("folder");
            std::fs::write(
                folder.join(format!("file{index}.txt")),
                format!("{index}\n"),
            )
            .expect("write");
        }
        (dir, repo)
    }

    /// How many `hash-object` processes ran in `repo`.
    fn hash_spawns(repo: &Path) -> usize {
        let root = repo.to_string_lossy().into_owned();
        SPAWN_LOG
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|line| line.contains(&root) && line.contains("\0hash-object"))
            .count()
    }

    /// Lets every file's timestamps fall out of the racy window, as a file
    /// nobody touched for a while has.
    fn settle() {
        std::thread::sleep(Duration::from_millis(2_200));
    }

    #[test]
    fn a_second_checkpoint_hashes_no_unchanged_file() {
        let (_dir, repo) = repo(60);
        settle();
        let first = checkpoint_commit(&repo).expect("capture").expect("tree");
        let before = hash_spawns(&repo);
        let second = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert_eq!(first, second);
        assert_eq!(
            hash_spawns(&repo) - before,
            0,
            "nothing changed, so nothing is hashed again"
        );

        // A changed file is hashed again and lands in the tree.
        std::fs::write(repo.join("dir1/file1.txt"), "changed\n").expect("write");
        let third = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert_ne!(third.tree, second.tree);
        assert!(
            checkpoint_changes(&repo, &third.tree)
                .expect("plan")
                .is_empty()
        );
        let changes = checkpoint_changes(&repo, &second.tree).expect("plan");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "dir1/file1.txt");
    }

    #[test]
    fn a_blob_git_gc_removed_is_hashed_again() {
        let (_dir, repo) = repo(3);
        settle();
        let first = checkpoint_commit(&repo).expect("capture").expect("tree");
        // Nothing references the checkpoint, so gc drops its blobs.
        git(&repo, &["gc", "-q", "--prune=now"]);
        let second = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert_eq!(first, second);
        let blob = git(
            &repo,
            &["rev-parse", &format!("{}:dir0/file0.txt", second.tree)],
        );
        assert_eq!(git(&repo, &["cat-file", "-t", &blob]), "blob");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_targets_are_hashed_in_one_batch() {
        let (_dir, repo) = repo(0);
        for index in 0..12 {
            std::os::unix::fs::symlink(
                format!("target-{index}"),
                repo.join(format!("link{index}")),
            )
            .expect("link");
        }
        let before = hash_spawns(&repo);
        let checkpoint = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert!(
            hash_spawns(&repo) - before <= 2,
            "one batch for files and one for link targets, not one per link"
        );
        let entry = git(&repo, &["ls-tree", &checkpoint.tree, "link7"]);
        assert!(entry.starts_with("120000 blob "), "{entry}");
        let blob = entry.split_whitespace().nth(2).expect("id").to_owned();
        assert_eq!(git(&repo, &["cat-file", "blob", &blob]), "target-7");
    }

    /// A git that takes `seconds` over every `--stdin-paths` batch and runs
    /// the real git for everything else.
    #[cfg(unix)]
    fn slow_batch_git(dir: &Path, seconds: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let real = std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("which git");
        let real = String::from_utf8(real.stdout)
            .expect("utf8")
            .trim()
            .to_owned();
        let fake = dir.join("slow-git");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\ncase \"$*\" in *--stdin-paths*) sleep {seconds};; esac\nexec '{real}' \"$@\"\n"
            ),
        )
        .expect("fake git");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        fake
    }

    #[cfg(unix)]
    #[test]
    fn a_hash_batch_that_times_out_never_falls_back_to_one_git_per_file() {
        let (dir, repo) = repo(40);
        let fake = slow_batch_git(dir.path(), 12);
        OBSERVATION_LIMIT.with(|limit| limit.set(Some(Duration::from_secs(1))));
        let started = Instant::now();
        let outcome = super::network_unix_tests::with_git(fake, || checkpoint_commit(&repo));
        OBSERVATION_LIMIT.with(|limit| limit.set(None));
        let error = outcome.expect_err("a capture that ran out of time is no checkpoint");
        assert!(error.contains("took longer"), "{error}");
        assert!(
            hash_spawns(&repo) <= 2,
            "no hash-object per file after the batch timed out"
        );
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[cfg(unix)]
    #[test]
    fn a_capture_past_its_deadline_is_too_slow_and_keeps_what_it_hashed() {
        let (dir, repo) = repo(30);
        settle();
        let fake = slow_batch_git(dir.path(), 12);
        let started = Instant::now();
        let outcome = super::network_unix_tests::with_git(fake, || {
            checkpoint_commit_within(&repo, Instant::now() + Duration::from_secs(1))
        });
        assert_eq!(outcome, Err(CaptureError::TooSlow));
        assert!(started.elapsed() < Duration::from_secs(4));
        // Without the slow git it completes.
        let checkpoint = checkpoint_commit_within(&repo, Instant::now() + CHECKPOINT_BUDGET)
            .expect("capture")
            .expect("tree");
        assert_eq!(
            checkpoint_commit(&repo).expect("capture").expect("tree"),
            checkpoint
        );
    }

    #[test]
    fn an_unfinished_build_adds_what_it_learned_to_the_cache() {
        let (_dir, repo) = repo(5);
        settle();
        let blobs: Vec<String> = (0..5)
            .map(|index| format!("dir{}/file{index}.txt", index % 4))
            .collect();
        let mut learned = Learned::new(&repo);
        for path in &blobs {
            let meta = std::fs::symlink_metadata(repo.join(path)).expect("meta");
            learned.learn(
                path,
                StatKey::of(&meta),
                "0123456789012345678901234567890123456789",
            );
        }
        // Not complete: what it learned is added to what was known.
        drop(learned);
        assert_eq!(blob_cache().get(&repo).len(), 5);
    }

    /// A rewrite that keeps the size and puts the old mtime back still moves
    /// the inode change time, so the cache hashes the file again. Without the
    /// change time (or inode) in the key, the stale blob would be reused.
    #[cfg(unix)]
    #[test]
    fn a_same_size_rewrite_with_its_old_mtime_is_hashed_again() {
        let (_dir, repo) = repo(1);
        let path = repo.join("dir0/file0.txt");
        settle();
        let first = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert!(
            blob_cache().get(&repo).get("dir0/file0.txt").is_some(),
            "a settled file is remembered"
        );
        let modified = std::fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("mtime");
        std::fs::write(&path, "9\n").expect("write");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(modified)
            .expect("set mtime");
        let meta = std::fs::metadata(&path).expect("meta");
        assert_eq!(meta.len(), 2);
        assert_eq!(meta.modified().expect("mtime"), modified);
        let before = hash_spawns(&repo);
        let second = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert!(hash_spawns(&repo) > before, "the rewritten file was hashed");
        assert_ne!(first.tree, second.tree);
        let changes = checkpoint_changes(&repo, &first.tree).expect("plan");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "dir0/file0.txt");
    }

    #[test]
    fn a_file_written_in_the_racy_window_is_never_remembered() {
        let (_dir, repo) = repo(1);
        // Written just now: its timestamps are within the margin.
        let first = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert!(blob_cache().get(&repo).get("dir0/file0.txt").is_none());
        // Same size, same second: only a rehash can see the new bytes.
        std::fs::write(repo.join("dir0/file0.txt"), "9\n").expect("write");
        let second = checkpoint_commit(&repo).expect("capture").expect("tree");
        assert_ne!(first.tree, second.tree);
    }

    #[test]
    fn checkpoint_refs_keep_a_tree_and_are_deleted_only_while_unchanged() {
        let (_dir, repo) = repo(1);
        let checkpoint = checkpoint_commit(&repo).expect("capture").expect("tree");
        let prefix = "refs/rein/checkpoints/install_a/";
        let name = "refs/rein/checkpoints/install_a/th_1/turn_1";
        keep_checkpoint_ref(&repo, name, &checkpoint.tree).expect("ref");
        // Another install's ref is not listed under this one's folder.
        keep_checkpoint_ref(
            &repo,
            "refs/rein/checkpoints/install_b/th_1/turn_1",
            &checkpoint.tree,
        )
        .expect("ref");
        let git_dir = common_dir(&repo, OBSERVATION_GIT_TIMEOUT).expect("git dir");
        let refs = checkpoint_refs(&git_dir, prefix).expect("refs");
        assert_eq!(refs, [(name.to_owned(), checkpoint.tree.clone())]);
        assert!(checkpoint_refs(&git_dir, "refs/heads/").is_err());
        // A delete that names another object leaves the ref alone.
        let other = "4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_owned();
        assert!(drop_checkpoint_refs(&git_dir, &[(name.to_owned(), other)]).is_err());
        assert_eq!(checkpoint_refs(&git_dir, prefix).expect("refs").len(), 1);
        drop_checkpoint_refs(&git_dir, &refs).expect("delete");
        assert!(checkpoint_refs(&git_dir, prefix).expect("refs").is_empty());
        assert_eq!(
            checkpoint_refs(&git_dir, "refs/rein/checkpoints/install_b/")
                .expect("refs")
                .len(),
            1
        );
    }
}

#[cfg(all(test, unix))]
mod read_command_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn git(dir: &Path, args: &[&str]) {
        let status = git_command()
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn reads_never_run_the_repositorys_fsmonitor_command() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "init",
            ],
        );
        let marker = scratch.path().join("ran");
        let hook = scratch.path().join("monitor.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
        git(
            &repo,
            &["config", "core.fsmonitor", &hook.display().to_string()],
        );
        std::fs::write(repo.join("a.txt"), "a\nb\n").unwrap();
        std::fs::write(repo.join("new.txt"), "n\n").unwrap();

        for args in [
            &["status", "--porcelain=v1", "-z", "--untracked-files=all"][..],
            &[
                "diff",
                "--name-status",
                "-z",
                "--find-renames",
                "HEAD",
                "--",
            ][..],
            &["diff", "--numstat", "-z", "HEAD", "--"][..],
            &["ls-files", "--others", "--exclude-standard", "-z"][..],
        ] {
            let out = run_command(read_command(&repo).args(args), Duration::from_secs(30))
                .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
            assert!(!out.is_empty(), "git {args:?} still reports the change");
            assert!(
                !marker.exists(),
                "git {args:?} ran the repository's core.fsmonitor command"
            );
        }
    }
}

#[cfg(test)]
mod shell_word_tests {
    use super::*;

    /// A path is one word of a command, and nothing in it counts for the shell.
    #[test]
    fn a_path_in_a_command_is_one_word_for_the_shell() {
        let word = |path: &str| shell_word(Path::new(path));
        assert_eq!(word("/a/b-c_1.d"), "/a/b-c_1.d");
        assert_eq!(word("/My Files/$HOME"), "'/My Files/$HOME'");
        assert_eq!(word("a;b`c`"), "'a;b`c`'");
        let quoted = if cfg!(windows) {
            "'it''s'"
        } else {
            r"'it'\''s'"
        };
        assert_eq!(word("it's"), quoted);
    }
}
