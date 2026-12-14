//! Which listening ports belong to which thread (ADR-158).
//!
//! Pure: the platform modules read the process table and the listening
//! sockets, and this module decides what a thread owns. A process belongs to
//! a thread when it descends from the thread's harness session or from one of
//! its terminals' shells. The harness process itself is left out: its own
//! ports (OpenCode's server, a debugger) are the harness's, not something the
//! agent started. A terminal's shell is kept, because `exec`-ing a server
//! from the prompt replaces the shell with it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use rein_protocol::{LocalServer, LocalServerSource, ThreadId};

/// One row of the process table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessRow {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    /// The executable's short name, when the system reports it.
    pub(crate) name: Option<String>,
}

/// The address a listening socket is bound to, when the daemon can reach it
/// on loopback.
///
/// Only the two addresses the tunnel dials count as loopback: `127.0.0.1`
/// and `::1`. A socket on another `127.x.x.x` address is left out, because a
/// tunnel that dialled `127.0.0.1` for it would reach whatever else holds
/// that port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Bind {
    /// `127.0.0.1` (or `::ffff:127.0.0.1` on an IPv6 socket).
    Loopback4,
    /// `::1`.
    Loopback6,
    /// `0.0.0.0`: every IPv4 interface.
    Any4,
    /// `::`: every IPv6 interface (and IPv4 too on a dual-stack socket).
    Any6,
}

impl Bind {
    /// Bound to every interface rather than loopback only.
    pub(crate) fn all_interfaces(self) -> bool {
        matches!(self, Self::Any4 | Self::Any6)
    }

    /// The one loopback address a tunnel dials to reach this socket: its own
    /// family's, never the other one, which another process may hold.
    pub(crate) fn dial_address(self, port: u16) -> SocketAddr {
        match self {
            Self::Loopback4 | Self::Any4 => SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            Self::Loopback6 | Self::Any6 => SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        }
    }
}

/// One listening TCP socket a browser on this computer can reach as
/// `localhost`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listening {
    pub(crate) pid: u32,
    pub(crate) port: u16,
    pub(crate) bind: Bind,
}

/// A process a thread started: its harness session or a terminal's shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Root {
    pub(crate) thread_id: ThreadId,
    pub(crate) pid: u32,
    pub(crate) source: LocalServerSource,
}

/// Bounds the walk, so a process table with a cycle in it (a recycled parent
/// id on Windows) or a fork bomb never stalls a scan.
const MAX_OWNED: usize = 20_000;

/// Every process a thread owns, with the thread and what started it.
///
/// `daemon_pid` is never owned: the daemon is not a dev server, and a root
/// that names it (a test harness that runs in-process) must not claim the
/// daemon's own ports.
pub(crate) fn owners(
    processes: &[ProcessRow],
    roots: &[Root],
    daemon_pid: u32,
) -> HashMap<u32, (ThreadId, LocalServerSource)> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in processes {
        // A process that names itself as its parent (pid 0 on some systems)
        // would loop the walk.
        if row.pid != row.ppid {
            children.entry(row.ppid).or_default().push(row.pid);
        }
    }
    let mut owned: HashMap<u32, (ThreadId, LocalServerSource)> = HashMap::new();
    let mut seen: HashSet<u32> = HashSet::new();
    // Terminals first: a shell's pid is its own root, and a terminal is the
    // more specific answer for a process both could reach.
    let mut ordered: Vec<&Root> = roots.iter().collect();
    ordered.sort_by_key(|root| matches!(root.source, LocalServerSource::Agent));
    for root in ordered {
        if root.pid == daemon_pid || !seen.insert(root.pid) {
            continue;
        }
        let keep_root = !matches!(root.source, LocalServerSource::Agent);
        if keep_root {
            owned.insert(root.pid, (root.thread_id.clone(), root.source.clone()));
        }
        let mut queue: VecDeque<u32> = VecDeque::from([root.pid]);
        while let Some(pid) = queue.pop_front() {
            for &child in children.get(&pid).map(Vec::as_slice).unwrap_or_default() {
                if child == daemon_pid || !seen.insert(child) {
                    continue;
                }
                if owned.len() >= MAX_OWNED {
                    return owned;
                }
                owned.insert(child, (root.thread_id.clone(), root.source.clone()));
                queue.push_back(child);
            }
        }
    }
    owned
}

/// What one scan found: each thread's servers, and the loopback addresses
/// each of its ports can be dialled on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) servers: HashMap<ThreadId, Vec<LocalServer>>,
    /// The addresses a tunnel to `(thread, port)` may dial: only those a
    /// socket of that thread listens on, exact loopback binds first.
    pub(crate) endpoints: HashMap<(ThreadId, u16), Vec<SocketAddr>>,
}

impl Found {
    /// The addresses a tunnel to `thread_id`'s `port` may dial.
    pub(crate) fn endpoints(&self, thread_id: &ThreadId, port: u16) -> Vec<SocketAddr> {
        self.endpoints
            .get(&(thread_id.clone(), port))
            .cloned()
            .unwrap_or_default()
    }
}

