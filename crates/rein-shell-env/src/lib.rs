//! The login shell's environment, for processes a GUI or a service starts
//! (ADR-220).
//!
//! An app opened from the Dock, Finder or a desktop launcher, and a launchd
//! agent, start with the system's bare environment: `PATH` is
//! `/usr/bin:/bin:/usr/sbin:/sbin`, and nothing from `.zshrc`, `.zprofile` or
//! `.bashrc` is set. Agents the daemon runs then cannot find an nvm or
//! Homebrew `node`, `gh`, `pnpm` or `cargo`, miss a corporate CA bundle, or
//! cannot reach the SSH agent the person configured.
//!
//! This asks the person's login shell once, like a new terminal would
//! (`$SHELL -ilc`, t3code #28556), for an allow-list of variables
//! ([`NAMES`]), each framed by markers so whatever the rc files print is
//! ignored. The shell gets no terminal, no input and a deadline; on time-out
//! its whole process group is killed. [`merge`] then puts the shell's `PATH`
//! entries first (keeping every existing entry), and sets any other variable
//! only where it is missing: a value already in the environment is the
//! person's explicit choice and is never replaced. The one exception is the
//! SSH agent socket launchd gives every macOS app ([`is_launchd_agent_socket`]),
//! which nobody chose: an agent the shell names (1Password, Secretive)
//! replaces it.
//!
//! A shell can need longer than its deadline just once: the first one after a
//! boot, with nvm or oh-my-zsh on a cold disk. It is asked once more with
//! [`RETRY_TIMEOUT`], and an app that cannot wait uses what the shell said the
//! last time meanwhile ([`save`], [`load`]; ADR-261).
//!
//! Values are never logged: callers report names and counts only.
//! `REIN_NO_SHELL_ENV=1` turns the whole thing off. Windows has no login
//! shell to ask, and [`login_environment`] returns nothing there.

use std::collections::HashSet;
use std::ffi::OsString;
use std::time::Duration;

/// The variables taken from the login shell: where tools live, the locale,
/// certificate bundles and the SSH agent. Never tokens or keys.
pub const NAMES: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SSH_AUTH_SOCK",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "HOMEBREW_PREFIX",
    "HOMEBREW_CELLAR",
    "HOMEBREW_REPOSITORY",
    "NVM_DIR",
    "VOLTA_HOME",
    "PNPM_HOME",
    "BUN_INSTALL",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "JAVA_HOME",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "GH_CONFIG_DIR",
    "GLAB_CONFIG_DIR",
    "AZURE_CONFIG_DIR",
];

/// How long the login shell may take before it is killed (t3code's budget).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the second try may take, after the first one timed out (t3code
/// #48666).
pub const RETRY_TIMEOUT: Duration = Duration::from_secs(20);

/// Set to `1` (or any non-empty value) to skip the login shell entirely.
pub const OPT_OUT: &str = "REIN_NO_SHELL_ENV";

/// The most output read from the shell; rc files can print a lot.
#[cfg(unix)]
const MAX_OUTPUT: u64 = 1024 * 1024;

/// Why the login shell gave nothing.
#[derive(Debug)]
pub enum CaptureError {
    /// This platform has no login shell to ask (Windows).
    Unsupported,
    /// [`OPT_OUT`] is set.
    OptedOut,
    /// No usable shell: `$SHELL` is unset or not an absolute path.
    NoShell,
    /// The shell did not finish within the deadline; it was killed.
    TimedOut,
    /// The shell could not be started or read.
    Io(std::io::Error),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("this platform has no login shell to ask"),
            Self::OptedOut => write!(f, "{OPT_OUT} is set"),
            Self::NoShell => f.write_str("no login shell is configured"),
            Self::TimedOut => f.write_str("the login shell did not answer in time"),
            Self::Io(error) => write!(f, "the login shell could not run: {error}"),
        }
    }
}

impl std::error::Error for CaptureError {}

fn start_marker(name: &str) -> String {
    format!("__REIN_ENV_START_{name}__")
}

fn end_marker(name: &str) -> String {
    format!("__REIN_ENV_END_{name}__")
}

