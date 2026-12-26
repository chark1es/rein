//! Listening ports and the process table on Linux, from `/proc` (ADR-158).
//!
//! `/proc/net/tcp` and `/proc/net/tcp6` list every listening socket with its
//! inode; `/proc/<pid>/fd` links a process to its sockets. Only the processes
//! a thread owns have their descriptors read, so a scan stays cheap however
//! many processes the computer runs.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashMap;

use super::scan::{Bind, ProcessRow};

/// `TCP_LISTEN` in the `st` column.
const LISTEN_STATE: &str = "0A";

/// At most this many descriptors are read in one scan.
#[cfg(target_os = "linux")]
const FD_WALK_LIMIT: usize = 50_000;

/// One `/proc/<pid>/stat` line: pid, parent, the command name, the process
/// group and the start time (clock ticks since boot).
///
/// The name sits in parentheses and may itself hold spaces and parentheses,
/// so the fields after it are found from the last `)`.
pub(crate) fn parse_stat(raw: &str) -> Option<ProcessRow> {
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    let pid = raw[..open].trim().parse().ok()?;
    let name = raw.get(open + 1..close)?.to_owned();
    let rest: Vec<&str> = raw.get(close + 1..)?.split_whitespace().collect();
    // state, ppid, pgrp, session, … starttime is the 20th after the name.
    let ppid = rest.get(1)?.parse().ok()?;
    let started = rest.get(19).and_then(|field| field.parse().ok());
    Some(ProcessRow {
        pid,
        ppid,
        name: (!name.is_empty()).then_some(name),
        pgid: rest.get(2).and_then(|field| field.parse().ok()),
        started,
        // The same field a stop and a sampled launch read.
        identity: started,
    })
}

