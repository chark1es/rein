//! Reading the machine: memory, disk, CPU load and the process table
//! (ADR-140).
//!
//! Every read here is cheap (a few small files, or one system call per
//! volume) except the process table, which the caller asks for only while
//! memory or CPU is short. What a platform cannot read is `None`, and its
//! level stays where it was.
//!
//! - **Linux:** `/proc/meminfo`'s `MemAvailable`, `statvfs`, the load
//!   average with idle time from `/proc/stat`, and `/proc/<pid>/stat`. In a
//!   container or a unit with limits, memory and CPU are rein's cgroup's:
//!   its `memory.max` caps the total and what is available (the reading that
//!   admits new work), and idle time is that of the `cpu.max` quota, never
//!   more than the host has idle. Load is divided by the same quota, so half
//!   a CPU with one runnable task is twice overloaded.
//! - **macOS:** the kernel's own memory-pressure level, `statvfs`, the load
//!   average, and `ps` for the process table.
//! - **Windows:** available memory and free disk space; Windows has no load
//!   average, so CPU overload is not reported, and agents are not named.

use std::path::{Path, PathBuf};

use super::agents::Proc;
use super::levels::{Sample, Volume};

/// Reads one sample at a time, keeping what a rate needs between them.
#[derive(Debug, Default)]
pub(crate) struct SystemReader {
    /// `/proc/stat`'s idle and total CPU ticks at the last sample (Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    cpu_ticks: Option<(u64, u64)>,
    /// The CPU quota's cgroup usage at the last sample, and when (Linux).
    #[cfg(target_os = "linux")]
    quota_usage: Option<(rein_harness::resources::CpuQuota, u64, std::time::Instant)>,
}

impl SystemReader {
    /// Memory, disk on `paths`' volumes, and CPU load.
    pub(crate) fn sample(&mut self, paths: &[PathBuf]) -> Sample {
        let (memory_available, memory_total, memory_verdict) = memory();
        #[cfg(target_os = "linux")]
        let (cores, load_per_core, cpu_idle) = match rein_harness::resources::CpuCapacity::read() {
            Some(cpu) => {
                let cpus = cpu.millicores as f64 / 1000.0;
                (
                    Some(cpus),
                    load_per_core(cpus),
                    self.cpu_idle(cpu.quota, cpus),
                )
            }
            None => (None, None, None),
        };
        #[cfg(not(target_os = "linux"))]
        let cores = std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as f64);
        #[cfg(all(unix, not(target_os = "linux")))]
        let (load_per_core, cpu_idle) = (cores.and_then(load_per_core), None);
        #[cfg(not(unix))]
        let (load_per_core, cpu_idle) = (None, None);
        Sample {
            memory_available,
            memory_total,
            memory_verdict,
            volumes: volumes(paths),
            cores,
            load_per_core,
            cpu_idle,
        }
    }

    #[cfg(target_os = "linux")]
    fn cpu_idle(
        &mut self,
        quota: Option<rein_harness::resources::CpuQuota>,
        cpus: f64,
    ) -> Option<f64> {
        let text = std::fs::read_to_string("/proc/stat").ok()?;
        let now = parse_cpu_ticks(&text)?;
        let usage = quota.as_ref().and_then(|quota| {
            let used = quota.usage_usec()?;
            Some((quota.clone(), used, std::time::Instant::now()))
        });
        let previous = std::mem::replace(&mut self.quota_usage, usage.clone());
        let before = self.cpu_ticks.replace(now)?;
        let total = now.1.checked_sub(before.1)?;
        let idle = now.0.checked_sub(before.0)?;
        if total == 0 {
            return None;
        }
        let host_idle = idle as f64 / total as f64;
        if quota.is_none() {
            return Some(host_idle);
        }
        let used = match (previous, usage) {
            (Some((was, before, then)), Some((is, now, at))) if was == is => {
                let wall = at.duration_since(then).as_micros() as f64;
                (wall > 0.0).then(|| now.saturating_sub(before) as f64 / wall)
            }
            _ => None,
        };
        Some(quota_idle(host_idle, online_cpus(&text), cpus, used))
    }
}

