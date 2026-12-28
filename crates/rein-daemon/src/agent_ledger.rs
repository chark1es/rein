//! Agents never outlive a crashed daemon (ADR-021, ADR-202; Unix).
//!
//! Every agent the daemon starts is written down in a ledger file for this
//! daemon run: `<data_dir>/agent-processes/<daemon pid>-<daemon start>-<run>.json`,
//! holding the machine's boot id, the daemon's own pid and start time, and
//! for each agent its pid, start time, process group and environment marker
//! (`REIN_AGENT_LAUNCH`). The file is replaced whole through a rename, so a
//! reader sees the old list or the new one, and an agent is taken off the
//! list once it has been ended.
//!
//! When a daemon starts, before any thread is restored or a cut-short turn
//! is continued (ADR-117), it goes through the files earlier runs left:
//!
//! - A file from an earlier boot is dropped: every process it names is gone.
//! - Unreadable files and incomplete identities stay for retry. A live
//!   owner keeps its agents, except for an earlier image of this daemon.
//! - Otherwise each recorded agent that still runs under the same pid and
//!   start time has its group ended, and so does every process of this user
//!   that started after it and carries its marker (a job that left its
//!   group). An agent whose pid now names another process is not touched.
//! - A record is kept when one of its processes could not be ended or the
//!   process list could not be read, so the next start tries again;
//!   otherwise the file goes. Live processes whose environment cannot be
//!   read are never signalled; once the agent is gone, they keep its record
//!   for at most [`UNREADABLE_SWEEPS`] starts.
//!
//! Ownership is never inferred from names or command lines: only the
//! recorded identities and the random marker count.
//!
//! Windows needs none of this: an agent's job object is closed with the
//! daemon and ends every process in it (`KILL_ON_JOB_CLOSE`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rein_harness::resources::launch;
use serde::{Deserialize, Serialize};

use crate::host_load::kill::{AgentKiller, KillOutcome, ProcessIdentity, SystemKiller};

/// The folder under the data directory that holds one file per daemon run.
pub(crate) const DIRECTORY: &str = "agent-processes";

/// How long a startup sweep waits for the processes it ended to go.
const SWEEP_WAIT: Duration = Duration::from_secs(3);

/// How many startup sweeps keep a record whose leader is gone while live
/// processes that cannot be read remain. A non-dumpable process (a
/// sandboxed browser renderer, `ssh-agent`) hides its environment for as
/// long as it runs, so waiting longer would keep the record for good. Such
/// processes are never signalled, only no longer waited for.
const UNREADABLE_SWEEPS: u32 = 3;

/// A process named by its pid and the OS's own start time for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    pub(crate) start: u64,
}

/// One agent a daemon started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Agent {
    pub(crate) pid: u32,
    pub(crate) start: u64,
    /// The agent's process group; it leads its own (ADR-140).
    pub(crate) pgid: u32,
    /// The launch's `REIN_AGENT_LAUNCH` value.
    #[serde(default)]
    pub(crate) marker: Option<String>,
    /// Startup sweeps that found nothing left to end but live processes
    /// whose environment could not be read (see [`UNREADABLE_SWEEPS`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) unreadable_sweeps: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// One daemon run's ledger file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ledger {
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    owner: Option<Process>,
    #[serde(default)]
    agents: Vec<Agent>,
}

/// This daemon run's ledger: what [`rein_harness::agent_process`] records
/// each agent launch in.
pub(crate) struct AgentLedger {
    path: PathBuf,
    boot_id: Option<String>,
    owner: Process,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    next: u64,
    agents: BTreeMap<u64, Agent>,
}

impl AgentLedger {
    /// This daemon run's ledger in `data_dir`; nothing is written until the
    /// first agent starts.
    pub(crate) fn new(data_dir: &Path, owner: Process) -> Self {
        Self {
            // An exec restart shares pid and start with the previous image.
            // Never overwrite its unreadable or partially swept ledger.
            path: data_dir.join(DIRECTORY).join(format!(
                "{}-{}-{}.json",
                owner.pid,
                owner.start,
                uuid::Uuid::now_v7().simple()
            )),
            boot_id: boot_id(),
            owner,
            state: Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Writes the list as it stands; an empty list removes the file.
    fn save(&self, state: &State) {
        let result = if state.agents.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        } else {
            let ledger = Ledger {
                boot_id: self.boot_id.clone(),
                owner: Some(self.owner),
                agents: state.agents.values().cloned().collect(),
            };
            write_ledger(&self.path, &ledger)
        };
        if let Err(error) = result {
            tracing::warn!(%error, "could not update the agent process ledger");
        }
    }
}

impl rein_harness::agent_process::Ledger for AgentLedger {
    fn record(&self, pid: u32, marker: &str) -> Option<u64> {
        // Without a start time a later daemon could not tell this agent from
        // a process that reused its pid, so it would never be ended anyway.
        let ProcessIdentity(start) = SystemKiller.identify(pid)?;
        let mut state = self.lock();
        let key = state.next;
        state.next += 1;
        state.agents.insert(
            key,
            Agent {
                pid,
                start,
                pgid: pid,
                marker: Some(marker.to_owned()),
                unreadable_sweeps: 0,
            },
        );
        self.save(&state);
        Some(key)
    }

