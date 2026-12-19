//! Finding one agent launch's processes by a marker in their environment
//! (ADR-202, Unix).
//!
//! Every agent launch gets `REIN_AGENT_LAUNCH=<random>` in its environment,
//! and every process it starts inherits it. A job that leaves the agent's
//! process tree at once (`setsid`, a double fork that reparents it to init)
//! is never seen by the once-a-second sampler, but it still carries the
//! marker, so ending the launch can still find it.
//!
//! A process counts only when all of these hold: it is not this process or
//! init, it belongs to this user, it started no earlier than the launch's
//! leader, and its environment carries exactly this launch's marker. It is
//! signalled only while the OS still reports the start time it was found
//! with, so a pid the kernel gave to someone else is never touched.
//!
//! - **Linux:** `/proc/<pid>/environ`.
//! - **macOS:** `sysctl(KERN_PROCARGS2)`.

use super::fallback;

/// The environment variable that names an agent launch.
pub const ENV: &str = "REIN_AGENT_LAUNCH";

/// `pid`'s start time as the OS records it (Linux: clock ticks since boot,
/// macOS: microseconds since the epoch). With the pid it names one process.
pub fn start_time(pid: u32) -> Option<u64> {
    fallback::process(pid).map(|process| process.start)
}

/// Whether ending a launch leaves its processes that serve on a port alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listeners {
    /// Leave a process that holds a listening socket running, or one whose
    /// sockets cannot all be checked.
    ///
    /// No production caller since ADR-203: a sampled launch now ends like a
    /// cgroup or a Windows job, listeners and all, and the idle reaper keeps
    /// a session whose agent server listens instead. Kept, with its test, for
    /// a caller that must spare listeners again.
    Spare,
    /// End them too: every launch end (a session that ended, the daemon's
    /// shutdown, a startup sweep after a crash).
    End,
}

/// A verified marker match. Even when signalling fails, a startup sweep
/// needs the identity to confirm exit or keep the launch for another try.
#[derive(Debug, PartialEq, Eq)]
pub struct Attempt {
    pub pid: u32,
    pub start: u64,
    pub sent: bool,
}

/// Verified marker matches, and what kept the scan from checking every
/// possible match.
#[derive(Debug, PartialEq, Eq)]
pub struct Scan {
    pub attempts: Vec<Attempt>,
    /// Every process was listed, this one included. When false nothing can
    /// be concluded about processes the scan never saw.
    pub enumerated: bool,
    /// Live processes whose start time, owner or environment could not be
    /// read, so they might carry the marker. They are never signalled. On
    /// Linux a non-dumpable process (a sandboxed browser renderer,
    /// `ssh-agent`) hides its environment for as long as it runs.
    pub unreadable: Vec<u32>,
}

impl Scan {
    /// Whether every possible match was checked.
    pub fn complete(&self) -> bool {
        self.enumerated && self.unreadable.is_empty()
    }
}

/// End matching jobs. A sweep handles the group leader separately, under
/// stricter checks, so the marker must never bypass a refused group kill.
pub fn end_marked(marker: &str, since: u64, listeners: Listeners, leader: Option<u32>) -> Scan {
    end_marked_with(marker, since, listeners, leader, |pid| {
        // SAFETY: a positive process id rechecked immediately before this call.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) == 0 }
    })
}

