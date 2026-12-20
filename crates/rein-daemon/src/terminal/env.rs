//! The environment a terminal's shell starts with.
//!
//! A shell inherits the daemon's environment, which can carry things that
//! belong to whoever started `reind`, not to the terminal: the tmux, screen or
//! zellij session of the pane it was started from, and rein's own secrets.
//! [`TERMINAL_ENV_BLOCKLIST`] keeps those out. Only inherited values are
//! removed; an explicit value in the open request is still set.
//!
//! On top of that a terminal gets a few values that make shells behave in a
//! viewer that attaches later: `TERM_PROGRAM=rein`, a UTF-8 locale when the
//! daemon has none (a launchd service starts with no `LANG`), and fish's
//! `no-query-term` feature so fish does not wait for an answer to a query sent
//! before any viewer attached.
//!
//! [`clean_appimage_env`] is separate: `reind` started from the Linux AppImage
//! drops the AppImage runtime's variables once, before any thread exists, so
//! no child process loads the bundle's libraries instead of the system's.

use std::ffi::OsString;

/// Inherited variables a terminal never gets.
///
/// The multiplexer variables would make `tmux split-window`, clipboard helpers
/// and the like act on the unrelated pane `reind` was started from (t3code
/// #13359). The rest are rein's own secrets and launch markers: the operator's
/// one-time pairing secret (and its 1.x name), the MCP bearer tokens a harness
/// is given, the relay's key, the desktop control-channel marker and the
/// service's log file (a `reind serve` run there would write into it).
pub const TERMINAL_ENV_BLOCKLIST: &[&str] = &[
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOW",
    "REIN_PAIRING_PSK",
    "H4RN_PAIRING_PSK",
    "REIN_MCP_AUTH_TOKEN",
    "REIN_MCP_BEARER_TOKEN",
    "REIN_CONNECT_KEK",
    "REIN_DESKTOP_CONTROL",
    "REIN_LOG_FILE",
];

/// Inherited variables with this prefix are dropped too: zellij sets
/// `ZELLIJ`, `ZELLIJ_SESSION_NAME`, `ZELLIJ_PANE_ID` and more.
const TERMINAL_ENV_BLOCKED_PREFIX: &str = "ZELLIJ";

/// What a terminal reports itself as.
pub const TERM_PROGRAM: &str = "rein";

/// The fish feature that stops fish querying the terminal at startup.
const FISH_NO_QUERY_TERM: &str = "no-query-term";

/// Whether an inherited variable is kept from terminals.
pub fn is_blocked(key: &str) -> bool {
    let key_upper = key.to_ascii_uppercase();
    TERMINAL_ENV_BLOCKLIST
        .iter()
        .any(|blocked| key_upper == *blocked)
        || key_upper.starts_with(TERMINAL_ENV_BLOCKED_PREFIX)
}

/// How a terminal's environment differs from the inherited one.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TerminalEnv {
    /// Inherited variables to remove.
    pub remove: Vec<String>,
    /// Variables to set, in order.
    pub set: Vec<(String, String)>,
}

/// Builds a terminal's environment changes from the `inherited` one.
///
/// `locale_fallback` is the `LC_CTYPE` set when none of `LC_ALL`, `LC_CTYPE`
/// or `LANG` is (see [`locale_fallback`]). The caller applies the open
/// request's own variables afterwards, so they win over everything here.
pub fn terminal_env<K, V>(
    inherited: impl IntoIterator<Item = (K, V)>,
    locale_fallback: Option<&str>,
) -> TerminalEnv
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut env = TerminalEnv::default();
    let mut has_locale = false;
    let mut fish_features: Option<String> = None;
    for (key, value) in inherited {
        let (key, value) = (key.as_ref(), value.as_ref());
        if is_blocked(key) {
            env.remove.push(key.to_owned());
            continue;
        }
        if matches!(key, "LC_ALL" | "LC_CTYPE" | "LANG") && !value.is_empty() {
            has_locale = true;
        }
        if key == "fish_features" {
            fish_features = Some(value.to_owned());
        }
    }
    env.set.push(("TERM".into(), "xterm-256color".into()));
    env.set.push(("COLORTERM".into(), "truecolor".into()));
    env.set.push(("TERM_PROGRAM".into(), TERM_PROGRAM.into()));
    if let Some(features) = with_no_query_term(fish_features.as_deref()) {
        env.set.push(("fish_features".into(), features));
    }
    if !has_locale && let Some(locale) = locale_fallback {
        env.set.push(("LC_CTYPE".into(), locale.to_owned()));
    }
    env
}

