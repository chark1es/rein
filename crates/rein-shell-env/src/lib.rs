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
//! person's explicit choice and is never replaced.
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

/// The command the login shell runs: each name's value between two marker
/// lines, through the external `printenv` so it works the same in sh, bash,
/// zsh, fish and nushell (only `;` and quoted words).
pub fn capture_command(names: &[&str]) -> String {
    names
        .iter()
        .filter(|name| valid_name(name))
        .map(|name| {
            format!(
                "printf '%s\\n' '{}'; printenv {name}; printf '%s\\n' '{}'",
                start_marker(name),
                end_marker(name)
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

/// Reads what [`capture_command`] printed: each name's value, in `names`
/// order. A name that is unset, empty or not framed is left out. Anything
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
        if !value.is_empty() {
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
        let existing = current(name).filter(|value| !value.is_empty());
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

/// `first`'s entries, then `then`'s that are not among them; empty entries
/// dropped.
pub fn merge_path(first: &str, then: &str) -> String {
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
pub fn login_environment(timeout: Duration) -> Result<Vec<(String, String)>, CaptureError> {
    if std::env::var_os(OPT_OUT).is_some_and(|value| !value.is_empty()) {
        return Err(CaptureError::OptedOut);
    }
    let shell = login_shell().ok_or(CaptureError::NoShell)?;
    let captured = capture(&shell, NAMES, timeout)?;
    Ok(merge(|name| std::env::var_os(name), &captured))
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
/// job control cannot stop it and a prompt cannot wait for an answer. Past
/// `timeout` its process group is killed and [`CaptureError::TimedOut`]
/// returned; nothing waits on it after that.
#[cfg(unix)]
pub fn capture(
    shell: &std::path::Path,
    names: &[&str],
    timeout: Duration,
) -> Result<Vec<(String, String)>, CaptureError> {
    use std::io::Read;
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
    let mut child = command.spawn().map_err(CaptureError::Io)?;
    let pid = child.id();
    let Some(mut stdout) = child.stdout.take() else {
        kill_group(pid);
        let _ = child.wait();
        return Err(CaptureError::Io(std::io::Error::other("no stdout")));
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("rein-shell-env".to_owned())
        .spawn(move || {
            let mut output = Vec::new();
            let read = (&mut stdout).take(MAX_OUTPUT).read_to_end(&mut output);
            drop(stdout);
            let _ = child.wait();
            let _ = sender.send(read.map(|_| output));
        });
    if let Err(error) = reader {
        kill_group(pid);
        return Err(CaptureError::Io(error));
    }
    match receiver.recv_timeout(timeout) {
        Ok(Ok(output)) => Ok(parse(&String::from_utf8_lossy(&output), names)),
        Ok(Err(error)) => Err(CaptureError::Io(error)),
        Err(_) => {
            // The reader ends once the group is gone and the pipe closes.
            kill_group(pid);
            Err(CaptureError::TimedOut)
        }
    }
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
        assert!(command.contains("printenv PATH"));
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
        let dir = std::env::temp_dir().join(format!("rein-shell-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A login shell whose rc files print, then runs the command with a
        // PATH and a CA variable of their own.
        let shell = script(
            &dir,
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
        let dir = std::env::temp_dir().join(format!("rein-shell-env-hang-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // An rc file that waits forever (an update prompt, a locked rehash),
        // with a child holding the pipe open too.
        let shell = script(&dir, "sleep 30 &\nsleep 30");
        let started = std::time::Instant::now();
        let result = capture(&shell, &["PATH"], Duration::from_millis(300));
        assert!(matches!(result, Err(CaptureError::TimedOut)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "never blocks past the deadline"
        );
    }

    #[cfg(unix)]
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
}