/// Each thread's servers, by port.
///
/// A port two sockets of one thread share (IPv4 and IPv6, or `SO_REUSEPORT`
/// workers) is listed once: under its lowest pid, and as every-interface when
/// either socket is. Its dial addresses are kept per socket, so a thread that
/// listens on `::1` only is never dialled on `127.0.0.1`, where another
/// thread's or process's server may sit on the same port.
pub(crate) fn servers_by_thread(
    owners: &HashMap<u32, (ThreadId, LocalServerSource)>,
    listening: &[Listening],
    processes: &[ProcessRow],
) -> Found {
    let names: HashMap<u32, &str> = processes
        .iter()
        .filter_map(|row| row.name.as_deref().map(|name| (row.pid, name)))
        .collect();
    let mut by_thread: HashMap<ThreadId, BTreeMap<u16, LocalServer>> = HashMap::new();
    let mut binds: HashMap<(ThreadId, u16), BTreeSet<Bind>> = HashMap::new();
    for socket in listening {
        let Some((thread_id, source)) = owners.get(&socket.pid) else {
            continue;
        };
        binds
            .entry((thread_id.clone(), socket.port))
            .or_default()
            .insert(socket.bind);
        let servers = by_thread.entry(thread_id.clone()).or_default();
        match servers.get_mut(&socket.port) {
            Some(existing) => {
                existing.all_interfaces |= socket.bind.all_interfaces();
                if socket.pid < existing.pid {
                    existing.pid = socket.pid;
                    existing.process_name = names.get(&socket.pid).map(|name| (*name).to_owned());
                    existing.source = source.clone();
                }
            }
            None => {
                servers.insert(
                    socket.port,
                    LocalServer {
                        port: socket.port,
                        all_interfaces: socket.bind.all_interfaces(),
                        process_name: names.get(&socket.pid).map(|name| (*name).to_owned()),
                        pid: socket.pid,
                        source: source.clone(),
                    },
                );
            }
        }
    }
    let endpoints = binds
        .into_iter()
        .map(|((thread, port), binds)| {
            // `Bind` orders exact loopback binds before wildcards.
            let mut addresses: Vec<SocketAddr> = Vec::new();
            for bind in binds {
                let address = bind.dial_address(port);
                if !addresses.contains(&address) {
                    addresses.push(address);
                }
            }
            ((thread, port), addresses)
        })
        .collect();
    Found {
        servers: by_thread
            .into_iter()
            .map(|(thread, servers)| (thread, servers.into_values().collect()))
            .collect(),
        endpoints,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::TerminalId;

    fn row(pid: u32, ppid: u32, name: &str) -> ProcessRow {
        ProcessRow {
            pid,
            ppid,
            name: Some(name.to_owned()),
        }
    }

    fn agent(thread: &str, pid: u32) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            pid,
            source: LocalServerSource::Agent,
        }
    }

    fn terminal(thread: &str, terminal: &str, pid: u32) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            pid,
            source: LocalServerSource::Terminal {
                terminal_id: TerminalId::new(terminal),
            },
        }
    }

    fn by_thread(
        owners: &HashMap<u32, (ThreadId, LocalServerSource)>,
        listening: &[Listening],
        processes: &[ProcessRow],
    ) -> HashMap<ThreadId, Vec<LocalServer>> {
        servers_by_thread(owners, listening, processes).servers
    }

    fn listen(pid: u32, port: u16) -> Listening {
        Listening {
            pid,
            port,
            bind: Bind::Loopback4,
        }
    }

    /// The daemon (1) runs claude (10) for t1, which runs a shell (11) that
    /// started vite (12); t2's terminal shell (20) runs a python server (21).
    /// An unrelated postgres (30) listens too.
    fn table() -> Vec<ProcessRow> {
        vec![
            row(1, 0, "reind"),
            row(10, 1, "claude"),
            row(11, 10, "bash"),
            row(12, 11, "node"),
            row(20, 1, "zsh"),
            row(21, 20, "python3"),
            row(30, 0, "postgres"),
        ]
    }

    #[test]
    fn a_server_belongs_to_the_thread_whose_session_or_terminal_started_it() {
        let roots = [agent("t1", 10), terminal("t2", "term_1", 20)];
        let owners = owners(&table(), &roots, 1);
        let servers = by_thread(
            &owners,
            &[listen(12, 5173), listen(21, 8000), listen(30, 5432)],
            &table(),
        );
        let t1 = &servers[&ThreadId::new("t1")];
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].port, 5173);
        assert_eq!(t1[0].process_name.as_deref(), Some("node"));
        assert_eq!(t1[0].source, LocalServerSource::Agent);
        let t2 = &servers[&ThreadId::new("t2")];
        assert_eq!(t2[0].port, 8000);
        assert_eq!(
            t2[0].source,
            LocalServerSource::Terminal {
                terminal_id: TerminalId::new("term_1")
            }
        );
        // Nobody's thread started postgres.
        assert_eq!(servers.len(), 2);
    }

    #[test]
    fn the_harness_process_s_own_ports_are_not_the_thread_s() {
        let owners = owners(&table(), &[agent("t1", 10)], 1);
        let servers = by_thread(&owners, &[listen(10, 4096)], &table());
        assert!(servers.is_empty());
    }

    #[test]
    fn a_shell_that_exec_ed_a_server_still_counts() {
        let owners = owners(&table(), &[terminal("t2", "term_1", 20)], 1);
        let servers = by_thread(&owners, &[listen(20, 3000)], &table());
        assert_eq!(servers[&ThreadId::new("t2")][0].port, 3000);
    }

    #[test]
    fn the_daemon_is_never_a_thread_s_server() {
        // A root that names the daemon (an in-process test harness) claims
        // nothing, and the walk does not pass through it either.
        let owners = owners(&table(), &[terminal("t1", "term_1", 1)], 1);
        assert!(owners.is_empty());
    }

    #[test]
    fn one_port_on_two_sockets_is_listed_once_under_its_lowest_pid() {
        let mut table = table();
        table.push(row(13, 12, "node"));
        let owners = owners(&table, &[agent("t1", 10)], 1);
        let servers = by_thread(
            &owners,
            &[
                listen(13, 5173),
                Listening {
                    pid: 12,
                    port: 5173,
                    bind: Bind::Any4,
                },
            ],
            &table,
        );
        let t1 = &servers[&ThreadId::new("t1")];
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].pid, 12);
        assert!(t1[0].all_interfaces);
    }

    #[test]
    fn a_cycle_in_the_table_ends_the_walk() {
        // A recycled parent id can make two processes each other's parent.
        let table = vec![row(40, 41, "a"), row(41, 40, "b")];
        let owners = owners(&table, &[agent("t1", 40)], 1);
        assert_eq!(owners.len(), 1);
        assert!(owners.contains_key(&41));
    }

    #[test]
    fn servers_are_sorted_by_port() {
        let owners = owners(&table(), &[agent("t1", 10)], 1);
        let servers = by_thread(
            &owners,
            &[listen(12, 9000), listen(11, 3000), listen(12, 5173)],
            &table(),
        );
        let ports: Vec<u16> = servers[&ThreadId::new("t1")]
            .iter()
            .map(|server| server.port)
            .collect();
        assert_eq!(ports, [3000, 5173, 9000]);
    }

    #[test]
    fn a_port_two_threads_hold_on_two_families_dials_each_thread_s_own() {
        // t1 listens on 127.0.0.1:5173 and t2 on [::1]:5173: legal, since the
        // two addresses differ. Each thread's tunnel dials only its own.
        let roots = [agent("t1", 10), terminal("t2", "term_1", 20)];
        let owners = owners(&table(), &roots, 1);
        let found = servers_by_thread(
            &owners,
            &[
                Listening {
                    pid: 12,
                    port: 5173,
                    bind: Bind::Loopback4,
                },
                Listening {
                    pid: 21,
                    port: 5173,
                    bind: Bind::Loopback6,
                },
            ],
            &table(),
        );
        let v4: SocketAddr = "127.0.0.1:5173".parse().unwrap();
        let v6: SocketAddr = "[::1]:5173".parse().unwrap();
        assert_eq!(found.endpoints(&ThreadId::new("t1"), 5173), [v4]);
        assert_eq!(found.endpoints(&ThreadId::new("t2"), 5173), [v6]);
        assert!(found.endpoints(&ThreadId::new("t3"), 5173).is_empty());
    }

    #[test]
    fn a_wildcard_dials_its_own_family_and_exact_binds_come_first() {
        let owners = owners(&table(), &[agent("t1", 10)], 1);
        let found = servers_by_thread(
            &owners,
            &[
                Listening {
                    pid: 12,
                    port: 3000,
                    bind: Bind::Any6,
                },
                Listening {
                    pid: 12,
                    port: 3000,
                    bind: Bind::Loopback4,
                },
                Listening {
                    pid: 12,
                    port: 8000,
                    bind: Bind::Any4,
                },
                // `::` and `::1` dial the same address: listed once.
                Listening {
                    pid: 11,
                    port: 9000,
                    bind: Bind::Any6,
                },
                Listening {
                    pid: 12,
                    port: 9000,
                    bind: Bind::Loopback6,
                },
            ],
            &table(),
        );
        let t1 = ThreadId::new("t1");
        let addresses = |port| found.endpoints(&t1, port);
        assert_eq!(
            addresses(3000),
            [
                "127.0.0.1:3000".parse::<SocketAddr>().unwrap(),
                "[::1]:3000".parse().unwrap()
            ]
        );
        assert_eq!(
            addresses(8000),
            ["127.0.0.1:8000".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(
            addresses(9000),
            ["[::1]:9000".parse::<SocketAddr>().unwrap()]
        );
        assert!(
            found.servers[&t1]
                .iter()
                .all(|server| server.port != 9000 || server.all_interfaces)
        );
    }
}
