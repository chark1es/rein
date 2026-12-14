//! Dev servers a thread started, and the preview tunnel to them (ADR-139).
//!
//! The service scans only while a connection watches a thread's list: with no
//! watcher it holds no timer and reads nothing. While watched it reads the
//! process table and the listening sockets every [`SCAN_INTERVAL`] and
//! publishes a new snapshot only when an answer changed, so a client is told
//! about a change, never asked to poll.
//!
//! `REIN_PORT_DISCOVERY=0` turns discovery off; the list is then empty and a
//! tunnel has nothing it may reach. The **Preview tunnel** setting
//! (`<data_dir>/preview-tunnel.json`, on by default) decides whether another
//! device may open a tunnel at all; a file that exists but cannot be read
//! turns it off, because a tunnel is a TCP connection into this computer.

pub(crate) mod linux;
pub(crate) mod macos;
pub(crate) mod scan;
pub(crate) mod tunnel;
pub(crate) mod windows;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use rein_protocol::{
    LocalServer, LocalServerDiscovery, LocalServerSource, PreviewTunnelSettings, ThreadId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use scan::{Listening, ProcessRow, Root};

/// The environment variable that turns discovery off when set to `0`.
pub const PORT_DISCOVERY_ENV: &str = "REIN_PORT_DISCOVERY";

/// The file holding the preview tunnel setting.
pub const PREVIEW_TUNNEL_FILE: &str = "preview-tunnel.json";

/// How often a watched computer is scanned.
const SCAN_INTERVAL: Duration = Duration::from_secs(2);

/// Longest one scan may take before its answer is dropped.
const SCAN_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a request that needs a fresh answer waits for it.
const FRESH_WAIT: Duration = Duration::from_secs(10);

/// Reads the process table and the listening sockets.
pub(crate) trait Probe: Send + Sync + 'static {
    /// Every process: pid, parent and name.
    fn processes(&self) -> std::io::Result<Vec<ProcessRow>>;
    /// The loopback and every-interface TCP listeners of `pids`.
    fn listening(&self, pids: &HashSet<u32>) -> std::io::Result<Vec<Listening>>;
}

/// The probe for this operating system, if there is one.
fn platform_probe() -> Option<Arc<dyn Probe>> {
    #[cfg(target_os = "linux")]
    {
        Some(Arc::new(linux::Proc))
    }
    #[cfg(target_os = "macos")]
    {
        Some(Arc::new(macos::LsofProbe))
    }
    #[cfg(windows)]
    {
        Some(Arc::new(windows::IpHelper))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// Whether discovery is on, from the daemon's environment.
pub(crate) fn discovery_from_env(value: Option<&str>, supported: bool) -> LocalServerDiscovery {
    if value.map(str::trim) == Some("0") {
        LocalServerDiscovery::OffByEnvironment
    } else if supported {
        LocalServerDiscovery::On
    } else {
        LocalServerDiscovery::Unsupported
    }
}

/// Collects the processes threads started, right now.
pub(crate) type RootSource = Arc<dyn Fn() -> BoxFuture<'static, Vec<Root>> + Send + Sync>;

/// The roots of a running daemon: every live harness session and every
/// running terminal opened from a thread.
pub(crate) fn daemon_roots(
    manager: Arc<crate::threads::ThreadManager>,
    terminals: Arc<crate::terminal::TerminalManager>,
) -> RootSource {
    Arc::new(move || {
        let manager = Arc::clone(&manager);
        let terminals = Arc::clone(&terminals);
        Box::pin(async move {
            let mut roots: Vec<Root> = manager
                .session_processes()
                .await
                .into_iter()
                .map(|(thread_id, pid)| Root {
                    thread_id,
                    pid,
                    source: LocalServerSource::Agent,
                })
                .collect();
            roots.extend(terminals.thread_processes().into_iter().map(
                |(thread_id, terminal_id, pid)| Root {
                    thread_id,
                    pid,
                    source: LocalServerSource::Terminal { terminal_id },
                },
            ));
            roots
        })
    })
}

/// Every thread's servers at one moment.
pub(crate) type Snapshot = Arc<HashMap<ThreadId, Vec<LocalServer>>>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct TunnelFile {
    enabled: bool,
}

fn tunnel_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PREVIEW_TUNNEL_FILE)
}

/// Reads the setting: on when the file is missing, off when it is unreadable.
pub(crate) fn read_tunnel_enabled(data_dir: &Path) -> bool {
    match std::fs::read(tunnel_path(data_dir)) {
        Ok(bytes) => serde_json::from_slice::<TunnelFile>(&bytes).is_ok_and(|file| file.enabled),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn write_tunnel_enabled(data_dir: &Path, enabled: bool) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = tunnel_path(data_dir);
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, serde_json::to_vec(&TunnelFile { enabled })?)?;
    std::fs::rename(&temp, &path)?;
    Ok(())
}

