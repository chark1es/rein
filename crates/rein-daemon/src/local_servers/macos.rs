//! Listening ports and the process table on macOS, from `ps` and `lsof`
//! (ADR-158).
//!
//! Both ship with every macOS install. `lsof` is asked only about the
//! processes a thread owns, which keeps it to a fraction of a second; each
//! run is bounded and ends its whole tree on a timeout.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use super::scan::{Bind, Listening, ProcessRow};

/// The columns `ps -axo` is asked for: the command last, since it is a path
/// that may hold spaces.
pub(crate) const PS_COLUMNS: &str = "pid=,ppid=,pgid=,etime=,comm=";

/// `ps` elapsed time, `[[dd-]hh:]mm:ss`, in seconds.
pub(crate) fn parse_etime(raw: &str) -> Option<u64> {
    let (days, clock) = match raw.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, raw),
    };
    let parts: Vec<u64> = clock
        .split(':')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return None,
    };
    Some(((days * 24 + hours) * 60 + minutes) * 60 + seconds)
}

/// The next whitespace-separated field of a padded `ps` line, and the rest.
fn field(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    if line.is_empty() {
        return None;
    }
    let end = line.find(char::is_whitespace).unwrap_or(line.len());
    Some((&line[..end], &line[end..]))
}

/// `ps -axo pid=,ppid=,pgid=,etime=,comm=` output, read at `now` (seconds
/// since the epoch): one process per line.
pub(crate) fn parse_ps(raw: &str, now: u64) -> Vec<ProcessRow> {
    raw.lines()
        .filter_map(|line| {
            let (pid, rest) = field(line)?;
            let (ppid, rest) = field(rest)?;
            let (pgid, rest) = field(rest).unwrap_or(("", ""));
            let (elapsed, rest) = field(rest).unwrap_or(("", ""));
            let pid = pid.parse().ok()?;
            let ppid = ppid.parse().ok()?;
            let pgid = pgid.parse().ok();
            let elapsed = parse_etime(elapsed);
            let command = rest.trim();
            let name = command
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            Some(ProcessRow {
                pid,
                ppid,
                name,
                pgid,
                started: elapsed.map(|elapsed| now.saturating_sub(elapsed)),
                // `ps` gives whole seconds; the scan asks the OS instead.
                identity: None,
            })
        })
        .collect()
}

/// `ps -ww -o pid=,args=` output: each process's command line.
pub(crate) fn parse_args(raw: &str) -> std::collections::HashMap<u32, String> {
    raw.lines()
        .filter_map(|line| {
            let (pid, args) = line.trim_start().split_once(char::is_whitespace)?;
            let args = args.trim();
            (!args.is_empty()).then_some((pid.parse().ok()?, args.to_owned()))
        })
        .collect()
}

/// What an `lsof` socket name's host is bound to, when a tunnel can reach it
/// on loopback. `ipv6` is the file's type line (`tIPv6`): `lsof` prints a
/// wildcard as `*` for both families.
fn classify(host: &str, ipv6: Option<bool>) -> Option<Bind> {
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    match host {
        "*" => match ipv6? {
            true => Some(Bind::Any6),
            false => Some(Bind::Any4),
        },
        "::" => Some(Bind::Any6),
        "0.0.0.0" | "::ffff:0.0.0.0" => Some(Bind::Any4),
        "::1" => Some(Bind::Loopback6),
        "127.0.0.1" | "::ffff:127.0.0.1" => Some(Bind::Loopback4),
        // Another 127.x.x.x is not where a tunnel dials, and `-n` never
        // prints a name such as `localhost`.
        _ => None,
    }
}

/// `lsof -F ptn` output for listening TCP sockets.
///
/// A `p` line starts a process, an `f` line one of its files; the file's `t`
/// line (`IPv4` or `IPv6`) comes before its `n` line, which names the socket
/// as `host:port`. Other field lines are skipped.
pub(crate) fn parse_lsof(raw: &str) -> Vec<Listening> {
    let mut found = Vec::new();
    let mut pid: Option<u32> = None;
    let mut ipv6: Option<bool> = None;
    for line in raw.lines() {
        let Some(tag) = line.chars().next() else {
            continue;
        };
        let value = &line[tag.len_utf8()..];
        match tag {
            'p' => {
                pid = value.parse().ok();
                ipv6 = None;
            }
            'f' => ipv6 = None,
            't' => {
                ipv6 = match value {
                    "IPv6" => Some(true),
                    "IPv4" => Some(false),
                    _ => None,
                }
            }
            'n' => {
                let Some(pid) = pid else { continue };
                // "host:port", or "host:port->peer:port" for a connection.
                let name = value.split("->").next().unwrap_or(value);
                let Some((host, port)) = name.rsplit_once(':') else {
                    continue;
                };
                let (Some(bind), Ok(port)) = (classify(host, ipv6), port.parse::<u16>()) else {
                    continue;
                };
                if port != 0 {
                    found.push(Listening { pid, port, bind });
                }
            }
            _ => {}
        }
    }
    found
}

#[cfg(target_os = "macos")]
pub(crate) struct LsofProbe;

#[cfg(target_os = "macos")]
const RUN_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(target_os = "macos")]
fn run(program: &str, args: &[String]) -> std::io::Result<crate::process_tree::Finished> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    crate::process_tree::run_bounded(&mut command, None, RUN_LIMIT, |command| command.spawn())
        .map_err(|error| std::io::Error::other(format!("{program}: {error:?}")))
}

