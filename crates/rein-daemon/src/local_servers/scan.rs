//! Which listening ports belong to which thread (ADR-158).
//!
//! Pure: the platform modules read the process table and the listening
//! sockets, and this module decides what a thread owns. A process belongs to
//! a thread when it descends from the thread's harness session or from one of
//! its terminals' shells, or when it is still in that launch's workload after
//! leaving the tree (ADR-203): a cgroup, a Windows job, the processes the
//! sampler saw, the launch's process group, or the launch's environment
//! marker. `npm run dev &` from a shell that exits at once is reparented to
//! init, so ancestry alone loses it. The harness itself is left out: its own
//! ports (OpenCode's server, a debugger) are the harness's, not something the
//! agent started. The harness is the session's process and, when that is
//! only a launcher (`cmd.exe /c opencode.cmd`, a Node bin shim, `npx`), the
//! launchers below it down to the first real program ([`harnesses`]); the
//! ports a session reports as its own are left out whichever process holds
//! them. A terminal's shell is kept, because `exec`-ing a server from the
//! prompt replaces the shell with it.
//!
//! Two kinds of listener are never a thread's server (ADR-203): a browser's
//! DevTools endpoint (`--remote-debugging-port=`, an automation browser), and
//! an MCP server the harness itself started (in the harness's own process
//! group, its direct child, or on Windows under only `cmd`/`npx`/`node`
//! launchers, with an MCP server's command line).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use rein_harness::resources::Member;
use rein_protocol::{LocalServer, LocalServerSource, ThreadId};

/// One row of the process table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessRow {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    /// The executable's short name, when the system reports it.
    pub(crate) name: Option<String>,
    /// The process group, where the system has them (not Windows).
    pub(crate) pgid: Option<u32>,
    /// When it started, in a unit that only compares within one table
    /// (Linux: clock ticks since boot; macOS: seconds since the epoch).
    pub(crate) started: Option<u64>,
    /// Its start time in the unit a stop checks (`kill::identify`) and a
    /// sampled launch records, where the table reads it exactly (Linux), so
    /// a pid reused since the table was read is never taken for it.
    pub(crate) identity: Option<u64>,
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
    /// The ports a harness session reported as its own (OpenCode's server):
    /// never the thread's servers, whichever process holds them.
    pub(crate) ports: Vec<u16>,
}

/// Most launchers followed from a session's process to its harness, or
/// from an MCP server up to its harness.
const MAX_LAUNCHERS: usize = 6;

/// A process table's short name for a program: lowercased, without its
/// folder, arguments or Windows extension (`npm exec x` → `npm`).
fn program(name: &str) -> String {
    let name = name.split_whitespace().next().unwrap_or(name);
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext))
        .map_or_else(|| name.clone(), str::to_owned)
}

/// A program that only starts another: `cmd.exe` running a `.cmd` shim, a
/// Node bin shim, `npx` and the other package runners.
fn is_launcher(name: Option<&str>) -> bool {
    name.map(program).is_some_and(|program| {
        matches!(
            program.as_str(),
            "cmd" | "node" | "npx" | "npm" | "bun" | "bunx" | "pnpm" | "pnpx" | "yarn"
        )
    })
}

/// A shell, or `cmd`: how an agent runs a command, so never a launcher's
/// target on the way down to a harness.
fn is_shell(name: Option<&str>) -> bool {
    name.map(program).is_some_and(|program| {
        matches!(
            program.as_str(),
            "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "nu" | "cmd" | "powershell" | "pwsh"
        )
    })
}

/// How long after its session's process a launcher's child may start and
/// still be the harness: a launch takes a moment, an agent's first command
/// comes later.
const LAUNCH_WINDOW_SECS: u64 = 5;

/// [`ProcessRow::started`] units in a second: clock ticks on Linux, seconds
/// on macOS (Windows rows carry no start time).
fn started_per_second() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: sysconf only reads a configuration value.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        u64::try_from(ticks)
            .ok()
            .filter(|ticks| *ticks > 0)
            .unwrap_or(100)
    }
    #[cfg(not(target_os = "linux"))]
    {
        1
    }
}

