//! Whether the daemon on a local port is this user's own (ADR-261).
//!
//! The app sends its access token to a daemon on `127.0.0.1`. Another account
//! on the same computer (fast user switching, a shared workstation) or a
//! `reind` inside WSL can hold rein's usual port, and `/healthz` is public:
//! an answer proves nothing. Any local program that bound the port first
//! would collect the token.
//!
//! What proves it is this user's data folder, which nobody else can write:
//!
//! 1. A running daemon holds an exclusive lock on the folder, which the
//!    system releases when it exits. A free lock means no daemon of this
//!    user runs, whatever answers.
//! 2. While it is held, `serving.json` names the port its holder answers on
//!    (`crates/rein-daemon/src/serving.rs`). Only that port is this user's. A
//!    daemon from before ADR-261 writes no such file; the usual port is then
//!    the candidate.
//! 3. Either way the system must say that the program listening on the port is
//!    a process of this user, and on Windows that it is `reind`
//!    ([`listener_is_own`]): WSL's port relay is one of this user's processes
//!    too. A daemon that stops or lost its listener still holds the lock, and
//!    anybody can bind the port it left.
//!
//! Anything that cannot be told counts as somebody else's.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The daemon's lock file (`rein_daemon::legacy::LEGACY_DAEMON_LOCK_FILE`):
/// the 1.x name, on every version.
const LOCK_FILE: &str = ".h4rn-daemon.lock";

/// `rein_daemon::serving::SERVING_FILE`.
const SERVING_FILE: &str = "serving.json";

/// The port the daemon uses unless told otherwise (`reind serve` default).
pub const DEFAULT_PORT: u16 = 47800;

/// Where this app's daemon goes when someone else holds [`DEFAULT_PORT`].
/// Past the ports WSL distributions get (`wsl::store::WSL_PORT_END`).
const FALLBACK_PORTS: std::ops::RangeInclusive<u16> = 47900..=47999;

/// What a data folder says about this user's daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// No daemon of this user runs.
    Free,
    /// One runs and answers on this port.
    Serving(u16),
    /// One runs, but names no port: it is still starting, or older than
    /// ADR-261.
    Unnamed,
}

#[derive(Deserialize)]
struct Serving {
    pid: u32,
    port: u16,
}

/// The folders this user's daemon keeps its data in, as
/// `rein_daemon::config::default_data_dir` picks them: the one the
/// environment names, else rein's and then 1.x's.
pub fn data_dirs() -> Vec<PathBuf> {
    if let Some(explicit) = std::env::var_os("REIN_DATA_DIR")
        .or_else(|| std::env::var_os("H4RN_DATA_DIR"))
        .filter(|value| !value.is_empty())
    {
        return vec![PathBuf::from(explicit)];
    }
    dirs::data_dir()
        .map(|base| vec![base.join("rein"), base.join("h4rn")])
        .unwrap_or_default()
}

/// What `dirs` say: the first folder a daemon holds decides.
pub fn claim(dirs: &[PathBuf]) -> Claim {
    dirs.iter()
        .map(|dir| claim_in(dir))
        .find(|claim| *claim != Claim::Free)
        .unwrap_or(Claim::Free)
}

fn claim_in(dir: &Path) -> Claim {
    if !lock_is_held(&dir.join(LOCK_FILE)) {
        return Claim::Free;
    }
    let serving = std::fs::read(dir.join(SERVING_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Serving>(&bytes).ok())
        // A daemon rolled back to before ADR-261 leaves its predecessor's
        // file in place while it holds the lock itself.
        .filter(|serving| process_is_alive(serving.pid));
    match serving {
        Some(serving) => Claim::Serving(serving.port),
        None => Claim::Unnamed,
    }
}

/// The port this user's daemon answers on, given what the folder says.
/// `candidates` are the ports a daemon that names none may be on; `answers`
/// and `own_listener` look at one port each.
pub fn own_port(
    claim: Claim,
    candidates: &[u16],
    answers: impl Fn(u16) -> bool,
    own_listener: impl Fn(u16) -> bool,
) -> Option<u16> {
    match claim {
        Claim::Free => None,
        Claim::Serving(port) => (answers(port) && own_listener(port)).then_some(port),
        Claim::Unnamed => candidates
            .iter()
            .copied()
            .find(|port| answers(*port) && own_listener(*port)),
    }
}

/// The port to start this app's daemon on: the usual one unless it is taken.
/// With every port taken, the usual one: the daemon then says so itself.
pub fn port_to_bind(is_free: impl Fn(u16) -> bool) -> u16 {
    std::iter::once(DEFAULT_PORT)
        .chain(FALLBACK_PORTS)
        .find(|port| is_free(*port))
        .unwrap_or(DEFAULT_PORT)
}

/// Whether a daemon could bind `port` on `127.0.0.1` now.
pub fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// Whether a daemon holds the lock at `path`. The probe asks for a shared
/// lock and lets go at once, so it can never keep a starting daemon out: that
/// one tries for 100 ms.
#[cfg(unix)]
fn lock_is_held(path: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    // SAFETY: a valid descriptor for both calls.
    unsafe {
        if libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) == 0 {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            return false;
        }
    }
    std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
}

