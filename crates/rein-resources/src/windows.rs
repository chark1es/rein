//! Nested jobs, assigned outermost first while the leader is suspended.
//! Never retry outside the jobs. The leaf alone owns cancellation.
use super::{
    Budget, Limits, Tree, device, io,
    process_job::{Job, resume},
};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::{
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus},
        JobObjects::*,
        ProcessStatus::{
            GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
            PROCESS_MEMORY_COUNTERS_EX,
        },
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        SystemServices::JOB_OBJECT_MSG_JOB_MEMORY_LIMIT,
        Threading::{
            GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_QUERY_INFORMATION,
            PROCESS_VM_READ,
        },
    },
};

fn memory() -> io::Result<MEMORYSTATUSEX> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: initialized structure with its length set.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(status)
}

/// The machine at startup: a CPU count that cannot be read is one.
pub(super) fn initial_capacity() -> io::Result<Limits> {
    let status = memory()?;
    Ok(Limits {
        cpu: std::thread::available_parallelism().map_or(1, usize::from) as u64 * 1000,
        bytes: status.ullTotalPhys.min(status.ullTotalPageFile),
    })
}

/// The machine's memory and CPUs, or an error when any of it could not be
/// read; a live budget then keeps what it has instead of shrinking to a guess.
pub(super) fn capacity() -> io::Result<Limits> {
    let cpus = std::thread::available_parallelism()?;
    Ok(Limits {
        cpu: usize::from(cpus) as u64 * 1000,
        ..initial_capacity()?
    })
}

pub(super) fn available() -> Option<u64> {
    let status = memory().ok()?;
    Some(status.ullAvailPhys.min(status.ullAvailPageFile))
}

pub(super) struct Group {
    job: Job,
    port: Option<OwnedHandle>,
}