fn end_marked_with(
    marker: &str,
    since: u64,
    listeners: Listeners,
    leader: Option<u32>,
    signal: impl Fn(u32) -> bool,
) -> Scan {
    let mut scan = Scan {
        attempts: Vec::new(),
        enumerated: true,
        unreadable: Vec::new(),
    };
    if marker.is_empty() {
        return scan;
    }
    let me = std::process::id();
    // SAFETY: a plain call with no arguments.
    let user = unsafe { libc::geteuid() };
    // An empty or unmounted /proc is not a complete snapshot.
    let mut saw_self = false;
    let enumerated = fallback::visit_pids(|pid| {
        saw_self |= pid == me;
        if pid <= 1 || pid == me || Some(pid) == leader {
            return;
        }
        let start = start_time(pid);
        if start.is_some_and(|start| start < since) {
            return;
        }
        let owner = uid(pid);
        if owner.is_some_and(|owner| owner != user) {
            return;
        }
        let (Some(start), Some(_)) = (start, owner) else {
            if !confirmed_exit(pid) {
                scan.unreadable.push(pid);
            }
            return;
        };
        match carries(pid, marker) {
            Some(false) => return,
            None => {
                if !confirmed_exit(pid) {
                    scan.unreadable.push(pid);
                }
                return;
            }
            Some(true) => {}
        }
        if listeners == Listeners::Spare && serves(pid) {
            return;
        }
        let sent = start_time(pid) == Some(start) && signal(pid);
        scan.attempts.push(Attempt { pid, start, sent });
    });
    scan.enumerated = enumerated && saw_self;
    scan
}

/// A process can disappear between enumeration and inspection. When its
/// details are unreadable, only ESRCH or a kernel report that it can no
/// longer run (a zombie, or no address space left) rules it out.
fn confirmed_exit(pid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: a signal-zero probe of a positive pid from the process table.
    let probe = unsafe { libc::kill(raw, 0) };
    if probe == -1 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }
    // A signal still reaches an unreaped zombie, whose environment Linux
    // hides behind root-owned /proc files.
    defunct(pid)
}

#[cfg(target_os = "linux")]
fn defunct(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| defunct_stat(&stat))
        .unwrap_or(false)
}

/// Whether a /proc/<pid>/stat line shows a task that runs no more user
/// code: a zombie or dead task, or one that has released its memory map
/// while exiting (a zero `vsize`; kernel threads never reach this check).
#[cfg(any(target_os = "linux", test))]
fn defunct_stat(stat: &[u8]) -> Option<bool> {
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = std::str::from_utf8(&stat[end + 1..])
        .ok()?
        .split_whitespace();
    let state = fields.next()?;
    let vsize = fields.nth(19)?.parse::<u64>().ok()?;
    Some(matches!(state, "Z" | "X" | "x") || vsize == 0)
}

#[cfg(target_os = "macos")]
fn defunct(pid: u32) -> bool {
    const SZOMB: u32 = 5; // <sys/proc.h>
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return false;
    };
    // SAFETY: a zeroed plain struct the call fills.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let Ok(size) = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()) else {
        return false;
    };
    // SAFETY: an out buffer of exactly the size given.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    read == size && info.pbi_status == SZOMB
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn defunct(_pid: u32) -> bool {
    false
}

/// Whether `pid` runs as this process's effective user.
pub fn owned_by_me(pid: u32) -> bool {
    // SAFETY: a plain call with no arguments.
    let me = unsafe { libc::geteuid() };
    uid(pid) == Some(me)
}

#[cfg(target_os = "linux")]
fn uid(pid: u32) -> Option<libc::uid_t> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(format!("/proc/{pid}"))
        .ok()
        .map(|metadata| metadata.uid())
}

#[cfg(target_os = "macos")]
fn uid(pid: u32) -> Option<libc::uid_t> {
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: a zeroed plain struct the call fills.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: an out buffer of exactly the size given.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (read == size).then_some(info.pbi_uid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn uid(_pid: u32) -> Option<libc::uid_t> {
    None
}

/// The launch marker `pid` carries, when it runs as this user, started no
/// earlier than `since` and its environment can be read.
pub(crate) fn marker_of(pid: u32, since: u64) -> Option<String> {
    if pid <= 1 || pid == std::process::id() || !owned_by_me(pid) {
        return None;
    }
    let start = start_time(pid)?;
    if start < since {
        return None;
    }
    let environment = environment(pid)?;
    let prefix = format!("{ENV}=");
    let value = environment
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))?;
    // Still the same process: its pid was not given to another meanwhile.
    (start_time(pid) == Some(start))
        .then(|| String::from_utf8(value.to_vec()).ok())
        .flatten()
        .filter(|marker| !marker.is_empty())
}