    fn remove(&self, key: u64) {
        let mut state = self.lock();
        if state.agents.remove(&key).is_some() {
            self.save(&state);
        }
    }
}

impl rein_mcp::upstream::stdio::ProcessLedger for AgentLedger {
    fn record(&self, pid: u32, marker: &str) -> Option<u64> {
        rein_harness::agent_process::Ledger::record(self, pid, marker)
    }

    fn remove(&self, key: u64) {
        rein_harness::agent_process::Ledger::remove(self, key);
    }
}

/// Ends what earlier daemon runs left running, then starts this run's ledger
/// and hands it to the agent launcher. Call once, holding the data folder's
/// lock, before any thread is restored.
pub(crate) fn start(data_dir: &Path) {
    let me = std::process::id();
    let Some(ProcessIdentity(start)) = SystemKiller.identify(me) else {
        tracing::warn!("could not read the daemon's own start time; agent ledger disabled");
        return;
    };
    let report = sweep(data_dir, &SystemKiller, SWEEP_WAIT);
    if report.ended > 0 || report.kept > 0 {
        tracing::warn!(
            ended = report.ended,
            kept = report.kept,
            "ended agents a previous daemon left running"
        );
    }
    let ledger = std::sync::Arc::new(AgentLedger::new(data_dir, Process { pid: me, start }));
    if !rein_harness::agent_process::set_ledger(ledger.clone()) {
        tracing::debug!("an agent ledger was already installed");
    }
    // The hub's stdio MCP servers are recorded the same way (ADR-224).
    if !rein_mcp::upstream::stdio::set_process_ledger(ledger) {
        tracing::debug!("an MCP server ledger was already installed");
    }
}

/// What a startup sweep did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SweepReport {
    /// Recorded agents (or jobs carrying their marker) that were signalled.
    pub(crate) ended: usize,
    /// Records kept because a process could not be ended.
    pub(crate) kept: usize,
}

/// Goes through the ledger files in `data_dir` (see the module notes).
pub(crate) fn sweep(data_dir: &Path, killer: &dyn AgentKiller, wait: Duration) -> SweepReport {
    sweep_on_boot(data_dir, killer, wait, boot_id().as_deref())
}

/// A missing start time alone cannot distinguish an exit from a read error.
#[derive(PartialEq, Eq)]
enum Status {
    Running,
    Gone,
    Unknown,
}

fn status(process: Process, killer: &dyn AgentKiller) -> Status {
    let Ok(pid) = libc::pid_t::try_from(process.pid) else {
        return Status::Unknown;
    };
    if pid <= 1 || process.start == 0 {
        return Status::Unknown;
    }
    match killer.identify(process.pid) {
        Some(ProcessIdentity(start)) if start == process.start => Status::Running,
        Some(_) => Status::Gone,
        None => {
            // SAFETY: signal zero probes a positive pid without signalling it.
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                Status::Gone
            } else {
                Status::Unknown
            }
        }
    }
}

fn sweep_on_boot(
    data_dir: &Path,
    killer: &dyn AgentKiller,
    wait: Duration,
    boot: Option<&str>,
) -> SweepReport {
    let directory = data_dir.join(DIRECTORY);
    let mut report = SweepReport::default();
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return report;
    };
    let Some(now) = boot.and_then(boot_uuid) else {
        return report;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read agent ledger, keeping it for retry");
                continue;
            }
        };
        let Ok(ledger) = serde_json::from_slice::<Ledger>(&bytes) else {
            tracing::warn!(path = %path.display(), "invalid agent ledger, leaving it untouched");
            continue;
        };
        // Older macOS records contain a mutable wall-clock boot time.
        // It cannot be compared with a boot session UUID, even after reboot.
        let (Some(then), Some(owner)) =
            (ledger.boot_id.as_deref().and_then(boot_uuid), ledger.owner)
        else {
            continue;
        };
        if then != now {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        match status(owner, killer) {
            Status::Gone => {}
            // This runs under the data lock before this image records anything.
            Status::Running if owner.pid == std::process::id() => {}
            Status::Running | Status::Unknown => continue,
        }
        let (ended, kept) = end_survivors(&ledger.agents, killer, wait, |marker, since, leader| {
            launch::end_marked(marker, since, launch::Listeners::End, Some(leader))
        });
        report.ended += ended;
        report.kept += kept.len();
        let result = if kept.is_empty() {
            std::fs::remove_file(&path)
        } else {
            write_ledger(
                &path,
                &Ledger {
                    agents: kept,
                    ..ledger
                },
            )
        };
        if let Err(error) = result {
            tracing::warn!(%error, "could not update an earlier agent process ledger");
        }
    }
    report
}