/// Keeps the scanner running while held.
pub(crate) struct WatchGuard {
    service: Arc<LocalServerService>,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.service.watchers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The daemon's dev-server discovery and preview tunnel setting.
pub struct LocalServerService {
    discovery: LocalServerDiscovery,
    probe: Option<Arc<dyn Probe>>,
    roots: RootSource,
    daemon_pid: u32,
    data_dir: PathBuf,
    snapshot: watch::Sender<Snapshot>,
    /// Counts finished scans, so a request can wait for one that started
    /// after it asked.
    scans: watch::Sender<u64>,
    watchers: AtomicUsize,
    rescan: AtomicBool,
    wake: Notify,
    tunnel: watch::Sender<bool>,
    /// Serialises setting writes, so the file and the watch never disagree.
    tunnel_write: Mutex<()>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for LocalServerService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalServerService")
            .field("discovery", &self.discovery)
            .field("watchers", &self.watchers.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl LocalServerService {
    /// A service for this operating system, reading the environment.
    pub(crate) fn new(data_dir: PathBuf, roots: RootSource) -> Arc<Self> {
        let probe = platform_probe();
        let discovery = discovery_from_env(
            std::env::var(PORT_DISCOVERY_ENV).ok().as_deref(),
            probe.is_some(),
        );
        Self::with_probe(data_dir, roots, probe, discovery)
    }

    pub(crate) fn with_probe(
        data_dir: PathBuf,
        roots: RootSource,
        probe: Option<Arc<dyn Probe>>,
        discovery: LocalServerDiscovery,
    ) -> Arc<Self> {
        let enabled = read_tunnel_enabled(&data_dir);
        Arc::new(Self {
            discovery,
            probe,
            roots,
            daemon_pid: std::process::id(),
            data_dir,
            snapshot: watch::channel(Arc::default()).0,
            scans: watch::channel(0).0,
            watchers: AtomicUsize::new(0),
            rescan: AtomicBool::new(false),
            wake: Notify::new(),
            tunnel: watch::channel(enabled).0,
            tunnel_write: Mutex::new(()),
            task: Mutex::new(None),
        })
    }

    /// Starts the scanner. It sleeps until something watches.
    pub fn start(self: &Arc<Self>) {
        if self.discovery != LocalServerDiscovery::On {
            return;
        }
        let mut task = self.task.lock().unwrap_or_else(|p| p.into_inner());
        if task.is_some() {
            return;
        }
        let service = Arc::clone(self);
        *task = Some(tokio::spawn(async move {
            loop {
                service.wait_for_work().await;
                service.scan_once().await;
                // A watcher that arrives or a fresh request ends the wait
                // early; otherwise the next scan follows the interval.
                let _ = tokio::time::timeout(SCAN_INTERVAL, service.wake.notified()).await;
            }
        }));
    }

    /// Stops the scanner (daemon shutdown and tests).
    pub fn stop(&self) {
        if let Some(task) = self.task.lock().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
    }

    async fn wait_for_work(&self) {
        loop {
            let wake = self.wake.notified();
            if self.watchers.load(Ordering::SeqCst) > 0 || self.rescan.swap(false, Ordering::SeqCst)
            {
                return;
            }
            wake.await;
        }
    }

    async fn scan_once(&self) {
        let roots = (self.roots)().await;
        let probe = self.probe.clone();
        let daemon_pid = self.daemon_pid;
        let result = if roots.is_empty() {
            // Nothing a thread started is running: no process is read.
            Some(HashMap::new())
        } else if let Some(probe) = probe {
            let work = tokio::task::spawn_blocking(move || scan(&*probe, &roots, daemon_pid));
            match tokio::time::timeout(SCAN_TIMEOUT, work).await {
                Ok(Ok(Ok(found))) => Some(found),
                Ok(Ok(Err(error))) => {
                    tracing::debug!(%error, "listening ports could not be read");
                    None
                }
                Ok(Err(error)) => {
                    tracing::debug!(%error, "the port scan stopped");
                    None
                }
                Err(_) => {
                    tracing::debug!("the port scan took too long");
                    None
                }
            }
        } else {
            Some(HashMap::new())
        };
        if let Some(found) = result {
            self.snapshot.send_if_modified(|current| {
                if **current == found {
                    false
                } else {
                    *current = Arc::new(found);
                    true
                }
            });
        }
        self.scans.send_modify(|count| *count += 1);
    }

    /// Whether ports are looked for.
    pub fn discovery(&self) -> LocalServerDiscovery {
        self.discovery
    }

    /// Follows the snapshot; the scanner runs while the guard is held.
    pub(crate) fn watch(self: &Arc<Self>) -> (WatchGuard, watch::Receiver<Snapshot>) {
        self.watchers.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_one();
        (
            WatchGuard {
                service: Arc::clone(self),
            },
            self.snapshot.subscribe(),
        )
    }

    /// The current answer for one thread.
    pub fn servers(&self, thread_id: &ThreadId) -> Vec<LocalServer> {
        self.snapshot
            .borrow()
            .get(thread_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Scans now and returns the answer, for a request that must not act on
    /// a stale one (a tunnel to a port that just opened).
    pub async fn fresh(&self, thread_id: &ThreadId) -> Vec<LocalServer> {
        if self.discovery != LocalServerDiscovery::On {
            return Vec::new();
        }
        let mut scans = self.scans.subscribe();
        let seen = *scans.borrow_and_update();
        self.rescan.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        // Two finished scans: the first may have started before this asked.
        let _ = tokio::time::timeout(FRESH_WAIT, async {
            while *scans.borrow_and_update() < seen + 2 {
                if scans.changed().await.is_err() {
                    break;
                }
                // The scanner sleeps between scans while nobody watches; ask
                // again so the second scan starts at once.
                self.rescan.store(true, Ordering::SeqCst);
                self.wake.notify_one();
            }
        })
        .await;
        self.servers(thread_id)
    }

    /// The preview tunnel setting.
    pub fn tunnel_settings(&self) -> PreviewTunnelSettings {
        PreviewTunnelSettings {
            enabled: *self.tunnel.borrow(),
        }
    }

    /// Whether another device may open a tunnel.
    pub fn tunnel_enabled(&self) -> bool {
        *self.tunnel.borrow()
    }

    /// Follows the preview tunnel setting.
    pub(crate) fn tunnel_watch(&self) -> watch::Receiver<bool> {
        self.tunnel.subscribe()
    }

    /// Changes the preview tunnel setting; off closes every open tunnel.
    pub fn set_tunnel_enabled(&self, enabled: bool) -> anyhow::Result<PreviewTunnelSettings> {
        let _write = self.tunnel_write.lock().unwrap_or_else(|p| p.into_inner());
        write_tunnel_enabled(&self.data_dir, enabled)?;
        self.tunnel.send_replace(enabled);
        Ok(self.tunnel_settings())
    }
}

/// What one client connection holds: its open tunnels and which watch is
/// current. Dropping it ends the tunnels and every watch's follower.
pub(crate) struct ConnectionServers {
    pub(crate) tunnels: tunnel::ConnectionTunnels,
    /// Counts `watch` requests. A follower ends once a newer watch begins or
    /// the connection is gone (the sender drops with it).
    generation: watch::Sender<u64>,
}

impl ConnectionServers {
    pub(crate) fn new(tx: tokio::sync::mpsc::Sender<crate::server::Outbound>) -> Self {
        Self {
            tunnels: tunnel::ConnectionTunnels::new(tx),
            generation: watch::channel(0).0,
        }
    }

    /// Starts a new watch, ending the one before; returns its generation and
    /// a receiver its follower ends on.
    pub(crate) fn begin_watch(&self) -> (u64, watch::Receiver<u64>) {
        let mut generation = 0;
        self.generation.send_modify(|current| {
            *current += 1;
            generation = *current;
        });
        (generation, self.generation.subscribe())
    }
}

/// One scan: the processes threads own, then only their sockets.
fn scan(
    probe: &dyn Probe,
    roots: &[Root],
    daemon_pid: u32,
) -> std::io::Result<HashMap<ThreadId, Vec<LocalServer>>> {
    let processes = probe.processes()?;
    let owners = scan::owners(&processes, roots, daemon_pid);
    if owners.is_empty() {
        return Ok(HashMap::new());
    }
    let pids: HashSet<u32> = owners.keys().copied().collect();
    let listening = probe.listening(&pids)?;
    Ok(scan::servers_by_thread(&owners, &listening, &processes))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A probe with a fixed table that tests change between scans.
    #[derive(Default)]
    pub(crate) struct FixedProbe {
        pub(crate) processes: Mutex<Vec<ProcessRow>>,
        pub(crate) listening: Mutex<Vec<Listening>>,
        pub(crate) reads: AtomicUsize,
    }

    impl Probe for FixedProbe {
        fn processes(&self) -> std::io::Result<Vec<ProcessRow>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(self.processes.lock().unwrap().clone())
        }

        fn listening(&self, pids: &HashSet<u32>) -> std::io::Result<Vec<Listening>> {
            Ok(self
                .listening
                .lock()
                .unwrap()
                .iter()
                .filter(|socket| pids.contains(&socket.pid))
                .cloned()
                .collect())
        }
    }

    pub(crate) fn fixed_roots(roots: Vec<Root>) -> RootSource {
        Arc::new(move || {
            let roots = roots.clone();
            Box::pin(async move { roots })
        })
    }

    pub(crate) fn service_with(
        data_dir: &Path,
        probe: Arc<FixedProbe>,
        roots: Vec<Root>,
    ) -> Arc<LocalServerService> {
        LocalServerService::with_probe(
            data_dir.to_path_buf(),
            fixed_roots(roots),
            Some(probe as Arc<dyn Probe>),
            LocalServerDiscovery::On,
        )
    }

    pub(crate) fn vite_probe(port: u16) -> Arc<FixedProbe> {
        let probe = Arc::new(FixedProbe::default());
        *probe.processes.lock().unwrap() = vec![
            ProcessRow {
                pid: 100,
                ppid: 1,
                name: Some("claude".into()),
            },
            ProcessRow {
                pid: 101,
                ppid: 100,
                name: Some("node".into()),
            },
        ];
        *probe.listening.lock().unwrap() = vec![Listening {
            pid: 101,
            port,
            all_interfaces: false,
        }];
        probe
    }

    pub(crate) fn agent_root(thread: &str) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            pid: 100,
            source: LocalServerSource::Agent,
        }
    }

    #[test]
    fn discovery_is_off_only_for_zero_and_unsupported_without_a_probe() {
        assert_eq!(discovery_from_env(None, true), LocalServerDiscovery::On);
        assert_eq!(
            discovery_from_env(Some("1"), true),
            LocalServerDiscovery::On
        );
        assert_eq!(
            discovery_from_env(Some("0"), true),
            LocalServerDiscovery::OffByEnvironment
        );
        assert_eq!(
            discovery_from_env(Some(" 0 "), false),
            LocalServerDiscovery::OffByEnvironment
        );
        assert_eq!(
            discovery_from_env(None, false),
            LocalServerDiscovery::Unsupported
        );
    }

    #[test]
    fn the_tunnel_is_on_by_default_and_off_when_its_file_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_tunnel_enabled(dir.path()));
        write_tunnel_enabled(dir.path(), false).unwrap();
        assert!(!read_tunnel_enabled(dir.path()));
        write_tunnel_enabled(dir.path(), true).unwrap();
        assert!(read_tunnel_enabled(dir.path()));
        std::fs::write(tunnel_path(dir.path()), b"{not json").unwrap();
        assert!(!read_tunnel_enabled(dir.path()));
    }

