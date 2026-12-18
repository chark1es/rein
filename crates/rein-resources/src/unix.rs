use super::{Budget, Limits, Tree, device, fallback, io};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where cgroup v2 is mounted.
#[cfg(target_os = "linux")]
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

#[cfg(target_os = "linux")]
fn current() -> Option<PathBuf> {
    cgroup_in(
        &fs::read_to_string("/proc/self/cgroup").ok()?,
        Path::new(CGROUP_ROOT),
    )
}

/// The cgroup v2 path `/proc/self/cgroup` names, or `None` without one.
fn cgroup_in(text: &str, root: &Path) -> Option<PathBuf> {
    let path = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(root.join(cgroup_relative(path)?))
}

fn cgroup_relative(path: &str) -> Option<&str> {
    let relative = path.strip_prefix('/')?.trim_start_matches('/');
    (!relative.split('/').any(|part| part == "..")).then_some(relative)
}

/// A cgroup's `memory.max`: `Ok(None)` when it sets no limit (`max`, or no
/// memory controller there), an error when the file cannot be read or says
/// something else. Unreadable is not unlimited.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn memory_max(dir: &Path) -> io::Result<Option<u64>> {
    let Some(text) = limit_file(&dir.join("memory.max"))? else {
        return Ok(None);
    };
    match text.trim() {
        "max" => Ok(None),
        value => value.parse().map(Some).map_err(|_| garbled("memory.max")),
    }
}

/// A cgroup's `cpu.max` quota in thousandths of a CPU, read like
/// [`memory_max`].
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn cpu_max(dir: &Path) -> io::Result<Option<u64>> {
    let Some(text) = limit_file(&dir.join("cpu.max"))? else {
        return Ok(None);
    };
    let mut fields = text.split_whitespace();
    let quota = fields.next().ok_or_else(|| garbled("cpu.max"))?;
    let period = fields
        .next()
        .and_then(|period| period.parse::<u64>().ok())
        .filter(|period| *period > 0)
        .ok_or_else(|| garbled("cpu.max"))?;
    match quota {
        "max" => Ok(None),
        quota => {
            let quota = quota.parse::<u64>().map_err(|_| garbled("cpu.max"))?;
            Ok(Some(quota.saturating_mul(1000) / period))
        }
    }
}

/// A limit file's text, or `None` where the cgroup has no such file.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn limit_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn garbled(file: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unexpected {file}"))
}

/// The cgroups from `path` up to and including `root`, the nearest first.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn ancestors<'a>(path: &'a Path, root: &'a Path) -> impl Iterator<Item = &'a Path> {
    path.ancestors()
        .take_while(move |dir| dir.starts_with(root))
}

/// One `/proc/meminfo` field, in bytes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn meminfo_field(meminfo: &str, field: &str) -> Option<u64> {
    let kib = meminfo
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    Some(kib * 1024)
}

/// Available and total memory as rein sees it: the host's, narrowed by every
/// enclosing cgroup's `memory.max` (its limit, and the limit less its working
/// set). A container or a `MemoryMax=` unit is smaller than the host.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn memory_in(meminfo: &str, cgroup: Option<&Path>, root: &Path) -> (Option<u64>, Option<u64>) {
    let mut available = meminfo_field(meminfo, "MemAvailable:");
    let mut total = meminfo_field(meminfo, "MemTotal:");
    for dir in cgroup.into_iter().flat_map(|path| ancestors(path, root)) {
        if let Ok(Some(max)) = memory_max(dir) {
            total = Some(total.map_or(max, |total| total.min(max)));
            if let Some(used) = working_set(dir) {
                available = available.map(|available| available.min(max.saturating_sub(used)));
            }
        }
    }
    (available, total)
}

/// Memory rein may use, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// What a new workload could still allocate.
    pub available: u64,
    /// The most there is: the host's memory or a smaller cgroup limit.
    pub total: u64,
}