fn set<T>(job: &Job, class: JOBOBJECTINFOCLASS, value: &T) -> io::Result<()> {
    // SAFETY: the callers pair each information class with its Win32 structure.
    if unsafe {
        SetInformationJobObject(
            job.0,
            class,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as u32,
        )
    } == 0
    {
        return Err(io::Error::other(format!(
            "Windows could not apply job limit {class}: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

fn query<T: Default>(job: &Job, class: JOBOBJECTINFOCLASS) -> Option<T> {
    let mut value = T::default();
    // SAFETY: the two callers use the matching structure and its full size.
    let ok = unsafe {
        QueryInformationJobObject(
            job.0,
            class,
            (&raw mut value).cast(),
            size_of::<T>() as u32,
            null_mut(),
        )
    };
    (ok != 0).then_some(value)
}

const MEMORY_LIMIT: &str = "Windows denied a workload memory allocation. Reduce parallelism or close other workloads and retry";

/// Sets a job's memory and CPU limits, on a new job or a live one.
fn limit(job: &Job, limits: Limits, parent: Limits) -> io::Result<()> {
    let mut memory = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    memory.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
    memory.JobMemoryLimit = limits.bytes.try_into().unwrap_or(usize::MAX);
    set(job, JobObjectExtendedLimitInformation, &memory)?;
    // Nested CpuRate is relative to the capped parent, in 1/100 percent.
    let cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
        ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
        Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
            CpuRate: (limits.cpu * 10000 / parent.cpu) as u32,
        },
    };
    set(job, JobObjectCpuRateControlInformation, &cpu)
}

impl Group {
    fn limited(limits: Limits, parent: Limits) -> io::Result<Self> {
        let job = Job::new(true).ok_or_else(io::Error::last_os_error)?;
        limit(&job, limits, parent)?;
        // SAFETY: INVALID_HANDLE_VALUE creates a standalone port, owned here.
        let handle = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let port = unsafe { OwnedHandle::from_raw_handle(handle) };
        let association = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: null_mut(),
            CompletionPort: handle,
        };
        set(
            &job,
            JobObjectAssociateCompletionPortInformation,
            &association,
        )?;
        Ok(Self {
            job,
            port: Some(port),
        })
    }

    pub(super) fn device(budget: Budget) -> io::Result<Self> {
        Self::limited(budget.device, budget.host)
    }
    pub(super) fn pressure(&self, _: Budget) -> bool {
        // GlobalMemoryStatusEx supplies physical and commit headroom.
        false
    }
    pub(super) fn backend(&self) -> &'static str {
        "nested Windows jobs"
    }
    pub(super) fn family(&self, budget: Budget) -> io::Result<Self> {
        Self::limited(budget.family, budget.device)
    }
    /// Rewrites a device or family job's limits after the machine changed.
    pub(super) fn set_limits(&self, limits: Limits, parent: Limits) -> io::Result<()> {
        limit(&self.job, limits, parent)
    }
    pub(super) fn leaf(&self) -> io::Result<Self> {
        Ok(Self {
            job: Job::new(true).ok_or_else(io::Error::last_os_error)?,
            port: None,
        })
    }

    pub(super) fn end(&self) {
        self.job.terminate()
    }

    fn drain(&self, family: Option<&str>) {
        let Some(port) = &self.port else { return };
        let mut unresolved = false;
        // Bound the work done by a supervisor even under process churn.
        for _ in 0..1024 {
            let (mut code, mut key, mut data) = (0, 0, null_mut());
            // SAFETY: a live port and valid outputs. Job data encodes an
            // integer pid, never dereferenced as an OVERLAPPED pointer.
            if unsafe {
                GetQueuedCompletionStatus(port.as_raw_handle(), &mut code, &mut key, &mut data, 0)
            } == 0
            {
                break;
            }
            if code == JOB_OBJECT_MSG_JOB_MEMORY_LIMIT {
                // The session polling this port may be a sibling of the
                // offending terminal. Attribute only to a verified member.
                let process = open_process(data as usize as u32);
                let owner = device().ok().and_then(|device| {
                    let trees = super::lock(&device.live).trees.clone();
                    let mut candidates = trees
                        .iter()
                        .filter_map(std::sync::Weak::upgrade)
                        .filter(|tree| family.is_none_or(|id| tree.family.id == id));
                    if let Some(process) = process {
                        candidates.find(|tree| tree.group.contains(&process))
                    } else {
                        // A short-lived worker can already be gone. Only
                        // infer a launch when the family has a single leaf.
                        family?;
                        let first = candidates.next()?;
                        candidates.next().is_none().then_some(first)
                    }
                });
                if let Some(owner) = owner {
                    owner.hit(MEMORY_LIMIT);
                } else {
                    unresolved = true;
                }
                tracing::warn!(target: "rein_daemon::resources",
                    family,
                    pid = data as usize,
                    "Windows denied a workload memory allocation"
                );
            }
        }
        if unresolved && let (Some(id), Some(report)) = (family, super::REPORTER.get()) {
            report(id, MEMORY_LIMIT);
        }
    }

    pub(super) fn check(&self, tree: &Tree) {
        tree.family.group.drain(Some(&tree.family.id));
        if let Ok(device) = device() {
            device.group.drain(None);
        }
    }

    fn contains(&self, process: &OwnedHandle) -> bool {
        let mut member = 0;
        // SAFETY: both handles are owned and the output is writable.
        unsafe {
            IsProcessInJob(process.as_raw_handle(), self.job.0, &mut member) != 0 && member != 0
        }
    }

    pub(super) fn report(&self, tree: &Tree) {
        let worker = open_process(tree.pid.load(super::Ordering::Acquire))
            .filter(|process| self.contains(process))
            .and_then(|process| process_stats(process.as_raw_handle()));
        let memory: Option<JOBOBJECT_EXTENDED_LIMIT_INFORMATION> =
            query(&self.job, JobObjectExtendedLimitInformation);
        let cpu: Option<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> =
            query(&self.job, JobObjectBasicAccountingInformation);
        tracing::info!(target: "rein_daemon::resources", family = %tree.family.id, pid = tree.pid.load(super::Ordering::Acquire),
            worker_private_bytes = worker.map(|s| s.0), worker_handles = worker.map(|s| s.1),
            peak_commit_bytes = memory.map(|m| m.PeakJobMemoryUsed as u64),
            processes = cpu.map(|c| c.ActiveProcesses),
            cpu_ms = cpu.map(|c| (c.TotalUserTime + c.TotalKernelTime) / 10000),
            "workload job usage");
    }
}

/// The pids a job's process list holds, retried with a larger buffer while
/// the job grows between the calls. Empty when Windows will not say.
fn job_pids(job: &Job) -> Vec<u32> {
    // The header (two u32s) is followed by one usize per process.
    let start =
        std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
    let mut capacity: usize = 64;
    for _ in 0..4 {
        let words = start + capacity;
        let mut buffer = vec![0usize; words];
        let bytes = u32::try_from(words * size_of::<usize>()).unwrap_or(u32::MAX);
        // SAFETY: a writable, usize-aligned buffer of `bytes` bytes, which
        // covers JOBOBJECT_BASIC_PROCESS_ID_LIST's header and alignment.
        let ok = unsafe {
            QueryInformationJobObject(
                job.0,
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                bytes,
                null_mut(),
            )
        };
        // SAFETY: the buffer starts with the list's header in both cases:
        // a short buffer still reports how many processes are assigned.
        let header = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let assigned = header.NumberOfAssignedProcesses as usize;
        if ok != 0 {
            let listed = (header.NumberOfProcessIdsInList as usize).min(capacity);
            return buffer[start..start + listed]
                .iter()
                .filter_map(|pid| u32::try_from(*pid).ok())
                .filter(|pid| *pid != 0)
                .collect();
        }
        if assigned <= capacity {
            return Vec::new();
        }
        capacity = assigned + 16;
    }
    Vec::new()
}

impl Tree {
    pub(super) fn group_members(&self) -> Vec<super::Member> {
        job_pids(&self.group.job)
            .into_iter()
            .map(|pid| super::Member { pid, start: None })
            .collect()
    }

    /// Attach either a suspended harness or a waiting PTY trampoline.
    /// The caller owns the live child and must kill it on any error.
    pub fn attach(&self, pid: u32, process: Option<RawHandle>, suspended: bool) -> io::Result<()> {
        let process = process.ok_or_else(|| io::Error::other("missing Windows process handle"))?;
        for group in [&device()?.group, &self.family.group, &self.group] {
            if !group.job.assign(process) {
                return Err(io::Error::other(format!(
                    "Windows could not enforce Rein's job limits: {}",
                    io::Error::last_os_error()
                )));
            }
        }
        self.started(pid)?;
        if suspended {
            resume(pid)?
        }
        Ok(())
    }
}

fn open_process(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: a successful call returns one owned kernel handle.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
        (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
    }
}

fn process_stats(process: HANDLE) -> Option<(u64, u32)> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&counters) as u32;
    let mut handles = 0;
    // SAFETY: a live process handle and two valid output buffers.
    unsafe {
        if K32GetProcessMemoryInfo(process, (&raw mut counters).cast(), size) == 0
            || GetProcessHandleCount(process, &mut handles) == 0
        {
            return None;
        }
    }
    Some((counters.PrivateUsage as u64, handles))
}