/// Windows: the daemon keeps the file open and shares it with nobody.
#[cfg(windows)]
fn lock_is_held(path: &Path) -> bool {
    /// `ERROR_SHARING_VIOLATION`.
    const SHARING_VIOLATION: i32 = 32;
    std::fs::File::open(path).is_err_and(|error| error.raw_os_error() == Some(SHARING_VIOLATION))
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    crate::shutdown::pid_alive(pid)
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    crate::leftovers::ProcessHandle::open(pid, false).is_some_and(|process| !process.has_exited())
}

/// Whether the system says a process of this user, and nobody else, listens
/// where `127.0.0.1:port` leads. `false` when it cannot tell.
#[cfg(target_os = "linux")]
pub fn listener_is_own(port: u16) -> bool {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let tables: String = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect();
    let owners = listener_uids(&tables, port);
    !owners.is_empty() && owners.iter().all(|owner| *owner == uid)
}

/// The owners of the sockets in `/proc/net/tcp{,6}` lines that listen where
/// `127.0.0.1:port` leads. A socket on another address is left out: this
/// user's tailnet listener has the same port and outlives the local one in a
/// stop, and another account may have the port on an address of its own.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn listener_uids(tables: &str, port: u16) -> Vec<u32> {
    /// `TCP_LISTEN` in the `st` column.
    const LISTEN: &str = "0A";
    /// `127.0.0.1` and the wildcards, for IPv4, IPv6 and IPv4 mapped into
    /// IPv6. Each 32-bit word is printed in host (little-endian) order.
    const LOOPBACK: [&str; 5] = [
        "0100007F",
        "00000000",
        "00000000000000000000000000000000",
        "0000000000000000FFFF00000100007F",
        "0000000000000000FFFF000000000000",
    ];
    tables
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (address, local_port) = fields.get(1)?.rsplit_once(':')?;
            (fields.get(3) == Some(&LISTEN)
                && u16::from_str_radix(local_port, 16) == Ok(port)
                && LOOPBACK.contains(&address))
            .then_some(())?;
            fields.get(7)?.parse().ok()
        })
        .collect()
}

/// macOS: `lsof`, which ships with the system and shows an ordinary user
/// their own processes only. The kernel refuses a second user's socket on a
/// port one already has, so a listener of ours where `127.0.0.1` leads is the
/// only one.
#[cfg(target_os = "macos")]
pub fn listener_is_own(port: u16) -> bool {
    use std::time::{Duration, Instant};
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut command = std::process::Command::new("/usr/sbin/lsof");
    command.args([
        "-nP",
        "-a",
        &format!("-u{uid}"),
        &format!("-iTCP:{port}"),
        "-sTCP:LISTEN",
        "-Fn",
    ]);
    // It exits with 1, and so gives nothing here, when it found no such socket.
    crate::shutdown::output_bounded(command, Instant::now() + Duration::from_secs(2))
        .is_some_and(|names| lsof_names_loopback(&String::from_utf8_lossy(&names)))
}

/// Whether one of the sockets in `lsof -nP -Fn` output is on `127.0.0.1` or on
/// every address (`*`), as [`listener_uids`] tells them apart.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn lsof_names_loopback(output: &str) -> bool {
    output
        .lines()
        .filter_map(|line| line.strip_prefix('n')?.rsplit_once(':'))
        .any(|(host, _)| matches!(host, "127.0.0.1" | "*"))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn listener_is_own(_port: u16) -> bool {
    false
}

/// Windows: every IPv4 listener where `127.0.0.1:port` leads must be a `reind`
/// in this logon session.
#[cfg(windows)]
pub fn listener_is_own(port: u16) -> bool {
    windows_listener::pids(port).is_some_and(|pids| {
        !pids.is_empty()
            && pids.iter().all(|pid| {
                crate::leftovers::in_own_session(*pid)
                    && crate::leftovers::ProcessHandle::open(*pid, false)
                        .and_then(|process| process.image_path())
                        .is_some_and(|image| is_daemon_image(&image.to_string_lossy()))
            })
    })
}