/// [`Memory`] from `/proc/meminfo` and the daemon's cgroup (Linux; `None`
/// elsewhere or when unreadable). The same reading admits new workloads.
pub fn memory() -> Option<Memory> {
    #[cfg(target_os = "linux")]
    {
        let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
        let cgroup = current();
        match memory_in(&meminfo, cgroup.as_deref(), Path::new(CGROUP_ROOT)) {
            (Some(available), Some(total)) => Some(Memory { available, total }),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// A CPU quota (`cpu.max`) on the daemon's cgroup or one around it: a
/// container's `--cpus`, or a unit's `CPUQuota=`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuQuota {
    path: PathBuf,
    /// The quota in thousandths of a CPU.
    pub millicores: u64,
}

impl CpuQuota {
    /// CPU time the quota's cgroup and everything under it has used, in
    /// microseconds (`cpu.stat`'s `usage_usec`).
    pub fn usage_usec(&self) -> Option<u64> {
        fs::read_to_string(self.path.join("cpu.stat"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec ")?.trim().parse().ok())
    }
}

/// CPU capacity for both workload budgets and load samples.
#[derive(Debug)]
pub struct CpuCapacity {
    /// Allowed CPUs capped by the tightest quota, in thousandths of a CPU.
    pub millicores: u64,
    /// The v2 cgroup whose CPU usage counts against the quota, if any.
    pub quota: Option<CpuQuota>,
    complete: bool,
}

impl CpuCapacity {
    /// Read affinity and all enclosing quotas once for a load sample.
    #[cfg(target_os = "linux")]
    pub fn read() -> Option<Self> {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        let membership = fs::read_to_string("/proc/self/cgroup").ok()?;
        let cpu = Self::read_in(Some(&status), &membership, Path::new(CGROUP_ROOT));
        cpu.complete.then_some(cpu)
    }

    fn read_in(status: Option<&str>, membership: &str, root: &Path) -> Self {
        let cgroup = cgroup_in(membership, root);
        let allowed = status.and_then(allowed_cpus);
        let mut complete = allowed.is_some();
        let mut quota: Option<CpuQuota> = None;
        for dir in cgroup
            .as_deref()
            .into_iter()
            .flat_map(|path| ancestors(path, root))
        {
            match cpu_max(dir) {
                Ok(Some(millicores))
                    if quota.as_ref().is_none_or(|q| millicores < q.millicores) =>
                {
                    quota = Some(CpuQuota {
                        path: dir.to_owned(),
                        millicores,
                    });
                }
                Ok(_) => {}
                Err(_) => complete = false,
            }
        }
        let mut millicores = allowed.unwrap_or(1) * 1000;
        if let Some(q) = &quota {
            millicores = millicores.min(q.millicores);
        } else if let Some(path) = v1_cpu_path(membership) {
            match v1_capacity(path, root, millicores) {
                Ok(capacity) => millicores = capacity,
                Err(_) => complete = false,
            }
        }
        Self {
            millicores,
            quota,
            complete,
        }
    }
}

/// A hybrid hierarchy can have a v2 entry but keep CPU control on v1.
fn v1_cpu_path(membership: &str) -> Option<&str> {
    membership.lines().find_map(|line| {
        let (_, rest) = line.split_once(':')?;
        let (controllers, path) = rest.split_once(':')?;
        controllers
            .split(',')
            .any(|name| name == "cpu")
            .then_some(path)
    })
}

/// Keep fractional v1 quotas where the controller is mounted conventionally.
/// For other mounts, let the standard library locate it (whole CPUs only).
fn v1_capacity(path: &str, root: &Path, affinity: u64) -> io::Result<u64> {
    let fallback = || Ok(affinity.min(std::thread::available_parallelism()?.get() as u64 * 1000));
    let Some(relative) = cgroup_relative(path) else {
        return fallback();
    };
    for name in ["cpu", "cpu,cpuacct", "cpuacct,cpu"] {
        let mount = root.join(name);
        let leaf = mount.join(relative);
        let mut found = false;
        let mut capacity = affinity;
        for dir in ancestors(&leaf, &mount) {
            // The hierarchy root may have no CFS bandwidth files.
            let Some(quota) = limit_file(&dir.join("cpu.cfs_quota_us"))? else {
                continue;
            };
            found = true;
            if quota.trim() == "-1" {
                continue;
            }
            let quota = quota
                .trim()
                .parse::<u64>()
                .map_err(|_| garbled("cpu.cfs_quota_us"))?;
            let period = fs::read_to_string(dir.join("cpu.cfs_period_us"))?
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| garbled("cpu.cfs_period_us"))?;
            capacity = capacity.min(quota.saturating_mul(1000) / period);
        }
        if found {
            return Ok(capacity);
        }
    }
    fallback()
}

/// Count the bits in Linux's hexadecimal affinity mask. available_parallelism
/// already floors the quota to whole CPUs, losing e.g. the half in 1.5.
fn allowed_cpus(status: &str) -> Option<u64> {
    let mask = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed:"))?;
    let count = mask.trim().split(',').try_fold(0u64, |sum, word| {
        Some(sum + u64::from(u32::from_str_radix(word, 16).ok()?.count_ones()))
    })?;
    (count > 0).then_some(count)
}

/// Memory assumed when the machine's cannot be read.
const FALLBACK_BYTES: u64 = 4 * 1024 * super::MIB;

/// The machine as rein's budget sees it, and whether every figure behind it
/// was read. An incomplete reading is a guess (4 GiB of memory, one CPU).
struct Probe {
    limits: Limits,
    complete: bool,
}

impl Probe {
    /// Only a complete reading may replace a budget: an unreadable
    /// `/proc/meminfo` on a 16 GiB machine must not become a 4 GiB budget
    /// that stops agents using what they are allowed.
    fn checked(self) -> io::Result<Limits> {
        if self.complete {
            Ok(self.limits)
        } else {
            Err(io::Error::other("memory or CPU limits could not be read"))
        }
    }
}

/// Apply the cgroup limits to the host memory and process affinity.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn capacity_in(
    meminfo: Option<&str>,
    membership: &str,
    root: &Path,
    status: Option<&str>,
) -> Probe {
    let cpu = CpuCapacity::read_in(status, membership, root);
    let cgroup = cgroup_in(membership, root);
    let mut bytes = meminfo.and_then(|meminfo| meminfo_field(meminfo, "MemTotal:"));
    let mut complete = bytes.is_some() && cpu.complete;
    for dir in cgroup
        .as_deref()
        .into_iter()
        .flat_map(|path| ancestors(path, root))
    {
        match memory_max(dir) {
            Ok(Some(max)) => bytes = Some(bytes.map_or(max, |bytes| bytes.min(max))),
            Ok(None) => {}
            Err(_) => complete = false,
        }
    }
    Probe {
        limits: Limits {
            cpu: cpu.millicores,
            bytes: bytes.unwrap_or(FALLBACK_BYTES),
        },
        complete,
    }
}

#[cfg(target_os = "linux")]
fn probe() -> Probe {
    let meminfo = fs::read_to_string("/proc/meminfo").ok();
    let status = fs::read_to_string("/proc/self/status").ok();
    let membership = fs::read_to_string("/proc/self/cgroup").ok();
    let mut probe = capacity_in(
        meminfo.as_deref(),
        membership.as_deref().unwrap_or_default(),
        Path::new(CGROUP_ROOT),
        status.as_deref(),
    );
    probe.complete &= membership.is_some();
    probe
}

#[cfg(not(target_os = "linux"))]
fn probe() -> Probe {
    let parallelism = std::thread::available_parallelism();
    let cpus = parallelism.as_ref().map_or(1, |cpus| usize::from(*cpus)) as u64 * 1000;
    #[cfg(target_os = "macos")]
    let probe = {
        let mut bytes = 0u64;
        let mut size = size_of::<u64>();
        // SAFETY: hw.memsize writes a uint64_t to the sized buffer.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut bytes).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        let read = status == 0 && bytes > 0;
        Probe {
            limits: Limits {
                cpu: cpus,
                bytes: if read { bytes } else { FALLBACK_BYTES },
            },
            complete: read,
        }
    };
    #[cfg(not(target_os = "macos"))]
    let probe = Probe {
        limits: Limits {
            cpu: cpus,
            bytes: FALLBACK_BYTES,
        },
        complete: true,
    };
    Probe {
        complete: probe.complete && parallelism.is_ok(),
        ..probe
    }
}

/// The machine's memory and CPUs, or an error when any of it could not be
/// read; a live budget then keeps what it has.
pub(super) fn capacity() -> io::Result<Limits> {
    probe().checked()
}

/// The machine at startup, when there is no budget yet: a figure that could
/// not be read is guessed.
pub(super) fn initial_capacity() -> io::Result<Limits> {
    Ok(probe().limits)
}

fn number(path: PathBuf) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

// An ancestor's memory.current includes cold file cache left behind by
// finished builds. Use the same working set for both admission checks.
fn working_set(path: &std::path::Path) -> Option<u64> {
    let used = number(path.join("memory.current"))?;
    let inactive = fs::read_to_string(path.join("memory.stat"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|line| line.strip_prefix("inactive_file ")?.parse::<u64>().ok())
        })
        .unwrap_or_default();
    Some(used.saturating_sub(inactive))
}

pub(super) fn available() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
        memory_in(&meminfo, current().as_deref(), Path::new(CGROUP_ROOT)).0
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Writes a group's CPU and memory limits. `memory.high` never ends up above
/// `memory.max` on the way: a lower limit moves `high` first, a higher one
/// moves `max` first.
fn write_limits(path: &Path, limits: Limits) -> io::Result<()> {
    fs::write(
        path.join("cpu.max"),
        format!("{} 100000", (limits.cpu * 100).max(1000)),
    )?;
    let high = (
        path.join("memory.high"),
        (limits.bytes * 9 / 10).to_string(),
    );
    let max = (path.join("memory.max"), limits.bytes.to_string());
    let growing = number(path.join("memory.max")).is_some_and(|now| now < limits.bytes);
    let order = if growing { [max, high] } else { [high, max] };
    for (file, value) in order {
        fs::write(file, value)?;
    }
    Ok(())
}

pub(super) struct Group {
    path: Option<PathBuf>,
}

impl Group {
    pub(super) fn device(budget: Budget) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        if let Some(parent) = current() {
            match Self::delegated(parent, budget) {
                Ok(group) => return Ok(group),
                Err(error) => {
                    tracing::warn!(target: "rein_daemon::resources", %error, "no delegated cpu+memory cgroup; using sampled process limits")
                }
            }
        }
        let _ = budget;
        Ok(Self { path: None })
    }

    #[cfg(target_os = "linux")]
    fn delegated(parent: PathBuf, budget: Budget) -> io::Result<Self> {
        // Only split a private, writable unit. Never move anyone else's
        // processes, or migrate a workload outside inherited restrictions.
        if parent == std::path::Path::new("/sys/fs/cgroup")
            || fs::read_to_string(parent.join("cgroup.procs"))?.trim()
                != std::process::id().to_string()
        {
            return Err(io::Error::other("shared cgroup"));
        }
        let control = parent.join("rein-control");
        fs::create_dir_all(&control)?;
        fs::write(control.join("cgroup.procs"), "0")?;
        fs::write(parent.join("cgroup.subtree_control"), "+cpu +memory")?;
        let workloads = parent.join("rein-workloads");
        // A previous daemon may have exited before dropping the device
        // group. rmdir can only remove an empty cgroup. Never kill or
        // migrate unknown occupants to reclaim the path.
        if workloads.exists() {
            fs::remove_dir(&workloads).inspect_err(|error| {
                tracing::error!(target: "rein_daemon::resources", %error,
                    "cannot reclaim the previous workload cgroup, falling back to sampling");
            })?;
        }
        Self::create(workloads, Some(budget.device))
    }

    pub(super) fn backend(&self) -> &'static str {
        if self.sampled() {
            "sampled process trees (best effort)"
        } else {
            "cgroup v2"
        }
    }

    pub(super) fn pressure(&self, budget: Budget) -> bool {
        #[cfg(target_os = "macos")]
        {
            let mut level: libc::c_int = 0;
            let mut size = size_of_val(&level);
            // SAFETY: the pressure level is an int, read into a sized buffer.
            let status = unsafe {
                libc::sysctlbyname(
                    c"kern.memorystatus_vm_pressure_level".as_ptr(),
                    (&raw mut level).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if status == 0 && level == 4 {
                return true;
            }
        }
        self.path.as_ref().is_some_and(|path| {
            working_set(path).is_some_and(|used| used > budget.device.bytes * 9 / 10)
        })
    }

    pub(super) fn sampled(&self) -> bool {
        self.path.is_none()
    }

    fn create(path: PathBuf, limits: Option<Limits>) -> io::Result<Self> {
        fs::create_dir(&path)?;
        let group = Self {
            path: Some(path.clone()),
        };
        if !path.join("cgroup.kill").exists() {
            return Err(io::Error::other("cgroup.kill unavailable"));
        }
        if let Some(limits) = limits {
            write_limits(&path, limits)?;
            if path.join("memory.swap.max").exists() {
                fs::write(path.join("memory.swap.max"), "0")?;
            }
            fs::write(path.join("cgroup.subtree_control"), "+cpu +memory")?;
        }
        Ok(group)
    }

    fn child(&self, limits: Option<Limits>) -> io::Result<Self> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        match &self.path {
            Some(path) => Self::create(
                path.join(SEQUENCE.fetch_add(1, Ordering::Relaxed).to_string()),
                limits,
            ),
            None => Ok(Self { path: None }),
        }
    }

    pub(super) fn family(&self, budget: Budget) -> io::Result<Self> {
        self.child(Some(budget.family))
    }
    pub(super) fn leaf(&self) -> io::Result<Self> {
        self.child(None)
    }

    /// Rewrites a device or family group's limits after the machine changed.
    /// Sampled trees read the budget itself, so they have nothing to write.
    pub(super) fn set_limits(&self, limits: Limits, _parent: Limits) -> io::Result<()> {
        match &self.path {
            Some(path) => write_limits(path, limits),
            None => Ok(()),
        }
    }

    pub(super) fn end(&self) {
        if let Some(path) = &self.path
            && let Err(error) = fs::write(path.join("cgroup.kill"), "1")
        {
            tracing::warn!(target: "rein_daemon::resources", %error, "could not stop workload cgroup");
        }
    }

    pub(super) fn check(&self, tree: &Tree) {
        if let Some(path) = &self.path
            && let Ok(events) = fs::read_to_string(path.join("memory.events"))
            && let Some(kills) = events
                .lines()
                .find_map(|line| line.strip_prefix("oom_kill ")?.parse::<u64>().ok())
            && tree.new_oom_kill(kills)
        {
            tree.hit("A process was killed under memory pressure. Reduce parallelism or close other workloads and retry");
        }
    }

    pub(super) fn report(&self, tree: &Tree) {
        if let Some(path) = &self.path {
            tracing::info!(target: "rein_daemon::resources", family = %tree.family.id, pid = tree.pid.load(Ordering::Acquire),
                bytes = number(path.join("memory.current")), peak_bytes = number(path.join("memory.peak")),
                cpu = ?fs::read_to_string(path.join("cpu.stat")).ok(),
                memory_events = ?fs::read_to_string(path.join("memory.events")).ok(),
                "workload usage");
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            // A killed task can take a moment to leave its cgroup.
            for _ in 0..10 {
                match fs::remove_dir(path) {
                    Ok(()) => return,
                    Err(error) if error.raw_os_error() == Some(libc::EBUSY) => {
                        std::thread::sleep(std::time::Duration::from_millis(5))
                    }
                    Err(error) => {
                        tracing::warn!(target: "rein_daemon::resources", %error, "workload cgroup removal failed");
                        return;
                    }
                }
            }
            tracing::warn!(target: "rein_daemon::resources", "workload cgroup still busy after termination");
        }
    }
}

