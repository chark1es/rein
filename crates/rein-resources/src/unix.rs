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
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::/"))?;
    if relative.split('/').any(|part| part == "..") {
        return None;
    }
    Some(PathBuf::from(CGROUP_ROOT).join(relative))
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
        if let Some(max) = number(dir.join("memory.max")) {
            total = Some(total.map_or(max, |total| total.min(max)));
            if let Some(used) = working_set(dir) {
                available = available.map(|available| available.min(max.saturating_sub(used)));
            }
        }
    }
    (available, total)
}

/// The enclosing cgroup whose `cpu.max` quota allows the fewest CPUs, with
/// that quota in thousandths of a CPU.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn cpu_quota_in(cgroup: &Path, root: &Path) -> Option<(PathBuf, u64)> {
    ancestors(cgroup, root)
        .filter_map(|dir| {
            let line = fs::read_to_string(dir.join("cpu.max")).ok()?;
            let mut fields = line.split_whitespace();
            let quota = fields.next()?.parse::<u64>().ok()?;
            let period = fields.next()?.parse::<u64>().ok().filter(|p| *p > 0)?;
            Some((dir.to_path_buf(), quota.saturating_mul(1000) / period))
        })
        .min_by_key(|(_, millicores)| *millicores)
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
    /// The tightest quota around this process (Linux), or `None` without one.
    pub fn find() -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            Self::find_in(&current()?, Path::new(CGROUP_ROOT))
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn find_in(cgroup: &Path, root: &Path) -> Option<Self> {
        cpu_quota_in(cgroup, root).map(|(path, millicores)| Self { path, millicores })
    }

    /// CPU time the quota's cgroup and everything under it has used, in
    /// microseconds (`cpu.stat`'s `usage_usec`).
    pub fn usage_usec(&self) -> Option<u64> {
        fs::read_to_string(self.path.join("cpu.stat"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec ")?.trim().parse().ok())
    }
}

pub(super) fn capacity() -> io::Result<Limits> {
    let mut limits = Limits {
        cpu: std::thread::available_parallelism().map_or(1, usize::from) as u64 * 1000,
        bytes: 4 * 1024 * super::MIB,
    };
    #[cfg(target_os = "linux")]
    {
        let root = Path::new(CGROUP_ROOT);
        let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let cgroup = current();
        if let (_, Some(total)) = memory_in(&meminfo, cgroup.as_deref(), root) {
            limits.bytes = total;
        }
        if let Some((_, quota)) = cgroup.as_deref().and_then(|path| cpu_quota_in(path, root)) {
            limits.cpu = limits.cpu.min(quota);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut size = size_of::<u64>();
        // SAFETY: hw.memsize writes a uint64_t to the sized buffer.
        unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut limits.bytes).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
        }
    }
    Ok(limits)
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
        let (dir, unit, control) = fake_tree();
        let root = dir.path();
        assert_eq!(CpuQuota::find_in(&control, root), None);
        fs::write(root.join("cpu.max"), "400000 100000\n").unwrap();
        fs::write(unit.join("cpu.max"), "150000 100000\n").unwrap();
        fs::write(
            unit.join("cpu.stat"),
            "usage_usec 5150000\nuser_usec 4100000\n",
        )
        .unwrap();
        let quota = CpuQuota::find_in(&control, root).unwrap();
        assert_eq!(quota.millicores, 1500);
        assert_eq!(quota.usage_usec(), Some(5_150_000));
        fs::write(unit.join("cpu.stat"), "").unwrap();
        assert_eq!(quota.usage_usec(), None);
    }

    #[test]
    fn limits_follow_a_change_in_memory_or_cpus() {
        let dir = tempfile::tempdir().unwrap();
        let workloads = dir.path().join("rein-workloads");
        let family_path = workloads.join("1");
        fs::create_dir_all(&family_path).unwrap();
        let host = Limits {
            cpu: 4000,
            bytes: 8 * GIB,
        };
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
            group: Group {
                path: Some(workloads.clone()),
            },
            live: std::sync::Mutex::default(),
        };
        super::super::lock(&device.live)
            .families
            .insert("f".into(), Arc::downgrade(&family));
        let limits = |path: &PathBuf| {
            let high = number(path.join("memory.high")).unwrap();
            let max = number(path.join("memory.max")).unwrap();
            assert!(high <= max);
            let cpu = fs::read_to_string(path.join("cpu.max")).unwrap();
            (max, cpu.trim().to_owned())
        };
        let follow = |host: io::Result<Limits>| {
            let live = super::super::lock(&device.live);
            device.follow(&live, host);
        };

        // Nothing changed, or the machine could not be read: no rewrite.
        follow(Ok(host));
        follow(Err(io::Error::other("unreadable")));
        assert_eq!(device.budget().host, host);

        // The VM grew to 16 GiB and 8 CPUs.
        let grown = Limits {
            cpu: 8000,
            bytes: 16 * GIB,
        };
        follow(Ok(grown));
        let new = Budget::new(grown);
        assert_eq!(device.budget().host, grown);
        assert_eq!(
            limits(&workloads),
            (new.device.bytes, format!("{} 100000", new.device.cpu * 100))
        );
        assert_eq!(
            limits(&family_path),
            (new.family.bytes, format!("{} 100000", new.family.cpu * 100))
        );

        // It shrank to 2 GiB, but one family's limits cannot be written: the
        // change is not recorded, so the next look tries again.
        let shrunk = Limits {
            cpu: 8000,
            bytes: 2 * GIB,
        };
        fs::rename(&family_path, dir.path().join("moved")).unwrap();
        follow(Ok(shrunk));
        assert_eq!(device.budget().host, grown);
        fs::rename(dir.path().join("moved"), &family_path).unwrap();
        follow(Ok(shrunk));
        let new = Budget::new(shrunk);
        assert_eq!(device.budget().host, shrunk);
        assert_eq!(limits(&workloads).0, new.device.bytes);
        assert_eq!(limits(&family_path).0, new.family.bytes);
        drop(family);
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