    #[tokio::test]
    async fn nothing_is_read_while_nobody_watches() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(probe.reads.load(Ordering::SeqCst), 0);
        service.stop();
    }

    #[tokio::test]
    async fn a_watcher_hears_a_server_start_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        let listening = probe.listening.lock().unwrap().clone();
        probe.listening.lock().unwrap().clear();
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let (guard, mut rx) = service.watch();
        // Starts empty.
        assert!(service.fresh(&ThreadId::new("t1")).await.is_empty());
        *probe.listening.lock().unwrap() = listening;
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .unwrap()
            .unwrap();
        let servers = service.servers(&ThreadId::new("t1"));
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].port, 5173);
        probe.listening.lock().unwrap().clear();
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(service.servers(&ThreadId::new("t1")).is_empty());
        drop(guard);
        let reads = probe.reads.load(Ordering::SeqCst);
        tokio::time::sleep(SCAN_INTERVAL + Duration::from_millis(500)).await;
        // At most the scan that was already under way when the guard went.
        assert!(probe.reads.load(Ordering::SeqCst) <= reads + 1);
        service.stop();
    }

    #[tokio::test]
    async fn fresh_scans_even_without_a_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(5173), vec![agent_root("t1")]);
        service.start();
        let servers = service.fresh(&ThreadId::new("t1")).await;
        assert_eq!(servers[0].port, 5173);
        service.stop();
    }

    #[tokio::test]
    async fn turning_the_tunnel_off_is_heard_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(5173), Vec::new());
        let mut rx = service.tunnel_watch();
        assert!(service.tunnel_enabled());
        service.set_tunnel_enabled(false).unwrap();
        rx.changed().await.unwrap();
        assert!(!*rx.borrow());
        assert!(!read_tunnel_enabled(dir.path()));
    }
}