/// `/proc/stat`'s first line as (idle + iowait, total) ticks.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_cpu_ticks(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    let ticks: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|field| field.parse().ok())
        .collect();
    if ticks.len() < 4 {
        return None;
    }
    // user nice system idle iowait irq softirq steal; guest time is already
    // in user and nice.
    let idle = ticks[3] + ticks.get(4).copied().unwrap_or(0);
    let total = ticks.iter().take(8).sum();
    Some((idle, total))
}

/// The number of CPUs `/proc/stat` lists (`cpu0`, `cpu1`, …).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn online_cpus(text: &str) -> usize {
    text.lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count()
}

/// The idle share of a CPU quota: the CPUs it has free (the quota less what
/// its cgroup used, or all of it when usage could not be read), but never
/// more than the host has idle, because agents in other cgroups load the
/// host too. A saturated container on an idle host reads busy, and an idle
/// container on a host busy with other tenants reads as busy as the host's
/// free CPUs leave it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn quota_idle(
    host_idle: f64,
    host_cpus: usize,
    quota_cpus: f64,
    used_cpus: Option<f64>,
) -> f64 {
    let host_cpus = host_cpus as f64;
    if host_cpus <= 0.0 || quota_cpus <= 0.0 {
        return host_idle;
    }
    let capacity = quota_cpus.min(host_cpus);
    let free = used_cpus.map_or(capacity, |used| (capacity - used).max(0.0));
    (free.min(host_idle * host_cpus) / capacity).clamp(0.0, 1.0)
}

/// The one-minute load average per CPU rein may use, fractions included.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn load_per_cpu(load: f64, cpus: f64) -> Option<f64> {
    (cpus > 0.0).then(|| load / cpus)
}

/// `/proc/meminfo`'s `MemAvailable` and `MemTotal`, in bytes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_meminfo(text: &str) -> (Option<u64>, Option<u64>) {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .map(|kib| kib * 1024)
    };
    (field("MemAvailable:"), field("MemTotal:"))
}

#[cfg(target_os = "linux")]
fn memory() -> (Option<u64>, Option<u64>, Option<rein_protocol::LoadLevel>) {
    // Warnings and workload admission use the same cgroup memory reading
    // with different thresholds.
    if let Some(memory) = rein_harness::resources::memory() {
        return (Some(memory.available), Some(memory.total), None);
    }
    match std::fs::read_to_string("/proc/meminfo") {
        Ok(text) => {
            let (available, total) = parse_meminfo(&text);
            (available, total, None)
        }
        Err(_) => (None, None, None),
    }
}

#[cfg(target_os = "macos")]
fn memory() -> (Option<u64>, Option<u64>, Option<rein_protocol::LoadLevel>) {
    use rein_protocol::LoadLevel;
    let mut level: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: a NUL-terminated name, and an out buffer of the size given.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut level as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    let verdict = (result == 0).then_some(match level {
        4 => LoadLevel::Severe,
        2 => LoadLevel::Elevated,
        _ => LoadLevel::None,
    });
    (None, None, verdict)
}

#[cfg(windows)]
fn memory() -> (Option<u64>, Option<u64>, Option<rein_protocol::LoadLevel>) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed plain struct whose length field is set before the call.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is a valid MEMORYSTATUSEX with its length set.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return (None, None, None);
    }
    (Some(status.ullAvailPhys), Some(status.ullTotalPhys), None)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn memory() -> (Option<u64>, Option<u64>, Option<rein_protocol::LoadLevel>) {
    (None, None, None)
}

/// Free and total bytes on every distinct volume under `paths`.
fn volumes(paths: &[PathBuf]) -> Vec<Volume> {
    let mut seen = Vec::new();
    let mut volumes = Vec::new();
    for path in paths {
        let Some((id, volume)) = volume(path) else {
            continue;
        };
        if !seen.contains(&id) {
            seen.push(id);
            volumes.push(volume);
        }
    }
    volumes
}