#[cfg(target_os = "macos")]
impl super::Probe for LsofProbe {
    fn processes(&self) -> std::io::Result<Vec<ProcessRow>> {
        let finished = run("/bin/ps", &["-axo".into(), PS_COLUMNS.into()])?;
        // This daemon runs, so a table without a row is no answer.
        if !finished.status.success() || finished.stdout.is_empty() {
            return Err(std::io::Error::other("ps listed no process"));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        Ok(parse_ps(&String::from_utf8_lossy(&finished.stdout), now))
    }

    fn commands(
        &self,
        pids: &std::collections::HashSet<u32>,
    ) -> std::io::Result<std::collections::HashMap<u32, String>> {
        if pids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let list = pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let args = ["-ww", "-o", "pid=,args=", "-p", &list].map(str::to_owned);
        let finished = run("/bin/ps", &args)?;
        let commands = parse_args(&String::from_utf8_lossy(&finished.stdout));
        // `ps` shows a zombie, too, so one it left out has ended by now, or
        // the answer is not whole.
        let left_out = pids.iter().find(|pid| {
            !commands.contains_key(pid)
                && libc::pid_t::try_from(**pid).is_ok_and(|pid| {
                    // SAFETY: signal 0 only checks that the pid exists.
                    let exists = unsafe { libc::kill(pid, 0) } == 0;
                    exists || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                })
        });
        match left_out {
            Some(pid) => Err(std::io::Error::other(format!("ps left out process {pid}"))),
            None => Ok(commands),
        }
    }

    fn listening(&self, pids: &std::collections::HashSet<u32>) -> std::io::Result<Vec<Listening>> {
        if pids.is_empty() {
            return Ok(Vec::new());
        }
        let list = pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let args = ["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fptn", "-p", &list].map(str::to_owned);
        // `lsof` exits 1 when nothing matched; its output is still the answer.
        let finished = run("/usr/sbin/lsof", &args)?;
        Ok(parse_lsof(&String::from_utf8_lossy(&finished.stdout)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_rows_keep_the_executable_s_name_group_and_start() {
        let rows = parse_ps(
            "    1     0     1 3-04:05:06 /sbin/launchd\n  512     1   512    01:02:03 /Applications/rein.app/Contents/MacOS/reind\n  640   512   640       00:10 /usr/local/bin/node\n  641   640   640       00:05 /Applications/Some App.app/Contents/MacOS/Some App\n bad line\n",
            100_000,
        );
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2].pid, 640);
        assert_eq!(rows[2].ppid, 512);
        assert_eq!(rows[2].pgid, Some(640));
        assert_eq!(rows[2].name.as_deref(), Some("node"));
        assert_eq!(rows[2].started, Some(99_990));
        assert_eq!(rows[3].name.as_deref(), Some("Some App"));
        assert_eq!(rows[3].pgid, Some(640));
        assert_eq!(rows[1].started, Some(100_000 - 3723));
        assert_eq!(
            rows[0].started,
            Some(100_000u64.saturating_sub(3 * 86_400 + 4 * 3600 + 5 * 60 + 6))
        );
    }

    #[test]
    fn elapsed_times_read_in_every_ps_form() {
        assert_eq!(parse_etime("00:07"), Some(7));
        assert_eq!(parse_etime("12:34"), Some(754));
        assert_eq!(parse_etime("1:02:03"), Some(3723));
        assert_eq!(parse_etime("2-00:00:01"), Some(172_801));
        assert_eq!(parse_etime("soon"), None);
        assert_eq!(parse_etime("1:2:3:4"), None);
    }

    #[test]
    fn ps_args_keep_each_command_line() {
        let args = parse_args(
            "  700 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --remote-debugging-port=9222\n  701 node vite\n 702\n",
        );
        assert!(args[&700].ends_with("--remote-debugging-port=9222"));
        assert_eq!(args[&701], "node vite");
        assert!(!args.contains_key(&702));
    }

    #[test]
    fn lsof_lists_loopback_and_wildcard_listeners_by_process() {
        let raw = "p640\nf21\ntIPv4\nn127.0.0.1:5173\nf22\ntIPv6\nn[::1]:5173\np700\nf5\ntIPv4\nn*:3000\nf6\ntIPv6\nn*:3001\np701\nf7\ntIPv4\nn192.168.1.5:8080\nf8\ntIPv4\nn127.0.0.2:8081\np702\nf8\ntIPv6\nn[::ffff:127.0.0.1]:9000\nf9\ntIPv6\nn[::]:9001\n";
        let found = parse_lsof(raw);
        let listen = |pid, port, bind| Listening { pid, port, bind };
        assert_eq!(
            found,
            [
                listen(640, 5173, Bind::Loopback4),
                listen(640, 5173, Bind::Loopback6),
                listen(700, 3000, Bind::Any4),
                listen(700, 3001, Bind::Any6),
                listen(702, 9000, Bind::Loopback4),
                listen(702, 9001, Bind::Any6),
            ]
        );
    }

    #[test]
    fn a_wildcard_without_its_family_is_left_out() {
        // A `t` line belongs to its own file only.
        assert!(parse_lsof("p700\nf5\ntIPv4\nf6\nn*:3000\n").is_empty());
    }

    #[test]
    fn lsof_output_without_a_process_line_lists_nothing() {
        assert!(parse_lsof("n127.0.0.1:5173\n").is_empty());
        assert!(parse_lsof("").is_empty());
    }
}
