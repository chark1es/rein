//! Which port this data folder's daemon answers on (ADR-261).
//!
//! `/healthz` is public, so an answer on the local port says nothing about
//! whose daemon it is: another account on the same computer, or a `reind`
//! inside WSL, can hold it. The desktop app sends its access token only to a
//! daemon it can tell is this user's own, and reads that here: the file sits
//! in the data folder, which only this user (and so only this user's daemon)
//! can write, and counts only while the folder's lock is held.
//!
//! A daemon removes a predecessor's file as soon as it holds the lock, writes
//! its own once its socket is bound, and removes that before its sockets
//! close. A daemon that lost its listener some other way still holds the lock,
//! so whoever sends the token also checks who listens: [`own_address`] for
//! `reind`'s own commands, `ownership.rs` for the app.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The file's name in the data folder. `apps/desktop/src-tauri/src/ownership.rs`
/// reads it.
pub const SERVING_FILE: &str = "serving.json";

#[derive(Serialize, Deserialize)]
struct Serving {
    pid: u32,
    /// The port on `127.0.0.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    /// The port on `::1`, named only when nothing answers on `127.0.0.1`. The
    /// desktop app dials IPv4 alone and reads such a file as naming no port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port_v6: Option<u16>,
}

impl Serving {
    fn address(&self) -> Option<SocketAddr> {
        self.port
            .map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .or_else(|| {
                self.port_v6
                    .map(|port| SocketAddr::from((Ipv6Addr::LOCALHOST, port)))
            })
    }
}

/// Drops the file: an earlier daemon's before binding, or this one's before
/// its sockets close. Call it while holding the folder's lock.
pub(crate) fn clear(data_dir: &Path) {
    let path = data_dir.join(SERVING_FILE);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove serving.json");
    }
}

/// Resolves with `shutdown`, once the file is gone: from then on the listeners
/// may close, and another account may take the port.
pub(crate) async fn withdraw_on(data_dir: &Path, shutdown: impl Future<Output = ()>) {
    shutdown.await;
    clear(data_dir);
}

/// Says that this process answers on `127.0.0.1` at the port `addrs` binds,
/// else on `::1`. Nothing is written when none of them does. Not fatal: the desktop app then
/// falls back to asking the system who listens.
pub(crate) fn announce(data_dir: &Path, addrs: &[SocketAddr]) {
    let port = loopback_port(addrs);
    let port_v6 = match port {
        Some(_) => None,
        None => loopback_port_v6(addrs),
    };
    if port.or(port_v6).is_none() {
        return;
    }
    let serving = Serving {
        pid: std::process::id(),
        port,
        port_v6,
    };
    let written = serde_json::to_vec(&serving)
        .map_err(std::io::Error::other)
        .and_then(|bytes| crate::atomic_file::write_atomic(&data_dir.join(SERVING_FILE), &bytes));
    if let Err(error) = written {
        tracing::warn!(%error, "could not write serving.json");
    }
}

/// The port of the first address that answers on `127.0.0.1`: that address
/// itself, or the IPv4 wildcard. An IPv6 wildcard answers IPv4 only on some
/// systems, so it does not count.
fn loopback_port(addrs: &[SocketAddr]) -> Option<u16> {
    addrs
        .iter()
        .find(|addr| match addr.ip() {
            IpAddr::V4(ip) => ip == std::net::Ipv4Addr::LOCALHOST || ip.is_unspecified(),
            IpAddr::V6(_) => false,
        })
        .map(SocketAddr::port)
}

/// The same for `::1`.
fn loopback_port_v6(addrs: &[SocketAddr]) -> Option<u16> {
    addrs
        .iter()
        .find(|addr| match addr.ip() {
            IpAddr::V4(_) => false,
            IpAddr::V6(ip) => ip == Ipv6Addr::LOCALHOST || ip.is_unspecified(),
        })
        .map(SocketAddr::port)
}