/// The command the login shell runs: one helper, `/bin/sh -c '…'`, that
/// prints each name's value between two marker lines.
///
/// The login shell runs a single external command, so its own options and
/// hooks touch nothing inside: `set -e` or `set -u` cannot stop the helper
/// at an unset name, and a `DEBUG` trap or `preexec` that prints a title
/// escape runs once, before it. The helper inherits every exported variable,
/// starts with a newline so its first marker is a line of its own whatever
/// came before, and reads each value as `${NAME-}`, which is empty for an
/// unset name. Inside the single quotes there is no `'` and no `\\`, so sh,
/// bash, zsh, fish, nushell and csh all pass the helper through as is.
pub fn capture_command(names: &[&str]) -> String {
    let script = std::iter::once("printf \"\\n\"".to_owned())
        .chain(names.iter().filter(|name| valid_name(name)).map(|name| {
            format!(
                "printf \"%s\\n%s\\n%s\\n\" \"{}\" \"${{{name}-}}\" \"{}\"",
                start_marker(name),
                end_marker(name)
            )
        }))
        .collect::<Vec<_>>()
        .join("; ");
    format!("/bin/sh -c '{script}'")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

/// Reads what [`capture_command`] printed: each name's value, in `names`
/// order. A name that is unset, empty, not framed or holding a NUL byte is
/// left out. Anything
/// outside the markers (banners, prompts, rc output) is ignored.
pub fn parse(output: &str, names: &[&str]) -> Vec<(String, String)> {
    let mut values = Vec::new();
    for name in names {
        let start = start_marker(name);
        let end = end_marker(name);
        // The marker must be a whole line, so an rc file echoing the
        // command cannot start a value early.
        let Some(after) = find_line(output, &start, 0) else {
            continue;
        };
        let value_start = after;
        let Some(end_line) = find_line_start(output, &end, value_start) else {
            continue;
        };
        let value = output[value_start..end_line]
            .strip_suffix('\n')
            .unwrap_or(&output[value_start..end_line]);
        let value = value.strip_suffix('\r').unwrap_or(value);
        // A NUL cannot be in an environment variable: another writer's bytes
        // got into the frame. Dropped without a word: never print a value.
        if !value.is_empty() && !value.contains('\0') {
            values.push(((*name).to_owned(), value.to_owned()));
        }
    }
    values
}

/// The byte after the line that is exactly `line` (and its newline), the
/// first one at or after `from`.
fn find_line(text: &str, line: &str, from: usize) -> Option<usize> {
    let start = find_line_start(text, line, from)?;
    let end = start + line.len();
    let rest = &text[end..];
    if rest.starts_with("\r\n") {
        Some(end + 2)
    } else if rest.starts_with('\n') {
        Some(end + 1)
    } else {
        Some(end)
    }
}

/// Where the first line at or after `from` that is exactly `line` begins.
fn find_line_start(text: &str, line: &str, from: usize) -> Option<usize> {
    let mut search = from;
    while let Some(found) = text.get(search..)?.find(line) {
        let start = search + found;
        let end = start + line.len();
        let at_line_start = start == 0 || text.as_bytes()[start - 1] == b'\n';
        let at_line_end =
            end == text.len() || text.as_bytes()[end] == b'\n' || text[end..].starts_with("\r\n");
        if at_line_start && at_line_end {
            return Some(start);
        }
        search = end;
    }
    None
}

/// What to set, given the environment as it is (`current`) and what the
/// login shell reported (`captured`): `PATH` merged with the shell's
/// entries first, any other variable only where `current` has none.
/// Variables that would not change are left out.
pub fn merge(
    current: impl Fn(&str) -> Option<OsString>,
    captured: &[(String, String)],
) -> Vec<(String, String)> {
    let mut set = Vec::new();
    for (name, value) in captured {
        let existing = current(name);
        if name != "PATH" && existing.as_deref() == Some(std::ffi::OsStr::new(value)) {
            continue;
        }
        let existing = existing
            .filter(|value| !value.is_empty())
            .filter(|value| !(name == "SSH_AUTH_SOCK" && is_launchd_agent_socket(value)));
        if name == "PATH" {
            let existing = existing
                .as_ref()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            let merged = merge_path(value, &existing);
            if merged != existing {
                set.push((name.clone(), merged));
            }
        } else if existing.is_none() {
            set.push((name.clone(), value.clone()));
        }
    }
    set
}

/// Whether `value` is the SSH agent socket launchd hands every GUI app and
/// launch agent on macOS (`/private/tmp/com.apple.launchd.<id>/Listeners`).
/// Nobody chose it: an agent the login shell names instead (1Password,
/// Secretive, a `gpg-agent`) replaces it, and a shell that names nothing
/// keeps it.
pub fn is_launchd_agent_socket(value: &std::ffi::OsStr) -> bool {
    let Some(value) = value.to_str() else {
        return false;
    };
    let rest = value
        .strip_prefix("/private/tmp/com.apple.launchd.")
        .or_else(|| value.strip_prefix("/tmp/com.apple.launchd."));
    rest.and_then(|rest| rest.strip_suffix("/Listeners"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// `first`'s entries, then `then`'s that are not among them; empty entries
/// dropped. When `then` already holds every one of `first`'s entries it is
/// kept as it is: a `PATH` from a terminal with a virtualenv, a nix shell or
/// a reordered `PATH` is the person's own order.
pub fn merge_path(first: &str, then: &str) -> String {
    let present: HashSet<&str> = then.split(':').filter(|entry| !entry.is_empty()).collect();
    if !present.is_empty()
        && first
            .split(':')
            .filter(|entry| !entry.is_empty())
            .all(|entry| present.contains(entry))
    {
        return then.to_owned();
    }
    let mut seen = HashSet::new();
    first
        .split(':')
        .chain(then.split(':'))
        .filter(|entry| !entry.is_empty() && seen.insert(*entry))
        .collect::<Vec<_>>()
        .join(":")
}

/// The variables to set for processes started from this one: the login
/// shell's ([`capture`]), merged over this process's environment
/// ([`merge`]).
///
/// Asks once more, with [`RETRY_TIMEOUT`], when the shell needs longer than
/// `timeout`: for a caller nobody is waiting on.
pub fn login_environment(timeout: Duration) -> Result<Vec<(String, String)>, CaptureError> {
    let captured = match ask_login_shell(timeout) {
        Err(CaptureError::TimedOut) => ask_login_shell(RETRY_TIMEOUT)?,
        answer => answer?,
    };
    Ok(over_own_environment(&captured))
}

/// What the person's login shell sets of [`NAMES`], as it says it.
pub fn ask_login_shell(timeout: Duration) -> Result<Vec<(String, String)>, CaptureError> {
    if std::env::var_os(OPT_OUT).is_some_and(|value| !value.is_empty()) {
        return Err(CaptureError::OptedOut);
    }
    let shell = login_shell().ok_or(CaptureError::NoShell)?;
    capture(&shell, NAMES, timeout)
}

/// [`merge`] over this process's own environment.
pub fn over_own_environment(captured: &[(String, String)]) -> Vec<(String, String)> {
    merge(|name| std::env::var_os(name), captured)
}

/// Keeps what `shell` said for a start whose shell is too slow: readable by
/// its owner only, written whole. An answer without a `PATH` is not one worth
/// keeping, and never replaces the last good one.
///
/// The format is `/proc/<pid>/environ`'s: `NAME=value` entries that each end
/// in a NUL byte, which no variable can hold, after a first `SHELL` entry.
pub fn save(
    file: &std::path::Path,
    shell: &std::path::Path,
    captured: &[(String, String)],
) -> std::io::Result<()> {
    use std::io::Write as _;

    if !captured.iter().any(|(name, _)| name == "PATH") {
        return Ok(());
    }
    let mut text = format!("SHELL={}\0", shell.display());
    for (name, value) in captured {
        text.push_str(&format!("{name}={value}\0"));
    }
    if let Some(directory) = file.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = std::path::PathBuf::from(temporary);
    // A leftover's permissions would be kept: start from no file.
    let _ = std::fs::remove_file(&temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options.open(&temporary).and_then(|mut out| {
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&temporary, file)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// What [`save`] kept, when `shell` is still the person's shell. Only
/// [`NAMES`], and no `SSH_AUTH_SOCK` whose socket is gone: an agent's socket
/// often has a new name after each login.
pub fn load(file: &std::path::Path, shell: &std::path::Path) -> Option<Vec<(String, String)>> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut entries = text
        .split_terminator('\0')
        .filter_map(|entry| entry.split_once('='));
    let (first, saved_shell) = entries.next()?;
    if first != "SHELL" || std::path::Path::new(saved_shell) != shell {
        return None;
    }
    Some(
        entries
            .filter(|(name, value)| {
                NAMES.contains(name)
                    && (*name != "SSH_AUTH_SOCK" || std::path::Path::new(value).exists())
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
    )
}

/// The person's login shell: `$SHELL` when it is an absolute path that
/// exists, else the account's shell from the user database.
pub fn login_shell() -> Option<std::path::PathBuf> {
    let usable =
        |shell: std::path::PathBuf| (shell.is_absolute() && shell.exists()).then_some(shell);
    std::env::var_os("SHELL")
        .map(std::path::PathBuf::from)
        .and_then(usable)
        .or_else(|| account_shell().and_then(usable))
}

/// The shell the user database names for this account.
#[cfg(unix)]
fn account_shell() -> Option<std::path::PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: `passwd` is plain data; all-zero is a valid empty record.
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: every pointer is valid for the call, and `buffer` outlives the
    // strings `record` points into.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut record,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() || record.pw_shell.is_null() {
        return None;
    }
    // SAFETY: a non-null `pw_shell` is a C string inside `buffer`.
    let shell = unsafe { CStr::from_ptr(record.pw_shell) };
    let shell = std::ffi::OsStr::from_bytes(shell.to_bytes());
    (!shell.is_empty()).then(|| std::path::PathBuf::from(shell))
}

#[cfg(not(unix))]
fn account_shell() -> Option<std::path::PathBuf> {
    None
}

/// Runs `shell -ilc` with [`capture_command`] and reads the values back.
///
/// The shell runs in a session of its own with no terminal and no input, so
/// job control cannot stop it and a prompt cannot wait for an answer. The
/// result is ready when the shell itself exits, not when its output closes:
/// a background job an rc file started can hold the pipe open for as long
/// as it runs, so after the exit only what is already written is read, for
/// at most [`EXIT_GRACE`]. Past `timeout` the shell's process group is
/// killed and [`CaptureError::TimedOut`] returned. One thread does all of
/// it and nothing is left behind: no reader blocked on a pipe, no zombie.
#[cfg(unix)]
pub fn capture(
    shell: &std::path::Path,
    names: &[&str],
    timeout: Duration,
) -> Result<Vec<(String, String)>, CaptureError> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut command = Command::new(shell);
    command
        .arg("-ilc")
        .arg(capture_command(names))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe and touches no memory of ours.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut child = command.spawn().map_err(CaptureError::Io)?;
    let pid = child.id();
    let give_up = |child: &mut std::process::Child, error: CaptureError| {
        kill_group(pid);
        let _ = child.wait();
        Err(error)
    };
    let Some(stdout) = child.stdout.take() else {
        return give_up(
            &mut child,
            CaptureError::Io(std::io::Error::other("no stdout")),
        );
    };
    match read_until_exit(&mut child, stdout, deadline) {
        Ok(output) => Ok(parse(&String::from_utf8_lossy(&output), names)),
        Err(error) => give_up(&mut child, error),
    }
}

/// How long the output is still read after the shell exited, for a pipe
/// that a background job keeps open.
#[cfg(unix)]
pub const EXIT_GRACE: Duration = Duration::from_millis(200);

/// How long one wait on the pipe lasts before the shell's exit is checked.
#[cfg(unix)]
const POLL_STEP: Duration = Duration::from_millis(20);

/// Reads `stdout` until the shell has exited and the pipe is closed or
/// [`EXIT_GRACE`] has passed since the exit; `TimedOut` when the shell is
/// still running at `deadline`. Output past [`MAX_OUTPUT`] is read and
/// dropped, so a chatty rc file never blocks on a full pipe.
#[cfg(unix)]
fn read_until_exit(
    child: &mut std::process::Child,
    mut stdout: std::process::ChildStdout,
    deadline: std::time::Instant,
) -> Result<Vec<u8>, CaptureError> {
    use std::os::fd::AsRawFd;
    use std::time::Instant;

    let fd = stdout.as_raw_fd();
    // SAFETY: `fd` is our open pipe end; only its status flags change.
    let nonblocking = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if !nonblocking {
        return Err(CaptureError::Io(std::io::Error::last_os_error()));
    }
    let mut output = Vec::new();
    let mut closed = false;
    let mut exited_at: Option<Instant> = None;
    loop {
        if exited_at.is_none() && child.try_wait().map_err(CaptureError::Io)?.is_some() {
            exited_at = Some(Instant::now());
        }
        let now = Instant::now();
        let stop_reading_at = match exited_at {
            Some(at) if closed || now >= at + EXIT_GRACE => return Ok(output),
            Some(at) => at + EXIT_GRACE,
            None if now >= deadline => return Err(CaptureError::TimedOut),
            None => deadline,
        };
        let step = stop_reading_at
            .saturating_duration_since(now)
            .min(POLL_STEP);
        if closed {
            // Output is done, the shell is not: wait for its exit alone.
            std::thread::sleep(step);
            continue;
        }
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = libc::c_int::try_from(step.as_millis().max(1)).unwrap_or(libc::c_int::MAX);
        // SAFETY: one valid `pollfd` for the duration of the call.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(CaptureError::Io(error));
        }
        if ready == 0 {
            continue;
        }
        if drain_step(&mut stdout, &mut output).map_err(CaptureError::Io)? == Drained::Closed {
            closed = true;
        }
    }
}

/// The most one [`drain_step`] reads before the deadline and the exit are
/// checked again: a writer that keeps the pipe full never holds the loop.
#[cfg(unix)]
const DRAIN_STEP_BYTES: usize = 64 * 1024;

/// What one [`drain_step`] saw.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Drained {
    /// The pipe is still open: empty for now, or the step's share was read.
    Open,
    /// The writers are gone (end of file).
    Closed,
}

/// Reads what the pipe has now, at most [`DRAIN_STEP_BYTES`], keeping up to
/// [`MAX_OUTPUT`] in `output` and dropping the rest.
#[cfg(unix)]
fn drain_step(stdout: &mut impl std::io::Read, output: &mut Vec<u8>) -> std::io::Result<Drained> {
    let mut chunk = [0u8; 8192];
    let mut taken = 0;
    while taken < DRAIN_STEP_BYTES {
        match stdout.read(&mut chunk) {
            Ok(0) => return Ok(Drained::Closed),
            Ok(read) => {
                taken += read;
                let room = usize::try_from(MAX_OUTPUT)
                    .unwrap_or(usize::MAX)
                    .saturating_sub(output.len());
                output.extend_from_slice(&chunk[..read.min(room)]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Drained::Open)
}

/// Windows has no login shell to ask.
#[cfg(not(unix))]
pub fn capture(
    _shell: &std::path::Path,
    _names: &[&str],
    _timeout: Duration,
) -> Result<Vec<(String, String)>, CaptureError> {
    Err(CaptureError::Unsupported)
}

/// The login environment for threads that need it while another reads it:
/// [`Pending::finish`] once, [`Pending::wait`] with a bound from anywhere.
#[derive(Debug, Default)]
pub struct Pending {
    vars: std::sync::Mutex<Option<Vec<(String, String)>>>,
    done: std::sync::Condvar,
}

impl Pending {
    /// Stores the result (empty when the shell gave nothing) and wakes
    /// every waiter. A later call replaces it.
    pub fn finish(&self, vars: Vec<(String, String)>) {
        *self.lock() = Some(vars);
        self.done.notify_all();
    }

    /// The result, waiting up to `bound` for [`Pending::finish`]; `None` when
    /// it did not come in time.
    pub fn wait(&self, bound: Duration) -> Option<Vec<(String, String)>> {
        let deadline = std::time::Instant::now() + bound;
        let mut vars = self.lock();
        loop {
            if let Some(vars) = vars.as_ref() {
                return Some(vars.clone());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            vars = self
                .done
                .wait_timeout(vars, left)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Vec<(String, String)>>> {
        self.vars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: plain signals to the group `setsid` made, then to the leader
    // in case `setsid` failed and it is still in ours.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
        libc::kill(pid, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_between_their_markers_whatever_the_rc_files_print() {
        let names = ["PATH", "SSH_AUTH_SOCK", "LANG", "NODE_EXTRA_CA_CERTS"];
        let output = format!(
            "\u{1b}[32mWelcome to fish\u{1b}[0m\nLast login: today\n{}\n/opt/homebrew/bin:/usr/bin\n{}\n\
             motd: {} is in this sentence\n{}\n{}\n{}\n\n{}\n{}\r\n/etc/ca.pem\r\n{}\r\n",
            start_marker("PATH"),
            end_marker("PATH"),
            start_marker("LANG"),
            start_marker("SSH_AUTH_SOCK"),
            end_marker("SSH_AUTH_SOCK"),
            start_marker("LANG"),
            end_marker("LANG"),
            start_marker("NODE_EXTRA_CA_CERTS"),
            end_marker("NODE_EXTRA_CA_CERTS"),
        );
        assert_eq!(
            parse(&output, &names),
            vec![
                ("PATH".to_owned(), "/opt/homebrew/bin:/usr/bin".to_owned()),
                ("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/ca.pem".to_owned()),
            ],
            "unset and empty values are left out; a marker inside a sentence is not a line"
        );
    }

    #[test]
    fn a_value_with_several_lines_is_kept_whole() {
        let output = format!(
            "{}\nfirst\nsecond\n{}\n",
            start_marker("LANG"),
            end_marker("LANG")
        );
        assert_eq!(
            parse(&output, &["LANG"]),
            vec![("LANG".to_owned(), "first\nsecond".to_owned())]
        );
    }

    #[test]
    fn a_missing_end_marker_gives_nothing() {
        let output = format!("{}\n/usr/bin\n", start_marker("PATH"));
        assert!(parse(&output, &["PATH"]).is_empty());
        assert!(parse("", &["PATH"]).is_empty());
    }

    #[test]
    fn path_puts_the_shells_entries_first_and_keeps_every_existing_one() {
        assert_eq!(
            merge_path("/opt/homebrew/bin:/usr/bin::", "/usr/bin:/bin:/usr/sbin"),
            "/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin"
        );
        assert_eq!(merge_path("", "/usr/bin"), "/usr/bin");
    }

    #[test]
    fn explicit_values_are_never_replaced() {
        let current = |name: &str| match name {
            "PATH" => Some(OsString::from("/usr/bin:/bin")),
            "SSH_AUTH_SOCK" => Some(OsString::from("/private/tmp/launchd/Listeners")),
            "LANG" => Some(OsString::new()),
            _ => None,
        };
        let captured = vec![
            ("PATH".to_owned(), "/Users/me/.nvm/bin:/usr/bin".to_owned()),
            (
                "SSH_AUTH_SOCK".to_owned(),
                "/Users/me/1password.sock".to_owned(),
            ),
            ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
            ("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/corp.pem".to_owned()),
        ];
        assert_eq!(
            merge(current, &captured),
            vec![
                (
                    "PATH".to_owned(),
                    "/Users/me/.nvm/bin:/usr/bin:/bin".to_owned()
                ),
                ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
                ("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/corp.pem".to_owned()),
            ],
            "an existing SSH_AUTH_SOCK stays; an empty LANG counts as missing"
        );
        let unchanged = |name: &str| (name == "PATH").then(|| OsString::from("/a:/b"));
        assert!(merge(unchanged, &[("PATH".to_owned(), "/a".to_owned())]).is_empty());
    }

    #[test]
    fn the_command_only_names_safe_variables() {
        let command = capture_command(&["PATH", "BAD;rm", "9X", ""]);
        assert!(command.contains("${PATH-}"));
        assert!(command.starts_with("/bin/sh -c '"));
        assert_eq!(command.matches('\'').count(), 2, "one quoted word");
        assert!(
            !command.contains("\\\\"),
            "fish would fold a double backslash"
        );
        assert!(!command.contains("BAD"));
        assert!(!command.contains("9X"));
        for name in NAMES {
            assert!(valid_name(name), "{name}");
            assert!(
                !name.contains("TOKEN") && !name.contains("KEY") && !name.contains("SECRET"),
                "{name}"
            );
        }
    }

    #[cfg(unix)]
    fn script(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-shell");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_real_shell_answers_through_the_markers() {
        let dir = tempfile::tempdir().unwrap();
        // A login shell whose rc files print, then runs the command with a
        // PATH and a CA variable of their own.
        let shell = script(
            dir.path(),
            "echo 'welcome!'\nexport PATH=/from/rc:/usr/bin:/bin\nexport NODE_EXTRA_CA_CERTS=/etc/corp.pem\nshift\nexec /bin/sh -c \"$1\"",
        );
        let captured = capture(
            &shell,
            &["PATH", "NODE_EXTRA_CA_CERTS", "LANG_UNSET_X"],
            DEFAULT_TIMEOUT,
        )
        .expect("the shell answers");
        assert_eq!(
            captured,
            vec![
                ("PATH".to_owned(), "/from/rc:/usr/bin:/bin".to_owned()),
                ("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/corp.pem".to_owned()),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_hangs_is_killed_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        // An rc file that waits forever (an update prompt, a locked rehash),
        // with a child holding the pipe open too.
        let shell = script(dir.path(), "sleep 30 &\nsleep 30");
        let started = std::time::Instant::now();
        let result = capture(&shell, &["PATH"], Duration::from_millis(300));
        assert!(matches!(result, Err(CaptureError::TimedOut)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "never blocks past the deadline"
        );
    }

    #[cfg(unix)]
    fn said(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn the_last_good_answer_is_kept_for_the_same_shell() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app/login-env");
        let zsh = std::path::Path::new("/bin/zsh");
        assert_eq!(load(&file, zsh), None, "nothing kept yet");
        let answer = said(&[("PATH", "/opt/homebrew/bin:/usr/bin"), ("LANG", "a\nb=c")]);
        save(&file, zsh, &answer).unwrap();
        assert_eq!(load(&file, zsh), Some(answer.clone()));
        assert_eq!(load(&file, std::path::Path::new("/bin/bash")), None);

        // A shell that gave nothing says nothing about the last one that did.
        save(&file, zsh, &[]).unwrap();
        save(&file, zsh, &said(&[("LANG", "C")])).unwrap();
        assert_eq!(load(&file, zsh), Some(answer));
        let newer = said(&[("PATH", "/usr/bin")]);
        save(&file, zsh, &newer).unwrap();
        assert_eq!(load(&file, zsh), Some(newer));

        std::fs::write(&file, "half a line").unwrap();
        assert_eq!(load(&file, zsh), None);
    }

    #[test]
    fn a_kept_agent_socket_that_is_gone_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login-env");
        let socket = dir.path().join("agent.sock");
        std::fs::write(&socket, b"").unwrap();
        let shell = std::path::Path::new("/bin/zsh");
        let answer = said(&[
            ("PATH", "/usr/bin"),
            ("SSH_AUTH_SOCK", socket.to_str().unwrap()),
        ]);
        save(&file, shell, &answer).unwrap();
        assert_eq!(load(&file, shell), Some(answer));
        std::fs::remove_file(&socket).unwrap();
        assert_eq!(load(&file, shell), Some(said(&[("PATH", "/usr/bin")])));
    }

    #[test]
    fn only_the_allow_list_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login-env");
        std::fs::write(&file, "SHELL=/bin/zsh\0PATH=/bin\0LD_PRELOAD=/x.so\0").unwrap();
        assert_eq!(
            load(&file, std::path::Path::new("/bin/zsh")),
            Some(said(&[("PATH", "/bin")]))
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_kept_answer_is_its_owner_s_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login-env");
        save(
            &file,
            std::path::Path::new("/bin/zsh"),
            &said(&[("PATH", "/bin")]),
        )
        .unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_account_has_a_shell() {
        // An account in the user database names one; a container user may
        // have no entry at all.
        if let Some(shell) = account_shell() {
            assert!(shell.is_absolute(), "{}", shell.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_shell_is_an_error_not_a_panic() {
        let result = capture(
            std::path::Path::new("/nonexistent/rein-shell"),
            &["PATH"],
            DEFAULT_TIMEOUT,
        );
        assert!(matches!(result, Err(CaptureError::Io(_))), "{result:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_background_job_holding_the_output_does_not_lose_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        // An rc file that starts a job which keeps the shell's stdout open
        // after the shell itself has answered and exited.
        let shell = script(
            dir.path(),
            "sleep 5 &\nexport NODE_EXTRA_CA_CERTS=/etc/corp.pem\nshift\n/bin/sh -c \"$1\"",
        );
        let started = std::time::Instant::now();
        let captured = capture(&shell, &["NODE_EXTRA_CA_CERTS"], DEFAULT_TIMEOUT)
            .expect("the shell answered before it exited");
        assert_eq!(
            captured,
            vec![("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/corp.pem".to_owned())]
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "ready at the shell's exit, not when the job closes the pipe: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_chatty_rc_file_is_read_to_the_end() {
        let dir = tempfile::tempdir().unwrap();
        // More than a pipe buffer before the answer.
        let shell = script(
            dir.path(),
            "i=0; while [ $i -lt 4000 ]; do echo 'motd line motd line motd line'; i=$((i+1)); done\nexport LANG=C.UTF-8\nshift\nexec /bin/sh -c \"$1\"",
        );
        let captured = capture(&shell, &["LANG"], DEFAULT_TIMEOUT).expect("answers");
        assert_eq!(captured, vec![("LANG".to_owned(), "C.UTF-8".to_owned())]);
    }

    #[test]
    fn a_value_with_a_nul_byte_is_dropped_and_the_rest_survive() {
        // Another stdout writer (a DEBUG trap) put a NUL inside a frame:
        // `set_var` and `Command::env` cannot take it.
        let output = format!(
            "{}\n/usr/bin\0junk\n{}\n{}\n/etc/ca.pem\n{}\n",
            start_marker("PATH"),
            end_marker("PATH"),
            start_marker("NODE_EXTRA_CA_CERTS"),
            end_marker("NODE_EXTRA_CA_CERTS"),
        );
        assert_eq!(
            parse(&output, &["PATH", "NODE_EXTRA_CA_CERTS"]),
            vec![("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/ca.pem".to_owned())]
        );
    }

    /// A login shell for `capture`: `shell` itself, with `HOME` (and zsh's
    /// `ZDOTDIR`) at `home`, so its profile is the test's.
    #[cfg(unix)]
    fn shell_at_home(
        dir: &std::path::Path,
        shell: &str,
        home: &std::path::Path,
    ) -> std::path::PathBuf {
        script(
            dir,
            &format!(
                "HOME='{home}' ZDOTDIR='{home}' exec {shell} \"$@\"",
                home = home.display()
            ),
        )
    }

    #[cfg(unix)]
    fn which(program: &str) -> Option<std::path::PathBuf> {
        std::env::var_os("PATH")?
            .to_str()?
            .split(':')
            .map(|dir| std::path::Path::new(dir).join(program))
            .find(|path| path.is_file())
            .or_else(|| {
                let fixed = std::path::Path::new("/bin").join(program);
                fixed.is_file().then_some(fixed)
            })
    }

    /// Runs `shell` as a login shell whose profile is `profile`, and returns
    /// what it reports for the CA variable, the SSH agent and `PATH`'s first
    /// entry.
    #[cfg(unix)]
    fn capture_with_profile(
        shell: &str,
        profile_file: &str,
        profile: &str,
    ) -> Vec<(String, String)> {
        let Some(program) = which(shell) else {
            return Vec::new();
        };
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join(profile_file), profile).unwrap();
        let shell = shell_at_home(dir.path(), &program.display().to_string(), &home);
        capture(
            &shell,
            // PATH first: noise before the first marker must not lose it.
            &["PATH", "LC_ALL", "SSH_AUTH_SOCK", "NODE_EXTRA_CA_CERTS"],
            DEFAULT_TIMEOUT,
        )
        .expect("the shell answers")
        .into_iter()
        .map(|(name, value)| {
            if name == "PATH" {
                let first = value.split(':').next().unwrap_or_default().to_owned();
                (name, first)
            } else {
                (name, value)
            }
        })
        .collect()
    }

    /// What every profile below exports.
    #[cfg(unix)]
    const PROFILE_EXPORTS: &str = "unset LC_ALL\n\
        export PATH=/from/profile:$PATH\n\
        export SSH_AUTH_SOCK=/run/agent.sock\n\
        export NODE_EXTRA_CA_CERTS=/etc/corp.pem\n";

    #[cfg(unix)]
    fn expected() -> Vec<(String, String)> {
        vec![
            ("PATH".to_owned(), "/from/profile".to_owned()),
            ("SSH_AUTH_SOCK".to_owned(), "/run/agent.sock".to_owned()),
            ("NODE_EXTRA_CA_CERTS".to_owned(), "/etc/corp.pem".to_owned()),
        ]
    }

    #[cfg(unix)]
    #[test]
    fn bash_a_title_escape_without_a_newline_loses_nothing() {
        if which("bash").is_none() {
            return;
        }
        let profile = format!("{PROFILE_EXPORTS}printf '\\033]0;my title\\007'\n");
        assert_eq!(
            capture_with_profile("bash", ".bash_profile", &profile),
            expected()
        );
    }

    #[cfg(unix)]
    #[test]
    fn bash_a_debug_trap_that_prints_loses_nothing() {
        if which("bash").is_none() {
            return;
        }
        // A prompt framework's title update before every command, with a
        // NUL in it for good measure.
        let profile = format!("{PROFILE_EXPORTS}trap 'printf \"\\033]0;cmd\\007\\000\"' DEBUG\n");
        assert_eq!(
            capture_with_profile("bash", ".bash_profile", &profile),
            expected()
        );
    }

    #[cfg(unix)]
    #[test]
    fn bash_set_e_with_an_unset_name_loses_nothing() {
        if which("bash").is_none() {
            return;
        }
        let profile = format!("{PROFILE_EXPORTS}set -eu\n");
        assert_eq!(
            capture_with_profile("bash", ".bash_profile", &profile),
            expected()
        );
    }

    #[cfg(unix)]
    #[test]
    fn zsh_noise_and_err_exit_lose_nothing() {
        if which("zsh").is_none() {
            return;
        }
        let profile = format!(
            "{PROFILE_EXPORTS}setopt ERR_EXIT NO_UNSET\nprint -n '\\e]0;my title\\a'\n\
             TRAPDEBUG() {{ print -n '\\e]0;cmd\\a' }}\n"
        );
        assert_eq!(capture_with_profile("zsh", ".zshrc", &profile), expected());
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_never_stops_writing_still_times_out() {
        let dir = tempfile::tempdir().unwrap();
        // Several writers keep the pipe readable at every poll.
        let shell = script(dir.path(), "yes & yes & yes & exec yes");
        let started = std::time::Instant::now();
        let result = capture(&shell, &["PATH"], Duration::from_millis(300));
        assert!(matches!(result, Err(CaptureError::TimedOut)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the deadline holds: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn one_drain_step_hands_back_a_pipe_that_never_runs_dry() {
        // A reader that always has more, like a pipe a fast writer refills
        // between reads: the step must come back for the deadline check.
        let mut endless = std::io::repeat(b'y');
        let mut output = Vec::new();
        let step = drain_step(&mut endless, &mut output).expect("reads");
        assert_eq!(step, Drained::Open);
        assert!(output.len() <= DRAIN_STEP_BYTES, "{}", output.len());
        // Past the cap, what is read is dropped.
        let mut output = vec![0; usize::try_from(MAX_OUTPUT).unwrap()];
        drain_step(&mut endless, &mut output).expect("reads");
        assert_eq!(output.len() as u64, MAX_OUTPUT);
        // A closed pipe says so.
        let mut closed: &[u8] = b"tail";
        let mut output = Vec::new();
        assert_eq!(
            drain_step(&mut closed, &mut output).unwrap(),
            Drained::Closed
        );
        assert_eq!(output, b"tail");
    }

    #[cfg(unix)]
    #[test]
    fn a_job_that_never_stops_writing_after_the_answer_ends_at_the_grace() {
        let dir = tempfile::tempdir().unwrap();
        let shell = script(
            dir.path(),
            "yes & yes & yes &\nexport NODE_EXTRA_CA_CERTS=/etc/corp.pem\nshift\n/bin/sh -c \"$1\"",
        );
        let started = std::time::Instant::now();
        // The answer may be lost in the noise; the point is that it ends.
        let _ = capture(&shell, &["NODE_EXTRA_CA_CERTS"], Duration::from_secs(30));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the exit grace holds: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn launchds_own_agent_socket_gives_way_to_the_shells() {
        use std::ffi::OsStr;
        assert!(is_launchd_agent_socket(OsStr::new(
            "/private/tmp/com.apple.launchd.AbC123/Listeners"
        )));
        assert!(is_launchd_agent_socket(OsStr::new(
            "/tmp/com.apple.launchd.x/Listeners"
        )));
        for chosen in [
            "/Users/me/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock",
            "/private/tmp/com.apple.launchd./Listeners",
            "/private/tmp/com.apple.launchd.a/b/Listeners",
            "/private/tmp/com.apple.launchd.a/Listeners.sock",
        ] {
            assert!(!is_launchd_agent_socket(OsStr::new(chosen)), "{chosen}");
        }
        let launchd = |name: &str| {
            (name == "SSH_AUTH_SOCK")
                .then(|| OsString::from("/private/tmp/com.apple.launchd.AbC123/Listeners"))
        };
        let shell_agent = "/Users/me/.1password/agent.sock".to_owned();
        assert_eq!(
            merge(
                launchd,
                &[("SSH_AUTH_SOCK".to_owned(), shell_agent.clone())]
            ),
            vec![("SSH_AUTH_SOCK".to_owned(), shell_agent)],
            "1Password or Secretive configured in the shell replaces launchd's default"
        );
        assert!(
            merge(
                launchd,
                &[(
                    "SSH_AUTH_SOCK".to_owned(),
                    "/private/tmp/com.apple.launchd.AbC123/Listeners".to_owned()
                )]
            )
            .is_empty(),
            "a shell that names launchd's own socket changes nothing"
        );
    }

    #[test]
    fn a_path_that_already_has_every_shell_entry_keeps_its_order() {
        // Started from a terminal with a virtualenv first.
        assert_eq!(
            merge_path(
                "/opt/homebrew/bin:/usr/bin",
                "/venv/bin:/usr/bin:/opt/homebrew/bin"
            ),
            "/venv/bin:/usr/bin:/opt/homebrew/bin"
        );
        let current = |name: &str| {
            (name == "PATH").then(|| OsString::from("/venv/bin:/usr/bin:/opt/homebrew/bin"))
        };
        assert!(
            merge(
                current,
                &[("PATH".to_owned(), "/opt/homebrew/bin:/usr/bin".to_owned())]
            )
            .is_empty()
        );
    }

    #[test]
    fn pending_waits_at_most_its_bound() {
        let pending = Pending::default();
        let started = std::time::Instant::now();
        assert_eq!(pending.wait(Duration::from_millis(50)), None);
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(pending.wait(Duration::ZERO), None);
    }

    #[test]
    fn pending_wakes_a_waiter_as_soon_as_it_finishes() {
        let pending = std::sync::Arc::new(Pending::default());
        let finisher = std::sync::Arc::clone(&pending);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            finisher.finish(vec![("LANG".to_owned(), "C".to_owned())]);
        });
        let started = std::time::Instant::now();
        let vars = pending.wait(Duration::from_secs(30));
        thread.join().unwrap();
        assert_eq!(vars, Some(vec![("LANG".to_owned(), "C".to_owned())]));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "not the full bound"
        );
        // Ready results come back at once, even with no bound left.
        assert_eq!(pending.wait(Duration::ZERO).map(|vars| vars.len()), Some(1));
        let empty = Pending::default();
        empty.finish(Vec::new());
        assert_eq!(empty.wait(Duration::ZERO), Some(Vec::new()));
    }
}
