//! No delegated controllers (including macOS). Keep identities of observed
//! descendants across reparenting. RSS includes shared pages and sampling
//! cannot see every short-lived process. Never act on a bare remembered pid.
use super::{Arc, Budget, HashMap, Ordering, Tree, lock};

pub(super) struct Affinity {
    #[cfg(target_os = "linux")]
    mask: Option<libc::cpu_set_t>,
}

impl Affinity {
    pub(super) fn new(budget: Budget, family: &str) -> Self {
        #[cfg(target_os = "linux")]
        {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hash = DefaultHasher::new();
            family.hash(&mut hash);
            // All families draw from the same restricted set. Rotate the
            // subset within it so two builds need not share every core.
            // SAFETY: both sets are sized cpu_set_t, indices below CPU_SETSIZE.
            unsafe {
                let mut allowed = std::mem::zeroed();
                if libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut allowed) != 0 {
                    return Self { mask: None };
                }
                let pool: Vec<_> = (0..libc::CPU_SETSIZE as usize)
                    .filter(|&i| libc::CPU_ISSET(i, &allowed))
                    .take((budget.device.cpu / 1000).max(1) as usize)
                    .collect();
                if pool.is_empty() {
                    return Self { mask: None };
                }
                let mut mask = std::mem::zeroed();
                for i in 0..(budget.family.cpu / 1000).max(1) as usize {
                    libc::CPU_SET(
                        pool[(hash.finish() as usize % pool.len() + i) % pool.len()],
                        &mut mask,
                    );
                }
                Self { mask: Some(mask) }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (budget, family);
            Self {}
        }
    }