/// Only the original same-user group leader can authorize a group signal.
/// end_tree rechecks the start time immediately before signalling.
fn end_leader(
    agent: &Agent,
    killer: &dyn AgentKiller,
) -> Result<KillOutcome, crate::host_load::kill::KillRefusal> {
    use crate::host_load::kill::KillRefusal;
    let leader = Process {
        pid: agent.pid,
        start: agent.start,
    };
    match status(leader, killer) {
        Status::Gone => return Ok(KillOutcome::NotRunning),
        Status::Unknown => return Err(KillRefusal::NoIdentity(agent.pid)),
        Status::Running => {}
    }
    // A daemon started from inside the dead daemon's agent group (an
    // agent's shell ran `reind serve`) must not end its own group.
    // SAFETY: a plain call about this process.
    let own_group = unsafe { libc::getpgid(0) };
    if agent.pid == std::process::id() || agent.pgid != agent.pid
        || own_group == -1
        || own_group == agent.pgid as libc::pid_t
        || !launch::owned_by_me(agent.pid)
        // SAFETY: status checked that pid is a positive pid_t.
        || unsafe { libc::getpgid(agent.pid as libc::pid_t) } != agent.pgid as libc::pid_t
    {
        return Err(KillRefusal::NoIdentity(agent.pid));
    }
    let outcome = killer.end_tree(agent.pid, ProcessIdentity(agent.start))?;
    if outcome == KillOutcome::NotRunning && status(leader, killer) != Status::Gone {
        return Err(KillRefusal::NoIdentity(agent.pid));
    }
    Ok(outcome)
}

