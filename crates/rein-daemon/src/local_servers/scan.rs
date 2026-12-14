//! Which listening ports belong to which thread (ADR-139).
//!
//! Pure: the platform modules read the process table and the listening
//! sockets, and this module decides what a thread owns. A process belongs to
//! a thread when it descends from the thread's harness session or from one of
//! its terminals' shells. The harness process itself is left out: its own
//! ports (OpenCode's server, a debugger) are the harness's, not something the
//! agent started. A terminal's shell is kept, because `exec`-ing a server
//! from the prompt replaces the shell with it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use rein_protocol::{LocalServer, LocalServerSource, ThreadId};

/// One row of the process table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessRow {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    /// The executable's short name, when the system reports it.
    pub(crate) name: Option<String>,
}

/// One listening TCP socket a browser on this computer can reach as
/// `localhost`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listening {
    pub(crate) pid: u32,
    pub(crate) port: u16,
    /// Bound to every interface rather than loopback only.
    pub(crate) all_interfaces: bool,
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

/// Each thread's servers, by port.
///
/// A port two sockets share (IPv4 and IPv6, or `SO_REUSEPORT` workers) is
/// listed once: under its lowest pid, and as every-interface when either
/// socket is.
pub(crate) fn servers_by_thread(
    owners: &HashMap<u32, (ThreadId, LocalServerSource)>,
    listening: &[Listening],
    processes: &[ProcessRow],
) -> HashMap<ThreadId, Vec<LocalServer>> {
    let names: HashMap<u32, &str> = processes
        .iter()
        .filter_map(|row| row.name.as_deref().map(|name| (row.pid, name)))
        .collect();
    let mut by_thread: HashMap<ThreadId, BTreeMap<u16, LocalServer>> = HashMap::new();
    for socket in listening {
        let Some((thread_id, source)) = owners.get(&socket.pid) else {
            continue;
        };
        let servers = by_thread.entry(thread_id.clone()).or_default();
        match servers.get_mut(&socket.port) {
            Some(existing) => {
                existing.all_interfaces |= socket.all_interfaces;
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
                        all_interfaces: socket.all_interfaces,
                        process_name: names.get(&socket.pid).map(|name| (*name).to_owned()),
                        pid: socket.pid,
                        source: source.clone(),
                    },
                );
            }
        }
    }
    by_thread
        .into_iter()
        .map(|(thread, servers)| (thread, servers.into_values().collect()))
        .collect()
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

    fn listen(pid: u32, port: u16) -> Listening {
        Listening {
            pid,
            port,
            all_interfaces: false,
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
        let servers = servers_by_thread(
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
        let servers = servers_by_thread(&owners, &[listen(10, 4096)], &table());
        assert!(servers.is_empty());
    }

    #[test]
    fn a_shell_that_exec_ed_a_server_still_counts() {
        let owners = owners(&table(), &[terminal("t2", "term_1", 20)], 1);
        let servers = servers_by_thread(&owners, &[listen(20, 3000)], &table());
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
        let servers = servers_by_thread(
            &owners,
            &[
                listen(13, 5173),
                Listening {
                    pid: 12,
                    port: 5173,
                    all_interfaces: true,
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
        let servers = servers_by_thread(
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
}