/// A process's command line, its arguments joined by spaces.
pub(crate) fn parse_cmdline(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let joined = text
        .split('\0')
        .filter(|argument| !argument.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// What a `/proc/net/tcp{,6}` local address is bound to, when a tunnel can
/// reach it on loopback.
///
/// Each 32-bit word is printed in host (little-endian) order: `0100007F` is
/// `127.0.0.1`. Only `127.0.0.1` and `::1` count as loopback (another
/// `127.x.x.x` is not where the tunnel dials), and an address bound to one LAN
/// interface is left out too.
fn classify(hex: &str) -> Option<Bind> {
    let hex = hex.to_ascii_uppercase();
    match hex.len() {
        8 => match hex.as_str() {
            "00000000" => Some(Bind::Any4),
            "0100007F" => Some(Bind::Loopback4),
            _ => None,
        },
        32 => {
            if hex.bytes().all(|byte| byte == b'0') {
                Some(Bind::Any6)
            } else if hex == format!("{}01000000", "0".repeat(24)) {
                Some(Bind::Loopback6)
            } else if hex.starts_with(&format!("{}FFFF0000", "0".repeat(16))) {
                // An IPv4-mapped address: the socket answers IPv4.
                classify(&hex[24..])
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Listening loopback or wildcard sockets in `/proc/net/tcp` or `tcp6`:
/// inode → (port, bind).
pub(crate) fn parse_net_tcp(raw: &str) -> HashMap<u64, (u16, Bind)> {
    let mut sockets = HashMap::new();
    for line in raw.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 || fields[3] != LISTEN_STATE {
            continue;
        }
        let Some((address, port)) = fields[1].split_once(':') else {
            continue;
        };
        let Some(bind) = classify(address) else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port, 16) else {
            continue;
        };
        let Ok(inode) = fields[9].parse::<u64>() else {
            continue;
        };
        if port == 0 || inode == 0 {
            continue;
        }
        sockets.insert(inode, (port, bind));
    }
    sockets
}

/// The inode a `/proc/<pid>/fd/<n>` link names when it is a socket.
pub(crate) fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// Whether a `/proc/<pid>/stat` line is of a process that ended and was not
/// reaped yet.
fn stat_says_zombie(raw: &str) -> bool {
    raw.rfind(')')
        .and_then(|close| raw.get(close + 1..))
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|state| matches!(state, "Z" | "X"))
}

/// Whether `pid` has ended, reaped or not.
#[cfg(target_os = "linux")]
fn is_zombie(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(raw) => stat_says_zombie(&raw),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct Proc;

#[cfg(target_os = "linux")]
impl super::Probe for Proc {
    fn processes(&self) -> std::io::Result<Vec<ProcessRow>> {
        let mut rows = Vec::new();
        for entry in std::fs::read_dir("/proc")? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            // A process can exit between the listing and the read.
            if let Ok(raw) = std::fs::read_to_string(entry.path().join("stat"))
                && let Some(row) = parse_stat(&raw)
            {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    fn listening(
        &self,
        pids: &std::collections::HashSet<u32>,
    ) -> std::io::Result<Vec<super::scan::Listening>> {
        if pids.is_empty() {
            return Ok(Vec::new());
        }
        let mut sockets = parse_net_tcp(&std::fs::read_to_string("/proc/net/tcp")?);
        // A kernel without IPv6 has no tcp6.
        if let Ok(raw) = std::fs::read_to_string("/proc/net/tcp6") {
            sockets.extend(parse_net_tcp(&raw));
        }
        if sockets.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        let mut walked = 0usize;
        for &pid in pids {
            let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
                continue;
            };
            for entry in entries.flatten() {
                walked += 1;
                if walked > FD_WALK_LIMIT {
                    return Ok(found);
                }
                let Ok(link) = std::fs::read_link(entry.path()) else {
                    continue;
                };
                let Some(inode) = link.to_str().and_then(socket_inode) else {
                    continue;
                };
                if let Some(&(port, bind)) = sockets.get(&inode) {
                    found.push(super::scan::Listening { pid, port, bind });
                }
            }
        }
        Ok(found)
    }

    fn commands(
        &self,
        pids: &std::collections::HashSet<u32>,
    ) -> std::io::Result<HashMap<u32, String>> {
        let ended = |error: &std::io::Error| {
            error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH)
        };
        let mut commands = HashMap::new();
        for &pid in pids {
            match std::fs::read(format!("/proc/{pid}/cmdline")) {
                Ok(raw) => {
                    // Without one it is a zombie, or a program that cleared it.
                    let command = parse_cmdline(&raw);
                    if command.is_some() || !is_zombie(pid) {
                        commands.insert(pid, command.unwrap_or_default());
                    }
                }
                Err(error) if ended(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_with_spaces_and_parentheses_in_the_name_parses() {
        let row = parse_stat("4242 (npm run (dev)) S 4100 4242 4100 0 -1 4194560 1 0").unwrap();
        assert_eq!(row.pid, 4242);
        assert_eq!(row.ppid, 4100);
        assert_eq!(row.name.as_deref(), Some("npm run (dev)"));
        assert_eq!(row.pgid, Some(4242));
        // Too short to hold a start time.
        assert_eq!(row.started, None);
        assert!(parse_stat("garbage").is_none());
        assert!(!stat_says_zombie("4242 (npm Z (dev)) S 4100 4242"));
        assert!(stat_says_zombie("4242 (sh) Z 4100 4242"));
    }

    /// A program that shows no command line still runs; one that ended does
    /// not, reaped or not.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_process_that_ended_has_no_command() {
        use super::super::Probe;
        let me = std::process::id();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        while !is_zombie(pid) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let commands = Proc.commands(&[me, pid].into_iter().collect()).unwrap();
        assert!(commands.contains_key(&me));
        assert!(!commands.contains_key(&pid), "a zombie");
        child.wait().unwrap();
        assert!(
            Proc.commands(&[pid].into_iter().collect())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_full_stat_line_has_the_group_and_the_start_time() {
        let row = parse_stat(
            "7001 (node) S 1 6990 6990 0 -1 4194304 3043 0 0 0 12 3 0 0 20 0 11 0 987654 1200000 9000 18446744073709551615",
        )
        .unwrap();
        assert_eq!(row.ppid, 1);
        assert_eq!(row.pgid, Some(6990));
        assert_eq!(row.started, Some(987_654));
        assert_eq!(row.identity, Some(987_654));
    }

    #[test]
    fn a_command_line_joins_its_arguments() {
        assert_eq!(
            parse_cmdline(b"chrome\0--headless\0--remote-debugging-port=9222\0").as_deref(),
            Some("chrome --headless --remote-debugging-port=9222")
        );
        assert_eq!(parse_cmdline(b""), None);
    }

    const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111 1 0000000000000000 100 0 0 10 0
   1: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 222 1 0000000000000000 100 0 0 10 0
   2: 0501A8C0:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 333 1 0000000000000000 100 0 0 10 0
   3: 0100007F:1435 0100007F:D2F0 01 00000000:00000000 00:00000000 00000000  1000        0 444 1 0000000000000000 20 4 30 10 -1
   4: 0100007F:2328 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0000000000000000 100 0 0 10 0
   5: 0200007F:2329 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 666 1 0000000000000000 100 0 0 10 0";

    #[test]
    fn only_listening_loopback_and_wildcard_sockets_are_read() {
        let sockets = parse_net_tcp(TCP);
        assert_eq!(sockets.get(&111), Some(&(5173, Bind::Loopback4)));
        assert_eq!(sockets.get(&222), Some(&(3000, Bind::Any4)));
        // 192.168.1.5 only: not reachable as localhost.
        assert_eq!(sockets.get(&333), None);
        // An established connection, not a listener.
        assert_eq!(sockets.get(&444), None);
        assert_eq!(sockets.get(&555), Some(&(9000, Bind::Loopback4)));
        // 127.0.0.2: loopback, but not where a tunnel dials.
        assert_eq!(sockets.get(&666), None);
    }

    const TCP6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:1435 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 601 1 0000000000000000 100 0 0 10 0
   1: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 602 1 0000000000000000 100 0 0 10 0
   2: 0000000000000000FFFF00000100007F:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 603 1 0000000000000000 100 0 0 10 0
   3: 0000000000000000FFFF00000501A8C0:1F91 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 604 1 0000000000000000 100 0 0 10 0
   4: 20010DB8000000000000000000000001:1F92 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 605 1 0000000000000000 100 0 0 10 0";

    #[test]
    fn ipv6_loopback_wildcard_and_mapped_loopback_are_read() {
        let sockets = parse_net_tcp(TCP6);
        assert_eq!(sockets.get(&601), Some(&(5173, Bind::Loopback6)));
        assert_eq!(sockets.get(&602), Some(&(3000, Bind::Any6)));
        assert_eq!(sockets.get(&603), Some(&(8080, Bind::Loopback4)));
        assert_eq!(sockets.get(&604), None);
        assert_eq!(sockets.get(&605), None);
    }

    #[test]
    fn a_socket_link_names_its_inode() {
        assert_eq!(socket_inode("socket:[123456]"), Some(123_456));
        assert_eq!(socket_inode("pipe:[123]"), None);
        assert_eq!(socket_inode("/dev/null"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_listener_of_this_process_is_found() {
        use super::super::Probe;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id();
        let found = Proc.listening(&[pid].into_iter().collect()).unwrap();
        assert!(
            found.iter().any(|socket| socket.pid == pid
                && socket.port == port
                && socket.bind == Bind::Loopback4),
            "{found:?}"
        );
        let me = Proc
            .processes()
            .unwrap()
            .into_iter()
            .find(|row| row.pid == pid)
            .unwrap();
        assert!(me.ppid > 0);
    }
}