/// Each thread's harness processes: every agent root, and below one that is
/// only a launcher, each launcher's single child down to the first real
/// program (`cmd.exe` → `node` shim → `opencode`). A step is taken only to a
/// single child that is not a shell (an agent's command), on Unix only
/// within the root's process group, since an agent runs each command in a
/// group of its own, and only to a child that started within
/// [`LAUNCH_WINDOW_SECS`] of the root, since an agent's command (`bash -c
/// "npx vite"` that bash `exec`-ed into `node`) starts later.
pub(crate) fn harnesses(processes: &[ProcessRow], roots: &[Root]) -> HashMap<ThreadId, Vec<u32>> {
    let window = LAUNCH_WINDOW_SECS.saturating_mul(started_per_second());
    let rows: HashMap<u32, &ProcessRow> = processes.iter().map(|row| (row.pid, row)).collect();
    let mut children: HashMap<u32, Vec<&ProcessRow>> = HashMap::new();
    for row in processes {
        if row.pid != row.ppid {
            children.entry(row.ppid).or_default().push(row);
        }
    }
    let mut harnesses: HashMap<ThreadId, Vec<u32>> = HashMap::new();
    for root in roots
        .iter()
        .filter(|root| root.source == LocalServerSource::Agent)
    {
        let chain = harnesses.entry(root.thread_id.clone()).or_default();
        chain.push(root.pid);
        let launched = rows.get(&root.pid).and_then(|row| row.started);
        let mut current = root.pid;
        for _ in 0..MAX_LAUNCHERS {
            let Some(row) = rows.get(&current) else {
                break;
            };
            if !is_launcher(row.name.as_deref()) {
                break;
            }
            let [child] = children
                .get(&current)
                .map(Vec::as_slice)
                .unwrap_or_default()
            else {
                break;
            };
            let same_group = match (row.pgid, child.pgid) {
                (Some(group), Some(child_group)) => group == child_group,
                _ => true,
            };
            // Unknown start times (Windows) leave only the other checks.
            let in_launch = match (launched, child.started) {
                (Some(launched), Some(started)) => started <= launched.saturating_add(window),
                _ => true,
            };
            if is_shell(child.name.as_deref())
                || !same_group
                || !in_launch
                || chain.contains(&child.pid)
            {
                break;
            }
            chain.push(child.pid);
            current = child.pid;
        }
    }
    harnesses
}

/// How far up a process is followed to the MCP server that started it.
const MAX_ANCESTORS: usize = 32;

/// Bounds the walk, so a process table with a cycle in it (a recycled parent
/// id on Windows) or a fork bomb never stalls a scan.
const MAX_OWNED: usize = 20_000;

/// Who owns each process: the thread and what started it.
pub(crate) type Owners = HashMap<u32, (ThreadId, LocalServerSource)>;