/// The volume `path` is on, as an id to compare, and its free bytes; `None`
/// where that cannot be read.
pub(crate) fn free_space(path: &Path) -> Option<(u64, u64)> {
    volume(path).map(|(id, volume)| (id, volume.free))
}

#[cfg(unix)]
fn volume(path: &Path) -> Option<(u64, Volume)> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    let device = std::fs::metadata(path).ok()?.dev();
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a zeroed plain struct the call fills.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a valid out struct.
    if unsafe { libc::statvfs(name.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    let fragment = stats.f_frsize as u64;
    Some((
        device,
        Volume {
            #[allow(clippy::unnecessary_cast)]
            free: (stats.f_bavail as u64).saturating_mul(fragment),
            #[allow(clippy::unnecessary_cast)]
            total: (stats.f_blocks as u64).saturating_mul(fragment),
        },
    ))
}

#[cfg(windows)]
fn volume(path: &Path) -> Option<(u64, Volume)> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated wide path and three valid out pointers.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) } == 0 {
        return None;
    }
    // Volumes are told apart by their size and free space; two the same to
    // the byte are one as far as a warning goes.
    Some((total ^ total_free.rotate_left(17), Volume { free, total }))
}

#[cfg(not(any(unix, windows)))]
fn volume(_path: &Path) -> Option<(u64, Volume)> {
    None
}

#[cfg(unix)]
fn load_per_core(cpus: f64) -> Option<f64> {
    let mut load = [0f64; 3];
    // SAFETY: a buffer of three doubles, as asked for.
    if unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } < 1 {
        return None;
    }
    load_per_cpu(load[0], cpus)
}