/// Ends each recorded agent that still runs, and its marked jobs. Returns how
/// many processes were signalled and the records to keep.
fn end_survivors(
    agents: &[Agent],
    killer: &dyn AgentKiller,
    wait: Duration,
    end_jobs: impl Fn(&str, u64, u32) -> launch::Scan,
) -> (usize, Vec<Agent>) {
    let mut ended = 0;
    // Each agent and the processes signalled for it, to check they went.
    let mut signalled: Vec<(Agent, Vec<Process>)> = Vec::new();
    let mut kept = Vec::new();
    for agent in agents {
        let mut agent = agent.clone();
        let mut processes = Vec::new();
        let mut retry = false;
        let mut unreadable = Vec::new();
        match end_leader(&agent, killer) {
            Ok(KillOutcome::Ended) => {
                ended += 1;
                processes.push(Process {
                    pid: agent.pid,
                    start: agent.start,
                });
            }
            Ok(KillOutcome::NotRunning) => {}
            Err(error) => {
                tracing::warn!(pid = agent.pid, %error, "could not end an agent a previous daemon left running");
                retry = true;
            }
        }
        if let Some(marker) = agent.marker.as_deref().filter(|_| agent.start > 0) {
            let scan = end_jobs(marker, agent.start, agent.pid);
            retry |= !scan.enumerated;
            unreadable = scan.unreadable;
            for attempt in scan.attempts {
                ended += usize::from(attempt.sent);
                processes.push(Process {
                    pid: attempt.pid,
                    start: attempt.start,
                });
            }
        }
        if retry {
            // The leader or the process list is uncertain: try again with
            // no sweep counted.
            kept.push(agent);
        } else if !unreadable.is_empty() {
            agent.unreadable_sweeps += 1;
            if agent.unreadable_sweeps < UNREADABLE_SWEEPS {
                kept.push(agent);
            } else {
                // Dropped once the leader and every signalled job are
                // confirmed gone below; the unreadable ones are left alone.
                tracing::warn!(
                    pid = agent.pid,
                    unreadable = ?unreadable,
                    sweeps = agent.unreadable_sweeps,
                    "no longer waiting for processes whose environment cannot be read"
                );
                signalled.push((agent, processes));
            }
        } else {
            signalled.push((agent, processes));
        }
    }
    let deadline = Instant::now() + wait;
    for (agent, processes) in signalled {
        let gone = processes.iter().all(|process| {
            loop {
                if status(*process, killer) == Status::Gone || zombie(process.pid) {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        if !gone {
            kept.push(agent);
        }
    }
    (ended, kept)
}

/// A killed orphan is a zombie until init reaps it: it runs nothing.
fn zombie(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rfind(')')
                .is_some_and(|end| stat[end + 1..].trim_start().starts_with('Z'))
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

/// Replaces `path` with `ledger` through a rename, owner-only. Not synced to
/// disk on purpose: the file guards against a daemon crash, which keeps the
/// page cache, and after an OS crash the boot id differs and every process
/// it names is gone.
fn write_ledger(path: &Path, ledger: &Ledger) -> std::io::Result<()> {
    use std::io::Write as _;
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    create_private_dir(directory)?;
    let bytes = serde_json::to_vec(ledger).map_err(std::io::Error::other)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = directory.join(format!(".{name}.{}.tmp", uuid::Uuid::now_v7().simple()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&bytes)?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn create_private_dir(directory: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(directory)
}

/// This boot's id: processes recorded under another one are all gone.
#[cfg(target_os = "linux")]
fn boot_id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

fn boot_uuid(id: &str) -> Option<uuid::Uuid> {
    uuid::Uuid::parse_str(id).ok().filter(|id| !id.is_nil())
}

/// Unlike kern.boottime, the boot session UUID survives clock corrections.
#[cfg(target_os = "macos")]
fn boot_id() -> Option<String> {
    mac_boot_id(|name, buffer| {
        let mut size = buffer.len();
        // SAFETY: a NUL-terminated name, writable buffer and its exact size.
        let status = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0).then_some(size)
    })
}

#[cfg(any(target_os = "macos", test))]
fn mac_boot_id(read: impl FnOnce(&std::ffi::CStr, &mut [u8]) -> Option<usize>) -> Option<String> {
    let mut buffer = [0; 37]; // hyphenated UUID and terminating NUL
    let size = read(c"kern.bootsessionuuid", &mut buffer)?;
    let id = std::ffi::CStr::from_bytes_with_nul(buffer.get(..size)?).ok()?;
    Some(boot_uuid(id.to_str().ok()?)?.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn boot_id() -> Option<String> {
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rein_harness::agent_process::Ledger as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    fn identity(pid: u32) -> u64 {
        SystemKiller.identify(pid).expect("identity").0
    }

    /// Real marker scans see every process of this user. Tests that expect
    /// a complete scan share this; the one that starts a process hiding its
    /// environment takes it alone. It works within one process (`cargo test`);
    /// for nextest, the `process-scans` group in `.config/nextest.toml` does it.
    static SCANS: std::sync::RwLock<()> = std::sync::RwLock::new(());

    fn scans() -> std::sync::RwLockReadGuard<'static, ()> {
        SCANS
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A process that ran and is gone: a daemon that crashed.
    fn dead_owner() -> Process {
        let mut child = Command::new("sh")
            .args(["-c", "read _"])
            .stdin(Stdio::piped())
            .spawn()
            .expect("sh");
        let owner = Process {
            pid: child.id(),
            start: identity(child.id()),
        };
        drop(child.stdin.take());
        child.wait().expect("wait");
        owner
    }

    pub(crate) fn leave_dead_owner_ledger(data: &Path) -> PathBuf {
        let path = data.join(DIRECTORY).join("previous.json");
        write_ledger(
            &path,
            &Ledger {
                boot_id: boot_id(),
                owner: Some(dead_owner()),
                agents: vec![],
            },
        )
        .unwrap();
        path
    }

    fn marker() -> String {
        format!(
            "{:032x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
                ^ u128::from(std::process::id())
        )
    }

    /// A fake agent: `sleep 600` leading its own group, with a marker.
    fn agent(marker: &str) -> std::process::Child {
        Command::new("sleep")
            .arg("600")
            .env(rein_harness::resources::launch::ENV, marker)
            .process_group(0)
            .spawn()
            .expect("sleep")
    }

    fn gone(child: &mut std::process::Child) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child.try_wait().expect("try_wait").is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }

    fn files(data: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(data.join(DIRECTORY))
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default()
    }

    /// The daemon dies without shutting anything down; the next start ends
    /// its agent and a job that left the agent's group, and drops the file.
    #[test]
    fn a_crashed_daemons_agent_and_its_detached_job_are_ended_at_startup() {
        let _scans = scans();
        let data = tempfile::tempdir().expect("tempdir");
        let ledger = AgentLedger::new(data.path(), dead_owner());
        let marker = marker();
        let mut leader = agent(&marker);
        ledger.record(leader.id(), &marker).expect("recorded");
        // A job that left the agent's group (`setsid`), still marked.
        let mut job = agent(&marker);
        std::thread::sleep(Duration::from_millis(200));
        let file = files(data.path());
        assert_eq!(file.len(), 1, "one ledger file for the run");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file[0])
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // The crash: the ledger is never told the agent went.
        std::mem::forget(ledger);
        let report = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
        assert_eq!(report.kept, 0);
        assert!(report.ended >= 2, "{report:?}");
        assert!(gone(&mut leader), "the agent outlived its crashed daemon");
        assert!(
            gone(&mut job),
            "the detached job outlived its crashed daemon"
        );
        assert!(files(data.path()).is_empty(), "the swept file stays");
    }

    /// A record whose pid now names a later process (the start time differs)
    /// is never signalled.
    #[test]
    fn a_reused_pid_is_left_alone() {
        let data = tempfile::tempdir().expect("tempdir");
        let ledger = AgentLedger::new(data.path(), dead_owner());
        let mut stranger = agent("");
        let real = identity(stranger.id());
        ledger.lock().agents.insert(
            0,
            Agent {
                pid: stranger.id(),
                start: real.wrapping_add(1),
                pgid: stranger.id(),
                marker: None,
                unreadable_sweeps: 0,
            },
        );
        ledger.save(&ledger.lock());
        let report = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
        assert_eq!(report, SweepReport::default());
        assert!(
            stranger.try_wait().expect("try_wait").is_none(),
            "a process that is not the agent was signalled"
        );
        assert!(files(data.path()).is_empty());
        let _ = stranger.kill();
        let _ = stranger.wait();
    }

    #[test]
    fn unreadable_ledger_survives_until_a_successful_sweep() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join(DIRECTORY);
        create_private_dir(&dir).unwrap();
        let path = dir.join("old.json");
        let target = dir.join("temporarily-unavailable");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        sweep(data.path(), &SystemKiller, Duration::ZERO);
        assert!(path.is_symlink());
        write_ledger(
            &target,
            &Ledger {
                boot_id: boot_id(),
                owner: Some(dead_owner()),
                agents: vec![],
            },
        )
        .unwrap();
        sweep(data.path(), &SystemKiller, Duration::ZERO);
        assert!(!path.is_symlink());
    }

    #[test]
    fn an_exec_restart_sweeps_its_earlier_image_without_overwriting_retries() {
        let data = tempfile::tempdir().unwrap();
        let me = Process {
            pid: std::process::id(),
            start: identity(std::process::id()),
        };
        let earlier = AgentLedger::new(data.path(), me);
        let mut leader = agent("");
        earlier.record(leader.id(), "").unwrap();
        let current = AgentLedger::new(data.path(), me);
        assert_ne!(earlier.path, current.path);
        let report = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
        assert!(gone(&mut leader));
        assert_eq!(report.ended, 1);
        assert!(!earlier.path.exists());
    }

    struct RecordingKiller {
        unreadable: Option<u32>,
        calls: Mutex<Vec<u32>>,
    }

    impl AgentKiller for RecordingKiller {
        fn identify(&self, pid: u32) -> Option<ProcessIdentity> {
            if self.unreadable == Some(pid) {
                None
            } else {
                SystemKiller.identify(pid)
            }
        }

        fn end_tree(
            &self,
            pid: u32,
            _: ProcessIdentity,
        ) -> Result<KillOutcome, crate::host_load::kill::KillRefusal> {
            self.calls.lock().unwrap().push(pid);
            Err(crate::host_load::kill::KillRefusal::Failed("EPERM".into()))
        }
    }

    #[test]
    fn incomplete_identities_and_unreadable_live_owners_never_authorize_cleanup() {
        let data = tempfile::tempdir().unwrap();
        let mut leader = agent("");
        let mut owner = agent("");
        let live = Process {
            pid: owner.id(),
            start: identity(owner.id()),
        };
        let dead = dead_owner();
        let killer = RecordingKiller {
            unreadable: Some(live.pid),
            calls: Mutex::default(),
        };
        let path = data.path().join(DIRECTORY).join("old.json");
        let boot = uuid::Uuid::now_v7().to_string();
        let boot = Some(boot.as_str());
        for (then, now, owner, pgid) in [
            (Some("1700000000.123"), boot, Some(dead), leader.id()),
            (boot, Some("invalid"), Some(dead), leader.id()),
            (None, boot, Some(dead), leader.id()),
            (boot, None, Some(dead), leader.id()),
            (Some(""), Some(""), Some(dead), leader.id()),
            (boot, boot, None, leader.id()),
            (boot, boot, Some(live), leader.id()),
            (boot, boot, Some(dead), leader.id() + 1),
        ] {
            write_ledger(
                &path,
                &Ledger {
                    boot_id: then.map(String::from),
                    owner,
                    agents: vec![Agent {
                        pid: leader.id(),
                        start: identity(leader.id()),
                        pgid,
                        marker: None,
                        unreadable_sweeps: 0,
                    }],
                },
            )
            .unwrap();
            let before = std::fs::read(&path).unwrap();
            sweep_on_boot(data.path(), &killer, Duration::ZERO, now);
            assert!(killer.calls.lock().unwrap().is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        for child in [&mut leader, &mut owner] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    #[test]
    fn a_wall_clock_correction_does_not_change_the_mac_boot_session() {
        let session = uuid::Uuid::now_v7().to_string();
        let read_boot = |boot_time: &str| {
            mac_boot_id(|name, buffer| {
                let value = match name.to_bytes() {
                    b"kern.bootsessionuuid" => session.as_str(),
                    b"kern.boottime" => boot_time,
                    _ => return None,
                };
                buffer[..value.len()].copy_from_slice(value.as_bytes());
                Some(value.len() + 1)
            })
        };
        let before = read_boot("1700000000.123");
        let after = read_boot("1700003600.123");
        assert_eq!(before.as_ref(), Some(&session));
        assert_eq!(after, before);
        assert!(mac_boot_id(|_, _| None).is_none());
        assert!(mac_boot_id(|_, _| Some(0)).is_none());

        let data = tempfile::tempdir().unwrap();
        let mut leader = agent("");
        let killer = RecordingKiller {
            unreadable: None,
            calls: Mutex::default(),
        };
        let path = data.path().join(DIRECTORY).join("old.json");
        write_ledger(
            &path,
            &Ledger {
                boot_id: before,
                owner: Some(dead_owner()),
                agents: vec![Agent {
                    pid: leader.id(),
                    start: identity(leader.id()),
                    pgid: leader.id(),
                    marker: None,
                    unreadable_sweeps: 0,
                }],
            },
        )
        .unwrap();
        sweep_on_boot(data.path(), &killer, Duration::ZERO, after.as_deref());
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert_eq!(*killer.calls.lock().unwrap(), [leader.id()]);
        assert!(path.exists());
    }

    /// A daemon that still runs keeps its agents; a file from an earlier
    /// boot is dropped without signalling anything.
    #[test]
    fn a_live_owner_and_an_earlier_boot_are_never_signalled() {
        let data = tempfile::tempdir().expect("tempdir");
        let mut leader = agent("");
        let mut owner = agent("");
        let live = AgentLedger::new(
            data.path(),
            Process {
                pid: owner.id(),
                start: identity(owner.id()),
            },
        );
        live.record(leader.id(), "x").expect("recorded");
        assert_eq!(
            sweep(data.path(), &SystemKiller, SWEEP_WAIT),
            SweepReport::default()
        );
        assert!(leader.try_wait().expect("try_wait").is_none());
        assert_eq!(
            files(data.path()).len(),
            1,
            "a live owner's file was touched"
        );

        // The same record under a dead owner and another boot.
        let path = data.path().join(DIRECTORY).join("1-1.json");
        write_ledger(
            &path,
            &Ledger {
                boot_id: Some(uuid::Uuid::now_v7().to_string()),
                owner: Some(dead_owner()),
                agents: vec![Agent {
                    pid: leader.id(),
                    start: identity(leader.id()),
                    pgid: leader.id(),
                    marker: None,
                    unreadable_sweeps: 0,
                }],
            },
        )
        .expect("write");
        if boot_id().is_some() {
            sweep(data.path(), &SystemKiller, SWEEP_WAIT);
            assert!(leader.try_wait().expect("try_wait").is_none());
            assert!(!path.exists());
        }
        let _ = leader.kill();
        let _ = leader.wait();
        owner.kill().unwrap();
        owner.wait().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_incomplete_scan_keeps_the_launch_for_a_successful_retry() {
        use std::os::fd::AsRawFd as _;

        // Isolate the process-wide descriptor limit from other tests.
        const CHILD: &str = "REIN_LEDGER_EMFILE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let _scans = scans();
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "agent_ledger::tests::an_incomplete_scan_keeps_the_launch_for_a_successful_retry",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let data = tempfile::tempdir().unwrap();
        let ledger = AgentLedger::new(data.path(), dead_owner());
        let marker = marker();
        let mut leader = agent(&marker);
        ledger.record(leader.id(), &marker).unwrap();
        let mut job = agent(&marker);
        leader.kill().unwrap();
        leader.wait().unwrap();

        // Two slots: one for the ledger directory and one for reading its
        // file or opening /proc. A stat opened during enumeration hits EMFILE.
        let first = std::fs::File::open("/dev/null").unwrap();
        let second = std::fs::File::open("/dev/null").unwrap();
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: valid rlimit storage, lowering only the soft limit in this child.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            let reduced = libc::rlimit {
                rlim_cur: second.as_raw_fd() as libc::rlim_t + 1,
                ..limit
            };
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &reduced), 0);
        }
        drop((first, second));
        let failed = sweep(data.path(), &SystemKiller, Duration::ZERO);
        // SAFETY: restore descriptor availability before checking the result.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
        let retained = ledger.path.exists() && job.try_wait().unwrap().is_none();
        let retry = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
        if retry.ended == 0 {
            let _ = job.kill();
        }
        job.wait().unwrap();
        assert!(retained);
        assert_eq!(failed, SweepReport { ended: 0, kept: 1 });
        assert_eq!(retry, SweepReport { ended: 1, kept: 0 });
        assert!(!ledger.path.exists());
    }

    /// A live process of this user that hides its environment for as long
    /// as it runs, like a sandboxed browser renderer: a fork that turns off
    /// dumpability and waits. `None` when the environment stays readable
    /// (running as root).
    #[cfg(target_os = "linux")]
    struct Hidden(libc::pid_t);

    #[cfg(target_os = "linux")]
    impl Hidden {
        fn spawn() -> Option<Self> {
            // SAFETY: a plain call with no arguments.
            if unsafe { libc::geteuid() } == 0 {
                return None;
            }
            // SAFETY: the child makes only async-signal-safe system calls.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "fork");
            if pid == 0 {
                // SAFETY: plain system calls in the forked child.
                unsafe {
                    libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
                    loop {
                        libc::pause();
                    }
                }
            }
            let hidden = Self(pid);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match std::fs::read(format!("/proc/{pid}/environ")) {
                    Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                        return Some(hidden);
                    }
                    _ if Instant::now() >= deadline => return None,
                    _ => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }

        /// Not signalled: still running, not a zombie waiting to be reaped.
        fn alive(&self) -> bool {
            let mut status = 0;
            // SAFETY: our own child; WNOHANG never blocks.
            unsafe { libc::waitpid(self.0, &mut status, libc::WNOHANG) == 0 }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Hidden {
        fn drop(&mut self) {
            let mut status = 0;
            // SAFETY: our own unreaped child.
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
                libc::waitpid(self.0, &mut status, 0);
            }
        }
    }

    /// A non-dumpable process that started after a crashed daemon's agent
    /// might carry its marker but can never be read. It is never signalled,
    /// and once the agent is gone it keeps the record for a bounded number
    /// of starts only.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_unreadable_process_is_never_signalled_and_stops_keeping_the_record() {
        let _alone = SCANS
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let data = tempfile::tempdir().unwrap();
        let ledger = AgentLedger::new(data.path(), dead_owner());
        let marker = marker();
        let mut leader = agent(&marker);
        ledger.record(leader.id(), &marker).unwrap();
        let Some(hidden) = Hidden::spawn() else {
            eprintln!("the environment stays readable (root); skipped");
            leader.kill().unwrap();
            leader.wait().unwrap();
            return;
        };
        // The first start ends the agent; the hidden process stays.
        let first = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
        assert_eq!(first, SweepReport { ended: 1, kept: 1 });
        assert!(gone(&mut leader), "the agent outlived its crashed daemon");
        let read = || -> Ledger {
            serde_json::from_slice(&std::fs::read(&ledger.path).expect("kept")).expect("json")
        };
        assert_eq!(read().agents[0].unreadable_sweeps, 1);
        for count in 2..UNREADABLE_SWEEPS {
            let report = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
            assert_eq!(report, SweepReport { ended: 0, kept: 1 });
            assert_eq!(read().agents[0].unreadable_sweeps, count);
            assert!(hidden.alive(), "an unreadable process was signalled");
        }
        let last = sweep(data.path(), &SystemKiller, SWEEP_WAIT);
        assert_eq!(last, SweepReport::default());
        assert!(!ledger.path.exists(), "the record is kept for good");
        assert!(hidden.alive(), "an unreadable process was signalled");
    }

    /// A listing that failed, or a leader that cannot be identified, keeps
    /// the record without counting towards the unreadable limit.
    #[test]
    fn an_incomplete_listing_keeps_the_record_without_counting_a_sweep() {
        let gone = dead_owner();
        let record = Agent {
            pid: gone.pid,
            start: gone.start,
            pgid: gone.pid,
            marker: Some(marker()),
            unreadable_sweeps: UNREADABLE_SWEEPS - 1,
        };
        let failed = |_: &str, _: u64, _: u32| launch::Scan {
            attempts: Vec::new(),
            enumerated: false,
            unreadable: vec![u32::MAX],
        };
        let mut agents = vec![record.clone()];
        for _ in 0..UNREADABLE_SWEEPS + 2 {
            let (ended, kept) = end_survivors(&agents, &SystemKiller, Duration::ZERO, failed);
            assert_eq!(ended, 0);
            assert_eq!(kept, std::slice::from_ref(&record));
            agents = kept;
        }

        let mut leader = agent("");
        let unknown = Agent {
            pid: leader.id(),
            start: identity(leader.id()),
            pgid: leader.id(),
            marker: Some(marker()),
            unreadable_sweeps: UNREADABLE_SWEEPS - 1,
        };
        let killer = RecordingKiller {
            unreadable: Some(leader.id()),
            calls: Mutex::default(),
        };
        let (_, kept) = end_survivors(
            std::slice::from_ref(&unknown),
            &killer,
            Duration::ZERO,
            |_, _, _| launch::Scan {
                attempts: Vec::new(),
                enumerated: true,
                unreadable: vec![u32::MAX],
            },
        );
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert!(killer.calls.lock().unwrap().is_empty());
        assert_eq!(kept, [unknown]);

        // Listed in full with only unreadable processes left: counted, then
        // dropped at the limit.
        let mut agents = vec![Agent {
            unreadable_sweeps: 0,
            ..record
        }];
        for count in 1..UNREADABLE_SWEEPS {
            let (_, kept) = end_survivors(&agents, &SystemKiller, Duration::ZERO, |_, _, _| {
                launch::Scan {
                    attempts: Vec::new(),
                    enumerated: true,
                    unreadable: vec![u32::MAX],
                }
            });
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].unreadable_sweeps, count);
            agents = kept;
        }
        let (_, kept) = end_survivors(&agents, &SystemKiller, Duration::ZERO, |_, _, _| {
            launch::Scan {
                attempts: Vec::new(),
                enumerated: true,
                unreadable: vec![u32::MAX],
            }
        });
        assert!(kept.is_empty(), "{kept:?}");
    }

    /// A daemon started from inside a dead daemon's agent group never ends
    /// that group, which would end the daemon itself.
    #[test]
    fn a_daemon_inside_the_agents_group_never_ends_it() {
        // Joining another process group affects the whole test process.
        const CHILD: &str = "REIN_LEDGER_OWN_GROUP_TEST";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "agent_ledger::tests::a_daemon_inside_the_agents_group_never_ends_it",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let mut leader = agent("");
        // SAFETY: joins a group of this session, in this child process only.
        assert_eq!(unsafe { libc::setpgid(0, leader.id() as libc::pid_t) }, 0);
        let record = Agent {
            pid: leader.id(),
            start: identity(leader.id()),
            pgid: leader.id(),
            marker: None,
            unreadable_sweeps: 0,
        };
        let killer = RecordingKiller {
            unreadable: None,
            calls: Mutex::default(),
        };
        let refused = end_leader(&record, &killer);
        let (ended, kept) = end_survivors(
            std::slice::from_ref(&record),
            &killer,
            Duration::ZERO,
            |_, _, _| unreachable!("no marker"),
        );
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert!(refused.is_err(), "{refused:?}");
        assert!(killer.calls.lock().unwrap().is_empty());
        assert_eq!(ended, 0);
        assert_eq!(kept, [record]);
    }

    #[test]
    fn a_failed_marker_signal_keeps_the_launch_even_when_the_leader_is_gone() {
        let gone = dead_owner();
        let agent = Agent {
            pid: gone.pid,
            start: gone.start,
            pgid: gone.pid,
            marker: Some(marker()),
            unreadable_sweeps: 0,
        };
        let mut job = self::agent(agent.marker.as_deref().unwrap());
        let (ended, kept) = end_survivors(
            std::slice::from_ref(&agent),
            &SystemKiller,
            Duration::ZERO,
            |_, _, _| launch::Scan {
                enumerated: true,
                unreadable: Vec::new(),
                attempts: vec![launch::Attempt {
                    pid: job.id(),
                    start: identity(job.id()),
                    sent: false,
                }],
            },
        );
        job.kill().unwrap();
        job.wait().unwrap();
        assert_eq!(ended, 0);
        assert_eq!(kept, [agent]);
    }

    /// An agent that cannot be ended keeps its record, so the next start
    /// tries again; the agents that ended drop out of it.
    #[test]
    fn a_survivor_that_cannot_be_ended_keeps_its_record() {
        let data = tempfile::tempdir().expect("tempdir");
        let path = data.path().join(DIRECTORY).join("2-2.json");
        let marker = marker();
        let mut leader = agent(&marker);
        let mut job = agent(&marker);
        let stuck = Agent {
            pid: leader.id(),
            start: identity(leader.id()),
            pgid: leader.id(),
            marker: Some(marker),
            unreadable_sweeps: 0,
        };
        let exited = dead_owner();
        write_ledger(
            &path,
            &Ledger {
                boot_id: boot_id(),
                owner: Some(dead_owner()),
                agents: vec![
                    stuck.clone(),
                    Agent {
                        pid: exited.pid,
                        start: exited.start,
                        pgid: exited.pid,
                        marker: None,
                        unreadable_sweeps: 0,
                    },
                ],
            },
        )
        .expect("write");
        let killer = RecordingKiller {
            unreadable: None,
            calls: Mutex::default(),
        };
        let report = sweep(data.path(), &killer, Duration::ZERO);
        assert!(gone(&mut job), "independent jobs must still be ended");
        assert_eq!(report.ended, 1);
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert_eq!(*killer.calls.lock().unwrap(), [leader.id()]);
        assert_eq!(report.kept, 1);
        let left: Ledger =
            serde_json::from_slice(&std::fs::read(&path).expect("kept")).expect("json");
        assert_eq!(left.agents, vec![stuck]);
    }

    /// The run's file lists the agents that run now and goes once none do.
    #[test]
    fn the_file_follows_the_agents_and_goes_when_none_run() {
        let data = tempfile::tempdir().expect("tempdir");
        let me = Process {
            pid: std::process::id(),
            start: identity(std::process::id()),
        };
        let ledger = AgentLedger::new(data.path(), me);
        let mut one = agent("");
        let mut two = agent("");
        let first = ledger.record(one.id(), "a").expect("one");
        let second = ledger.record(two.id(), "b").expect("two");
        let read = || -> Ledger {
            serde_json::from_slice(&std::fs::read(&ledger.path).expect("file")).expect("json")
        };
        let saved = read();
        assert_eq!(saved.owner, Some(me));
        assert_eq!(saved.agents.len(), 2);
        assert_eq!(saved.agents[0].marker.as_deref(), Some("a"));
        ledger.remove(first);
        assert_eq!(read().agents.len(), 1);
        ledger.remove(second);
        assert!(!ledger.path.exists());
        for child in [&mut one, &mut two] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