pub(super) fn diagnostics(trees: usize) {
    // SAFETY: the current process pseudo-handle needs no close.
    let daemon = process_stats(unsafe { GetCurrentProcess() });
    let mut info = PERFORMANCE_INFORMATION::default();
    // SAFETY: a sized Win32 output structure.
    if unsafe { GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32) } != 0 {
        tracing::info!(target: "rein_daemon::resources", trees, daemon_handles = daemon.map(|d| d.1), daemon_private_bytes = daemon.map(|d| d.0),
            available_bytes = (info.PhysicalAvailable * info.PageSize) as u64,
            commit_limit_bytes = (info.CommitLimit * info.PageSize) as u64,
            committed_bytes = (info.CommitTotal * info.PageSize) as u64,
            "daemon resource sample");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    fn worker(mode: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "windows::tests::sleeping_worker"])
            .env("REIN_TEST_JOB_WORKER", mode)
            .stdout(Stdio::null());
        command
    }

    #[test]
    fn sleeping_worker() {
        match std::env::var("REIN_TEST_JOB_WORKER").as_deref() {
            Ok("leader") => {
                worker("child").status().unwrap();
            }
            Ok("child") => std::thread::sleep(Duration::from_secs(8)),
            Ok("cpu") => {
                // Spin until the test kills it. The bound only ends a
                // worker whose test died first.
                let until = Instant::now() + Duration::from_secs(60);
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
            }
            Ok("allocation") => {
                // Request more commit than the entire test job permits.
                // Never touch the pages, even if a broken cap allows it.
                let mut bytes = Vec::<u8>::new();
                assert!(bytes.try_reserve_exact(32 * 1024 * 1024).is_err());
            }
            _ => {}
        }
    }

    #[test]
    fn nested_cpu_rate_limits_measured_worker_time() {
        // A 0.25-core family inside a 1-core parent: a 2500 relative rate.
        // If Windows read that rate as 25% of the whole machine instead of
        // the parent, only the 1-core parent would bind, and the
        // single-threaded worker would get about 1 core on any host with 4+
        // logical CPUs (0.5 on two). A 1-CPU host gets a 0.5-core parent
        // instead, so the misread rate (50% of the machine) still reads 0.5.
        let host = capacity().unwrap();
        let parent = Limits {
            cpu: if host.cpu <= 1000 { 500 } else { 1000 },
            bytes: 128 * super::super::MIB,
        };
        let outer = Group::limited(parent, host).unwrap();
        let family = Group::limited(
            Limits {
                cpu: 250,
                bytes: 96 * super::super::MIB,
            },
            parent,
        )
        .unwrap();
        let leaf = family.leaf().unwrap();
        let mut child = worker("cpu")
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        if ![&outer, &family, &leaf]
            .iter()
            .all(|g| g.job.assign(child.as_raw_handle()))
            || resume(child.id()).is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            panic!("failed to launch CPU worker inside nested jobs");
        }
        // Job time is in 100 ns units.
        let used = || {
            let accounting = query::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>(
                &family.job,
                JobObjectBasicAccountingInformation,
            )
            .unwrap();
            (accounting.TotalKernelTime + accounting.TotalUserTime) as f64 / 10_000_000.0
        };
        // Windows lets a new job run above its cap at first: the worker's
        // first second averaged 0.33 to 0.45 cores against this 0.25 cap,
        // which pushed CI's whole-life average to 0.342. Measure only the
        // enforced rate, over a window that starts after that burst and
        // ends while the worker is still spinning.
        std::thread::sleep(Duration::from_secs(1));
        let (from, before) = (Instant::now(), used());
        std::thread::sleep(Duration::from_secs(2));
        let (seconds, elapsed) = (used() - before, from.elapsed());
        let running = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(running, "the CPU worker stopped before the window ended");
        let cores = seconds / elapsed.as_secs_f64();
        eprintln!(
            "Nested Windows CPU cap: {seconds:.3} CPU seconds in {elapsed:?} ({cores:.3} cores)"
        );
        // Half to 1.6 times the target. Clock-tick accounting adds about
        // 0.01 over two seconds; a parent-only cap measures 0.5 or more.
        assert!(
            (0.125..0.4).contains(&cores),
            "expected a quarter core, measured {cores:.3}"
        );
    }

    #[test]
    fn windows_refuses_an_allocation_beyond_the_job_commit_limit() {
        let host = capacity().unwrap();
        let group = Group::limited(
            Limits {
                cpu: host.cpu / 2,
                bytes: 24 * 1024 * 1024,
            },
            host,
        )
        .unwrap();
        let mut child = worker("allocation")
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        if !group.job.assign(child.as_raw_handle()) || resume(child.id()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("failed to launch allocation test worker in a job");
        }
        assert!(child.wait().unwrap().success());
    }

    fn launch(id: &str) -> (std::sync::Arc<Tree>, Child) {
        let tree = Tree::prepare(id).unwrap();
        let mut child = worker("leader")
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        if let Err(error) = tree.attach(child.id(), Some(child.as_raw_handle()), true) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("failed to attach test process: {error}");
        }
        (tree, child)
    }

    fn active(group: &Group) -> u32 {
        query::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>(
            &group.job,
            JobObjectBasicAccountingInformation,
        )
        .unwrap()
        .ActiveProcesses
    }

    // The Windows CI runner supplies the repository's version of
    // playwright-core and its preinstalled Chrome. No network navigation.
    // Prints how long each step took, for the CI log.
    const BROWSER_DRIVER: &str = r#"
        const start = Date.now();
        (async () => {
            const t0 = start;
            const { chromium } = require('playwright-core');
            const t1 = Date.now();
            console.error(`Browser driver: require ${t1 - t0} ms`);
            const browser = await chromium.launch({ channel: 'chrome', timeout: 120000 });
            const t2 = Date.now();
            console.error(`Browser driver: launch ${t2 - t1} ms`);
            try {
                const page = await browser.newPage();
                await page.setContent('<title>Rein test</title>');
                if (await page.title() !== 'Rein test') throw Error('renderer failed');
            } finally {
                await browser.close();
            }
            console.error(`Browser driver: page and close ${Date.now() - t2} ms`);
        })().catch(error => {
            console.error(`Browser driver failed after ${Date.now() - start} ms:`, error);
            process.exit(1);
        });
    "#;

    /// Start the browser driver suspended, let `attach` place it in its
    /// jobs and resume it, and call `end` if it outlives `limit`.
    fn drive_browser(
        attach: impl FnOnce(&Child) -> io::Result<()>,
        end: impl FnOnce(),
        limit: Duration,
    ) -> Option<std::process::ExitStatus> {
        let mut child = Command::new("node")
            .args(["-e", BROWSER_DRIVER])
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        if let Err(error) = attach(&child) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("failed to attach browser driver: {error}");
        }
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                end();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn windows_browser_workers_join_the_thread_job() {
        if std::env::var_os("REIN_TEST_PLAYWRIGHT").is_none() {
            return;
        }
        // Start Chrome once with no limits first. On fresh CI runners the
        // first launch inside the thread's 2-core job sometimes passed the
        // old 15 s launch timeout, while a warm launch under the same cap
        // took under a second on a desktop. A cold start (disk cache, a
        // virus scan of Chrome's binaries) is the runner's cost, so pay it
        // here, where a failure says so. The job without limits only ends
        // Chrome if the driver hangs.
        let warm = Job::new(true).unwrap();
        let unlimited = |child: &Child| {
            if !warm.assign(child.as_raw_handle()) {
                return Err(io::Error::last_os_error());
            }
            resume(child.id())
        };
        match drive_browser(unlimited, || warm.terminate(), Duration::from_secs(180)) {
            Some(status) if status.success() => {}
            status => panic!(
                "Chrome did not start even without Rein's job limits ({status:?}): a runner problem"
            ),
        }
        let tree = Tree::prepare("browser-test").unwrap();
        // Playwright's 120 s launch timeout ends first, so a slow start
        // fails with Playwright's own message in the log.
        let status = drive_browser(
            |child| tree.attach(child.id(), Some(child.as_raw_handle()), true),
            || tree.end(),
            Duration::from_secs(180),
        )
        .expect("browser driver timed out inside the thread job");
        assert!(
            status.success(),
            "browser driver failed inside the thread job"
        );
        // Cumulative membership includes short-lived browser workers.
        for group in [&tree.group, &tree.family.group] {
            let stats = query::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>(
                &group.job,
                JobObjectBasicAccountingInformation,
            )
            .unwrap();
            assert!(
                stats.TotalProcesses >= 3,
                "expected driver, browser and workers"
            );
        }
    }

    #[test]
    fn nested_jobs_count_descendants_and_cancel_one_leaf() {
        let (one, mut a) = launch("one");
        let (sibling, mut b) = launch("one");
        let (two, mut c) = launch("two");
        let d = device().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while active(&d.group) < 6 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(active(&one.family.group), 4);
        assert_eq!(active(&two.family.group), 2);
        // Windows returns the enforced job commit ceiling in whole pages.
        let mut info = PERFORMANCE_INFORMATION::default();
        // SAFETY: a sized Win32 output structure.
        assert_ne!(
            unsafe { GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32) },
            0
        );
        let page = info.PageSize as u64;
        for (group, limits, rate) in [
            (&d.group, d.budget().device, 8000),
            // The child job's rate is relative to the 80% parent.
            (&one.family.group, d.budget().family, 6250),
        ] {
            let memory: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
                query(&group.job, JobObjectExtendedLimitInformation).unwrap();
            assert_eq!(memory.JobMemoryLimit as u64, limits.bytes / page * page);
            let cpu: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION =
                query(&group.job, JobObjectCpuRateControlInformation).unwrap();
            assert_ne!(cpu.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, 0);
            // SAFETY: CpuRate is the active union member for HARD_CAP.
            assert_eq!(unsafe { cpu.Anonymous.CpuRate }, rate);
        }
        one.end();
        assert!(!a.wait().unwrap().success());
        while active(&one.group) != 0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(active(&d.group), 4);
        sibling.end();
        two.end();
        assert!(!b.wait().unwrap().success());
        assert!(!c.wait().unwrap().success());
    }
}