/// Whether `pid`'s environment holds exactly `REIN_AGENT_LAUNCH=<marker>`.
fn carries(pid: u32, marker: &str) -> Option<bool> {
    let environment = environment(pid)?;
    let wanted = format!("{ENV}={marker}");
    Some(
        environment
            .split(|byte| *byte == 0)
            .any(|entry| entry == wanted.as_bytes()),
    )
}

/// `pid`'s environment as NUL-separated `KEY=value` entries.
#[cfg(target_os = "linux")]
fn environment(pid: u32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ")).ok()
}

/// `pid`'s environment as NUL-separated `KEY=value` entries.
#[cfg(target_os = "macos")]
fn environment(pid: u32) -> Option<Vec<u8>> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut size: libc::size_t = 0;
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: a size query: a null buffer and a valid length pointer.
    if unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || size == 0
    {
        return None;
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: a buffer of `size` bytes and its length.
    if unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    buffer.truncate(size);
    procargs_environment(&buffer).map(<[u8]>::to_vec)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn environment(_pid: u32) -> Option<Vec<u8>> {
    None
}

/// The environment part of a `KERN_PROCARGS2` buffer: `argc` (a native
/// `int`), the executable path, NUL padding, `argc` arguments, then the
/// environment entries up to an empty one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn procargs_environment(buffer: &[u8]) -> Option<&[u8]> {
    const INT: usize = std::mem::size_of::<libc::c_int>();
    let argc = libc::c_int::from_ne_bytes(buffer.get(..INT)?.try_into().ok()?);
    let argc = usize::try_from(argc).ok()?;
    let mut at = INT;
    // The executable path, then its padding.
    at += buffer.get(at..)?.iter().position(|byte| *byte == 0)?;
    at += buffer.get(at..)?.iter().position(|byte| *byte != 0)?;
    for _ in 0..argc {
        at += buffer.get(at..)?.iter().position(|byte| *byte == 0)? + 1;
    }
    let rest = buffer.get(at..)?;
    // Entries end at the first empty one (two NULs in a row).
    let end = rest
        .windows(2)
        .position(|pair| pair == [0, 0])
        .map_or(rest.len(), |end| end + 1);
    Some(&rest[..end])
}

/// Only a complete negative check permits normal retirement. Any socket
/// counts on macOS, where checking for a listener is more expensive.
#[cfg(target_os = "linux")]
fn serves(pid: u32) -> bool {
    linux_listener(std::path::Path::new(&format!("/proc/{pid}"))).unwrap_or(true)
}