    pub(super) fn apply(&self, pid: i32) {
        #[cfg(target_os = "linux")]
        if let Some(mask) = &self.mask {
            // SAFETY: valid local set, no allocation in the child.
            unsafe {
                libc::sched_setaffinity(pid, size_of::<libc::cpu_set_t>(), mask);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Process {
    pub(super) pid: u32,
    parent: u32,
    pub(super) start: u64,
    pub bytes: u64,
    cpu_ms: u64,
}

#[cfg(target_os = "linux")]
pub(super) fn process(pid: u32) -> Option<Process> {
    let line = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let end = line.iter().rposition(|b| *b == b')')?;
    let mut fields = std::str::from_utf8(&line[end + 1..])
        .ok()?
        .split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let user = fields.nth(9)?.parse::<u64>().ok()?;
    let kernel = fields.next()?.parse::<u64>().ok()?;
    let start = fields.nth(6)?.parse().ok()?;
    let rss = fields.nth(1)?.parse::<u64>().ok()?;
    // SAFETY: constant sysconf queries.
    let (page, ticks) = unsafe {
        (
            libc::sysconf(libc::_SC_PAGESIZE),
            libc::sysconf(libc::_SC_CLK_TCK),
        )
    };
    Some(Process {
        pid,
        parent,
        start,
        bytes: rss * page as u64,
        cpu_ms: (user + kernel) * 1000 / ticks.max(1) as u64,
    })
}

#[cfg(target_os = "macos")]
pub(super) fn process(pid: u32) -> Option<Process> {
    // SAFETY: sized, initialized buffer, read only on a complete result.
    unsafe {
        let mut info: libc::proc_taskallinfo = std::mem::zeroed();
        let size = size_of_val(&info) as i32;
        if libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTASKALLINFO,
            0,
            (&raw mut info).cast(),
            size,
        ) != size
        {
            return None;
        }
        Some(Process {
            pid,
            parent: info.pbsd.pbi_ppid,
            start: info.pbsd.pbi_start_tvsec * 1_000_000 + info.pbsd.pbi_start_tvusec,
            bytes: info.ptinfo.pti_resident_size,
            cpu_ms: (info.ptinfo.pti_total_user + info.ptinfo.pti_total_system) / 1_000_000,
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn process(_: u32) -> Option<Process> {
    None
}

/// The sampler can use a partial snapshot. Launch cleanup also needs to
/// know whether every pid was enumerated so it can retry an incomplete scan.
fn table() -> Vec<Process> {
    let mut processes = Vec::new();
    visit_pids(|pid| processes.extend(process(pid)));
    processes
}

#[cfg(target_os = "linux")]
pub(super) fn visit_pids(mut visit: impl FnMut(u32)) -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return false;
    };
    let mut complete = true;
    for entry in dir {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        if let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        {
            visit(pid);
        }
    }
    complete
}

#[cfg(target_os = "macos")]
pub(super) fn visit_pids(mut visit: impl FnMut(u32)) -> bool {
    // SAFETY: null buffer requests the count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return false;
    }
    let mut pids = vec![0u32; count as usize + 128];
    let Ok(bytes) = i32::try_from(size_of_val(pids.as_slice())) else {
        return false;
    };
    // SAFETY: writable pid array and its exact byte length.
    let used = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if used <= 0 {
        return false;
    }
    let complete = (used as usize) < pids.len();
    for pid in pids.into_iter().take(used as usize) {
        visit(pid);
    }
    complete
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn visit_pids(_: impl FnMut(u32)) -> bool {
    false
}

#[derive(Default)]
pub(super) struct Tracked(HashMap<u32, Process>, Launch);

/// The launch's environment marker and its leader's start time.
#[derive(Default)]
struct Launch {
    marker: Option<String>,
    since: Option<u64>,
}

impl Tracked {
    pub(super) fn start(&mut self, pid: u32) {
        if let Some(root) = process(pid) {
            self.1.since = Some(root.start);
            self.0.insert(pid, root);
        }
    }

    pub(super) fn mark(&mut self, marker: &str) {
        self.1.marker = Some(marker.to_owned());
    }

    /// The processes sampled as this launch's, its leader included, with
    /// the start time each had when it was sampled.
    pub(super) fn members(&self) -> Vec<super::Member> {
        self.0
            .values()
            .map(|process| super::Member {
                pid: process.pid,
                start: Some(process.start),
            })
            .collect()
    }

    /// The launch's marker and its leader's start time, once both are known.
    pub(super) fn marker(&self) -> Option<(&str, u64)> {
        Some((self.1.marker.as_deref()?, self.1.since?))
    }

    fn update(&mut self, table: &[Process]) -> (u64, u64) {
        let mut next: HashMap<_, _> = table
            .iter()
            .filter(|p| self.0.get(&p.pid).is_some_and(|old| old.start == p.start))
            .map(|p| (p.pid, *p))
            .collect();
        loop {
            let before = next.len();
            for p in table {
                if next
                    .get(&p.parent)
                    .is_some_and(|parent| parent.start <= p.start)
                {
                    next.insert(p.pid, *p);
                }
            }
            if next.len() == before {
                break;
            }
        }
        let mut bytes = 0;
        let mut delta = 0;
        for p in next.values() {
            bytes += p.bytes;
            if let Some(old) = self.0.get(&p.pid).filter(|old| old.start == p.start) {
                delta += p.cpu_ms.saturating_sub(old.cpu_ms);
            }
        }
        self.0 = next;
        (bytes, delta)
    }

    pub(super) fn refresh(&mut self) {
        if !self.0.is_empty() {
            self.update(&table());
        }
    }

    pub(super) fn end(mut self) -> Option<impl FnOnce() + Send + 'static> {
        self.refresh();
        for p in self.0.values() {
            if p.pid > 1
                && p.pid != std::process::id()
                && process(p.pid).is_some_and(|now| now.start == p.start)
            {
                // SAFETY: a positive process id rechecked immediately above.
                unsafe {
                    libc::kill(p.pid as i32, libc::SIGKILL);
                }
            }
        }
        // Return the expensive marker search separately. The caller can
        // release the tree lock and schedule the scan on a blocking thread.
        //
        // A job serving on a port is ended like any other (ADR-203): ending a
        // launch ends all of it, as a cgroup or a Windows job does. What keeps
        // a dev server the person is previewing alive is the idle reaper,
        // which leaves the session (and so this tree) running while an agent
        // server listens.
        let marker = self.1.marker?;
        let since = self.1.since?;
        Some(move || {
            super::launch::end_marked(&marker, since, super::launch::Listeners::End, None);
        })
    }
}

#[derive(Default)]
pub(super) struct Sampler {
    last: Option<std::time::Instant>,
}

impl Sampler {
    pub(super) fn sample(&mut self, trees: &[Arc<Tree>], budget: Budget, report: bool) {
        if trees.is_empty() {
            super::BUSY.store(false, Ordering::Release);
            self.last = None;
            return;
        }
        let table = table();
        if table.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        let elapsed = self
            .last
            .replace(now)
            .map(|last| now.duration_since(last).as_millis().max(1) as u64);
        let mut totals = HashMap::new();
        let mut device = (0, 0);
        let mut usage = Vec::new();
        for tree in trees {
            let (bytes, delta) = lock(&tree.tracked).update(&table);
            let cpu = elapsed.map_or(0, |ms| delta * 1000 / ms);
            let total = totals.entry(&tree.family.id).or_insert((0, 0));
            total.0 += bytes;
            total.1 += cpu;
            device.0 += bytes;
            device.1 += cpu;
            usage.push((tree, bytes));
            if report {
                tracing::info!(target: "rein_daemon::resources", family = %tree.family.id, pid = tree.pid.load(Ordering::Acquire), bytes, cpu_millis_per_second = cpu, "sampled workload usage");
            }
        }
        // Stop just the largest contributing tree and measure again before
        // acting on another. Preserve every other terminal and session.
        let over = totals
            .values()
            .any(|(bytes, _)| *bytes > budget.family.bytes);
        if (over || device.0 > budget.device.bytes)
            && let Some((tree, bytes)) = usage
                .iter()
                .filter(|(t, _)| !over || totals[&t.family.id].0 > budget.family.bytes)
                .max_by_key(|(_, bytes)| *bytes)
        {
            tracing::warn!(target: "rein_daemon::resources",
                bytes,
                device_bytes = device.0,
                family_bytes = totals[&tree.family.id].0,
                "sampled memory budget exceeded"
            );
            tree.hit("Rein stopped this workload at the memory limit. Reduce parallelism or close other workloads and retry");
            tree.end();
        }
        let busy = device.1 > budget.device.cpu
            || totals.values().any(|(_, cpu)| *cpu > budget.family.cpu);
        super::BUSY.store(busy, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detached_children_stay_charged_but_reused_ids_do_not() {
        let p = |pid, parent, start| Process {
            pid,
            parent,
            start,
            bytes: 10,
            cpu_ms: 1,
        };
        let root = p(2, 1, 7);
        let mut tracked = Tracked(HashMap::from([(2, root)]), Launch::default());
        assert_eq!(
            tracked
                .update(&[p(4, 3, 10), root, p(3, 2, 8), p(1, 0, 1)])
                .0,
            30
        );
        assert_eq!(tracked.update(&[p(4, 1, 10), p(3, 1, 20)]).0, 10);
        assert_eq!(tracked.update(&[p(4, 1, 22)]).0, 0);
    }

    /// A job that left the leader's tree before the first sample was never
    /// tracked, but it carries the launch's marker: ending the launch ends
    /// it too.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn ending_a_launch_ends_a_job_that_left_before_the_first_sample() {
        use std::process::Command;
        let marker = format!(
            "fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        );
        let sleep = || {
            Command::new("sleep")
                .arg("30")
                .env(super::super::launch::ENV, &marker)
                .spawn()
                .expect("sleep")
        };
        let mut leader = sleep();
        let mut tracked = Tracked::default();
        tracked.mark(&marker);
        tracked.start(leader.id());
        // Started after the leader and outside its tree.
        let mut escaped = sleep();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let scan = tracked.end().expect("a separate marker scan");
        assert!(escaped.try_wait().unwrap().is_none());
        std::thread::spawn(scan).join().unwrap();
        assert!(!leader.wait().expect("wait").success());
        assert!(!escaped.wait().expect("wait").success());
    }

    /// Ending a launch ends its jobs that serve on a port too, as a cgroup
    /// or a Windows job does: the idle reaper, not the tree's end, is what
    /// keeps a previewed dev server alive (ADR-203).
    #[cfg(target_os = "linux")]
    #[test]
    fn ending_a_launch_ends_a_detached_job_that_serves_on_a_port() {
        use std::io::BufRead as _;
        use std::process::{Command, Stdio};
        let Some(python) = std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .map(|dir| dir.join("python3"))
            .find(|candidate| candidate.is_file())
        else {
            eprintln!("python3 not found; skipped");
            return;
        };
        let marker = format!(
            "fallback-listener-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        );
        let mut leader = Command::new("sleep")
            .arg("30")
            .env(super::super::launch::ENV, &marker)
            .spawn()
            .expect("sleep");
        let mut tracked = Tracked::default();
        tracked.mark(&marker);
        tracked.start(leader.id());
        // Outside the leader's tree, serving on a port.
        let mut server = Command::new(python)
            .args([
                "-c",
                "import socket,time\ns=socket.socket()\ns.bind(('127.0.0.1',0))\ns.listen()\nprint('up',flush=True)\ntime.sleep(30)",
            ])
            .env(super::super::launch::ENV, &marker)
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3");
        let mut line = String::new();
        std::io::BufReader::new(server.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("up");
        let scan = tracked.end().expect("a separate marker scan");
        std::thread::spawn(scan).join().unwrap();
        assert!(!leader.wait().expect("wait").success());
        assert!(
            !server.wait().expect("wait").success(),
            "the listening job was ended with its launch"
        );
    }
}