/// Every process a thread owns, with the thread and what started it.
///
/// First each root's descendants by parent (terminals before agents, since a
/// terminal is the more specific answer). Then what left the tree but stayed
/// in the launch: each root's workload `members` (by root pid), and every
/// process in the process group of a root or of a process already owned.
/// Each of those brings its own descendants. A process two roots could claim
/// keeps the first answer.
///
/// `daemon_pid` is never owned: the daemon is not a dev server, and a root
/// that names it (a test harness that runs in-process) must not claim the
/// daemon's own ports. Neither is an agent root itself.
pub(crate) fn owners(
    processes: &[ProcessRow],
    roots: &[Root],
    members: &HashMap<u32, Vec<Member>>,
    daemon_pid: u32,
) -> Owners {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut groups: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in processes {
        // A process that names itself as its parent (pid 0 on some systems)
        // would loop the walk.
        if row.pid != row.ppid {
            children.entry(row.ppid).or_default().push(row.pid);
        }
        if let Some(pgid) = row.pgid.filter(|pgid| *pgid > 1 && *pgid != row.pid) {
            groups.entry(pgid).or_default().push(row.pid);
        }
    }
    let rows: HashMap<u32, &ProcessRow> = processes.iter().map(|row| (row.pid, row)).collect();
    let mut owned: Owners = HashMap::new();
    let mut seen: HashSet<u32> = HashSet::new();
    // Terminals first: a shell's pid is its own root, and a terminal is the
    // more specific answer for a process both could reach.
    let mut ordered: Vec<&Root> = roots.iter().collect();
    ordered.sort_by_key(|root| matches!(root.source, LocalServerSource::Agent));
    let ordered: Vec<&Root> = ordered
        .into_iter()
        .filter(|root| root.pid != daemon_pid && seen.insert(root.pid))
        .collect();
    let walk = |root: &Root,
                start: Vec<u32>,
                owned: &mut Owners,
                seen: &mut HashSet<u32>,
                follow_groups: bool|
     -> bool {
        let mut queue: VecDeque<u32> = start.into();
        while let Some(pid) = queue.pop_front() {
            let group = follow_groups
                .then(|| groups.get(&pid).map(Vec::as_slice))
                .flatten()
                .unwrap_or_default();
            let kids = children.get(&pid).map(Vec::as_slice).unwrap_or_default();
            for &next in kids.iter().chain(group) {
                if next == daemon_pid || !seen.insert(next) {
                    continue;
                }
                if owned.len() >= MAX_OWNED {
                    return false;
                }
                owned.insert(next, (root.thread_id.clone(), root.source.clone()));
                queue.push_back(next);
            }
        }
        true
    };
    // Pass 1: ancestry, as before.
    for root in &ordered {
        if !matches!(root.source, LocalServerSource::Agent) {
            owned.insert(root.pid, (root.thread_id.clone(), root.source.clone()));
        }
        if !walk(root, vec![root.pid], &mut owned, &mut seen, false) {
            return owned;
        }
    }
    // Pass 2: what left the tree but stayed in the launch.
    for root in &ordered {
        let mut start: Vec<u32> = vec![root.pid];
        for member in members
            .get(&root.pid)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            // A sampled member whose pid now names a later process is not
            // the launch's any more.
            let same =
                rows.get(&member.pid)
                    .is_some_and(|row| match (member.start, row.identity) {
                        (Some(sampled), Some(now)) => sampled == now,
                        _ => true,
                    });
            let member = member.pid;
            if member == daemon_pid || !same || !seen.insert(member) {
                continue;
            }
            if owned.len() >= MAX_OWNED {
                return owned;
            }
            owned.insert(member, (root.thread_id.clone(), root.source.clone()));
            start.push(member);
        }
        // Everything this root owns, so its group members come along too.
        start.extend(
            owned
                .iter()
                .filter(|(_, (thread, source))| *thread == root.thread_id && *source == root.source)
                .map(|(pid, _)| *pid),
        );
        if !walk(root, start, &mut owned, &mut seen, true) {
            return owned;
        }
    }
    owned
}

/// Processes that may have left an agent launch before the sampler saw it,
/// so their environment marker decides (ADR-203): not owned, not a root or
/// the daemon, and started no earlier than the oldest agent root. Empty when
/// a root's start time is unknown, rather than every process on the machine.
pub(crate) fn late_strangers(
    processes: &[ProcessRow],
    roots: &[Root],
    owners: &Owners,
    daemon_pid: u32,
) -> HashSet<u32> {
    let agents: HashSet<u32> = roots
        .iter()
        .filter(|root| matches!(root.source, LocalServerSource::Agent))
        .map(|root| root.pid)
        .collect();
    if agents.is_empty() {
        return HashSet::new();
    }
    let mut oldest: Option<u64> = None;
    for pid in &agents {
        match processes.iter().find(|row| row.pid == *pid) {
            Some(ProcessRow {
                started: Some(started),
                ..
            }) => oldest = Some(oldest.map_or(*started, |oldest| oldest.min(*started))),
            // A root that is gone claims nothing; one with no start time
            // could make every process a candidate.
            Some(_) => return HashSet::new(),
            None => {}
        }
    }
    let Some(oldest) = oldest else {
        return HashSet::new();
    };
    processes
        .iter()
        .filter(|row| {
            row.pid > 1
                && row.pid != daemon_pid
                && !agents.contains(&row.pid)
                && !owners.contains_key(&row.pid)
                && row.started.is_some_and(|started| started >= oldest)
        })
        .map(|row| row.pid)
        .take(MAX_OWNED)
        .collect()
}

