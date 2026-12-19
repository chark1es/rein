//! Workload limits. The daemon itself never joins a workload. A family owns
//! the combined budget for a thread, its terminals and delegated sessions.
//! Each launch gets a separate lifetime so a restart cannot kill a sibling.
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

#[cfg(unix)]
mod fallback;
#[cfg(unix)]
pub mod launch;
pub mod process_job;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as platform;
#[cfg(unix)]
pub use unix::{CpuCapacity, CpuQuota, Memory, memory};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

const MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    // Thousandths of one logical CPU, including fractional single-core hosts.
    cpu: u64,
    bytes: u64,
}

#[derive(Clone, Copy, Debug)]
struct Budget {
    host: Limits,
    device: Limits,
    family: Limits,
}

impl Budget {
    fn new(host: Limits) -> Self {
        // Keep the per-thread ceilings independent of the shared allowance.
        Self {
            host,
            device: Limits {
                cpu: host.cpu * 4 / 5,
                bytes: host.bytes * 4 / 5,
            },
            family: Limits {
                cpu: host.cpu / 2,
                bytes: host.bytes * 2 / 5,
            },
        }
    }

    fn margin(&self) -> u64 {
        (self.host.bytes / 8).min(2048 * MIB)
    }

    fn admit(&self, available: u64) -> io::Result<()> {
        // Leave a launch margin even when other applications are busy.
        let margin = self.margin();
        if available < margin {
            tracing::warn!(target: "rein_daemon::resources", available, margin, "workload launch deferred for low memory");
            return Err(io::Error::other(
                "Rein has paused new work because this computer is low on memory. Free memory and retry the message",
            ));
        }
        Ok(())
    }
}

struct Family {
    id: String,
    group: platform::Group,
}

#[derive(Default)]
struct Live {
    families: HashMap<String, Weak<Family>>,
    trees: Vec<Weak<Tree>>,
    closed: bool,
}

struct Device {
    /// Follows the machine: see [`Device::follow`].
    budget: Mutex<Budget>,
    /// A rewrite failed part way: some limits may already be the new ones,
    /// so the next look rewrites them all even if the machine is back to
    /// the size `budget` was built from.
    stale: std::sync::atomic::AtomicBool,
    group: platform::Group,
    live: Mutex<Live>,
}

/// Whether the machine changed enough to rebuild the budget: any change in
/// CPUs, or memory by more than 1/64 (a resize, not a few pages the kernel
/// reserved or a Windows commit limit that grew with its page file).
fn moved(old: Limits, new: Limits) -> bool {
    old.cpu != new.cpu || old.bytes.abs_diff(new.bytes) > old.bytes / 64
}

/// How often the monitor re-reads the machine's memory and CPUs, in its
/// one-second ticks.
const FOLLOW_TICKS: u64 = 60;

impl Device {
    fn budget(&self) -> Budget {
        *lock(&self.budget)
    }

    /// Rebuilds the budget when the machine's memory or CPUs changed since it
    /// was computed (a VM or container resized live, Hyper-V dynamic memory,
    /// a WSL restart with another size), and rewrites the device's and every
    /// live family's limits to match. Stale limits either throttle agents
    /// with memory free, or sit above what exists, so the kernel's own OOM
    /// killer acts before rein's limit can.
    ///
    /// `host` is an error when any figure behind it could not be read: a
    /// guess must never shrink a workload's limits, so the budget stays.
    ///
    /// Callers hold `live`, so one rewrite runs at a time. Only a complete
    /// rewrite is recorded; a failed one marks the limits stale, and the next
    /// look rewrites them whatever size the machine is then.
    fn follow(&self, live: &Live, host: io::Result<Limits>) {
        let Ok(host) = host else { return };
        let old = self.budget();
        if !moved(old.host, host) && !self.stale.load(Ordering::Acquire) {
            return;
        }
        let new = Budget::new(host);
        let mut result = self.group.set_limits(new.device, new.host);
        for family in live.families.values().filter_map(Weak::upgrade) {
            if let Err(error) = family.group.set_limits(new.family, new.device) {
                result = Err(error);
            }
        }
        match result {
            Ok(()) => {
                *lock(&self.budget) = new;
                self.stale.store(false, Ordering::Release);
                tracing::info!(target: "rein_daemon::resources",
                    old = ?old.host, new = ?host, "workload budgets follow a change in memory or CPUs");
            }
            Err(error) => {
                self.stale.store(true, Ordering::Release);
                tracing::warn!(target: "rein_daemon::resources",
                    %error, "could not apply new workload budgets; retrying later");
            }
        }
    }
}