/// The loopback address of the daemon that runs on `data_dir`, proved now: the
/// folder is locked, and the process its file names holds the listener there.
/// The only address the owner token may be sent to. It blocks: on macOS it
/// runs `lsof`.
pub(crate) fn own_address(data_dir: &Path) -> anyhow::Result<SocketAddr> {
    if !lock_is_held(&data_dir.join(crate::legacy::LEGACY_DAEMON_LOCK_FILE)) {
        anyhow::bail!(
            "reind is not running on {}. Start it with `reind serve` (or the desktop app) and try again.",
            data_dir.display()
        );
    }
    let named = std::fs::read(data_dir.join(SERVING_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Serving>(&bytes).ok())
        .and_then(|serving| Some((serving.pid, serving.address()?)));
    let Some((pid, addr)) = named else {
        anyhow::bail!(
            "the reind running on {} names no address on this computer's loopback. It is starting or stopping, is older than this command, or listens on another address only.",
            data_dir.display()
        );
    };
    if !listens(pid, addr) {
        anyhow::bail!(
            "could not confirm that {addr} is your reind, so the access token was not sent. Try again, or restart reind."
        );
    }
    Ok(addr)
}

/// Whether process `pid`, of this user, is what answers on `addr`. `false`
/// when that cannot be told.
fn listens(pid: u32, addr: SocketAddr) -> bool {
    let Some(probe) = crate::local_servers::platform_probe() else {
        return false;
    };
    // Linux and macOS show an ordinary user the sockets of their own processes
    // only, and refuse a second user's socket on the same port. Windows shows
    // everybody's and lets two share a port, so there every listener counts,
    // and another account's process cannot be opened.
    let pids: HashSet<u32> = if cfg!(windows) {
        if probe.identity(pid).is_none() {
            return false;
        }
        let Ok(rows) = probe.processes() else {
            return false;
        };
        rows.into_iter().map(|row| row.pid).collect()
    } else {
        HashSet::from([pid])
    };
    let Ok(sockets) = probe.listening(&pids) else {
        return false;
    };
    let mut holders = sockets
        .iter()
        .filter(|socket| socket.bind.dial_address(socket.port) == addr)
        .map(|socket| socket.pid)
        .peekable();
    holders.peek().is_some() && holders.all(|holder| holder == pid)
}

/// Whether a daemon holds the lock at `path`. The probe asks for a shared
/// lock and lets go at once, so it cannot keep a starting daemon out: that one
/// tries for 100 ms.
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

#[cfg(not(any(unix, windows)))]
fn lock_is_held(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addrs(list: &[&str]) -> Vec<SocketAddr> {
        list.iter().map(|addr| addr.parse().unwrap()).collect()
    }

    #[test]
    fn the_port_is_one_that_answers_on_ipv4_loopback() {
        assert_eq!(loopback_port(&addrs(&["127.0.0.1:47800"])), Some(47800));
        assert_eq!(loopback_port(&addrs(&["0.0.0.0:47900"])), Some(47900));
        assert_eq!(
            loopback_port(&addrs(&["192.168.1.5:47800", "127.0.0.1:47801"])),
            Some(47801)
        );
        assert_eq!(loopback_port(&addrs(&["192.168.1.5:47800"])), None);
        assert_eq!(loopback_port(&addrs(&["[::1]:47800", "[::]:47800"])), None);
    }

    #[test]
    fn the_file_names_this_process_and_a_new_start_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SERVING_FILE);
        // Nothing to clear on a first start.
        clear(dir.path());
        announce(dir.path(), &addrs(&["127.0.0.1:47900"]));
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["port"], 47900);
        assert_eq!(written["pid"], std::process::id());
        clear(dir.path());
        assert!(!path.exists());
        // An address nothing on this computer can use announces nothing.
        announce(dir.path(), &addrs(&["192.168.1.5:47800"]));
        assert!(!path.exists());
        // An IPv6-only daemon names no IPv4 port for the app to take.
        announce(dir.path(), &addrs(&["[::1]:47800"]));
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(written.get("port").is_none());
        assert_eq!(written["port_v6"], 47800);
        let serving: Serving = serde_json::from_value(written).unwrap();
        assert_eq!(serving.address(), Some("[::1]:47800".parse().unwrap()));
    }

    /// The listeners close when the future resolves, so by then nothing may
    /// vouch for the port any more.
    #[tokio::test]
    async fn the_file_is_gone_before_the_listeners_may_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SERVING_FILE);
        announce(dir.path(), &addrs(&["127.0.0.1:47900"]));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let mut withdrawn = std::pin::pin!(withdraw_on(dir.path(), async {
            let _ = stopped.await;
        }));
        assert!(futures::poll!(withdrawn.as_mut()).is_pending());
        assert!(path.exists(), "it serves until the stop");
        stop.send(()).unwrap();
        withdrawn.await;
        assert!(!path.exists());
    }

    #[test]
    fn an_address_is_ours_only_while_the_named_process_listens_there() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // A crash leaves the file; nobody holds the folder.
        announce(dir.path(), &[addr]);
        assert!(own_address(dir.path()).is_err());

        let _held = crate::daemon::DataDirLock::acquire(dir.path()).unwrap();
        assert_eq!(own_address(dir.path()).unwrap(), addr);
        // The lock and the file still vouch for the port, the socket is gone.
        drop(listener);
        assert!(own_address(dir.path()).is_err());
        // A daemon that names no port.
        clear(dir.path());
        assert!(own_address(dir.path()).is_err());
    }
}