/// A browser's DevTools endpoint: an automation browser, never a dev server.
const DEVTOOLS_ARGUMENT: &str = "--remote-debugging-port=";

/// Whether a command line names an MCP server: a program, script, package
/// or package folder called `mcp`, `mcp-…`, `…-mcp` or `…mcp-server…`
/// (`mcp-remote`, `@playwright/mcp@latest`, `colab-mcp`,
/// `mcp-server-fetch`), or one from `@modelcontextprotocol/`.
pub(crate) fn names_mcp_server(command: &str) -> bool {
    command.split_whitespace().any(|token| {
        let token = token
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        token.split(['/', '\\']).any(|part| {
            if part == "@modelcontextprotocol" {
                return true;
            }
            // `name@version`, then a script or binary extension.
            let part = part.split('@').next().unwrap_or(part);
            let part = [".exe", ".cmd", ".js", ".mjs", ".cjs", ".py"]
                .iter()
                .find_map(|ext| part.strip_suffix(ext))
                .unwrap_or(part);
            part == "mcp"
                || part.starts_with("mcp-")
                || part.starts_with("mcp_")
                || part.ends_with("-mcp")
                || part.ends_with("_mcp")
                || part.contains("mcp-server")
        })
    })
}

/// Whether `row` was started by one of `harnesses` through launchers only
/// (`cmd /c npx …` on Windows: harness → `cmd` → `node` → the server).
fn launched_by(row: &ProcessRow, harnesses: &[u32], rows: &HashMap<u32, &ProcessRow>) -> bool {
    let mut parent = row.ppid;
    for _ in 0..MAX_LAUNCHERS {
        let Some(launcher) = rows.get(&parent) else {
            return false;
        };
        if !is_launcher(launcher.name.as_deref()) || launcher.pid == launcher.ppid {
            return false;
        }
        if harnesses.contains(&launcher.ppid) {
            return true;
        }
        parent = launcher.ppid;
    }
    false
}

/// The listening processes a thread does not own as servers (ADR-203):
/// DevTools endpoints, and MCP servers its harness started. An MCP server
/// counts as the harness's when it is in the harness's own process group
/// (agents run each command in a group of its own, so a dev server the agent
/// started is not), is the harness's direct child, or, where there are no
/// groups (Windows), was started through `cmd`/`npx`/`node` launchers only;
/// and its command line names an MCP server. `harnesses` is [`harnesses`];
/// `commands` holds the command lines of the listening processes the system
/// would show.
pub(crate) fn helpers(
    processes: &[ProcessRow],
    harnesses: &HashMap<ThreadId, Vec<u32>>,
    owners: &Owners,
    commands: &HashMap<u32, String>,
) -> HashSet<u32> {
    let rows: HashMap<u32, &ProcessRow> = processes.iter().map(|row| (row.pid, row)).collect();
    let agents = harnesses;
    commands
        .iter()
        .filter(|(pid, command)| {
            if command.contains(DEVTOOLS_ARGUMENT) {
                return true;
            }
            let Some((thread, LocalServerSource::Agent)) = owners.get(pid) else {
                return false;
            };
            let Some(row) = rows.get(pid) else {
                return false;
            };
            let harness_own = agents.get(thread).is_some_and(|harnesses| {
                harnesses
                    .iter()
                    .any(|harness| row.pgid == Some(*harness) || row.ppid == *harness)
                    || (row.pgid.is_none() && launched_by(row, harnesses, &rows))
            });
            harness_own && names_mcp_server(command)
        })
        .map(|(pid, _)| *pid)
        .collect()
}