impl Tree {
    /// Capture known descendants before a graceful hangup reparents them.
    /// Kernel groups already retain membership across reparenting.
    pub fn capture_descendants(&self) {
        if self.group.sampled() {
            super::lock(&self.tracked).refresh();
        }
    }

    /// Install a pre-exec hook. Only async-signal-safe calls are allowed
    /// after fork. Joining must succeed before any user code can run.
    pub fn configure(&self, command: &mut std::process::Command) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let file = self
            .group
            .path
            .as_ref()
            .map(|p| {
                fs::OpenOptions::new()
                    .write(true)
                    .open(p.join("cgroup.procs"))
            })
            .transpose()?;
        let affinity = fallback::Affinity::new(device()?.budget(), &self.family.id);
        // SAFETY: an already open descriptor, stack data and libc calls only.
        unsafe {
            command.pre_exec(move || {
                if let Some(file) = &file {
                    if libc::write(file.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1 {
                        return Err(io::Error::last_os_error());
                    }
                } else {
                    affinity.apply(0);
                }
                libc::nice(5);
                Ok(())
            });
        }
        Ok(())
    }

    /// Record a pre-exec launch, or attach a waiting PTY trampoline before
    /// the parent lets it exec the requested shell.
    pub fn attach(&self, pid: u32, waiting: bool) -> io::Result<()> {
        if waiting {
            if let Some(path) = &self.group.path {
                fs::write(path.join("cgroup.procs"), pid.to_string())?;
            } else {
                fallback::Affinity::new(device()?.budget(), &self.family.id).apply(pid as i32);
            }
        }
        self.started(pid)
    }
}

