//! Listening ports and the process table on macOS, from `ps` and `lsof`
//! (ADR-139).
//!
//! Both ship with every macOS install. `lsof` is asked only about the
//! processes a thread owns, which keeps it to a fraction of a second; each
//! run is bounded and ends its whole tree on a timeout.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use super::scan::{Listening, ProcessRow};

/// `ps -axo pid=,ppid=,comm=` output: one process per line, the command last
/// (a path that may hold spaces).
pub(crate) fn parse_ps(raw: &str) -> Vec<ProcessRow> {
    raw.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, rest) = line.split_once(char::is_whitespace)?;
            let rest = rest.trim_start();
            let (ppid, command) = match rest.split_once(char::is_whitespace) {
                Some((ppid, command)) => (ppid, command.trim()),
                None => (rest, ""),
            };
            let name = command
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            Some(ProcessRow {
                pid: pid.parse().ok()?,
                ppid: ppid.parse().ok()?,
                name,
            })
        })
        .collect()
}

/// Whether an `lsof` socket name's host is reachable as `localhost`, and if
/// so whether it is every interface.
fn classify(host: &str) -> Option<bool> {
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    let host = host.strip_prefix("::ffff:").unwrap_or(host);
    match host {
        "*" | "::" | "0.0.0.0" => Some(true),
        "::1" | "localhost" => Some(false),
        _ if host.starts_with("127.") => Some(false),
        _ => None,
    }
}

/// `lsof -F pn` output for listening TCP sockets.
///
/// A `p` line starts a process; each `n` line after it names one socket as
/// `host:port`. Other field lines (`f`) are skipped.
pub(crate) fn parse_lsof(raw: &str) -> Vec<Listening> {
    let mut found = Vec::new();
    let mut pid: Option<u32> = None;
    for line in raw.lines() {
        let Some(tag) = line.chars().next() else {
            continue;
        };
        let value = &line[tag.len_utf8()..];
        match tag {
            'p' => pid = value.parse().ok(),
            'n' => {
                let Some(pid) = pid else { continue };
                // "host:port", or "host:port->peer:port" for a connection.
                let name = value.split("->").next().unwrap_or(value);
                let Some((host, port)) = name.rsplit_once(':') else {
                    continue;
                };
                let (Some(all_interfaces), Ok(port)) = (classify(host), port.parse::<u16>())
                else {
                    continue;
                };
                if port != 0 {
                    found.push(Listening {
                        pid,
                        port,
                        all_interfaces,
                    });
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
        let finished = run("/bin/ps", &["-axo".into(), "pid=,ppid=,comm=".into()])?;
        Ok(parse_ps(&String::from_utf8_lossy(&finished.stdout)))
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
        let args = [
            "-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fpn", "-p", &list,
        ]
        .map(str::to_owned);
        // `lsof` exits 1 when nothing matched; its output is still the answer.
        let finished = run("/usr/sbin/lsof", &args)?;
        Ok(parse_lsof(&String::from_utf8_lossy(&finished.stdout)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_rows_keep_the_executable_s_name() {
        let rows = parse_ps(
            "    1     0 /sbin/launchd\n  512     1 /Applications/rein.app/Contents/MacOS/reind\n  640   512 /usr/local/bin/node\n  641   640 /Applications/Some App.app/Contents/MacOS/Some App\n bad line\n",
        );
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2].pid, 640);
        assert_eq!(rows[2].ppid, 512);
        assert_eq!(rows[2].name.as_deref(), Some("node"));
        assert_eq!(rows[3].name.as_deref(), Some("Some App"));
    }

    #[test]
    fn lsof_lists_loopback_and_wildcard_listeners_by_process() {
        let raw = "p640\nf21\nn127.0.0.1:5173\nf22\nn[::1]:5173\np700\nf5\nn*:3000\np701\nf7\nn192.168.1.5:8080\np702\nf8\nn[::ffff:127.0.0.1]:9000\nf9\nn[::]:9001\n";
        let found = parse_lsof(raw);
        assert_eq!(
            found,
            [
                Listening {
                    pid: 640,
                    port: 5173,
                    all_interfaces: false
                },
                Listening {
                    pid: 640,
                    port: 5173,
                    all_interfaces: false
                },
                Listening {
                    pid: 700,
                    port: 3000,
                    all_interfaces: true
                },
                Listening {
                    pid: 702,
                    port: 9000,
                    all_interfaces: false
                },
                Listening {
                    pid: 702,
                    port: 9001,
                    all_interfaces: true
                },
            ]
        );
    }

    #[test]
    fn lsof_output_without_a_process_line_lists_nothing() {
        assert!(parse_lsof("n127.0.0.1:5173\n").is_empty());
        assert!(parse_lsof("").is_empty());
    }
}