/// Which threads still have something of their own running (ADR-250), out of
/// the processes `owners` gives them: a command their agent started, even one
/// that left the harness's tree, or an open terminal.
///
/// What only belongs to the harness does not count, or every thread with a
/// live session would: the harness itself, the plain programs in its own
/// process group, and the MCP servers it started with what those started.
/// Agents run each command in a group of its own, so a direct child outside
/// the harness's group is taken for an MCP server only when it names one, is
/// no shell, and started as the harness did. In doubt it is a command: the
/// answer decides whether a folder may be deleted.
///
/// `commands` holds the command line of every owned process that still runs.
/// One that is missing has ended (or is a zombie), except on Windows, which
/// does not show every process's.
pub(crate) fn at_work(
    processes: &[ProcessRow],
    harnesses: &HashMap<ThreadId, Vec<u32>>,
    owners: &Owners,
    commands: &HashMap<u32, String>,
) -> HashSet<ThreadId> {
    let window = LAUNCH_WINDOW_SECS.saturating_mul(started_per_second());
    let rows: HashMap<u32, &ProcessRow> = processes.iter().map(|row| (row.pid, row)).collect();
    let is_mcp_server = |row: &ProcessRow, harness: &[u32]| {
        if !commands
            .get(&row.pid)
            .is_some_and(|command| names_mcp_server(command))
        {
            return false;
        }
        if row.pgid.is_some_and(|group| harness.contains(&group)) {
            return true;
        }
        let launched = harness
            .first()
            .and_then(|root| rows.get(root))
            .and_then(|root| root.started);
        let as_it_started = match (launched, row.started) {
            (Some(launched), Some(started)) => started <= launched.saturating_add(window),
            _ => true,
        };
        !is_shell(row.name.as_deref())
            && as_it_started
            && (harness.contains(&row.ppid)
                || (row.pgid.is_none() && launched_by(row, harness, &rows)))
    };
    owners
        .iter()
        .filter(|(pid, (thread, source))| {
            let Some(row) = rows.get(pid) else {
                return false;
            };
            match commands.get(pid) {
                // `ps` shows a zombie as `<defunct>` or its name in brackets.
                Some(command)
                    if command.contains("<defunct>")
                        || (command.starts_with('(') && command.ends_with(')')) =>
                {
                    return false;
                }
                Some(_) => {}
                None if cfg!(windows) => {}
                None => return false,
            }
            if !matches!(source, LocalServerSource::Agent) {
                return true;
            }
            let harness = harnesses.get(thread).map(Vec::as_slice).unwrap_or_default();
            // Windows gives a program without a window a console host.
            if harness.contains(pid)
                || row.name.as_deref().map(program).as_deref() == Some("conhost")
            {
                return false;
            }
            let mut current = *row;
            for _ in 0..MAX_ANCESTORS {
                if is_mcp_server(current, harness) {
                    return false;
                }
                match rows.get(&current.ppid) {
                    Some(parent)
                        if owners.contains_key(&parent.pid) && parent.pid != current.pid =>
                    {
                        current = *parent;
                    }
                    _ => break,
                }
            }
            is_shell(row.name.as_deref()) || !row.pgid.is_some_and(|group| harness.contains(&group))
        })
        .map(|(_, (thread, _))| thread.clone())
        .collect()
}

/// What one scan found: each thread's servers, and the loopback addresses
/// each of its ports can be dialled on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) servers: HashMap<ThreadId, Vec<LocalServer>>,
    /// The addresses a tunnel to `(thread, port)` may dial: only those a
    /// socket of that thread listens on, exact loopback binds first.
    pub(crate) endpoints: HashMap<(ThreadId, u16), Vec<SocketAddr>>,
    /// Each thread's harness's own ports, left out of its servers: what the
    /// session reported, and what a harness process (a launcher's target)
    /// listens on. A stop of one is refused.
    pub(crate) harness_ports: HashMap<ThreadId, BTreeSet<u16>>,
    /// Every thread's harness processes ([`harnesses`]): never signalled.
    pub(crate) harness_pids: BTreeSet<u32>,
    /// Each listed process's start time as the scan saw it, in the unit a
    /// stop checks, so a stop never signals a later process that reused the
    /// pid. A process the scan could not identify is missing.
    pub(crate) identities: HashMap<u32, u64>,
}

