//! Agents never outlive a crashed daemon (ADR-021, ADR-202; Unix).
//!
//! Every agent the daemon starts is written down in a ledger file for this
//! daemon run: `<data_dir>/agent-processes/<daemon pid>-<daemon start>.json`,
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
//! - A file whose owner still runs (same pid and start time) is left alone.
//! - Otherwise each recorded agent that still runs under the same pid and
//!   start time has its group ended, and so does every process of this user
//!   that started after it and carries its marker (a job that left its
//!   group). An agent whose pid now names another process is not touched.
//! - A record is kept when one of its processes could not be ended, so the
//!   next start tries again; otherwise the file goes.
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

use serde::{Deserialize, Serialize};

use crate::host_load::kill::{AgentKiller, KillOutcome, ProcessIdentity, SystemKiller};

/// The folder under the data directory that holds one file per daemon run.
pub(crate) const DIRECTORY: &str = "agent-processes";

/// How long a startup sweep waits for the processes it ended to go.
const SWEEP_WAIT: Duration = Duration::from_secs(3);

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
            path: data_dir
                .join(DIRECTORY)
                .join(format!("{}-{}.json", owner.pid, owner.start)),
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
    let ledger = AgentLedger::new(data_dir, Process { pid: me, start });
    if !rein_harness::agent_process::set_ledger(std::sync::Arc::new(ledger)) {
        tracing::debug!("an agent ledger was already installed");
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
    let directory = data_dir.join(DIRECTORY);
    let mut report = SweepReport::default();
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return report;
    };
    let boot = boot_id();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let ledger = match std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<Ledger>(&bytes).map_err(|error| error.to_string())
            }) {
            Ok(ledger) => ledger,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "unreadable agent process ledger dropped");
                let _ = std::fs::remove_file(&path);
                continue;
            }
        };
        if let (Some(then), Some(now)) = (&ledger.boot_id, &boot)
            && then != now
        {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if ledger
            .owner
            .is_some_and(|owner| killer.identify(owner.pid) == Some(ProcessIdentity(owner.start)))
        {
            // Its daemon still runs: its agents are its own.
            continue;
        }
        let (ended, kept) = end_survivors(&ledger.agents, killer, wait);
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

/// Ends each recorded agent that still runs, and its marked jobs. Returns how
/// many processes were signalled and the records to keep.
fn end_survivors(
    agents: &[Agent],
    killer: &dyn AgentKiller,
    wait: Duration,
) -> (usize, Vec<Agent>) {
    let mut ended = 0;
    // Each agent and the processes signalled for it, to check they went.
    let mut signalled: Vec<(&Agent, Vec<Process>)> = Vec::new();
    let mut kept = Vec::new();
    for agent in agents {
        let identity = ProcessIdentity(agent.start);
        let mut processes = Vec::new();
        match killer.end_tree(agent.pid, identity) {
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
                kept.push(agent.clone());
                continue;
            }
        }
        if let Some(marker) = agent.marker.as_deref() {
            for (pid, start) in rein_harness::resources::launch::end_marked(
                marker,
                agent.start,
                rein_harness::resources::launch::Listeners::End,
            ) {
                ended += 1;
                processes.push(Process { pid, start });
            }
        }
        signalled.push((agent, processes));
    }
    let deadline = Instant::now() + wait;
    for (agent, processes) in signalled {
        let gone = processes.iter().all(|process| {
            loop {
                let running = rein_harness::resources::launch::start_time(process.pid)
                    .is_some_and(|start| start == process.start)
                    && !zombie(process.pid);
                if !running {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        if !gone {
            kept.push(agent.clone());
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

/// This boot's id: the kernel's boot time.
#[cfg(target_os = "macos")]
fn boot_id() -> Option<String> {
    let mut boot = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    let mut name = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    // SAFETY: a timeval out buffer and its exact size.
    let status = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            2,
            (&raw mut boot).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && boot.tv_sec > 0).then(|| format!("{}.{}", boot.tv_sec, boot.tv_usec))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn boot_id() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_harness::agent_process::Ledger as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    fn identity(pid: u32) -> u64 {
        SystemKiller.identify(pid).expect("identity").0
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

    /// A daemon that still runs keeps its agents; a file from an earlier
    /// boot is dropped without signalling anything.
    #[test]
    fn a_live_owner_and_an_earlier_boot_are_never_signalled() {
        let data = tempfile::tempdir().expect("tempdir");
        let mut leader = agent("");
        let me = Process {
            pid: std::process::id(),
            start: identity(std::process::id()),
        };
        let live = AgentLedger::new(data.path(), me);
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
                boot_id: Some("an-earlier-boot".into()),
                owner: Some(dead_owner()),
                agents: vec![Agent {
                    pid: leader.id(),
                    start: identity(leader.id()),
                    pgid: leader.id(),
                    marker: None,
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
    }

    /// An agent that cannot be ended keeps its record, so the next start
    /// tries again; the agents that ended drop out of it.
    #[test]
    fn a_survivor_that_cannot_be_ended_keeps_its_record() {
        struct Refusing;
        impl AgentKiller for Refusing {
            fn identify(&self, pid: u32) -> Option<ProcessIdentity> {
                SystemKiller.identify(pid)
            }
            fn end_tree(
                &self,
                pid: u32,
                _expected: ProcessIdentity,
            ) -> Result<KillOutcome, crate::host_load::kill::KillRefusal> {
                if pid == 4_000_001 {
                    Ok(KillOutcome::NotRunning)
                } else {
                    Err(crate::host_load::kill::KillRefusal::Failed("EPERM".into()))
                }
            }
        }
        let data = tempfile::tempdir().expect("tempdir");
        let path = data.path().join(DIRECTORY).join("2-2.json");
        let stuck = Agent {
            pid: 4_000_000,
            start: 1,
            pgid: 4_000_000,
            marker: None,
        };
        write_ledger(
            &path,
            &Ledger {
                boot_id: boot_id(),
                owner: Some(dead_owner()),
                agents: vec![
                    stuck.clone(),
                    Agent {
                        pid: 4_000_001,
                        start: 1,
                        pgid: 4_000_001,
                        marker: None,
                    },
                ],
            },
        )
        .expect("write");
        let report = sweep(data.path(), &Refusing, Duration::ZERO);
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