static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
type Reporter = Box<dyn Fn(&str, &'static str) + Send + Sync>;
static REPORTER: OnceLock<Reporter> = OnceLock::new();

/// Install a non-blocking sink for resource events in the production daemon.
pub fn on_limit(report: impl Fn(&str, &'static str) + Send + Sync + 'static) {
    let _ = REPORTER.set(Box::new(report));
}

static DEVICE: OnceLock<io::Result<Device>> = OnceLock::new();

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn device() -> io::Result<&'static Device> {
    DEVICE
        .get_or_init(|| {
            let budget = Budget::new(platform::initial_capacity()?);
            let group = platform::Group::device(budget)?;
            tracing::info!(target: "rein_daemon::resources",
                ?budget,
                backend = group.backend(),
                "workload budgets enabled"
            );
            std::thread::Builder::new()
                .name("rein-resources".into())
                .spawn(monitor)?;
            Ok(Device {
                budget: Mutex::new(budget),
                stale: std::sync::atomic::AtomicBool::new(false),
                group,
                live: Mutex::default(),
            })
        })
        .as_ref()
        .map_err(|error| {
            io::Error::other(format!(
                "Rein cannot establish workload limits on this computer: {error}"
            ))
        })
}

/// Initialise before the daemon starts helpers, while a delegated service
/// cgroup still contains only reind. Failure must not take down the API.
pub fn initialize() {
    if let Err(error) = device() {
        tracing::error!(target: "rein_daemon::resources", %error, "workload launches disabled");
    }
}

/// Agent starts can wait for short bursts. Persistent CPU load still
/// permits lower-priority work, while a memory shortage needs a retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Start,
    Wait,
    LowMemory,
}

#[derive(Default)]
pub struct Pressure {
    cpu_busy: bool,
    low_memory: bool,
}

impl Pressure {
    pub fn admission(&self, waited: Duration) -> Admission {
        if (self.cpu_busy || self.low_memory) && waited < Duration::from_secs(15) {
            Admission::Wait
        } else if self.low_memory {
            Admission::LowMemory
        } else {
            Admission::Start
        }
    }
}

/// A permanent backend error is reported by prepare, never queued forever.
pub fn session_pressure() -> Pressure {
    let Some(Ok(device)) = DEVICE.get() else {
        return Pressure::default();
    };
    let budget = device.budget();
    Pressure {
        cpu_busy: BUSY.load(Ordering::Acquire),
        low_memory: device.group.pressure(budget)
            || platform::available().is_some_and(|available| available < budget.margin()),
    }
}

/// Close admission and end any trees whose async supervisors are still alive.
pub fn shutdown() {
    if let Some(Ok(device)) = DEVICE.get() {
        let trees = {
            let mut live = lock(&device.live);
            live.closed = true;
            std::mem::take(&mut live.trees)
        };
        for tree in trees.into_iter().filter_map(|tree| tree.upgrade()) {
            tree.end();
        }
        device.group.end();
    }
}

/// One process in a launch's workload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub pid: u32,
    /// Its start time as the sampler saw it, in [`launch::start_time`]'s
    /// unit, so a reader can tell a pid reused since the sample from the
    /// process it was. `None` for a kernel group's member (a cgroup, a
    /// Windows job), which the kernel drops the moment it exits.
    pub start: Option<u64>,
}