impl Found {
    /// Whether `port` is `thread_id`'s harness's own.
    pub(crate) fn harness_port(&self, thread_id: &ThreadId, port: u16) -> bool {
        self.harness_ports
            .get(thread_id)
            .is_some_and(|ports| ports.contains(&port))
    }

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
        ..Found::default()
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
            ..ProcessRow::default()
        }
    }

    fn owners(processes: &[ProcessRow], roots: &[Root], daemon_pid: u32) -> Owners {
        super::owners(processes, roots, &HashMap::new(), daemon_pid)
    }

    fn agent(thread: &str, pid: u32) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            pid,
            source: LocalServerSource::Agent,
            ports: Vec::new(),
        }
    }

    /// Members as a cgroup or a job lists them: no start times.
    fn kernel(pids: &[u32]) -> Vec<Member> {
        pids.iter()
            .map(|pid| Member {
                pid: *pid,
                start: None,
            })
            .collect()
    }

    fn terminal(thread: &str, terminal: &str, pid: u32) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            pid,
            source: LocalServerSource::Terminal {
                terminal_id: TerminalId::new(terminal),
            },
            ports: Vec::new(),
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
    fn a_workload_member_that_left_the_tree_is_owned_with_its_children() {
        // vite (40) was reparented to init when its shell exited; its worker
        // (41) is still its child. postgres (30) is nobody's.
        let mut table = table();
        table.extend([row(40, 1, "node"), row(41, 40, "esbuild")]);
        let members = HashMap::from([(10, kernel(&[10, 11, 12, 40])), (99, kernel(&[30]))]);
        let owners = super::owners(&table, &[agent("t1", 10)], &members, 1);
        assert_eq!(owners[&40].0, ThreadId::new("t1"));
        assert_eq!(owners[&41].0, ThreadId::new("t1"));
        assert!(!owners.contains_key(&30), "another leader's members");
        assert!(!owners.contains_key(&10), "the harness itself");
    }

    #[test]
    fn a_process_in_the_harness_s_group_is_owned_after_its_parent_died() {
        // `cmd &` from a shell that did not start a group of its own: the
        // shell exited and the server (50) kept the harness's group.
        let mut table = table();
        table.push(ProcessRow {
            pgid: Some(10),
            ..row(50, 1, "python3")
        });
        // Another group's process under init is not.
        table.push(ProcessRow {
            pgid: Some(51),
            ..row(51, 1, "nginx")
        });
        let owners = owners(&table, &[agent("t1", 10)], 1);
        assert_eq!(owners[&50].0, ThreadId::new("t1"));
        assert!(!owners.contains_key(&51));
    }

    #[test]
    fn a_terminal_keeps_what_both_could_claim() {
        let members = HashMap::from([(10, kernel(&[10, 21]))]);
        let roots = [agent("t1", 10), terminal("t2", "term_1", 20)];
        let owners = super::owners(&table(), &roots, &members, 1);
        assert_eq!(owners[&21].0, ThreadId::new("t2"));
    }

    #[test]
    fn strangers_are_only_processes_started_after_an_agent() {
        let started = |pid: u32, ppid: u32, at: Option<u64>| ProcessRow {
            started: at,
            ..row(pid, ppid, "x")
        };
        let table = vec![
            started(1, 0, Some(0)),
            started(10, 1, Some(100)),
            started(11, 10, Some(110)),
            started(30, 1, Some(50)),
            started(40, 1, Some(120)),
        ];
        let roots = [agent("t1", 10)];
        let owners = owners(&table, &roots, 1);
        let strangers = late_strangers(&table, &roots, &owners, 1);
        assert_eq!(strangers, HashSet::from([40]));
        // A root without a start time makes nobody a stranger.
        let mut unknown = table.clone();
        unknown[1].started = None;
        assert!(late_strangers(&unknown, &roots, &owners, 1).is_empty());
        // Terminals bring no strangers: their shells carry no marker.
        assert!(late_strangers(&table, &[terminal("t1", "term_1", 10)], &owners, 1).is_empty());
    }

    #[test]
    fn mcp_server_command_lines_are_recognised() {
        for command in [
            "npx -y mcp-remote http://127.0.0.1:4700/mcp",
            "node /usr/lib/node_modules/@playwright/mcp/cli.js",
            "npx @playwright/mcp@latest",
            "uvx mcp-server-fetch",
            "/home/me/.local/bin/colab-mcp --port 0",
            "node C:\\npm\\node_modules\\@modelcontextprotocol\\server-filesystem\\dist\\index.js",
            "python -m my_mcp",
        ] {
            assert!(names_mcp_server(command), "{command}");
        }
        for command in [
            "node node_modules/.bin/vite",
            "python3 -m http.server 8000",
            "npm run dev",
            "rails server -p 3000",
        ] {
            assert!(!names_mcp_server(command), "{command}");
        }
    }

    #[test]
    fn helpers_are_devtools_and_the_harness_s_own_mcp_servers() {
        let mut table = table();
        table.extend([
            ProcessRow {
                pgid: Some(10),
                ..row(60, 10, "node")
            },
            ProcessRow {
                pgid: Some(61),
                ..row(61, 11, "node")
            },
            ProcessRow {
                pgid: Some(62),
                ..row(62, 11, "chrome")
            },
        ]);
        let roots = [agent("t1", 10)];
        let owners = owners(&table, &roots, 1);
        let commands = HashMap::from([
            (60, "npx -y mcp-remote http://127.0.0.1:1/mcp".to_owned()),
            // An MCP server the agent's shell started on purpose is a server
            // the person asked for: not the harness's.
            (61, "npx @playwright/mcp --port 8931".to_owned()),
            (62, "chrome --remote-debugging-port=9222".to_owned()),
            (12, "node vite".to_owned()),
        ]);
        let helpers = helpers(&table, &harnesses(&table, &roots), &owners, &commands);
        assert_eq!(helpers, HashSet::from([60, 62]));
    }

    #[test]
    fn a_sampled_member_whose_pid_was_reused_is_not_owned() {
        let mut table = table();
        table.push(ProcessRow {
            identity: Some(500),
            ..row(40, 1, "node")
        });
        let sampled = |start| {
            HashMap::from([(
                10,
                vec![Member {
                    pid: 40,
                    start: Some(start),
                }],
            )])
        };
        let roots = [agent("t1", 10)];
        assert!(super::owners(&table, &roots, &sampled(500), 1).contains_key(&40));
        assert!(!super::owners(&table, &roots, &sampled(400), 1).contains_key(&40));
    }

    /// `opencode.cmd` on Windows: Rust runs `cmd.exe /c`, whose `node` shim
    /// starts `opencode`, which serves. All three are the harness.
    fn launcher_table() -> Vec<ProcessRow> {
        vec![
            row(1, 0, "reind.exe"),
            row(10, 1, "cmd.exe"),
            row(11, 10, "node.exe"),
            row(12, 11, "opencode.exe"),
            // What the agent ran: a shell and the dev server under it.
            row(13, 12, "powershell.exe"),
            row(14, 13, "node.exe"),
        ]
    }

    #[test]
    fn a_harness_behind_launchers_is_the_harness_down_to_the_real_program() {
        let launched = launcher_table();
        let roots = [agent("t1", 10)];
        let harnesses = harnesses(&launched, &roots);
        assert_eq!(harnesses[&ThreadId::new("t1")], [10, 11, 12]);
        // A real program at the root is the harness alone.
        assert_eq!(harnesses_of(&table(), &[agent("t1", 10)]), [10]);
        // A launcher with two children, or whose child is a shell, stops it.
        let mut two = launcher_table();
        two.push(row(15, 10, "conhost.exe"));
        assert_eq!(harnesses_of(&two, &roots), [10]);
        let shell = vec![row(10, 1, "node"), row(11, 10, "bash"), row(12, 11, "vite")];
        assert_eq!(harnesses_of(&shell, &roots), [10]);
        // On Unix a step stays in the root's group: an agent's command runs
        // in a group of its own.
        let grouped = vec![
            ProcessRow {
                pgid: Some(10),
                ..row(10, 1, "node")
            },
            ProcessRow {
                pgid: Some(11),
                ..row(11, 10, "python3")
            },
        ];
        assert_eq!(harnesses_of(&grouped, &roots), [10]);
        let shim = vec![
            ProcessRow {
                pgid: Some(10),
                ..row(10, 1, "node")
            },
            ProcessRow {
                pgid: Some(10),
                ..row(11, 10, "opencode")
            },
        ];
        assert_eq!(harnesses_of(&shim, &roots), [10, 11]);
    }

    /// A Node harness whose one child is the agent's own `bash -c "npx
    /// vite"` in its group, which bash `exec`-ed into `node`: started well
    /// after the harness, so it is the agent's server, not the harness.
    #[test]
    fn a_launcher_s_child_that_started_after_the_launch_is_not_the_harness() {
        let second = started_per_second();
        let at = |pid: u32, ppid: u32, name: &str, started: u64| ProcessRow {
            pgid: Some(10),
            started: Some(started),
            ..row(pid, ppid, name)
        };
        let roots = [agent("t1", 10)];
        let launch = 1_000 * second;
        // The shim's own program starts with it: the harness.
        let shim = vec![
            at(10, 1, "node", launch),
            at(11, 10, "opencode", launch + second),
        ];
        assert_eq!(harnesses_of(&shim, &roots), [10, 11]);
        // Just inside the window still counts as the launch.
        let slow = vec![
            at(10, 1, "node", launch),
            at(11, 10, "opencode", launch + LAUNCH_WINDOW_SECS * second),
        ];
        assert_eq!(harnesses_of(&slow, &roots), [10, 11]);
        // The agent's command a minute in is not.
        let agent_command = vec![
            at(10, 1, "node", launch),
            at(11, 10, "node", launch + 60 * second),
        ];
        assert_eq!(harnesses_of(&agent_command, &roots), [10]);
        // A later launcher step is measured from the root too.
        let chain = vec![
            at(10, 1, "npx", launch),
            at(11, 10, "node", launch + second),
            at(12, 11, "node", launch + 60 * second),
        ];
        assert_eq!(harnesses_of(&chain, &roots), [10, 11]);
    }

    fn harnesses_of(table: &[ProcessRow], roots: &[Root]) -> Vec<u32> {
        harnesses(table, roots)
            .remove(&ThreadId::new("t1"))
            .unwrap_or_default()
    }

    #[test]
    fn program_names_lose_their_folder_extension_and_arguments() {
        assert_eq!(program("C:\\Windows\\System32\\cmd.exe"), "cmd");
        assert_eq!(program("npm exec @zed/agent"), "npm");
        assert_eq!(program("NODE.EXE"), "node");
        assert!(is_launcher(Some("npx.cmd")));
        assert!(!is_launcher(Some("opencode.exe")));
        assert!(is_shell(Some("pwsh.exe")));
    }

    /// Claude on Windows starts a stdio MCP server as `cmd /c npx …`: the
    /// listening `node` is the harness's grandchild or further down.
    #[test]
    fn a_windows_mcp_server_under_launchers_is_the_harness_s() {
        let table = vec![
            row(1, 0, "reind.exe"),
            row(10, 1, "claude.exe"),
            row(20, 10, "cmd.exe"),
            row(21, 20, "node.exe"),
            row(22, 21, "cmd.exe"),
            row(23, 22, "node.exe"),
            // An MCP server the agent's shell started on purpose.
            row(30, 10, "bash.exe"),
            row(31, 30, "node.exe"),
        ];
        let roots = [agent("t1", 10)];
        let owners = owners(&table, &roots, 1);
        let commands = HashMap::from([
            (23, "node mcp-remote http://127.0.0.1:1/mcp".to_owned()),
            (31, "node @playwright/mcp --port 8931".to_owned()),
        ]);
        let helpers = helpers(&table, &harnesses(&table, &roots), &owners, &commands);
        assert_eq!(helpers, HashSet::from([23]));
        // Where there are groups, the group decides, not the launchers.
        let grouped: Vec<ProcessRow> = table
            .iter()
            .map(|row| ProcessRow {
                pgid: Some(row.pid),
                ..row.clone()
            })
            .collect();
        let helpers = helpers_for(&grouped, &roots, &commands);
        assert!(helpers.is_empty(), "{helpers:?}");
    }

    fn helpers_for(
        table: &[ProcessRow],
        roots: &[Root],
        commands: &HashMap<u32, String>,
    ) -> HashSet<u32> {
        let owners = owners(table, roots, 1);
        helpers(table, &harnesses(table, roots), &owners, commands)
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