/// Whether a Windows program path is a rein daemon's: `reind.exe`, a name
/// `reind update` moved it to (`reind.old.exe`), or 1.x's `h4rnd.exe`.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_daemon_image(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    name.ends_with(".exe") && matches!(name.split('.').next(), Some("reind" | "h4rnd"))
}

#[cfg(windows)]
mod windows_listener {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    /// The processes listening on `port` at `127.0.0.1` or every IPv4 address;
    /// `None` when the table could not be read.
    pub fn pids(port: u16) -> Option<Vec<u32>> {
        let mut size: u32 = 0;
        // The table can grow between the size query and the read.
        for _ in 0..8 {
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
            // SAFETY: the buffer is `size` bytes or more and 8-byte aligned,
            // which covers the table's alignment; `size` is in and out.
            let status = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    u32::from(AF_INET),
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            match status {
                NO_ERROR => {}
                ERROR_INSUFFICIENT_BUFFER => continue,
                _ => return None,
            }
            // SAFETY: a successful call wrote a MIB_TCPTABLE_OWNER_PID header
            // followed by `dwNumEntries` rows into this buffer.
            return Some(unsafe {
                let header = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
                let count = (*header).dwNumEntries as usize;
                let rows = std::ptr::addr_of!((*header).table).cast::<MIB_TCPROW_OWNER_PID>();
                (0..count)
                    .map(|index| &*rows.add(index))
                    // The low 16 bits, in network order.
                    .filter(|row| u16::from_be((row.dwLocalPort & 0xffff) as u16) == port)
                    .filter(|row| {
                        matches!(
                            row.dwLocalAddr.to_ne_bytes(),
                            [127, 0, 0, 1] | [0, 0, 0, 0]
                        )
                    })
                    .map(|row| row.dwOwningPid)
                    .collect()
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serving(dir: &Path, pid: u32, port: u16) {
        std::fs::write(
            dir.join(SERVING_FILE),
            format!("{{\"pid\":{pid},\"port\":{port}}}"),
        )
        .unwrap();
    }

    /// The lock as a daemon holds it, let go as a daemon lets go: with an
    /// unlock. Closing the file is not enough here. A program another test
    /// starts at that moment has a copy of the descriptor until it runs, and
    /// the copy keeps the lock.
    #[cfg(unix)]
    struct Held(std::fs::File);

    #[cfg(unix)]
    impl Drop for Held {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd;
            // SAFETY: a valid descriptor.
            unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
        }
    }

    #[cfg(unix)]
    fn hold(dir: &Path) -> Held {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::create(dir.join(LOCK_FILE)).unwrap();
        // SAFETY: a valid descriptor.
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        Held(file)
    }

    #[cfg(unix)]
    #[test]
    fn a_port_is_claimed_only_while_the_folder_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = [dir.path().to_path_buf()];
        assert_eq!(claim(&dirs), Claim::Free, "no lock file yet");
        // A crash leaves both files; the lock went with the process.
        serving(dir.path(), std::process::id(), 47800);
        std::fs::write(dir.path().join(LOCK_FILE), b"").unwrap();
        assert_eq!(claim(&dirs), Claim::Free);

        let held = hold(dir.path());
        assert_eq!(claim(&dirs), Claim::Serving(47800));
        drop(held);
        assert_eq!(claim(&dirs), Claim::Free);
    }

    #[cfg(unix)]
    #[test]
    fn a_dead_daemon_s_file_names_no_port_for_the_older_one_holding_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = [dir.path().to_path_buf()];
        let _held = hold(dir.path());
        assert_eq!(claim(&dirs), Claim::Unnamed);
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        serving(dir.path(), dead, 47800);
        assert_eq!(claim(&dirs), Claim::Unnamed);
        std::fs::write(dir.path().join(SERVING_FILE), b"{ half").unwrap();
        assert_eq!(claim(&dirs), Claim::Unnamed);
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_a_daemon_holds_decides() {
        let rein = tempfile::tempdir().unwrap();
        let old = tempfile::tempdir().unwrap();
        let _held = hold(old.path());
        serving(old.path(), std::process::id(), 47800);
        assert_eq!(
            claim(&[rein.path().to_path_buf(), old.path().to_path_buf()]),
            Claim::Serving(47800)
        );
    }

    #[test]
    fn a_daemon_that_answers_is_ours_only_with_proof() {
        let answers = |port: u16| matches!(port, 47800 | 47900);
        let nobody = |_: u16| false;
        let anyone = |_: u16| true;
        let ports = [47800];
        // Another account's daemon holds the usual port and none of ours runs.
        assert_eq!(own_port(Claim::Free, &ports, answers, anyone), None);
        // Ours says where it is; what else answers does not matter.
        let ours = |port: u16| port == 47900;
        assert_eq!(
            own_port(Claim::Serving(47900), &ports, answers, ours),
            Some(47900)
        );
        // Ours is stopping: its lock and file are still there, its listener is
        // not, and another account took the port.
        assert_eq!(
            own_port(Claim::Serving(47900), &ports, answers, nobody),
            None
        );
        // Ours is on a port that does not answer (yet): never another one.
        assert_eq!(
            own_port(Claim::Serving(47901), &ports, answers, anyone),
            None
        );
        // An older daemon of ours runs somewhere, and a stranger answers.
        assert_eq!(own_port(Claim::Unnamed, &ports, answers, nobody), None);
        // The system says the listener is ours.
        assert_eq!(
            own_port(Claim::Unnamed, &ports, answers, anyone),
            Some(47800)
        );
        assert_eq!(own_port(Claim::Unnamed, &[47950], answers, anyone), None);
    }

    #[test]
    fn the_usual_port_is_preferred_and_wsl_s_are_never_taken() {
        assert_eq!(port_to_bind(|_| true), 47800);
        assert_eq!(port_to_bind(|port| port != 47800), 47900);
        assert_eq!(port_to_bind(|port| port > 47901), 47902);
        assert_eq!(port_to_bind(|_| false), 47800);
        assert!(*FALLBACK_PORTS.start() > crate::wsl::store::WSL_PORT_END);
        let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        assert!(!port_is_free(taken.local_addr().unwrap().port()));
    }

    #[test]
    fn proc_net_tcp_names_the_owner_of_each_listener() {
        // 47800 = 0xBAB8.
        let tables = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   \
             0: 0100007F:BAB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 31337 1 0000000000000000 100 0 0 10 0\n   \
             1: 0100007F:BAB8 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1001        0 31338 1 0000000000000000 20 4 30 10 -1\n   \
             2: 0100007F:BAB9 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1002        0 31339 1 0000000000000000 100 0 0 10 0\n   \
             3: 07004064:BAB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1003        0 31340 1 0000000000000000 100 0 0 10 0\n   \
             4: 07004064:BABA 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 31341 1 0000000000000000 100 0 0 10 0\n   \
             5: 00000000000000000000000000000000:BABB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1004        0 31342 1 0000000000000000 100 0 0 10 0\n";
        assert_eq!(listener_uids(tables, 47800), [1000]);
        assert_eq!(listener_uids(tables, 47801), [1002]);
        // Only on the tailnet address: 127.0.0.1 is free for anybody.
        assert!(listener_uids(tables, 47802).is_empty());
        assert_eq!(listener_uids(tables, 47803), [1004]);
        assert!(listener_uids(tables, 47804).is_empty());
    }

    #[test]
    fn lsof_s_own_listener_counts_only_where_loopback_leads() {
        assert!(lsof_names_loopback("p812\nf14\nn127.0.0.1:47800\n"));
        assert!(lsof_names_loopback("p812\nf14\nn*:47800\n"));
        assert!(lsof_names_loopback(
            "p812\nf15\nn100.64.0.7:47800\nf14\nn127.0.0.1:47800\n"
        ));
        // The tailnet listener outlives the local one in a stop.
        assert!(!lsof_names_loopback("p812\nf15\nn100.64.0.7:47800\n"));
        assert!(!lsof_names_loopback("p812\nf15\nn[::1]:47800\n"));
        assert!(!lsof_names_loopback(""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_s_own_listener_is_recognised() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listener_is_own(port));
        drop(listener);
        assert!(!listener_is_own(port));
    }

    #[test]
    fn only_a_reind_counts_as_a_windows_listener() {
        assert!(is_daemon_image(r"C:\Program Files\rein\reind.exe"));
        assert!(is_daemon_image(
            r"C:\Users\a\AppData\Local\rein\REIND.OLD.EXE"
        ));
        assert!(is_daemon_image("h4rnd.exe"));
        assert!(!is_daemon_image(r"C:\Program Files\WSL\wslrelay.exe"));
        assert!(!is_daemon_image(r"C:\reind\other.exe"));
        assert!(!is_daemon_image("reindeer.exe"));
    }
}