pub(super) fn diagnostics(trees: usize) {
    let daemon = fallback::process(std::process::id());
    tracing::info!(target: "rein_daemon::resources",
        trees,
        daemon_rss_bytes = daemon.map(|p| p.bytes),
        available_bytes = available(),
        "daemon resource sample"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;

    fn launch(family: &str) -> (Arc<Tree>, Child, u32) {
        let tree = Tree::prepare(family).unwrap();
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 8 & echo $!; wait"])
            .stdout(Stdio::piped());
        tree.configure(&mut command).unwrap();
        let mut child = command.spawn().unwrap();
        tree.attach(child.id(), false).unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        (tree, child, line.trim().parse().unwrap())
    }

    #[test]
    fn cold_build_cache_does_not_block_admission() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let budget = Budget::new(Limits {
            cpu: 1000,
            bytes: 1024 * super::super::MIB,
        });
        let used = budget.host.bytes - super::super::MIB;
        fs::write(path.join("memory.current"), used.to_string()).unwrap();
        let admit = || budget.admit(budget.host.bytes.saturating_sub(working_set(path).unwrap()));
        assert!(admit().is_err());
        fs::write(
            path.join("memory.stat"),
            "anon 1024\ninactive_file 268435456\n",
        )
        .unwrap();
        assert!(admit().is_ok());
    }

    /// A cgroup tree like a container's: `root/unit/rein-control`, with the
    /// unit limited.
    fn fake_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("unit");
        let control = unit.join("rein-control");
        fs::create_dir_all(&control).unwrap();
        for path in [dir.path(), &unit, &control] {
            fs::write(path.join("memory.max"), "max\n").unwrap();
            fs::write(path.join("cpu.max"), "max 100000\n").unwrap();
        }
        (dir, unit, control)
    }

    const GIB: u64 = 1024 * super::super::MIB;
    const MEMBERSHIP: &str = "0::/unit/rein-control\n";
    const STATUS: &str = "Cpus_allowed:\t0000000f,000000f0\nCpus_allowed_list:\t4-7,32-35\n";
    const MEMINFO: &str = "MemTotal:       16777216 kB\nMemAvailable:    8388608 kB\n";

    #[test]
    fn memory_is_the_smaller_of_the_host_and_the_cgroup_limit() {
        let (dir, unit, control) = fake_tree();
        let root = dir.path();
        // No limit: the host's figures.
        assert_eq!(
            memory_in(MEMINFO, Some(&control), root),
            (Some(8 * GIB), Some(16 * GIB))
        );
        // A 4 GiB container with 3 GiB in use, 512 MiB of it cold cache.
        fs::write(unit.join("memory.max"), (4 * GIB).to_string()).unwrap();
        fs::write(unit.join("memory.current"), (3 * GIB).to_string()).unwrap();
        fs::write(
            unit.join("memory.stat"),
            format!("anon 1\ninactive_file {}\n", GIB / 2),
        )
        .unwrap();
        assert_eq!(
            memory_in(MEMINFO, Some(&control), root),
            (Some(GIB + GIB / 2), Some(4 * GIB))
        );
        // A cgroup outside the root is not read.
        assert_eq!(
            memory_in(MEMINFO, Some(&control), &control.join("elsewhere")),
            (Some(8 * GIB), Some(16 * GIB))
        );
        assert_eq!(memory_in("", None, root), (None, None));
    }

    #[test]
    fn the_tightest_cpu_quota_and_its_usage_are_read() {
        let (dir, unit, _) = fake_tree();
        let root = dir.path();
        let read = |status| CpuCapacity::read_in(status, MEMBERSHIP, root);
        assert_eq!(read(Some(STATUS)).quota, None);
        assert_eq!(read(Some(STATUS)).millicores, 8000);
        for status in [None, Some("Cpus_allowed: 0"), Some("Cpus_allowed: ???")] {
            assert!(!read(status).complete);
        }
        fs::write(root.join("cpu.max"), "400000 100000\n").unwrap();
        fs::write(unit.join("cpu.max"), "150000 100000\n").unwrap();
        fs::write(
            unit.join("cpu.stat"),
            "usage_usec 5150000\nuser_usec 4100000\n",
        )
        .unwrap();
        let cpu = read(Some(STATUS));
        assert_eq!(cpu.millicores, 1500);
        assert_eq!(read(Some("Cpus_allowed: 20")).millicores, 1000);
        let quota = cpu.quota.unwrap();
        assert_eq!(quota.millicores, 1500);
        assert_eq!(quota.usage_usec(), Some(5_150_000));
        fs::write(unit.join("cpu.stat"), "").unwrap();
        assert_eq!(quota.usage_usec(), None);
    }

    #[test]
    fn v1_cpu_quota_caps_load_and_budget_with_or_without_v2_membership() {
        let (dir, _, _) = fake_tree();
        let root = dir.path();
        let parent = root.join("cpu/unit");
        let leaf = parent.join("rein-control");
        fs::create_dir_all(&leaf).unwrap();
        fs::write(leaf.join("cpu.cfs_quota_us"), "-1\n").unwrap();
        fs::write(leaf.join("cpu.cfs_period_us"), "100000\n").unwrap();
        fs::write(parent.join("cpu.cfs_period_us"), "100000\n").unwrap();
        for (membership, quota, expected) in [
            ("5:cpu:/unit/rein-control\n", "200000", 2000),
            (
                "0::/unit/rein-control\n5:cpuacct,cpu:/unit/rein-control\n",
                "150000",
                1500,
            ),
        ] {
            fs::write(parent.join("cpu.cfs_quota_us"), quota).unwrap();
            let sample = CpuCapacity::read_in(Some(STATUS), membership, root);
            assert!(sample.complete);
            assert_eq!(sample.millicores, expected);
            assert_eq!(sample.quota, None); // No v2 usage counter.
            let host = capacity_in(Some(MEMINFO), membership, root, Some(STATUS))
                .checked()
                .unwrap();
            assert_eq!(host.cpu, expected);
        }
    }

    #[test]
    fn combined_v1_mount_respects_affinity_and_rejects_a_bad_period() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let unit = root.join("cpu,cpuacct/unit");
        fs::create_dir_all(&unit).unwrap();
        let membership = "4:cpu,cpuacct:/unit\n";
        let read = |status| CpuCapacity::read_in(Some(status), membership, root);
        fs::write(unit.join("cpu.cfs_quota_us"), "75000").unwrap();
        fs::write(unit.join("cpu.cfs_period_us"), "50000").unwrap();
        assert_eq!(read("Cpus_allowed: 01").millicores, 1000);
        assert_eq!(read(STATUS).millicores, 1500);
        assert_eq!(
            CpuCapacity::read_in(Some(STATUS), "4:cpuacct:/unit\n", root).millicores,
            8000
        );
        fs::write(unit.join("cpu.cfs_period_us"), "0").unwrap();
        assert!(!read(STATUS).complete);
        assert!(
            capacity_in(Some(MEMINFO), membership, root, Some(STATUS))
                .checked()
                .is_err()
        );
    }

    /// A device and one live family, as cgroup folders under a temporary
    /// directory, with limits written for `host`.
    struct Following {
        dir: tempfile::TempDir,
        workloads: PathBuf,
        family_path: PathBuf,
        _family: Arc<super::super::Family>,
        device: super::super::Device,
    }

    impl Following {
        fn new(host: Limits) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let workloads = dir.path().join("rein-workloads");
            let family_path = workloads.join("1");
            fs::create_dir_all(&family_path).unwrap();
            let budget = Budget::new(host);
            write_limits(&workloads, budget.device).unwrap();
            write_limits(&family_path, budget.family).unwrap();
            let family = Arc::new(super::super::Family {
                id: "f".into(),
                group: Group {
                    path: Some(family_path.clone()),
                },
            });
            let device = super::super::Device {
                budget: std::sync::Mutex::new(budget),
                stale: std::sync::atomic::AtomicBool::new(false),
                group: Group {
                    path: Some(workloads.clone()),
                },
                live: std::sync::Mutex::default(),
            };
            super::super::lock(&device.live)
                .families
                .insert("f".into(), Arc::downgrade(&family));
            Self {
                dir,
                workloads,
                family_path,
                _family: family,
                device,
            }
        }

        fn follow(&self, host: io::Result<Limits>) {
            let live = super::super::lock(&self.device.live);
            self.device.follow(&live, host);
        }

        /// A group's `memory.max` and `cpu.max`; `memory.high` is never above
        /// `memory.max`.
        fn limits(path: &Path) -> (u64, String) {
            let high = number(path.join("memory.high")).unwrap();
            let max = number(path.join("memory.max")).unwrap();
            assert!(high <= max);
            let cpu = fs::read_to_string(path.join("cpu.max")).unwrap();
            (max, cpu.trim().to_owned())
        }

        /// Both groups hold `host`'s budget.
        fn assert_written(&self, host: Limits) {
            let budget = Budget::new(host);
            assert_eq!(
                Self::limits(&self.workloads),
                (
                    budget.device.bytes,
                    format!("{} 100000", budget.device.cpu * 100)
                )
            );
            assert_eq!(
                Self::limits(&self.family_path),
                (
                    budget.family.bytes,
                    format!("{} 100000", budget.family.cpu * 100)
                )
            );
        }
    }

    #[test]
    fn limits_follow_a_change_in_memory_or_cpus() {
        let host = Limits {
            cpu: 4000,
            bytes: 8 * GIB,
        };
        let f = Following::new(host);

        // Nothing changed, or the machine could not be read: no rewrite.
        f.follow(Ok(host));
        f.follow(Err(io::Error::other("unreadable")));
        assert_eq!(f.device.budget().host, host);

        // The VM grew to 16 GiB and 8 CPUs.
        let grown = Limits {
            cpu: 8000,
            bytes: 16 * GIB,
        };
        f.follow(Ok(grown));
        assert_eq!(f.device.budget().host, grown);
        f.assert_written(grown);

        // It shrank to 2 GiB, but one family's limits cannot be written: the
        // change is not recorded, so the next look tries again.
        let shrunk = Limits {
            cpu: 8000,
            bytes: 2 * GIB,
        };
        let moved = f.dir.path().join("moved");
        fs::rename(&f.family_path, &moved).unwrap();
        f.follow(Ok(shrunk));
        assert_eq!(f.device.budget().host, grown);
        fs::rename(&moved, &f.family_path).unwrap();
        f.follow(Ok(shrunk));
        assert_eq!(f.device.budget().host, shrunk);
        f.assert_written(shrunk);
    }

    #[test]
    fn a_half_written_change_is_undone_when_the_machine_returns_to_its_size() {
        let host = Limits {
            cpu: 8000,
            bytes: 16 * GIB,
        };
        let f = Following::new(host);
        // A shrink reaches the device group, then fails on the family.
        let moved = f.dir.path().join("moved");
        fs::rename(&f.family_path, &moved).unwrap();
        f.follow(Ok(Limits {
            bytes: 2 * GIB,
            ..host
        }));
        assert_eq!(f.device.budget().host, host);
        assert_eq!(
            Following::limits(&f.workloads).0,
            Budget::new(Limits {
                bytes: 2 * GIB,
                ..host
            })
            .device
            .bytes
        );
        // The VM is back to 16 GiB before the retry: the budget matches the
        // machine, but the device still holds the 2 GiB limit, so it is
        // written again.
        fs::rename(&moved, &f.family_path).unwrap();
        f.follow(Ok(host));
        assert_eq!(f.device.budget().host, host);
        f.assert_written(host);
        // Once whole, an unchanged machine writes nothing.
        fs::write(f.workloads.join("cpu.max"), "1000 100000").unwrap();
        f.follow(Ok(host));
        assert_eq!(Following::limits(&f.workloads).1, "1000 100000");
    }

    #[test]
    fn limits_follow_a_fractional_quota_increase() {
        let (dir, unit, _) = fake_tree();
        let probe = || capacity_in(Some(MEMINFO), MEMBERSHIP, dir.path(), Some(STATUS)).checked();
        fs::write(unit.join("cpu.max"), "100000 100000").unwrap();
        let host = probe().unwrap();
        assert_eq!(host.cpu, 1000);
        let f = Following::new(host);
        fs::write(unit.join("cpu.max"), "150000 100000").unwrap();
        f.follow(probe());
        let grown = Limits { cpu: 1500, ..host };
        assert_eq!(f.device.budget().host, grown);
        f.assert_written(grown);
    }

    #[test]
    fn a_failed_probe_never_shrinks_the_limits() {
        let (dir, unit, control) = fake_tree();
        let root = dir.path();
        let probe = |meminfo: Option<&str>| capacity_in(meminfo, MEMBERSHIP, root, Some(STATUS));
        // Read in full: the host's memory, and no cgroup limit ("max").
        let host = probe(Some(MEMINFO)).checked().unwrap();
        assert_eq!(
            host,
            Limits {
                cpu: 8000,
                bytes: 16 * GIB
            }
        );
        let f = Following::new(host);

        // /proc/meminfo could not be read: the 4 GiB guess is not a reading.
        let unreadable = probe(None);
        assert_eq!(unreadable.limits.bytes, FALLBACK_BYTES);
        f.follow(unreadable.checked());
        assert_eq!(f.device.budget().host, host);
        f.assert_written(host);

        // A limit file that says something unexpected is not "no limit".
        fs::write(unit.join("memory.max"), "garbled\n").unwrap();
        assert!(probe(Some(MEMINFO)).checked().is_err());
        fs::write(unit.join("memory.max"), "max\n").unwrap();
        fs::write(unit.join("cpu.max"), "\n").unwrap();
        assert!(probe(Some(MEMINFO)).checked().is_err());

        // A real limit, and a cgroup without the files, read in full.
        fs::write(unit.join("memory.max"), (4 * GIB).to_string()).unwrap();
        fs::write(unit.join("cpu.max"), "150000 100000\n").unwrap();
        fs::remove_file(control.join("memory.max")).unwrap();
        fs::remove_file(control.join("cpu.max")).unwrap();
        let limited = probe(Some(MEMINFO)).checked().unwrap();
        assert_eq!(
            limited,
            Limits {
                cpu: 1500,
                bytes: 4 * GIB
            }
        );
        f.follow(Ok(limited));
        f.assert_written(limited);
    }

    #[test]
    fn repeated_samples_only_report_new_kills() {
        let tree = Tree::prepare("event-test").unwrap();
        assert!(!tree.new_oom_kill(0));
        assert!(tree.new_oom_kill(1));
        assert!(!tree.new_oom_kill(1));
        assert!(tree.new_oom_kill(2));
        assert!(!tree.new_oom_kill(1));
    }

    #[test]
    fn simultaneous_families_share_device_but_cancel_independently() {
        let (one, mut first, descendant) = launch("one");
        let (sibling, mut terminal, _) = launch("one");
        let (other, mut second, _) = launch("two");
        assert!(Arc::ptr_eq(&one.family, &sibling.family));
        assert!(!Arc::ptr_eq(&one.family, &other.family));
        eprintln!("tested backend: {}", one.group.backend());
        #[cfg(target_os = "linux")]
        if let Some(path) = &one.group.path {
            let members = fs::read_to_string(path.join("cgroup.procs")).unwrap();
            for pid in [first.id(), descendant] {
                assert!(members.lines().any(|line| line == pid.to_string()));
            }
            let d = device().unwrap();
            for (group, limits) in [
                (&one.family.group, d.budget().family),
                (&d.group, d.budget().device),
            ] {
                let path = group.path.as_ref().unwrap();
                let actual = number(path.join("memory.max")).unwrap();
                assert!(actual.abs_diff(limits.bytes) < 65536);
                let cpu = fs::read_to_string(path.join("cpu.max")).unwrap();
                assert_eq!(cpu.trim(), format!("{} 100000", limits.cpu * 100));
            }
            assert!(
                !members
                    .lines()
                    .any(|line| line == std::process::id().to_string())
            );
        } else {
            assert!(std::env::var_os("REIN_TEST_REQUIRE_CGROUP").is_none());
            let cpus = |pid| {
                let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
                status
                    .lines()
                    .find_map(|s| s.strip_prefix("Cpus_allowed_list:"))
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            assert_eq!(cpus(first.id()), cpus(descendant));
            assert_eq!(cpus(terminal.id()), cpus(descendant));
        }
        if one.group.sampled() {
            // Force the sampler's real stop branch by lowering the test
            // threshold, without allocating more than a sleeping shell.
            let mut budget = device().unwrap().budget();
            budget.family.bytes = 1;
            fallback::Sampler::default().sample(std::slice::from_ref(&one), budget, false);
            assert!(one.failure().unwrap().contains("memory limit"));
        } else {
            one.end();
        }
        assert!(!first.wait().unwrap().success());
        #[cfg(target_os = "linux")]
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while let Ok(stat) = fs::read_to_string(format!("/proc/{descendant}/stat")) {
                if stat.contains(") Z ") {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "live descendant after stop"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(second.try_wait().unwrap().is_none());
        assert!(terminal.try_wait().unwrap().is_none());
        let old = one.group.path.clone();
        drop(one);
        if let Some(path) = old {
            assert!(!path.exists());
        }
        let replacement = Tree::prepare("one").unwrap();
        assert!(Arc::ptr_eq(&replacement.family, &sibling.family));
        sibling.end();
        other.end();
        assert!(!terminal.wait().unwrap().success());
        assert!(!second.wait().unwrap().success());
        let _ = descendant;
    }

    // Opt in only in a disposable delegated test scope. The child can
    // consume at most 16 MiB and a fraction of one core for 300 ms.
    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_worker() {
        match std::env::var("REIN_TEST_BOUNDED_WORKER").as_deref() {
            Ok("cpu") => {
                let end = std::time::Instant::now() + std::time::Duration::from_millis(300);
                while std::time::Instant::now() < end {
                    std::hint::spin_loop();
                }
            }
            Ok("memory") => {
                std::hint::black_box(vec![1u8; 16 * 1024 * 1024]);
            }
            _ => {}
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn delegated_kernel_throttles_and_reports_memory_failures() {
        if std::env::var_os("REIN_TEST_REQUIRE_CGROUP").is_none() {
            return;
        }
        for mode in ["cpu", "memory"] {
            let tree = Tree::prepare(mode).unwrap();
            let path = tree.family.group.path.as_ref().unwrap();
            if mode == "cpu" {
                fs::write(path.join("cpu.max"), "5000 100000").unwrap();
            } else {
                fs::write(path.join("memory.max"), "8388608").unwrap();
            }
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "unix::tests::bounded_worker"])
                .env("REIN_TEST_BOUNDED_WORKER", mode)
                .stdout(Stdio::null());
            tree.configure(&mut cmd).unwrap();
            let mut child = cmd.spawn().unwrap();
            tree.attach(child.id(), false).unwrap();
            let status = child.wait().unwrap();
            if mode == "cpu" {
                assert!(status.success());
                let stats = fs::read_to_string(path.join("cpu.stat")).unwrap();
                assert!(
                    stats
                        .lines()
                        .any(|line| line.strip_prefix("nr_throttled ").is_some_and(|n| n != "0")),
                    "{stats}"
                );
            } else {
                assert!(!status.success());
                assert!(tree.failure().unwrap().contains("memory pressure"));
            }
        }
    }
}