/// Every process on the machine, or `None` where it cannot be read.
#[cfg(target_os = "linux")]
pub(crate) fn process_table() -> Option<Vec<Proc>> {
    // SAFETY: sysconf only reads configuration values.
    let (page, ticks) = unsafe {
        (
            libc::sysconf(libc::_SC_PAGESIZE),
            libc::sysconf(libc::_SC_CLK_TCK),
        )
    };
    let page = u64::try_from(page).ok().filter(|page| *page > 0)?;
    let tick_ms = 1000.0 / f64::from(u32::try_from(ticks).ok().filter(|ticks| *ticks > 0)?);
    let mut table = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        // A process that exited since the listing has no file: skip it.
        let Ok(line) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some(proc) = super::agents::parse_proc_stat(line.trim_end(), page, tick_ms) {
            table.push(proc);
        }
    }
    Some(table)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_table() -> Option<Vec<Proc>> {
    let mut command = std::process::Command::new("/bin/ps");
    command.args(["-axo", "pid=,ppid=,rss=,cputime="]);
    let finished = crate::process_tree::run_bounded(
        &mut command,
        None,
        std::time::Duration::from_secs(3),
        |command| command.spawn(),
    )
    .ok()?;
    if !finished.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&finished.stdout)
            .lines()
            .filter_map(super::agents::parse_ps_line)
            .collect(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process_table() -> Option<Vec<Proc>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_reads_available_and_total() {
        let text = "MemTotal:       16303852 kB\nMemFree:          812340 kB\nMemAvailable:    9046120 kB\n";
        assert_eq!(
            parse_meminfo(text),
            (Some(9_046_120 * 1024), Some(16_303_852 * 1024))
        );
        // A kernel too old for MemAvailable says nothing about it.
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), (None, Some(1024)));
    }

    #[test]
    fn cpu_ticks_count_iowait_as_idle() {
        let text = "cpu  100 5 50 800 45 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8 9 10\n";
        assert_eq!(parse_cpu_ticks(text), Some((845, 1000)));
        assert_eq!(parse_cpu_ticks("intr 1 2 3"), None);
    }

    #[test]
    fn online_cpus_are_the_numbered_lines() {
        let text = "cpu  1 2 3 4\ncpu0 1 2 3 4\ncpu1 1 2 3 4\ncpu12 1 2 3 4\nintr 5\ncpufreq 1\n";
        assert_eq!(online_cpus(text), 3);
        assert_eq!(online_cpus(""), 0);
    }

    #[test]
    fn quota_idle_is_the_quota_free_within_the_host_idle() {
        let close = |actual: f64, expected: f64| {
            assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}")
        };
        // One CPU of quota, three quarters of it used, on an idle host.
        close(quota_idle(1.0, 8, 1.0, Some(0.75)), 0.25);
        // A 2-CPU container running 4 busy loops on an idle 16-CPU host:
        // host idle stays high, but the container has nothing free.
        close(quota_idle(0.87, 16, 2.0, Some(2.0)), 0.0);
        // An idle 2-CPU container on an 8-CPU host 90% busy elsewhere:
        // only 0.8 CPUs are free, 40% of the quota.
        close(quota_idle(0.1, 8, 2.0, Some(0.0)), 0.4);
        // Usage unreadable: the host's free CPUs still bound it.
        close(quota_idle(0.1, 8, 2.0, None), 0.4);
        close(quota_idle(0.9, 8, 2.0, None), 1.0);
        // A quota larger than the host counts the host's CPUs.
        close(quota_idle(0.5, 4, 32.0, Some(2.0)), 0.5);
        // Nothing to divide by: the host's own figure.
        close(quota_idle(0.3, 0, 2.0, Some(1.0)), 0.3);
    }

    #[test]
    fn load_is_divided_by_the_same_quota_as_idle_time() {
        use super::super::levels::{Sample, cpu_grade};
        use rein_protocol::LoadLevel;
        // Half a CPU of quota (`docker --cpus 0.5`), saturated, with one
        // runnable task on an otherwise idle 16-CPU host: Linux reports one
        // CPU of parallelism, but the demand is twice what the quota allows.
        let load = load_per_cpu(1.0, 0.5).unwrap();
        assert!((load - 2.0).abs() < 1e-9, "{load}");
        let sample = Sample {
            load_per_core: Some(load),
            cpu_idle: Some(quota_idle(0.95, 16, 0.5, Some(0.5))),
            ..Sample::default()
        };
        assert_eq!(
            cpu_grade(LoadLevel::None, &sample),
            Some(LoadLevel::Elevated)
        );
        assert_eq!(load_per_cpu(6.0, 4.0), Some(1.5));
        assert_eq!(load_per_cpu(1.0, 0.0), None);
    }

    #[test]
    fn a_saturated_cpu_and_a_half_is_below_the_warning_at_load_two() {
        use super::super::levels::cpu_grade;
        use rein_protocol::LoadLevel;

        let load = load_per_cpu(2.0, 1.5).unwrap();
        let idle = quota_idle(0.8, 8, 1.5, Some(1.5));
        assert!((load - 4.0 / 3.0).abs() < 1e-9);
        assert_eq!(idle, 0.0);
        let sample = Sample {
            load_per_core: Some(load),
            cpu_idle: Some(idle),
            ..Sample::default()
        };
        assert_eq!(cpu_grade(LoadLevel::None, &sample), Some(LoadLevel::None));
    }

    #[test]
    fn a_volume_is_counted_once_however_many_paths_are_on_it() {
        let here = std::env::current_dir().expect("cwd");
        let sample = SystemReader::default().sample(&[here.clone(), here.join("src"), here]);
        if cfg!(any(unix, windows)) {
            assert_eq!(sample.volumes.len(), 1);
            assert!(sample.volumes[0].total >= sample.volumes[0].free);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_table_holds_this_process() {
        let table = process_table().expect("readable /proc");
        let me = std::process::id();
        let own = table.iter().find(|proc| proc.pid == me).expect("this test");
        assert!(own.rss_bytes > 0);
        assert_eq!(
            super::super::kill::identify(me),
            Some(super::super::kill::ProcessIdentity(own.start))
        );
    }
}