/// The live launches whose leaders are `leaders`, each with the processes
/// in its workload now (see [`Tree::members`]). A leader with no live launch
/// is left out.
pub fn members_by_leader(leaders: &[u32]) -> HashMap<u32, Vec<Member>> {
    live_trees()
        .into_iter()
        .filter_map(|tree| {
            let leader = tree.pid.load(Ordering::Acquire);
            (leader != 0 && leaders.contains(&leader)).then(|| (leader, tree.members()))
        })
        .collect()
}

/// The leader of the live sampled launch whose environment marker `pid`
/// carries (ADR-202): a job that left the launch's process tree before the
/// sampler saw it, such as `npm run dev &` from a shell that exited at once.
/// `None` when `pid` carries no live launch's marker, runs as another user,
/// started before that launch's leader, or its environment cannot be read.
/// Kernel groups (a cgroup, a Windows job) list such jobs in
/// [`Tree::members`] already.
pub fn marked_leader(pid: u32) -> Option<u32> {
    #[cfg(unix)]
    {
        let marked: Vec<(u32, String, u64)> = live_trees()
            .into_iter()
            .filter(|tree| tree.group.sampled())
            .filter_map(|tree| {
                let leader = tree.pid.load(Ordering::Acquire);
                let tracked = lock(&tree.tracked);
                let (marker, since) = tracked.marker()?;
                (leader != 0).then(|| (leader, marker.to_owned(), since))
            })
            .collect();
        let since = marked.iter().map(|(_, _, since)| *since).min()?;
        let carried = launch::marker_of(pid, since)?;
        let start = launch::start_time(pid)?;
        marked
            .into_iter()
            .find(|(_, marker, since)| *marker == carried && start >= *since)
            .map(|(leader, _, _)| leader)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Whether launches are tracked by sampling (macOS, or Linux without a
/// delegated cgroup), so a job can leave a launch before it is seen and only
/// [`marked_leader`] finds it.
pub fn sampled() -> bool {
    #[cfg(unix)]
    {
        matches!(DEVICE.get(), Some(Ok(device)) if device.group.sampled())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Every launch that has started and not ended.
fn live_trees() -> Vec<Arc<Tree>> {
    let Some(Ok(device)) = DEVICE.get() else {
        return Vec::new();
    };
    let live = lock(&device.live);
    live.trees
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|tree| !tree.stopped.load(Ordering::Acquire))
        .collect()
}

/// One launch. A guard must live until its leader is reaped.
pub struct Tree {
    group: platform::Group,
    family: Arc<Family>,
    #[cfg(unix)]
    tracked: Mutex<fallback::Tracked>,
    pid: std::sync::atomic::AtomicU32,
    stopped: std::sync::atomic::AtomicBool,
    reason: OnceLock<&'static str>,
    #[cfg(unix)]
    oom_kills: std::sync::atomic::AtomicU64,
    #[cfg(windows)]
    last_notice: Mutex<Option<std::time::Instant>>,
}

use std::sync::atomic::Ordering;

impl Tree {
    /// Acquire a leaf before starting a process. The identifiers used by
    /// the OS are generated locally, never derived from a thread's text.
    pub fn prepare(id: &str) -> io::Result<Arc<Self>> {
        let device = device()?;
        let mut live = lock(&device.live);
        if live.closed {
            return Err(io::Error::other("Rein is shutting down"));
        }
        live.families.retain(|_, family| family.strong_count() > 0);
        live.trees.retain(|tree| tree.strong_count() > 0);
        device.follow(&live, platform::capacity());
        let budget = device.budget();
        // CPU pressure delays new sessions only. In particular, keep a
        // terminal available to investigate or cancel a busy command.
        if device.group.pressure(budget) {
            return Err(io::Error::other(
                "Rein is near its memory budget. Close other workloads and retry",
            ));
        }
        if let Some(available) = platform::available() {
            budget.admit(available)?;
        }
        let family = match live.families.get(id).and_then(Weak::upgrade) {
            Some(existing) => existing,
            None => {
                let family = Arc::new(Family {
                    id: id.to_owned(),
                    group: device.group.family(budget)?,
                });
                live.families.insert(id.to_owned(), Arc::downgrade(&family));
                family
            }
        };
        let tree = Arc::new(Self {
            group: family.group.leaf()?,
            family,
            #[cfg(unix)]
            tracked: Mutex::default(),
            pid: 0.into(),
            stopped: false.into(),
            reason: OnceLock::new(),
            #[cfg(unix)]
            oom_kills: 0.into(),
            #[cfg(windows)]
            last_notice: Mutex::new(None),
        });
        live.trees.push(Arc::downgrade(&tree));
        Ok(tree)
    }

    /// Bound build/test pools as well as enforcing the OS budgets. These
    /// hints reduce contention and peak allocations inside a throttled tree.
    pub fn workers(&self) -> usize {
        let budget = device().expect("a prepared tree has a device").budget();
        (budget.family.cpu / 1000)
            .min(budget.family.bytes / (1024 * MIB))
            .max(1) as usize
    }

    fn started(&self, pid: u32) -> io::Result<()> {
        #[cfg(unix)]
        if self.group.sampled() {
            lock(&self.tracked).start(pid);
        }
        self.pid.store(pid, Ordering::Release);
        tracing::debug!(target: "rein_daemon::resources", family = %self.family.id, pid, "workload started");
        if self.stopped.load(Ordering::Acquire) {
            self.group.end();
            return Err(io::Error::other("Rein is shutting down"));
        }
        Ok(())
    }

    /// Name this launch's environment marker (`launch::ENV`), before it is
    /// attached. Without a kernel group, ending the tree then also ends the
    /// launch's processes that left it before the sampler saw them.
    #[cfg(unix)]
    pub fn mark_launch(&self, marker: &str) {
        lock(&self.tracked).mark(marker);
    }

    /// The processes in this launch's workload now, its leader included:
    /// a cgroup's `cgroup.procs`, a Windows job's process list, or the
    /// processes the sampler has seen in the tree. Kernel groups keep a
    /// process that left the leader's tree (`setsid`, `nohup … &`); the
    /// sampled set keeps one it saw before it was reparented. Empty once the
    /// launch ended or when its group cannot be read.
    pub fn members(&self) -> Vec<Member> {
        if self.stopped.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.group_members()
    }

    /// End the leaf promptly, even while a sampler has a reference.
    pub fn end(&self) {
        #[cfg(windows)]
        if !self.stopped.swap(true, Ordering::AcqRel) {
            self.group.end();
        }
        #[cfg(unix)]
        if let Some(scan) = self.end_and_take_scan() {
            scan();
        }
    }

    /// End the leaf promptly and search for its detached jobs on a thread of
    /// its own, for async callers that cannot wait for the search.
    pub fn end_in_background(&self) {
        #[cfg(windows)]
        self.end();
        #[cfg(unix)]
        if let Some(scan) = self.end_and_take_scan() {
            // Run it here if no thread can be started, rather than skip it.
            let slot = Arc::new(Mutex::new(Some(scan)));
            let theirs = Arc::clone(&slot);
            let started = std::thread::Builder::new()
                .name("rein-marker-scan".into())
                .spawn(move || {
                    if let Some(scan) = lock(&theirs).take() {
                        scan();
                    }
                });
            if started.is_err()
                && let Some(scan) = lock(&slot).take()
            {
                scan();
            }
        }
    }

    /// End the tree immediately and return any remaining search for detached
    /// jobs. Async callers must run this search on a blocking thread.
    #[cfg(unix)]
    pub fn end_and_take_scan(&self) -> Option<impl FnOnce() + Send + 'static + use<>> {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.group.end();
        if !self.group.sampled() {
            return None;
        }
        let tracked = std::mem::take(&mut *lock(&self.tracked));
        tracked.end()
    }

    /// Diagnostic context for a single command. A long-lived harness may
    /// outlive many limit events, so never infer its exit cause from this.
    pub fn failure(&self) -> Option<&'static str> {
        self.group.check(self);
        self.reason.get().copied()
    }

    #[cfg(unix)]
    fn new_oom_kill(&self, kills: u64) -> bool {
        self.oom_kills.fetch_max(kills, Ordering::AcqRel) < kills
    }

    fn hit(&self, reason: &'static str) {
        self.reason.get_or_init(|| reason);
        #[cfg(windows)]
        {
            // Nested jobs can deliver the same denial to both completion
            // ports. Coalesce a burst without silencing later turns.
            let mut last = lock(&self.last_notice);
            if last.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        if let Some(report) = REPORTER.get() {
            report(&self.family.id, reason);
        }
        tracing::warn!(target: "rein_daemon::resources", family = %self.family.id, pid = self.pid.load(Ordering::Acquire),
            %reason, "workload limit reached");
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.end();
    }
}

fn monitor() {
    let mut ticks = 0u64;
    #[cfg(unix)]
    let mut sampler = fallback::Sampler::default();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Ok(device) = device() else { return };
        ticks += 1;
        let trees = {
            let mut live = lock(&device.live);
            if live.closed {
                return;
            }
            if ticks % FOLLOW_TICKS == 0 {
                device.follow(&live, platform::capacity());
            }
            live.trees.retain(|weak| weak.strong_count() > 0);
            live.families.retain(|_, weak| weak.strong_count() > 0);
            live.trees
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|tree| {
                    tree.pid.load(Ordering::Acquire) != 0 && !tree.stopped.load(Ordering::Acquire)
                })
                .collect::<Vec<_>>()
        };
        let report = ticks % 30 == 0;
        if report {
            platform::diagnostics(trees.len());
        }
        #[cfg(unix)]
        if device.group.sampled() {
            sampler.sample(&trees, device.budget(), report);
        }
        for tree in trees {
            tree.group.check(&tree);
            if report {
                tree.group.report(&tree);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_waits_are_bounded_and_cpu_alone_never_refuses_a_launch() {
        let admission = |cpu_busy, low_memory, waited| {
            Pressure {
                cpu_busy,
                low_memory,
            }
            .admission(waited)
        };
        for busy in [false, true] {
            assert_eq!(admission(busy, true, Duration::ZERO), Admission::Wait);
            assert_eq!(
                admission(busy, true, Duration::from_secs(15)),
                Admission::LowMemory
            );
            assert_eq!(
                admission(busy, false, Duration::from_secs(15)),
                Admission::Start
            );
        }
        assert_eq!(admission(true, false, Duration::ZERO), Admission::Wait);
        assert_eq!(
            admission(false, false, Duration::from_secs(1)),
            Admission::Start
        );
    }

    #[test]
    fn a_resize_moves_the_budget_but_a_few_pages_do_not() {
        let host = Limits {
            cpu: 4000,
            bytes: 8192 * MIB,
        };
        assert!(!moved(host, host));
        assert!(!moved(
            host,
            Limits {
                bytes: host.bytes - 64 * MIB,
                ..host
            }
        ));
        for changed in [
            Limits {
                bytes: 16384 * MIB,
                ..host
            },
            Limits {
                bytes: 4096 * MIB,
                ..host
            },
            Limits { cpu: 2000, ..host },
        ] {
            assert!(moved(host, changed), "{changed:?}");
        }
    }

    #[test]
    fn fractional_and_large_hosts_always_keep_headroom() {
        for cpu in [100, 1000, 2000, 12000, 128000] {
            for bytes in [512 * MIB, 4096 * MIB, 65536 * MIB] {
                let b = Budget::new(Limits { cpu, bytes });
                assert_eq!(b.device.cpu, cpu * 80 / 100);
                assert_eq!(b.device.bytes, bytes * 80 / 100);
                assert_eq!(b.family.cpu, cpu * 50 / 100);
                assert_eq!(b.family.bytes, bytes * 40 / 100);
                assert!(0 < b.family.cpu && b.family.cpu < b.device.cpu && b.device.cpu < cpu);
                assert!(
                    0 < b.family.bytes && b.family.bytes < b.device.bytes && b.device.bytes < bytes
                );
                assert!(b.admit(0).is_err());
                assert!(b.admit(bytes / 4).is_ok());
            }
        }
    }
}