/// `fish_features` with `no-query-term` appended, keeping the user's other
/// flags; `None` when the user already chose either way (`query-term` or
/// `no-query-term`), so their choice stands.
///
/// fish 4.1 and later send a primary device attributes query when they start
/// and wait up to about 10 s for the answer (t3code #19685). A terminal is
/// spawned before any viewer attaches, so nothing would answer it.
pub fn with_no_query_term(current: Option<&str>) -> Option<String> {
    let current = current.unwrap_or("").trim();
    let flags = current
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|flag| !flag.is_empty());
    let mut chosen = false;
    for flag in flags {
        if flag == "query-term" || flag == FISH_NO_QUERY_TERM {
            chosen = true;
        }
    }
    if chosen {
        return None;
    }
    if current.is_empty() {
        Some(FISH_NO_QUERY_TERM.to_owned())
    } else {
        Some(format!("{current},{FISH_NO_QUERY_TERM}"))
    }
}

/// The `LC_CTYPE` a terminal gets when the daemon has no locale at all.
///
/// A macOS launch agent starts with no `LANG`, and zsh then measures `❯` as
/// three columns and garbles the prompt (t3code #52317). macOS has no
/// `C.UTF-8`; `en_US.UTF-8` is always installed there and only sets the
/// character type. Linux uses `C.UTF-8`, which glibc 2.35+ and musl always
/// have. Windows has no POSIX locale.
pub fn locale_fallback() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("en_US.UTF-8")
    } else if cfg!(unix) {
        Some("C.UTF-8")
    } else {
        None
    }
}

/// Applies [`terminal_env`] for the daemon's own environment to `command`,
/// then the open request's `extra` variables.
pub fn apply(command: &mut portable_pty::CommandBuilder, extra: &[(String, String)]) {
    let inherited = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)));
    let env = terminal_env(inherited, locale_fallback());
    for key in &env.remove {
        command.env_remove(key);
    }
    for (key, value) in &env.set {
        command.env(key, value);
    }
    for (key, value) in extra {
        command.env(key, value);
    }
}

// --- The AppImage runtime environment -------------------------------------

/// Variables the AppImage runtime sets that describe the mount, not the user.
const APPIMAGE_MARKERS: [&str; 4] = ["APPIMAGE", "APPDIR", "ARGV0", "OWD"];

/// The changes that remove the AppImage runtime from an environment: every
/// marker, and every `:`-separated entry under `$APPDIR` from any variable.
///
/// The AppImage launcher prepends its mount to `PATH`, `LD_LIBRARY_PATH`,
/// `XDG_DATA_DIRS`, `GSETTINGS_SCHEMA_DIR` and the GTK module variables, so a
/// command an agent or a terminal ran loaded the bundle's libraries instead of
/// the system's (`notify-send: undefined symbol`, t3code #30688 and #3108).
/// The user's own entries are kept in order; a variable left with none is
/// removed. Nothing changes unless `APPIMAGE` or `APPDIR` is set.
///
/// Returns `(key, Some(new value))` to set and `(key, None)` to remove.
pub fn appimage_env_changes(vars: &[(OsString, OsString)]) -> Vec<(OsString, Option<OsString>)> {
    let get = |name: &str| {
        vars.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.to_string_lossy().into_owned())
    };
    if get("APPIMAGE").is_none() && get("APPDIR").is_none() {
        return Vec::new();
    }
    let mut changes: Vec<(OsString, Option<OsString>)> = APPIMAGE_MARKERS
        .iter()
        .filter(|marker| get(marker).is_some())
        .map(|marker| (OsString::from(marker), None))
        .collect();
    let app_dir = get("APPDIR").map(|dir| dir.trim_end_matches('/').to_owned());
    // An empty or root `APPDIR` would match every path; leave paths alone.
    let Some(app_dir) = app_dir.filter(|dir| !dir.is_empty()) else {
        return changes;
    };
    let under_app_dir = |entry: &str| entry == app_dir || entry.starts_with(&format!("{app_dir}/"));
    for (key, value) in vars {
        if APPIMAGE_MARKERS.iter().any(|marker| key == marker) {
            continue;
        }
        let Some(value) = value.to_str() else {
            continue;
        };
        if !value.split(':').any(under_app_dir) {
            continue;
        }
        let kept: Vec<&str> = value
            .split(':')
            .filter(|entry| !entry.is_empty() && !under_app_dir(entry))
            .collect();
        if kept.is_empty() {
            changes.push((key.clone(), None));
        } else {
            changes.push((key.clone(), Some(OsString::from(kept.join(":")))));
        }
    }
    changes
}

