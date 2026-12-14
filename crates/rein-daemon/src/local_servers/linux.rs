//! Listening ports and the process table on Linux, from `/proc` (ADR-139).
//!
//! `/proc/net/tcp` and `/proc/net/tcp6` list every listening socket with its
//! inode; `/proc/<pid>/fd` links a process to its sockets. Only the processes
//! a thread owns have their descriptors read, so a scan stays cheap however
//! many processes the computer runs.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashMap;

use super::scan::ProcessRow;

/// `TCP_LISTEN` in the `st` column.
const LISTEN_STATE: &str = "0A";

/// At most this many descriptors are read in one scan.
#[cfg(target_os = "linux")]
const FD_WALK_LIMIT: usize = 50_000;

/// One `/proc/<pid>/stat` line: pid, parent and the command name.
///
/// The name sits in parentheses and may itself hold spaces and parentheses,
/// so the fields after it are found from the last `)`.
pub(crate) fn parse_stat(raw: &str) -> Option<ProcessRow> {
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    let pid = raw[..open].trim().parse().ok()?;
    let name = raw.get(open + 1..close)?.to_owned();
    let mut rest = raw.get(close + 1..)?.split_whitespace();
    let _state = rest.next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some(ProcessRow {
        pid,
        ppid,
        name: (!name.is_empty()).then_some(name),
    })
}

/// Whether a `/proc/net/tcp{,6}` local address is reachable as `localhost`,
/// and if so whether it is every interface.
///
/// Each 32-bit word is printed in host (little-endian) order: `0100007F` is
/// `127.0.0.1`. Any `127.x.x.x` counts as loopback. An address bound to one
/// LAN interface only is not reachable on loopback and is left out.
fn classify(hex: &str) -> Option<bool> {
    let hex = hex.to_ascii_uppercase();
    match hex.len() {
        8 => {
            if hex == "00000000" {
                Some(true)
            } else if hex.ends_with("7F") {
                Some(false)
            } else {
                None
            }
        }
        32 => {
            if hex.bytes().all(|byte| byte == b'0') {
                Some(true)
            } else if hex == format!("{}01000000", "0".repeat(24)) {
                Some(false)
            } else if hex.starts_with(&format!("{}FFFF0000", "0".repeat(16))) {
                // An IPv4-mapped address.
                classify(&hex[24..])
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Listening loopback or wildcard sockets in `/proc/net/tcp` or `tcp6`:
/// inode → (port, every interface).
pub(crate) fn parse_net_tcp(raw: &str) -> HashMap<u64, (u16, bool)> {
    let mut sockets = HashMap::new();
    for line in raw.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 || fields[3] != LISTEN_STATE {
            continue;
        }
        let Some((address, port)) = fields[1].split_once(':') else {
            continue;
        };
        let Some(all_interfaces) = classify(address) else {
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
        sockets.insert(inode, (port, all_interfaces));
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
                if let Some(&(port, all_interfaces)) = sockets.get(&inode) {
                    found.push(super::scan::Listening {
                        pid,
                        port,
                        all_interfaces,
                    });
                }
            }
        }
        Ok(found)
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
        assert!(parse_stat("garbage").is_none());
    }

    const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111 1 0000000000000000 100 0 0 10 0
   1: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 222 1 0000000000000000 100 0 0 10 0
   2: 0501A8C0:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 333 1 0000000000000000 100 0 0 10 0
   3: 0100007F:1435 0100007F:D2F0 01 00000000:00000000 00:00000000 00000000  1000        0 444 1 0000000000000000 20 4 30 10 -1
   4: 0100007F:2328 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0000000000000000 100 0 0 10 0";

    #[test]
    fn only_listening_loopback_and_wildcard_sockets_are_read() {
        let sockets = parse_net_tcp(TCP);
        assert_eq!(sockets.get(&111), Some(&(5173, false)));
        assert_eq!(sockets.get(&222), Some(&(3000, true)));
        // 192.168.1.5 only: not reachable as localhost.
        assert_eq!(sockets.get(&333), None);
        // An established connection, not a listener.
        assert_eq!(sockets.get(&444), None);
        assert_eq!(sockets.get(&555), Some(&(9000, false)));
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
        assert_eq!(sockets.get(&601), Some(&(5173, false)));
        assert_eq!(sockets.get(&602), Some(&(3000, true)));
        assert_eq!(sockets.get(&603), Some(&(8080, false)));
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
            found
                .iter()
                .any(|socket| socket.pid == pid && socket.port == port && !socket.all_interfaces),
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