#[cfg(target_os = "linux")]
fn linux_listener(dir: &std::path::Path) -> Option<bool> {
    let mut listening = std::collections::HashSet::new();
    for table in ["net/tcp", "net/tcp6"] {
        // The process's own network namespace, not the daemon's.
        let text = std::fs::read_to_string(dir.join(table)).ok()?;
        listening.extend(listening_inodes(&text)?);
    }
    for entry in std::fs::read_dir(dir.join("fd")).ok()? {
        let target = std::fs::read_link(entry.ok()?.path()).ok()?;
        if let Some(socket) = target.to_str().and_then(|s| s.strip_prefix("socket:")) {
            let inode = socket
                .strip_prefix('[')?
                .strip_suffix(']')?
                .parse::<u64>()
                .ok()?;
            if listening.contains(&inode) {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Inodes of the listening sockets in a /proc/net/tcp{,6} table.
#[cfg(any(target_os = "linux", test))]
fn listening_inodes(table: &str) -> Option<Vec<u64>> {
    let mut lines = table.lines();
    if !lines
        .next()?
        .split_whitespace()
        .any(|field| field == "inode")
    {
        return None;
    }
    let mut inodes = Vec::new();
    for line in lines {
        let mut fields = line.split_whitespace();
        let state = u8::from_str_radix(fields.nth(3)?, 16).ok()?;
        let inode = fields.nth(5)?.parse().ok()?;
        if state == 0x0a {
            // TCP_LISTEN
            inodes.push(inode);
        }
    }
    Some(inodes)
}

#[cfg(target_os = "macos")]
fn serves(pid: u32) -> bool {
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return true;
    };
    let empty = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    descriptor_list(empty, |entries| {
        let buffer = if entries.is_empty() {
            std::ptr::null_mut()
        } else {
            entries.as_mut_ptr().cast()
        };
        // SAFETY: null for sizing, otherwise a checked, writable buffer.
        unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                buffer,
                size_of_val(entries) as i32,
            )
        }
    })
    .is_none_or(|entries| {
        entries
            .iter()
            .any(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
    })
}

/// PROC_PIDLISTFDS returns bytes, including for the initial size query.
/// A full buffer might omit sockets opened since sizing. Bound retries
/// under churn and treat zero (also returned on error) as unknown.
#[cfg(any(target_os = "macos", test))]
fn descriptor_list<T: Copy>(empty: T, mut query: impl FnMut(&mut [T]) -> i32) -> Option<Vec<T>> {
    let count = |bytes: i32| {
        let n = usize::try_from(bytes).ok()?;
        (n > 0 && n % size_of::<T>() == 0).then_some(n / size_of::<T>())
    };
    let mut capacity = count(query(&mut []))?;
    for _ in 0..3 {
        i32::try_from(capacity.checked_mul(size_of::<T>())?).ok()?;
        let mut entries = vec![empty; capacity];
        let used = count(query(&mut entries))?;
        if used < capacity {
            entries.truncate(used);
            return Some(entries);
        }
        capacity = capacity.checked_mul(2)?.max(used);
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn serves(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn marker() -> String {
        // Built at run time, unique per test run.
        format!(
            "test-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        )
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "")
    }

    #[test]
    fn procargs_environment_skips_the_path_padding_and_arguments() {
        let mut buffer = 2i32.to_ne_bytes().to_vec();
        buffer.extend_from_slice(
            b"/bin/agent\0\0\0\0agent\0--flag\0A=1\0REIN_AGENT_LAUNCH=x\0\0junk",
        );
        let environment = procargs_environment(&buffer).expect("parsed");
        let entries: Vec<&[u8]> = environment
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .collect();
        assert_eq!(entries, [&b"A=1"[..], &b"REIN_AGENT_LAUNCH=x"[..]]);
        assert_eq!(procargs_environment(&[1, 0]), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unreadable_listener_information_spares_the_process() {
        assert!(serves(i32::MAX as u32));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn both_tcp_tables_and_all_descriptors_must_be_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let header = "sl local_address rem_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n";
        std::fs::create_dir(dir.join("net")).unwrap();
        std::fs::write(dir.join("net/tcp"), header).unwrap();
        assert_eq!(linux_listener(dir), None);
        std::fs::write(dir.join("net/tcp6"), header).unwrap();
        assert_eq!(linux_listener(dir), None);
        std::fs::create_dir(dir.join("fd")).unwrap();
        assert_eq!(linux_listener(dir), Some(false));
        std::fs::write(dir.join("fd/1"), "").unwrap(); // read_link fails
        assert_eq!(linux_listener(dir), None);
        assert!(listening_inodes("").is_none());
        assert!(listening_inodes(&format!("{header}0: truncated")).is_none());
    }

    #[test]
    fn a_full_fd_buffer_requires_a_retry_and_zero_never_proves_absence() {
        let mut calls = 0;
        let list = descriptor_list(0u64, |buffer| {
            calls += 1;
            match calls {
                1 => {
                    assert!(buffer.is_empty());
                    512 * 8
                }
                2 => {
                    assert_eq!(buffer.len(), 512);
                    512 * 8
                }
                _ => {
                    buffer[512] = 1;
                    513 * 8
                }
            }
        })
        .unwrap();
        assert_eq!(list[512], 1);
        assert!(descriptor_list(0u64, |_| 0).is_none());
        for error in [0, -1, 7] {
            assert!(descriptor_list(0u64, |buf| if buf.is_empty() { 16 } else { error }).is_none());
        }
        assert!(descriptor_list(0u64, |buf| std::mem::size_of_val(buf).max(8) as i32).is_none());
    }

    #[test]
    fn only_listening_rows_count() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1\n\
   1: 0100007F:A000 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 4343 1\n";
        assert_eq!(listening_inodes(table).unwrap(), [4242]);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_unreadable_environment_is_not_a_mismatch_and_only_esrch_confirms_exit() {
        assert_eq!(carries(i32::MAX as u32, "absent"), None);
        assert!(!confirmed_exit(std::process::id()));
        let mut child = Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        assert!(confirmed_exit(child.id()));
    }

    #[test]
    fn a_zombie_or_unmapped_task_is_defunct() {
        let stat = |state: &str, vsize: u64| {
            format!(
                "42 (a (b) c) {state} 1 42 42 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 9999 {vsize} 0"
            )
        };
        assert_eq!(defunct_stat(stat("S", 4096).as_bytes()), Some(false));
        assert_eq!(defunct_stat(stat("R", 0).as_bytes()), Some(true));
        assert_eq!(defunct_stat(stat("Z", 4096).as_bytes()), Some(true));
        assert_eq!(defunct_stat(stat("X", 4096).as_bytes()), Some(true));
        assert_eq!(defunct_stat(b"42 (truncated) S 1"), None);
    }

    /// An exited but unreaped marked process has an unreadable environment
    /// yet still answers signal zero. It must not make the scan incomplete.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_unreaped_marked_child_does_not_leave_the_scan_incomplete() {
        let ours = format!("zombie-{}", std::process::id());
        let mut child = Command::new("true").env(ENV, &ours).spawn().expect("true");
        let since = start_time(child.id()).unwrap_or(0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !defunct(child.id()) {
            assert!(std::time::Instant::now() < deadline, "child never exited");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_ne!(carries(child.id(), &ours), Some(true));
        assert!(confirmed_exit(child.id()));
        let scan = end_marked_with(&ours, since, Listeners::End, None, |_| false);
        child.wait().expect("wait");
        assert!(scan.attempts.is_empty(), "{scan:?}");
        // Other live non-dumpable processes on the machine may be listed.
        assert!(scan.enumerated, "{scan:?}");
        assert!(!scan.unreadable.contains(&child.id()), "{scan:?}");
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
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match std::fs::read(format!("/proc/{pid}/environ")) {
                    Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                        return Some(hidden);
                    }
                    _ if std::time::Instant::now() >= deadline => return None,
                    _ => std::thread::sleep(std::time::Duration::from_millis(10)),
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

    /// A live non-dumpable process might carry the marker, so it is listed
    /// as unreadable and never signalled, while the listing stays complete.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_process_that_hides_its_environment_is_listed_and_never_signalled() {
        let since = start_time(std::process::id()).expect("own start");
        let Some(hidden) = Hidden::spawn() else {
            eprintln!("the environment stays readable (root); skipped");
            return;
        };
        let pid = hidden.0 as u32;
        assert!(serves(pid), "unreadable sockets count as serving");
        let signalled = std::sync::Mutex::new(Vec::new());
        let ours = marker();
        let scan = end_marked_with(&ours, since, Listeners::End, None, |pid| {
            signalled.lock().unwrap().push(pid);
            true
        });
        assert!(scan.enumerated, "{scan:?}");
        assert!(scan.unreadable.contains(&pid), "{scan:?}");
        assert!(!scan.complete());
        assert!(scan.attempts.is_empty(), "{scan:?}");
        assert!(signalled.lock().unwrap().is_empty());
        let real = end_marked(&ours, since, Listeners::End, None);
        assert!(real.unreadable.contains(&pid), "{real:?}");
        assert!(hidden.alive(), "an unreadable process was signalled");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_failed_signal_still_reports_the_marked_identity() {
        let ours = marker();
        let mut child = Command::new("sleep")
            .arg("30")
            .env(ENV, &ours)
            .spawn()
            .unwrap();
        let start = start_time(child.id()).unwrap();
        // `spawn` returns while the exec is still setting up the new stack,
        // and until then the environment reads back empty.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while carries(child.id(), &ours) != Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "the marker never became readable"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let scan = end_marked_with(&ours, start, Listeners::End, None, |_| false);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            scan.attempts,
            [Attempt {
                pid: child.id(),
                start,
                sent: false
            }]
        );
    }

    /// A job that left the agent's tree at once is found by its marker and
    /// ended; one with another launch's marker, or none, is left alone.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_detached_job_with_the_launch_marker_is_ended_and_others_are_not() {
        let ours = marker();
        let since = start_time(std::process::id()).expect("own start");
        let spawn = |value: Option<&str>| {
            let mut command = Command::new("sleep");
            command.arg("30").stdin(Stdio::null());
            command.env_remove(ENV);
            if let Some(value) = value {
                command.env(ENV, value);
            }
            command.spawn().expect("sleep")
        };
        let mut marked = spawn(Some(&ours));
        let other = format!("{ours}-other");
        let mut foreign = spawn(Some(&other));
        let mut plain = spawn(None);
        // Let the environment become readable after exec.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let signalled = end_marked(&ours, since, Listeners::End, None);
        assert_eq!(
            signalled
                .attempts
                .iter()
                .map(|attempt| attempt.pid)
                .collect::<Vec<_>>(),
            [marked.id()]
        );
        assert!(!marked.wait().expect("wait").success());
        assert!(foreign.try_wait().expect("try_wait").is_none());
        assert!(plain.try_wait().expect("try_wait").is_none());
        let _ = foreign.kill();
        let _ = plain.kill();
        let _ = foreign.wait();
        let _ = plain.wait();
    }

    /// A process that started before the launch's leader is never the
    /// launch's, whatever its environment says.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_process_older_than_the_leader_is_left_alone() {
        let ours = marker();
        let mut older = Command::new("sleep")
            .arg("30")
            .env(ENV, &ours)
            .spawn()
            .expect("sleep");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let after = start_time(older.id()).expect("start") + 1;
        assert!(
            end_marked(&ours, after, Listeners::End, None)
                .attempts
                .is_empty()
        );
        assert!(older.try_wait().expect("try_wait").is_none());
        let _ = older.kill();
        let _ = older.wait();
    }

    /// When a session ends on its own, a marked process serving on a port is
    /// spared; when the daemon that owned it is gone, it is ended.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_marked_listener_is_spared_unless_the_owner_died() {
        let ours = marker();
        let since = start_time(std::process::id()).expect("own start");
        let Ok(python) = which("python3") else {
            eprintln!("python3 not found; skipped");
            return;
        };
        let mut server = Command::new(python)
            .args([
                "-c",
                "import socket,time\ns=socket.socket()\ns.bind(('127.0.0.1',0))\ns.listen()\nprint('up',flush=True)\ntime.sleep(30)",
            ])
            .env(ENV, &ours)
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3");
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(server.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("up");
        assert!(serves(server.id()));
        assert!(
            end_marked(&ours, since, Listeners::Spare, None)
                .attempts
                .is_empty()
        );
        assert!(server.try_wait().expect("try_wait").is_none());
        assert_eq!(
            end_marked(&ours, since, Listeners::End, None)
                .attempts
                .len(),
            1
        );
        assert!(!server.wait().expect("wait").success());
    }

    #[cfg(target_os = "linux")]
    fn which(name: &str) -> Result<std::path::PathBuf, ()> {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
            .ok_or(())
    }
}