/// Removes the AppImage runtime from this process's environment, so every
/// child (agents, terminals, git, dev servers) starts with the user's own.
/// Returns the names it changed, for the log; never their values.
///
/// `reind`'s own libraries were resolved when it started, so changing
/// `LD_LIBRARY_PATH` now affects only the processes it starts.
///
/// # Safety
///
/// Changes the process environment: call it before any other thread exists.
pub unsafe fn clean_appimage_env() -> Vec<String> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let changes = appimage_env_changes(&vars);
    for (key, value) in &changes {
        // SAFETY: the caller guarantees no other thread reads the environment.
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
    changes
        .into_iter()
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(vars: &[(&str, &str)]) -> Vec<(String, String)> {
        vars.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn os_pairs(vars: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        vars.iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value)))
            .collect()
    }

    fn value<'a>(env: &'a TerminalEnv, key: &str) -> Option<&'a str> {
        env.set
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn multiplexer_and_secret_variables_are_removed() {
        let secret = format!("psk-{}", std::process::id());
        let env = terminal_env(
            pairs(&[
                ("TMUX", "/tmp/tmux-1000/default,1,0"),
                ("TMUX_PANE", "%3"),
                ("STY", "123.pts-0.host"),
                ("WINDOW", "0"),
                ("ZELLIJ", "0"),
                ("ZELLIJ_SESSION_NAME", "work"),
                ("ZELLIJ_PANE_ID", "2"),
                ("REIN_PAIRING_PSK", &secret),
                ("H4RN_PAIRING_PSK", &secret),
                ("REIN_MCP_AUTH_TOKEN", &secret),
                ("REIN_LOG_FILE", "/home/me/.rein/reind.log"),
                ("HOME", "/home/me"),
                ("PATH", "/usr/bin"),
            ]),
            None,
        );
        let mut removed = env.remove.clone();
        removed.sort();
        assert_eq!(
            removed,
            [
                "H4RN_PAIRING_PSK",
                "REIN_LOG_FILE",
                "REIN_MCP_AUTH_TOKEN",
                "REIN_PAIRING_PSK",
                "STY",
                "TMUX",
                "TMUX_PANE",
                "WINDOW",
                "ZELLIJ",
                "ZELLIJ_PANE_ID",
                "ZELLIJ_SESSION_NAME",
            ]
        );
        assert!(
            env.set.iter().all(|(_, value)| !value.contains(&secret)),
            "no secret is set back"
        );
    }

    #[test]
    fn a_terminal_names_itself_and_keeps_truecolor() {
        let env = terminal_env(pairs(&[("LANG", "en_GB.UTF-8")]), Some("C.UTF-8"));
        assert_eq!(value(&env, "TERM"), Some("xterm-256color"));
        assert_eq!(value(&env, "COLORTERM"), Some("truecolor"));
        assert_eq!(value(&env, "TERM_PROGRAM"), Some("rein"));
    }

    #[test]
    fn a_missing_locale_gets_the_utf8_fallback_and_a_set_one_is_kept() {
        let bare = terminal_env(pairs(&[("HOME", "/Users/me")]), Some("en_US.UTF-8"));
        assert_eq!(value(&bare, "LC_CTYPE"), Some("en_US.UTF-8"));

        for key in ["LANG", "LC_ALL", "LC_CTYPE"] {
            let set = terminal_env(pairs(&[(key, "de_DE.UTF-8")]), Some("en_US.UTF-8"));
            assert_eq!(
                value(&set, "LC_CTYPE"),
                None,
                "{key} already names a locale; nothing is added"
            );
        }

        let empty = terminal_env(pairs(&[("LANG", "")]), Some("C.UTF-8"));
        assert_eq!(
            value(&empty, "LC_CTYPE"),
            Some("C.UTF-8"),
            "an empty LANG names no locale"
        );

        let windows = terminal_env(pairs(&[]), None);
        assert_eq!(value(&windows, "LC_CTYPE"), None);
    }

    #[test]
    fn the_locale_fallback_matches_the_platform() {
        if cfg!(target_os = "macos") {
            assert_eq!(locale_fallback(), Some("en_US.UTF-8"));
        } else if cfg!(unix) {
            assert_eq!(locale_fallback(), Some("C.UTF-8"));
        } else {
            assert_eq!(locale_fallback(), None);
        }
    }

    #[test]
    fn fish_gets_no_query_term_unless_the_user_chose() {
        assert_eq!(with_no_query_term(None).as_deref(), Some("no-query-term"));
        assert_eq!(
            with_no_query_term(Some("")).as_deref(),
            Some("no-query-term")
        );
        assert_eq!(
            with_no_query_term(Some("qmark-noglob,regex-easyesc")).as_deref(),
            Some("qmark-noglob,regex-easyesc,no-query-term")
        );
        assert_eq!(with_no_query_term(Some("query-term")), None);
        assert_eq!(with_no_query_term(Some("qmark-noglob query-term")), None);
        assert_eq!(with_no_query_term(Some("no-query-term")), None);

        let env = terminal_env(pairs(&[("fish_features", "qmark-noglob")]), None);
        assert_eq!(
            value(&env, "fish_features"),
            Some("qmark-noglob,no-query-term")
        );
    }

    #[test]
    fn appimage_markers_and_mount_paths_are_removed() {
        let app_dir = "/tmp/.mount_reinAbC";
        let changes = appimage_env_changes(&os_pairs(&[
            ("APPIMAGE", "/home/me/rein.AppImage"),
            ("APPDIR", app_dir),
            ("ARGV0", "rein.AppImage"),
            ("OWD", "/home/me"),
            (
                "PATH",
                "/tmp/.mount_reinAbC/usr/bin:/home/me/.cargo/bin:/usr/bin",
            ),
            ("LD_LIBRARY_PATH", "/tmp/.mount_reinAbC/usr/lib"),
            (
                "XDG_DATA_DIRS",
                "/tmp/.mount_reinAbC/usr/share:/usr/local/share:/usr/share",
            ),
            ("GTK_PATH", "/tmp/.mount_reinAbC/usr/lib/gtk-3.0"),
            ("HOME", "/home/me"),
            ("DISPLAY", ":0"),
            // A sibling mount that only shares the prefix stays.
            ("OTHER", "/tmp/.mount_reinAbCdef/bin"),
        ]));
        let find = |name: &str| {
            changes
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        for marker in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
            assert_eq!(find(marker), Some(None), "{marker} is removed");
        }
        assert_eq!(
            find("PATH"),
            Some(Some(OsString::from("/home/me/.cargo/bin:/usr/bin")))
        );
        assert_eq!(find("LD_LIBRARY_PATH"), Some(None));
        assert_eq!(
            find("XDG_DATA_DIRS"),
            Some(Some(OsString::from("/usr/local/share:/usr/share")))
        );
        assert_eq!(find("GTK_PATH"), Some(None));
        assert_eq!(find("HOME"), None);
        assert_eq!(find("DISPLAY"), None);
        assert_eq!(find("OTHER"), None);
    }

    #[test]
    fn outside_an_appimage_nothing_changes() {
        let changes = appimage_env_changes(&os_pairs(&[
            ("PATH", "/usr/bin:/bin"),
            ("ARGV0", "something"),
            ("OWD", "/home/me"),
        ]));
        assert!(changes.is_empty());
    }

    #[test]
    fn a_root_appdir_never_strips_paths() {
        let changes = appimage_env_changes(&os_pairs(&[
            ("APPIMAGE", "/x.AppImage"),
            ("APPDIR", "/"),
            ("PATH", "/usr/bin:/bin"),
        ]));
        assert_eq!(
            changes,
            vec![
                (OsString::from("APPIMAGE"), None),
                (OsString::from("APPDIR"), None),
            ]
        );
    }
}
