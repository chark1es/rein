//! Reading the machine: memory, disk, CPU load and the process table
//! (ADR-140).
//!
//! Every read here is cheap (a few small files, or one system call per
//! volume) except the process table, which the caller asks for only while
//! memory or CPU is short. What a platform cannot read is `None`, and its
//! level stays where it was.
//!
//! - **Linux:** `/proc/meminfo`'s `MemAvailable`, `statvfs`, the load
//!   average with idle time from `/proc/stat`, and `/proc/<pid>/stat`.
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
}

impl SystemReader {
    /// Memory, disk on `paths`' volumes, and CPU load.
    pub(crate) fn sample(&mut self, paths: &[PathBuf]) -> Sample {
        let (memory_available, memory_total, memory_verdict) = memory();
        Sample {
            memory_available,
            memory_total,
            memory_verdict,
            volumes: volumes(paths),
            load_per_core: load_per_core(),
            cpu_idle: self.cpu_idle(),
        }
    }

    #[cfg(target_os = "linux")]
    fn cpu_idle(&mut self) -> Option<f64> {
        let text = std::fs::read_to_string("/proc/stat").ok()?;
        let now = parse_cpu_ticks(&text)?;
        let before = self.cpu_ticks.replace(now)?;
        let total = now.1.checked_sub(before.1)?;
        let idle = now.0.checked_sub(before.0)?;
        (total > 0).then(|| idle as f64 / total as f64)
    }

    #[cfg(not(target_os = "linux"))]
    fn cpu_idle(&mut self) -> Option<f64> {
        None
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
fn load_per_core() -> Option<f64> {
    let mut load = [0f64; 3];
    // SAFETY: a buffer of three doubles, as asked for.
    if unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } < 1 {
        return None;
    }
    let cores = std::thread::available_parallelism().ok()?.get();
    Some(load[0] / cores as f64)
}

#[cfg(not(unix))]
fn load_per_core() -> Option<f64> {
    None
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

/// A process's start time as the process table records it, to tell it
/// from a later one with the same pid; `None` where the platform does not
/// say cheaply, or the process is gone.
#[cfg(target_os = "linux")]
pub(crate) fn start_time(pid: u32) -> Option<u64> {
    let line = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    super::agents::parse_proc_stat(line.trim_end(), 1, 1.0).map(|proc| proc.start)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn start_time(_pid: u32) -> Option<u64> {
    None
}

/// Ends `pid` and every process it started, at once: a harness leads its own
/// process group (Unix) and `taskkill /T` walks its tree (Windows). Returns
/// without waiting.
#[cfg(unix)]
pub(crate) fn end_process_tree(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: plain signals to an integer group and process id.
    unsafe {
        if libc::killpg(pid, libc::SIGKILL) != 0 {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub(crate) fn end_process_tree(pid: u32) {
    // On its own thread: the caller holds a lock and must not wait for it.
    std::thread::spawn(move || {
        let mut command = std::process::Command::new("taskkill");
        command.args(["/T", "/F", "/PID", &pid.to_string()]);
        let _ = crate::process_tree::run_bounded(
            &mut command,
            None,
            std::time::Duration::from_secs(10),
            |command| {
                use std::os::windows::process::CommandExt as _;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW).spawn()
            },
        );
    });
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn end_process_tree(_pid: u32) {}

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
    fn a_volume_is_counted_once_however_many_paths_are_on_it() {
        let here = std::env::current_dir().expect("cwd");
        let sample = SystemReader::default().sample(&[here.clone(), here.join("src"), here]);
        if cfg!(any(unix, windows)) {
            assert_eq!(sample.volumes.len(), 1);
            assert!(sample.volumes[0].total >= sample.volumes[0].free);
        }
    }

    #[cfg(unix)]
    #[test]
    fn ending_a_tree_takes_the_processes_its_leader_started() {
        use std::os::unix::process::CommandExt as _;
        let mut leader = std::process::Command::new("sh")
            .args(["-c", "sleep 60 & echo $!; wait"])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh");
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(leader.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("child pid");
        let child: libc::pid_t = line.trim().parse().expect("pid");
        end_process_tree(leader.id());
        let _ = leader.wait();
        // The grandchild is gone too (a zombie is reaped by init shortly).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(child, 0) } == 0
                && start_time(child as u32).is_some_and(|_| {
                    std::fs::read_to_string(format!("/proc/{child}/stat"))
                        .map(|stat| !stat.contains(") Z "))
                        .unwrap_or(false)
                });
            if !alive {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the grandchild still runs"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_table_holds_this_process() {
        let table = process_table().expect("readable /proc");
        let me = std::process::id();
        let own = table.iter().find(|proc| proc.pid == me).expect("this test");
        assert!(own.rss_bytes > 0);
        assert_eq!(start_time(me), Some(own.start));
    }
}
