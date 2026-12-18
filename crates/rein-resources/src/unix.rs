use super::{Budget, Limits, Tree, device, fallback, io};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "linux")]
fn current() -> Option<PathBuf> {
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::/"))?;
    if relative.split('/').any(|part| part == "..") {
        return None;
    }
    Some(PathBuf::from("/sys/fs/cgroup").join(relative))
}

#[cfg(target_os = "linux")]
fn memory(field: &str) -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let kib = text
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    Some(kib * 1024)
}

pub(super) fn capacity() -> io::Result<Limits> {
    let mut limits = Limits {
        cpu: std::thread::available_parallelism().map_or(1, usize::from) as u64 * 1000,
        bytes: 4 * 1024 * super::MIB,
    };
    #[cfg(target_os = "linux")]
    {
        limits.bytes = memory("MemTotal:").unwrap_or(limits.bytes);
        if let Some(path) = current() {
            for dir in path
                .ancestors()
                .take_while(|p| p.starts_with("/sys/fs/cgroup"))
            {
                if let Some(max) = number(dir.join("memory.max")) {
                    limits.bytes = limits.bytes.min(max);
                }
                if let Ok(line) = fs::read_to_string(dir.join("cpu.max")) {
                    let mut fields = line.split_whitespace();
                    if let (Some(quota), Some(period)) = (
                        fields.next().and_then(|s| s.parse::<u64>().ok()),
                        fields
                            .next()
                            .and_then(|s| s.parse::<u64>().ok())
                            .filter(|p| *p > 0),
                    ) {
                        limits.cpu = limits.cpu.min(quota.saturating_mul(1000) / period);
                    }
                }
            }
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

/// Whether a previous run's workload group may be cleared, given the
/// `cgroup.procs` of the unit's control group before this daemon joined it:
/// only when no earlier daemon still sits there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn may_reclaim(earlier_daemon: &str) -> bool {
    earlier_daemon.trim().is_empty()
}

/// Ends every process in a previous run's workload group and its children
/// (`cgroup.kill` reaches the whole subtree), then removes the groups.
#[cfg(target_os = "linux")]
fn reclaim(workloads: &std::path::Path) -> io::Result<()> {
    if workloads.join("cgroup.kill").exists() {
        fs::write(workloads.join("cgroup.kill"), "1")?;
    }
    // A killed task takes a moment to leave its group.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match remove_groups(workloads) {
            Ok(()) => return Ok(()),
            Err(error) if std::time::Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
}

/// Removes a cgroup and its child groups, deepest first. A cgroup's control
/// files go with its directory; only directories are removed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn remove_groups(group: &std::path::Path) -> io::Result<()> {
    for entry in fs::read_dir(group)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_groups(&entry.path())?;
        }
    }
    fs::remove_dir(group)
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
        let mut bytes = memory("MemAvailable:")?;
        if let Some(path) = current() {
            for dir in path
                .ancestors()
                .take_while(|p| p.starts_with("/sys/fs/cgroup"))
            {
                if let (Some(max), Some(used)) = (number(dir.join("memory.max")), working_set(dir))
                {
                    bytes = bytes.min(max.saturating_sub(used));
                }
            }
        }
        Some(bytes)
    }
    #[cfg(not(target_os = "linux"))]
    None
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
        // Read before this daemon joins it: a daemon from an earlier run that
        // still lives sits there, and what it started is its own.
        let earlier_daemon = fs::read_to_string(control.join("cgroup.procs")).unwrap_or_default();
        fs::create_dir_all(&control)?;
        fs::write(control.join("cgroup.procs"), "0")?;
        fs::write(parent.join("cgroup.subtree_control"), "+cpu +memory")?;
        let workloads = parent.join("rein-workloads");
        // A previous daemon may have died before dropping the device group,
        // leaving its family and leaf groups and maybe agents that outlived
        // it. This unit is private to rein (checked above), so when no
        // earlier daemon is still in it, that group is rein's own: end what
        // runs there and remove it, rather than running unbounded on
        // sampling next to agents that should be gone (ADR-202). With an
        // earlier daemon still there, never touch it.
        if workloads.exists() && fs::remove_dir(&workloads).is_err() {
            let reclaimed = if may_reclaim(&earlier_daemon) {
                reclaim(&workloads)
            } else {
                Err(io::Error::other(
                    "an earlier daemon still runs in this unit",
                ))
            };
            reclaimed.inspect_err(|error| {
                tracing::error!(target: "rein_daemon::resources", %error,
                    "cannot reclaim the previous workload cgroup, falling back to sampling");
            })?;
            tracing::warn!(target: "rein_daemon::resources",
                "ended and removed the workload cgroup a previous daemon left behind");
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
            fs::write(
                path.join("cpu.max"),
                format!("{} 100000", (limits.cpu * 100).max(1000)),
            )?;
            fs::write(
                path.join("memory.high"),
                (limits.bytes * 9 / 10).to_string(),
            )?;
            fs::write(path.join("memory.max"), limits.bytes.to_string())?;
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
        let affinity = fallback::Affinity::new(device()?.budget, &self.family.id);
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
                fallback::Affinity::new(device()?.budget, &self.family.id).apply(pid as i32);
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

    /// A previous run's group is cleared only when no earlier daemon still
    /// sits in the unit's control group.
    #[test]
    fn only_an_ownerless_previous_workload_group_is_reclaimed() {
        assert!(may_reclaim(""));
        assert!(may_reclaim("\n"));
        assert!(!may_reclaim("4242\n"));
    }

    /// The family and leaf groups a dead daemon left are removed deepest
    /// first, so the device group can be made again.
    #[test]
    fn a_left_behind_group_tree_is_removed_deepest_first() {
        let dir = tempfile::tempdir().unwrap();
        let workloads = dir.path().join("rein-workloads");
        fs::create_dir_all(workloads.join("1").join("2")).unwrap();
        fs::create_dir_all(workloads.join("3")).unwrap();
        remove_groups(&workloads).unwrap();
        assert!(!workloads.exists());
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
                (&one.family.group, d.budget.family),
                (&d.group, d.budget.device),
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
            let mut budget = device().unwrap().budget;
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
