//! Dev servers a thread started, and the preview tunnel to them (ADR-158).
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
pub(crate) mod stop;
pub(crate) mod tunnel;
pub(crate) mod windows;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use rein_protocol::{
    LocalServer, LocalServerDiscovery, LocalServerSource, PreviewTunnelSettings, ThreadId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use rein_harness::resources::Member;
use scan::{Found, Listening, ProcessRow, Root};

/// The environment variable that turns discovery off when set to `0`.
pub const PORT_DISCOVERY_ENV: &str = "REIN_PORT_DISCOVERY";

/// The file holding the preview tunnel setting.
pub const PREVIEW_TUNNEL_FILE: &str = "preview-tunnel.json";

/// How often a watched computer is scanned.
const SCAN_INTERVAL: Duration = Duration::from_secs(2);

/// The pace while every watch is in the background: nobody is looking, but a
/// forward kept for the system browser still hears when its server is gone
/// (ADR-205). A tunnel that opens checks its port again on its own.
const BACKGROUND_SCAN_INTERVAL: Duration = Duration::from_secs(30);

/// Longest one scan may take before its answer is dropped.
const SCAN_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a request that needs a fresh answer waits for it.
const FRESH_WAIT: Duration = Duration::from_secs(10);

/// How old a watched snapshot may be for a tunnel to trust it without a scan
/// of its own: two intervals, so one slow scan does not force another.
const TRUSTED_AGE: Duration = Duration::from_secs(4);

/// Reads the process table and the listening sockets.
pub(crate) trait Probe: Send + Sync + 'static {
    /// Every process: pid, parent and name.
    fn processes(&self) -> std::io::Result<Vec<ProcessRow>>;
    /// The loopback and every-interface TCP listeners of `pids`.
    fn listening(&self, pids: &HashSet<u32>) -> std::io::Result<Vec<Listening>>;
    /// The command lines of `pids` (ADR-203). A pid is left out once it has
    /// ended, and on Windows also where the system does not show it. Any other
    /// that cannot be read fails the read: it may be running anything.
    fn commands(&self, pids: &HashSet<u32>) -> std::io::Result<HashMap<u32, String>>;
    /// `pid`'s start time in the unit a stop checks, or `None` when the OS
    /// will not say (ADR-203).
    fn identity(&self, pid: u32) -> Option<u64> {
        crate::host_load::kill::identify(pid).map(|identity| identity.0)
    }
}

/// The agent launches' kernel workloads (`rein-resources`), which keep a
/// process that left the harness's tree (ADR-203).
pub(crate) trait Workloads: Send + Sync + 'static {
    /// Each live launch's processes, by its leader's pid, with the start
    /// time a sampled launch saw each with.
    fn members(&self, leaders: &[u32]) -> HashMap<u32, Vec<Member>>;
    /// Whether launches are sampled, so a job can leave one unseen and only
    /// its environment marker tells.
    fn marks(&self) -> bool;
    /// The leader of the live launch whose marker `pid` carries.
    fn marked_leader(&self, pid: u32) -> Option<u32>;
}

/// The daemon's own launches.
pub(crate) struct SystemWorkloads;

impl Workloads for SystemWorkloads {
    fn members(&self, leaders: &[u32]) -> HashMap<u32, Vec<Member>> {
        rein_harness::resources::members_by_leader(leaders)
    }

    fn marks(&self) -> bool {
        rein_harness::resources::sampled()
    }

    fn marked_leader(&self, pid: u32) -> Option<u32> {
        rein_harness::resources::marked_leader(pid)
    }
}

/// The probe for this operating system, if there is one.
pub(crate) fn platform_probe() -> Option<Arc<dyn Probe>> {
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

/// Every process on this computer, for telling what a terminal's shell runs
/// (ADR-258).
pub(crate) fn process_table() -> std::io::Result<Vec<ProcessRow>> {
    platform_probe()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::Unsupported))?
        .processes()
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
                .map(|(thread_id, process)| Root {
                    thread_id,
                    pid: process.pid,
                    source: LocalServerSource::Agent,
                    ports: process.ports,
                })
                .collect();
            roots.extend(terminals.thread_processes().into_iter().map(
                |(thread_id, terminal_id, pid)| Root {
                    thread_id,
                    pid,
                    source: LocalServerSource::Terminal { terminal_id },
                    ports: Vec::new(),
                },
            ));
            roots
        })
    })
}

/// Every thread's servers at one moment, with the addresses each can be
/// dialled on.
pub(crate) type Snapshot = Arc<Found>;

/// The last scan that finished: when it started and whether it read the
/// computer. A failed scan keeps the snapshot before it, which is fine for
/// a list on screen but never for a tunnel's ownership check.
#[derive(Clone, Copy, Debug, Default)]
struct ScanMark {
    started: Option<Instant>,
    ok: bool,
}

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
    background: bool,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        if self.background {
            self.service
                .background_watchers
                .fetch_sub(1, Ordering::SeqCst);
        } else {
            self.service.watchers.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// The daemon's dev-server discovery and preview tunnel setting.
pub struct LocalServerService {
    discovery: LocalServerDiscovery,
    probe: Option<Arc<dyn Probe>>,
    workloads: Arc<dyn Workloads>,
    roots: RootSource,
    daemon_pid: u32,
    data_dir: PathBuf,
    snapshot: watch::Sender<Snapshot>,
    /// The last finished scan, so a request can wait for one that started
    /// after it asked and know whether it worked.
    scans: watch::Sender<ScanMark>,
    watchers: AtomicUsize,
    /// Watches held while nobody looks; they keep a slow pace (ADR-205).
    background_watchers: AtomicUsize,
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
        Self::with_workloads(data_dir, roots, probe, discovery, Arc::new(SystemWorkloads))
    }

    pub(crate) fn with_workloads(
        data_dir: PathBuf,
        roots: RootSource,
        probe: Option<Arc<dyn Probe>>,
        discovery: LocalServerDiscovery,
        workloads: Arc<dyn Workloads>,
    ) -> Arc<Self> {
        let enabled = read_tunnel_enabled(&data_dir);
        Arc::new(Self {
            discovery,
            probe,
            workloads,
            roots,
            daemon_pid: std::process::id(),
            data_dir,
            snapshot: watch::channel(Arc::default()).0,
            scans: watch::channel(ScanMark::default()).0,
            watchers: AtomicUsize::new(0),
            background_watchers: AtomicUsize::new(0),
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
                // early; otherwise the next scan follows the interval, slow
                // while only background watches hold it.
                let interval = if service.watchers.load(Ordering::SeqCst) > 0 {
                    SCAN_INTERVAL
                } else {
                    BACKGROUND_SCAN_INTERVAL
                };
                let _ = tokio::time::timeout(interval, service.wake.notified()).await;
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
            if self.watchers.load(Ordering::SeqCst) > 0
                || self.background_watchers.load(Ordering::SeqCst) > 0
                || self.rescan.swap(false, Ordering::SeqCst)
            {
                return;
            }
            wake.await;
        }
    }

    async fn scan_once(&self) {
        // This scan answers every request made before it starts: a wake-up
        // they left would only start a second scan right after (ADR-205).
        self.rescan.store(false, Ordering::SeqCst);
        let _ = futures::FutureExt::now_or_never(self.wake.notified());
        let started = Instant::now();
        let roots = (self.roots)().await;
        let probe = self.probe.clone();
        let workloads = Arc::clone(&self.workloads);
        let daemon_pid = self.daemon_pid;
        let result = if roots.is_empty() {
            // Nothing a thread started is running: no process is read.
            Some(Found::default())
        } else if let Some(probe) = probe {
            let work =
                tokio::task::spawn_blocking(move || scan(&*probe, &*workloads, &roots, daemon_pid));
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
            Some(Found::default())
        };
        let ok = result.is_some();
        if let Some(found) = result {
            // Watchers hear only of a change to what they are shown; what a
            // stop checks (the harness's ports, start times) is kept current
            // without waking them.
            self.snapshot.send_if_modified(|current| {
                let shown =
                    current.servers != found.servers || current.endpoints != found.endpoints;
                if **current != found {
                    *current = Arc::new(found);
                }
                shown
            });
        }
        self.scans.send_replace(ScanMark {
            started: Some(started),
            ok,
        });
    }

    /// Whether ports are looked for.
    pub fn discovery(&self) -> LocalServerDiscovery {
        self.discovery
    }

    /// Follows the snapshot; the scanner runs while the guard is held.
    #[cfg(test)]
    pub(crate) fn watch(self: &Arc<Self>) -> (WatchGuard, watch::Receiver<Snapshot>) {
        self.watch_as(false)
    }

    /// [`Self::watch`], at the slow pace when `background` (ADR-205).
    pub(crate) fn watch_as(
        self: &Arc<Self>,
        background: bool,
    ) -> (WatchGuard, watch::Receiver<Snapshot>) {
        if background {
            self.background_watchers.fetch_add(1, Ordering::SeqCst);
        } else {
            self.watchers.fetch_add(1, Ordering::SeqCst);
        }
        self.wake.notify_one();
        (
            WatchGuard {
                service: Arc::clone(self),
                background,
            },
            self.snapshot.subscribe(),
        )
    }

    /// The current answer for one thread.
    pub fn servers(&self, thread_id: &ThreadId) -> Vec<LocalServer> {
        self.snapshot
            .borrow()
            .servers
            .get(thread_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Asks for a scan that starts after this call and waits for it. `false`
    /// when it failed, took too long, or discovery is off.
    async fn scan_now(&self) -> bool {
        if self.discovery != LocalServerDiscovery::On {
            return false;
        }
        let asked = Instant::now();
        let mut scans = self.scans.subscribe();
        let wait = async {
            loop {
                let mark = *scans.borrow_and_update();
                if mark.started.is_some_and(|started| started >= asked) {
                    return mark.ok;
                }
                // The scanner sleeps between scans while nobody watches; ask
                // every time, so the scan after one already under way starts
                // at once.
                self.rescan.store(true, Ordering::SeqCst);
                self.wake.notify_one();
                if scans.changed().await.is_err() {
                    return false;
                }
            }
        };
        tokio::time::timeout(FRESH_WAIT, wait)
            .await
            .unwrap_or(false)
    }

    /// Scans now and returns the answer, for a list that should not show a
    /// stale one. A failed scan answers with the last list.
    pub async fn fresh(&self, thread_id: &ThreadId) -> Vec<LocalServer> {
        self.scan_now().await;
        self.servers(thread_id)
    }

    /// The addresses a tunnel to `thread_id`'s `port` may dial, from a
    /// current answer (ADR-158).
    ///
    /// A positive answer from the snapshot is trusted when its last scan
    /// worked and started less than [`TRUSTED_AGE`] ago, whether or not
    /// anything watches, so a burst of page connections waits for one scan,
    /// not one each. Otherwise, or when the snapshot does not list this
    /// exact thread and port, this scans again, and a scan that fails or
    /// times out answers `None`: a port is never reached on the word of an
    /// old list, because another thread or process may have taken it since.
    pub(crate) async fn verified_endpoints(
        &self,
        thread_id: &ThreadId,
        port: u16,
    ) -> Option<Vec<SocketAddr>> {
        if self.discovery != LocalServerDiscovery::On {
            return Some(Vec::new());
        }
        let mark = *self.scans.borrow();
        let current = mark.ok
            && mark
                .started
                .is_some_and(|started| started.elapsed() <= TRUSTED_AGE);
        if current {
            let endpoints = self.snapshot.borrow().endpoints(thread_id, port);
            if !endpoints.is_empty() {
                return Some(endpoints);
            }
        }
        if !self.scan_now().await {
            return None;
        }
        Some(self.snapshot.borrow().endpoints(thread_id, port))
    }

    /// Which of `threads` have a server their agent started listening now,
    /// from a scan that starts after this call (ADR-203). `None` when the
    /// scan failed or took too long; with discovery off, none of them.
    pub(crate) async fn agent_listeners(&self, threads: &[ThreadId]) -> Option<HashSet<ThreadId>> {
        if self.discovery != LocalServerDiscovery::On {
            return Some(HashSet::new());
        }
        if !self.scan_now().await {
            return None;
        }
        let snapshot = self.snapshot.borrow();
        Some(
            threads
                .iter()
                .filter(|thread| {
                    snapshot.servers.get(*thread).is_some_and(|servers| {
                        servers
                            .iter()
                            .any(|server| server.source == LocalServerSource::Agent)
                    })
                })
                .cloned()
                .collect(),
        )
    }

    /// Whether something may still run in `dir`, the folder of `threads`
    /// (ADR-250): a command one of their agents left running, one of their
    /// terminals, or any other program that works in the folder, such as one
    /// that outlived its session. `None` when that could not be read. This
    /// reads the process table itself: turning port discovery off does not
    /// turn it off.
    pub(crate) async fn works_in(&self, threads: &[ThreadId], dir: &Path) -> Option<bool> {
        let mut roots = (self.roots)().await;
        roots.retain(|root| threads.contains(&root.thread_id));
        let probe = self.probe.clone()?;
        let workloads = Arc::clone(&self.workloads);
        let (dir, daemon_pid) = (dir.to_path_buf(), self.daemon_pid);
        let work = tokio::task::spawn_blocking(move || {
            std::io::Result::Ok(
                any_at_work(&*probe, &*workloads, &roots, daemon_pid, &dir)?
                // Windows only says that some program holds the folder, which
                // a live harness does.
                || (cfg!(windows)
                    && roots.is_empty()
                    && crate::worktrees::trash::in_use_by_process(&dir)),
            )
        });
        match tokio::time::timeout(SCAN_TIMEOUT, work).await {
            Ok(Ok(Ok(works))) => Some(works),
            Ok(Ok(Err(error))) => {
                tracing::debug!(%error, "the process table could not be read");
                None
            }
            Ok(Err(error)) => {
                tracing::debug!(%error, "the process scan stopped");
                None
            }
            Err(_) => {
                tracing::debug!("the process scan took too long");
                None
            }
        }
    }

    /// Stops the server `thread_id` lists on `port` (ADR-203): ownership is
    /// checked again by a fresh scan, the harness and the daemon are never
    /// signalled, and the server's process group gets SIGTERM, then SIGKILL
    /// after [`stop::GRACE`] (Windows: `taskkill /T`, then `/F`).
    pub(crate) async fn stop_listed(
        &self,
        thread_id: &ThreadId,
        port: u16,
    ) -> Result<(), rein_protocol::ProtoError> {
        use rein_protocol::{ProtoError, ProtoErrorCode};
        if self.discovery != LocalServerDiscovery::On {
            return Err(ProtoError::new(
                ProtoErrorCode::Unsupported,
                "this computer does not look for dev servers",
                "Stop the server where it runs",
            ));
        }
        if !self.scan_now().await {
            return Err(ProtoError::new(
                ProtoErrorCode::Internal,
                "rein could not check which process serves this port",
                "Try again in a moment",
            ));
        }
        let snapshot = Arc::clone(&self.snapshot.borrow());
        if snapshot.harness_port(thread_id, port) {
            // The harness's own server (OpenCode's, even behind a launcher).
            return Err(stop::StopError::Protected.into_proto());
        }
        let server = snapshot
            .servers
            .get(thread_id)
            .and_then(|servers| servers.iter().find(|server| server.port == port));
        let Some(server) = server else {
            // Already gone: what the person asked for is true.
            return Ok(());
        };
        let roots = (self.roots)().await;
        let guard = stop::Guard::new(&roots, &snapshot.harness_pids, self.daemon_pid);
        let pid = server.pid;
        // The start time the scan that listed it saw: a pid reused since is
        // never signalled.
        let scanned = snapshot
            .identities
            .get(&pid)
            .copied()
            .map(crate::host_load::kill::ProcessIdentity);
        let outcome = tokio::task::spawn_blocking(crate::server::checked_worker(move || {
            crate::server::check_effect()?;
            stop::stop_server(pid, scanned, &guard).map_err(stop::StopError::into_proto)
        }))
        .await
        .map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                format!("the stop did not finish: {error}"),
                "Try again",
            )
        })?;
        // The list should drop the port now, not at the next interval.
        self.rescan.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        outcome
    }

    /// Test seam: the last scan started longer ago than [`TRUSTED_AGE`].
    #[cfg(test)]
    pub(crate) fn age_last_scan(&self) {
        self.scans.send_modify(|mark| {
            mark.started = Some(Instant::now() - TRUSTED_AGE - Duration::from_secs(1));
        });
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

/// Threads one connection may follow at once: the panel's, and the threads
/// whose forwarded pages are still in use on that device.
pub(crate) const MAX_WATCHED_THREADS: usize = 32;

/// What one client connection holds: its open tunnels and the threads it
/// follows. Closing or dropping it ends the tunnels and every follower.
pub(crate) struct ConnectionServers {
    pub(crate) tunnels: tunnel::ConnectionTunnels,
    /// Each followed thread's stop handle. A follower ends once its sender
    /// drops: a newer watch of the same thread, an unwatch, or the end of
    /// the connection.
    watches: Mutex<std::collections::HashMap<ThreadId, tokio::sync::oneshot::Sender<()>>>,
}

impl ConnectionServers {
    /// Tunnels whose bytes share the main queue (tests and helpers).
    #[cfg(test)]
    pub(crate) fn new(tx: tokio::sync::mpsc::Sender<crate::server::Outbound>) -> Self {
        Self::with_tunnel_queue(tx.clone(), tx)
    }

    /// Tunnel bytes go to `tunnel_queue`, a queue of their own that the
    /// writer drains after `tx` (ADR-205).
    pub(crate) fn with_tunnel_queue(
        tx: tokio::sync::mpsc::Sender<crate::server::Outbound>,
        tunnel_queue: tokio::sync::mpsc::Sender<crate::server::Outbound>,
    ) -> Self {
        Self {
            tunnels: tunnel::ConnectionTunnels::with_tunnel_queue(tx, tunnel_queue),
            watches: Mutex::default(),
        }
    }

    fn watches(
        &self,
    ) -> std::sync::MutexGuard<
        '_,
        std::collections::HashMap<ThreadId, tokio::sync::oneshot::Sender<()>>,
    > {
        self.watches.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts following `thread_id`, ending an earlier watch of the same
    /// thread; returns what its follower ends on.
    pub(crate) fn begin_watch(
        &self,
        thread_id: &ThreadId,
    ) -> Result<tokio::sync::oneshot::Receiver<()>, rein_protocol::ProtoError> {
        let mut watches = self.watches();
        // A follower whose connection queue closed is gone already.
        watches.retain(|_, stop| !stop.is_closed());
        if !watches.contains_key(thread_id) && watches.len() >= MAX_WATCHED_THREADS {
            return Err(rein_protocol::ProtoError::new(
                rein_protocol::ProtoErrorCode::RateLimited,
                "this connection follows too many threads' servers",
                "Close a preview, then try again",
            ));
        }
        let (stop, stopped) = tokio::sync::oneshot::channel();
        watches.insert(thread_id.clone(), stop);
        Ok(stopped)
    }

    /// Stops following `thread_id`.
    pub(crate) fn end_watch(&self, thread_id: &ThreadId) {
        self.watches().remove(thread_id);
    }

    /// Stops following every thread.
    pub(crate) fn end_watches(&self) {
        self.watches().clear();
    }

    /// The connection's socket closed: every follower ends and no pending
    /// tunnel open may dial, even while the connection's writer still runs.
    pub(crate) fn close(&self) {
        self.end_watches();
        self.tunnels.connection_closed();
    }

    #[cfg(test)]
    pub(crate) fn watched(&self) -> usize {
        let mut watches = self.watches();
        watches.retain(|_, stop| !stop.is_closed());
        watches.len()
    }
}

#[async_trait::async_trait]
impl crate::threads::AgentServers for LocalServerService {
    async fn listening(&self, threads: &[ThreadId]) -> Option<HashSet<ThreadId>> {
        self.agent_listeners(threads).await
    }

    async fn works_in(&self, threads: &[ThreadId], dir: &Path) -> Option<bool> {
        LocalServerService::works_in(self, threads, dir).await
    }
}

/// Whether anything `roots` started, besides the harnesses' own programs,
/// still runs (see [`scan::at_work`]), or anything else works in `dir`.
fn any_at_work(
    probe: &dyn Probe,
    workloads: &dyn Workloads,
    roots: &[Root],
    daemon_pid: u32,
    dir: &Path,
) -> std::io::Result<bool> {
    // Before the table, so that whatever is in the folder is in it, too.
    let inside = crate::worktrees::trash::processes_in(dir)?;
    let processes = probe.processes()?;
    let leaders: Vec<u32> = roots.iter().map(|root| root.pid).collect();
    let members = workloads.members(&leaders);
    let harnesses = scan::harnesses(&processes, roots);
    let mut owners = scan::owners(&processes, roots, &members, daemon_pid);
    if workloads.marks() {
        let agents: HashMap<u32, &Root> = roots
            .iter()
            .filter(|root| root.source == LocalServerSource::Agent)
            .map(|root| (root.pid, root))
            .collect();
        for pid in scan::late_strangers(&processes, roots, &owners, daemon_pid) {
            if let Some(root) = workloads
                .marked_leader(pid)
                .and_then(|leader| agents.get(&leader))
            {
                owners.insert(pid, (root.thread_id.clone(), root.source.clone()));
            }
        }
    }
    // A program an earlier session left is neither below a live one nor marked
    // as its own. What `owners` has is judged below; a short git of rein's own
    // is nobody's work.
    let known = |pid: &u32| {
        owners.contains_key(pid)
            || leaders.contains(pid)
            || harnesses.values().any(|harness| harness.contains(pid))
            || processes.iter().any(|row| {
                row.pid == *pid && row.ppid == daemon_pid && row.name.as_deref() == Some("git")
            })
    };
    if !inside.iter().all(known) {
        return Ok(true);
    }
    if owners.is_empty() {
        return Ok(false);
    }
    let commands = probe.commands(&owners.keys().copied().collect())?;
    Ok(!scan::at_work(&processes, &harnesses, &owners, &commands).is_empty())
}

fn scan(
    probe: &dyn Probe,
    workloads: &dyn Workloads,
    roots: &[Root],
    daemon_pid: u32,
) -> std::io::Result<Found> {
    let processes = probe.processes()?;
    let leaders: Vec<u32> = roots.iter().map(|root| root.pid).collect();
    let members = workloads.members(&leaders);
    let harnesses = scan::harnesses(&processes, roots);
    let mut owners = scan::owners(&processes, roots, &members, daemon_pid);
    let strangers = if workloads.marks() {
        scan::late_strangers(&processes, roots, &owners, daemon_pid)
    } else {
        HashSet::new()
    };
    // The harness's own ports (ADR-203): those its session reported, and
    // below, those a harness process listens on (a launcher's target, such
    // as `opencode serve` under `cmd.exe /c opencode.cmd`).
    let mut harness_ports: HashMap<ThreadId, std::collections::BTreeSet<u16>> = HashMap::new();
    for root in roots
        .iter()
        .filter(|root| root.source == LocalServerSource::Agent && !root.ports.is_empty())
    {
        harness_ports
            .entry(root.thread_id.clone())
            .or_default()
            .extend(root.ports.iter().copied());
    }
    let harness_of: HashMap<u32, &ThreadId> = harnesses
        .iter()
        .flat_map(|(thread, pids)| pids.iter().map(move |pid| (*pid, thread)))
        .collect();
    if owners.is_empty() && strangers.is_empty() {
        return Ok(Found {
            harness_ports,
            harness_pids: harness_of.keys().copied().collect(),
            ..Found::default()
        });
    }
    let pids: HashSet<u32> = owners.keys().copied().collect();
    let mut listening = probe.listening(&pids)?;
    if !strangers.is_empty() {
        // Read apart, so strangers never crowd an owned process's sockets
        // out of a bounded walk; a failure leaves them unclaimed.
        let agents: HashMap<u32, &Root> = roots
            .iter()
            .filter(|root| root.source == LocalServerSource::Agent)
            .map(|root| (root.pid, root))
            .collect();
        let mut claimed: HashMap<u32, Option<(ThreadId, LocalServerSource)>> = HashMap::new();
        for socket in probe.listening(&strangers).unwrap_or_default() {
            let owner = claimed
                .entry(socket.pid)
                .or_insert_with(|| {
                    let root = agents.get(&workloads.marked_leader(socket.pid)?)?;
                    Some((root.thread_id.clone(), root.source.clone()))
                })
                .clone();
            if let Some(owner) = owner {
                owners.entry(socket.pid).or_insert(owner);
                listening.push(socket);
            }
        }
    }
    let listeners: HashSet<u32> = listening
        .iter()
        .map(|socket| socket.pid)
        .filter(|pid| owners.contains_key(pid))
        .collect();
    let commands = if listeners.is_empty() {
        HashMap::new()
    } else {
        probe.commands(&listeners).unwrap_or_default()
    };
    let helpers = scan::helpers(&processes, &harnesses, &owners, &commands);
    listening.retain(|socket| !helpers.contains(&socket.pid));
    listening.retain(|socket| {
        if let Some(thread) = harness_of.get(&socket.pid) {
            harness_ports
                .entry((*thread).clone())
                .or_default()
                .insert(socket.port);
            return false;
        }
        !owners.get(&socket.pid).is_some_and(|(thread, _)| {
            harness_ports
                .get(thread)
                .is_some_and(|ports| ports.contains(&socket.port))
        })
    });
    // Each listener's start time as this scan saw it (ADR-203): the table's
    // where it is exact, a sampled launch's for its members, else the OS's
    // now. One that disagrees with what the scan saw is a reused pid.
    let rows: HashMap<u32, &ProcessRow> = processes.iter().map(|row| (row.pid, row)).collect();
    let sampled: HashMap<u32, u64> = members
        .values()
        .flatten()
        .filter_map(|member| Some((member.pid, member.start?)))
        .collect();
    let mut identities: HashMap<u32, u64> = HashMap::new();
    let mut reused: HashSet<u32> = HashSet::new();
    let listeners: HashSet<u32> = listening.iter().map(|socket| socket.pid).collect();
    for pid in listeners {
        let table = rows.get(&pid).and_then(|row| row.identity);
        let identity = match table {
            Some(identity) => Some(identity),
            None => {
                let now = probe.identity(pid);
                match (sampled.get(&pid), now) {
                    (Some(sampled), Some(now)) if *sampled != now => {
                        reused.insert(pid);
                        continue;
                    }
                    (sampled, now) => now.or(sampled.copied()),
                }
            }
        };
        if let Some(identity) = identity {
            identities.insert(pid, identity);
        }
    }
    listening.retain(|socket| !reused.contains(&socket.pid));
    let mut found = scan::servers_by_thread(&owners, &listening, &processes);
    found.harness_ports = harness_ports;
    found.harness_pids = harness_of.keys().copied().collect();
    let listed: HashSet<u32> = found
        .servers
        .values()
        .flatten()
        .map(|server| server.pid)
        .collect();
    identities.retain(|pid, _| listed.contains(pid));
    found.identities = identities;
    Ok(found)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A probe with a fixed table that tests change between scans.
    #[derive(Default)]
    pub(crate) struct FixedProbe {
        pub(crate) processes: Mutex<Vec<ProcessRow>>,
        pub(crate) listening: Mutex<Vec<Listening>>,
        pub(crate) commands: Mutex<HashMap<u32, String>>,
        pub(crate) reads: AtomicUsize,
        /// Scans fail while set.
        pub(crate) fail: AtomicBool,
        /// Only the command lines cannot be read while set.
        pub(crate) fail_commands: AtomicBool,
        /// Scans wait while set.
        pub(crate) paused: AtomicBool,
        /// Start times by pid; a pid not here asks the OS.
        pub(crate) identities: Mutex<HashMap<u32, u64>>,
    }

    impl Probe for FixedProbe {
        fn processes(&self) -> std::io::Result<Vec<ProcessRow>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            while self.paused.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("the table could not be read"));
            }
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

        fn commands(&self, pids: &HashSet<u32>) -> std::io::Result<HashMap<u32, String>> {
            if self.fail_commands.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("no command lines"));
            }
            Ok(self
                .commands
                .lock()
                .unwrap()
                .iter()
                .filter(|(pid, _)| pids.contains(pid))
                .map(|(pid, command)| (*pid, command.clone()))
                .collect())
        }

        fn identity(&self, pid: u32) -> Option<u64> {
            match self.identities.lock().unwrap().get(&pid) {
                Some(identity) => Some(*identity),
                None => crate::host_load::kill::identify(pid).map(|identity| identity.0),
            }
        }
    }

    /// Launch workloads a test sets: members by leader, and markers.
    #[derive(Default)]
    pub(crate) struct FixedWorkloads {
        pub(crate) members: Mutex<HashMap<u32, Vec<Member>>>,
        /// pid → the leader whose marker it carries; set means sampled.
        pub(crate) marked: Mutex<Option<HashMap<u32, u32>>>,
    }

    impl Workloads for FixedWorkloads {
        fn members(&self, leaders: &[u32]) -> HashMap<u32, Vec<Member>> {
            self.members
                .lock()
                .unwrap()
                .iter()
                .filter(|(leader, _)| leaders.contains(leader))
                .map(|(leader, pids)| (*leader, pids.clone()))
                .collect()
        }

        fn marks(&self) -> bool {
            self.marked.lock().unwrap().is_some()
        }

        fn marked_leader(&self, pid: u32) -> Option<u32> {
            self.marked.lock().unwrap().as_ref()?.get(&pid).copied()
        }
    }

    pub(crate) fn service_with_workloads(
        data_dir: &Path,
        probe: Arc<FixedProbe>,
        roots: Vec<Root>,
        workloads: Arc<FixedWorkloads>,
    ) -> Arc<LocalServerService> {
        LocalServerService::with_workloads(
            data_dir.to_path_buf(),
            fixed_roots(roots),
            Some(probe as Arc<dyn Probe>),
            LocalServerDiscovery::On,
            workloads,
        )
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
        service_with_workloads(data_dir, probe, roots, Arc::default())
    }

    pub(crate) fn vite_probe(port: u16) -> Arc<FixedProbe> {
        let probe = Arc::new(FixedProbe::default());
        *probe.processes.lock().unwrap() = vec![
            ProcessRow {
                pid: 100,
                ppid: 1,
                name: Some("claude".into()),
                ..ProcessRow::default()
            },
            ProcessRow {
                pid: 101,
                ppid: 100,
                name: Some("node".into()),
                ..ProcessRow::default()
            },
        ];
        *probe.listening.lock().unwrap() = vec![Listening {
            pid: 101,
            port,
            bind: scan::Bind::Loopback4,
        }];
        probe
    }

    /// `vite_probe` plus a second thread, t2 (root 200), whose server 201
    /// listens on nothing yet.
    pub(crate) fn two_thread_probe(port: u16) -> Arc<FixedProbe> {
        let probe = vite_probe(port);
        probe.processes.lock().unwrap().extend([
            ProcessRow {
                pid: 200,
                ppid: 1,
                name: Some("codex".into()),
                ..ProcessRow::default()
            },
            ProcessRow {
                pid: 201,
                ppid: 200,
                name: Some("python3".into()),
                ..ProcessRow::default()
            },
        ]);
        probe
    }

    pub(crate) fn root(thread: &str, pid: u32) -> Root {
        Root {
            thread_id: ThreadId::new(thread),
            pid,
            source: LocalServerSource::Agent,
            ports: Vec::new(),
        }
    }

    pub(crate) fn agent_root(thread: &str) -> Root {
        root(thread, 100)
    }

    /// Members as a cgroup or a job lists them: no start times.
    fn kernel(pids: &[u32]) -> Vec<Member> {
        pids.iter()
            .map(|pid| Member {
                pid: *pid,
                start: None,
            })
            .collect()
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
    async fn a_new_watch_scans_once() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        // What a watch request does: hold a watch, then answer from a scan
        // that starts after it. Before ADR-205 the two wake-ups it left
        // started two or three scans back to back.
        let (_guard, _rx) = service.watch();
        assert_eq!(service.fresh(&ThreadId::new("t1")).await.len(), 1);
        tokio::time::sleep(SCAN_INTERVAL / 2).await;
        assert_eq!(probe.reads.load(Ordering::SeqCst), 1);
        service.stop();
    }

    #[tokio::test]
    async fn background_watches_keep_a_slow_pace_until_someone_looks() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let (background, _rx) = service.watch_as(true);
        service.fresh(&ThreadId::new("t1")).await;
        let reads = probe.reads.load(Ordering::SeqCst);
        tokio::time::sleep(SCAN_INTERVAL + Duration::from_millis(500)).await;
        assert_eq!(
            probe.reads.load(Ordering::SeqCst),
            reads,
            "no scheduled scan"
        );
        // Someone looks again: the usual pace is back.
        let (_foreground, _rx) = service.watch();
        tokio::time::sleep(SCAN_INTERVAL + Duration::from_millis(500)).await;
        assert!(probe.reads.load(Ordering::SeqCst) >= reads + 2);
        drop(background);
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
    async fn a_tunnel_trusts_a_recent_positive_scan_even_unwatched() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let t1 = ThreadId::new("t1");
        let v4: SocketAddr = "127.0.0.1:5173".parse().unwrap();
        // Nothing watches: a page opened in the system browser.
        assert_eq!(service.fresh(&t1).await.len(), 1);
        // A burst of connections right after a successful scan waits for
        // none: the positive answer about this exact thread and port holds.
        let reads = probe.reads.load(Ordering::SeqCst);
        for _ in 0..4 {
            assert_eq!(service.verified_endpoints(&t1, 5173).await, Some(vec![v4]));
        }
        assert_eq!(probe.reads.load(Ordering::SeqCst), reads);
        // A port the snapshot does not list is never trusted: it scans.
        assert_eq!(
            service.verified_endpoints(&t1, 3000).await,
            Some(Vec::new())
        );
        assert!(probe.reads.load(Ordering::SeqCst) > reads);
        // Another thread's port is not this thread's answer either.
        assert_eq!(
            service.verified_endpoints(&ThreadId::new("t2"), 5173).await,
            Some(Vec::new())
        );
        // An old scan is old news, so a scan decides, and a scan that fails
        // refuses rather than trusting the old list.
        service.age_last_scan();
        probe.fail.store(true, Ordering::SeqCst);
        assert_eq!(service.verified_endpoints(&t1, 5173).await, None);
        // A recent scan that failed is not trusted either.
        service.scans.send_replace(ScanMark {
            started: Some(Instant::now()),
            ok: false,
        });
        assert_eq!(service.verified_endpoints(&t1, 5173).await, None);
        probe.fail.store(false, Ordering::SeqCst);
        probe.listening.lock().unwrap().clear();
        service.scans.send_replace(ScanMark {
            started: Some(Instant::now()),
            ok: true,
        });
        service.age_last_scan();
        assert_eq!(
            service.verified_endpoints(&t1, 5173).await,
            Some(Vec::new())
        );
        service.stop();
    }

    #[test]
    fn a_connection_follows_several_threads_and_drops_each_on_its_own() {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let servers = ConnectionServers::new(tx);
        let t1 = ThreadId::new("t1");
        let t2 = ThreadId::new("t2");
        let mut first = servers.begin_watch(&t1).unwrap();
        let mut other = servers.begin_watch(&t2).unwrap();
        assert_eq!(servers.watched(), 2);
        // Watching t1 again ends only t1's first follower.
        let mut again = servers.begin_watch(&t1).unwrap();
        assert_eq!(
            first.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(
            other.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
        // Unwatching t2 leaves t1 followed.
        servers.end_watch(&t2);
        assert_eq!(
            other.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(
            again.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
        // The count is bounded; a follower that ended frees its place.
        let held: Vec<_> = (0..MAX_WATCHED_THREADS - 1)
            .map(|index| {
                servers
                    .begin_watch(&ThreadId::new(format!("x{index}")))
                    .unwrap()
            })
            .collect();
        let error = servers
            .begin_watch(&ThreadId::new("one-too-many"))
            .unwrap_err();
        assert_eq!(error.code, rein_protocol::ProtoErrorCode::RateLimited);
        drop(again);
        assert!(servers.begin_watch(&ThreadId::new("one-too-many")).is_ok());
        // Closing ends every follower.
        servers.close();
        assert_eq!(servers.watched(), 0);
        drop(held);
    }

    /// A real process in a group of its own, standing in for `npm run dev`,
    /// reaped by a thread of its own as init would reap it.
    #[cfg(unix)]
    fn real_server() -> (u32, std::thread::JoinHandle<()>) {
        use std::os::unix::process::CommandExt as _;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let pid = child.id();
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });
        (pid, reaper)
    }

    #[cfg(unix)]
    fn listed(pid: u32, port: u16) -> Arc<FixedProbe> {
        let probe = vite_probe(port);
        probe.processes.lock().unwrap().push(ProcessRow {
            pid,
            ppid: 100,
            name: Some("node".into()),
            ..ProcessRow::default()
        });
        probe.listening.lock().unwrap().push(Listening {
            pid,
            port: port + 1,
            bind: scan::Bind::Loopback4,
        });
        probe
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_ends_a_listed_server_and_drops_it_from_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let (pid, reaper) = real_server();
        let probe = listed(pid, 5173);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let t1 = ThreadId::new("t1");
        assert!(
            service
                .fresh(&t1)
                .await
                .iter()
                .any(|server| server.pid == pid)
        );
        // Another thread may not stop it: its list does not name the port.
        service
            .stop_listed(&ThreadId::new("t2"), 5174)
            .await
            .unwrap();
        assert!(crate::host_load::kill::identify(pid).is_some());
        service.stop_listed(&t1, 5174).await.unwrap();
        reaper.join().unwrap();
        // Once the probe no longer sees it, the list follows.
        probe
            .listening
            .lock()
            .unwrap()
            .retain(|socket| socket.pid != pid);
        assert!(
            service
                .fresh(&t1)
                .await
                .iter()
                .all(|server| server.pid != pid)
        );
        service.stop();
    }

    #[tokio::test]
    async fn stop_refuses_the_harness_and_answers_when_it_cannot_check() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        // The harness itself listening, as if listed (it never is).
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let guard = stop::Guard::new(
            &[agent_root("t1")],
            &std::collections::BTreeSet::new(),
            std::process::id(),
        );
        assert_eq!(
            stop::stop_server(100, None, &guard),
            Err(stop::StopError::Protected)
        );
        assert_eq!(
            stop::stop_server(std::process::id(), None, &guard),
            Err(stop::StopError::Protected)
        );
        // A scan that fails never stops anything on an old list's word.
        probe.fail.store(true, Ordering::SeqCst);
        let error = service
            .stop_listed(&ThreadId::new("t1"), 5173)
            .await
            .unwrap_err();
        assert_eq!(error.code, rein_protocol::ProtoErrorCode::Internal);
        service.stop();
    }

    /// `npm run dev &` from a shell that exited: node's parent is init, but
    /// the launch's workload (or its marker) still says whose it is.
    #[tokio::test]
    async fn a_server_that_left_the_agent_s_tree_is_still_listed() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        probe.processes.lock().unwrap().extend([
            // Reparented to init: no ancestry left.
            ProcessRow {
                pid: 150,
                ppid: 1,
                name: Some("node".into()),
                ..ProcessRow::default()
            },
            // Someone else's server, also under init.
            ProcessRow {
                pid: 160,
                ppid: 1,
                name: Some("postgres".into()),
                ..ProcessRow::default()
            },
        ]);
        probe.listening.lock().unwrap().extend([
            Listening {
                pid: 150,
                port: 3000,
                bind: scan::Bind::Loopback4,
            },
            Listening {
                pid: 160,
                port: 5432,
                bind: scan::Bind::Loopback4,
            },
        ]);
        let workloads = Arc::new(FixedWorkloads::default());
        let service = service_with_workloads(
            dir.path(),
            Arc::clone(&probe),
            vec![agent_root("t1")],
            Arc::clone(&workloads),
        );
        service.start();
        let t1 = ThreadId::new("t1");
        let ports = |servers: Vec<LocalServer>| -> Vec<u16> {
            servers.iter().map(|server| server.port).collect()
        };
        // Ancestry alone loses it.
        assert_eq!(ports(service.fresh(&t1).await), [5173]);
        // A cgroup or a Windows job still lists it.
        workloads
            .members
            .lock()
            .unwrap()
            .insert(100, kernel(&[100, 101, 150]));
        assert_eq!(ports(service.fresh(&t1).await), [3000, 5173]);
        // A sampled launch finds it by its marker instead.
        workloads.members.lock().unwrap().clear();
        *workloads.marked.lock().unwrap() = Some(HashMap::from([(150, 100)]));
        {
            let mut processes = probe.processes.lock().unwrap();
            for row in processes.iter_mut() {
                row.started = Some(if row.pid == 1 {
                    1
                } else {
                    50 + u64::from(row.pid)
                });
            }
        }
        assert_eq!(ports(service.fresh(&t1).await), [3000, 5173]);
        // The tunnel may reach it too.
        assert!(
            !service
                .verified_endpoints(&t1, 3000)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            service
                .verified_endpoints(&t1, 5432)
                .await
                .unwrap()
                .is_empty()
        );
        service.stop();
    }

    /// The agent's own MCP servers and automation browsers are not its dev
    /// servers; a vite it started is.
    #[tokio::test]
    async fn mcp_servers_and_devtools_browsers_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        probe.processes.lock().unwrap().extend([
            // A stdio MCP server in the harness's own group.
            ProcessRow {
                pid: 110,
                ppid: 100,
                name: Some("node".into()),
                pgid: Some(100),
                ..ProcessRow::default()
            },
            // The headless Chrome a browser MCP drives.
            ProcessRow {
                pid: 111,
                ppid: 110,
                name: Some("chrome".into()),
                pgid: Some(100),
                ..ProcessRow::default()
            },
            // A dev server whose command line happens to say "mcp", started
            // by the agent's shell in a group of its own.
            ProcessRow {
                pid: 121,
                ppid: 120,
                name: Some("node".into()),
                pgid: Some(120),
                ..ProcessRow::default()
            },
            ProcessRow {
                pid: 120,
                ppid: 100,
                name: Some("bash".into()),
                pgid: Some(120),
                ..ProcessRow::default()
            },
        ]);
        probe.listening.lock().unwrap().extend([
            Listening {
                pid: 110,
                port: 3334,
                bind: scan::Bind::Loopback4,
            },
            Listening {
                pid: 111,
                port: 9222,
                bind: scan::Bind::Loopback4,
            },
            Listening {
                pid: 121,
                port: 4000,
                bind: scan::Bind::Loopback4,
            },
        ]);
        *probe.commands.lock().unwrap() = HashMap::from([
            (101, "node /app/node_modules/.bin/vite".to_owned()),
            (
                110,
                "node /usr/lib/node_modules/@playwright/mcp/cli.js".to_owned(),
            ),
            (
                111,
                "/opt/chrome/chrome --headless --remote-debugging-port=9222".to_owned(),
            ),
            (121, "node server.js --name my-mcp-docs".to_owned()),
        ]);
        let service = service_with(dir.path(), probe, vec![agent_root("t1")]);
        service.start();
        let ports: Vec<u16> = service
            .fresh(&ThreadId::new("t1"))
            .await
            .iter()
            .map(|server| server.port)
            .collect();
        assert_eq!(ports, [4000, 5173]);
        service.stop();
    }

    #[tokio::test]
    async fn the_reaper_hears_only_agent_servers_and_a_failed_scan_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let probe = two_thread_probe(5173);
        let service = service_with(
            dir.path(),
            Arc::clone(&probe),
            vec![
                agent_root("t1"),
                Root {
                    thread_id: ThreadId::new("t2"),
                    pid: 200,
                    source: LocalServerSource::Terminal {
                        terminal_id: rein_protocol::TerminalId::new("term_1"),
                    },
                    ports: Vec::new(),
                },
            ],
        );
        service.start();
        probe.listening.lock().unwrap().push(Listening {
            pid: 201,
            port: 8000,
            bind: scan::Bind::Loopback4,
        });
        let threads = [
            ThreadId::new("t1"),
            ThreadId::new("t2"),
            ThreadId::new("t3"),
        ];
        // t2's server runs in a terminal, which the session does not hold.
        assert_eq!(
            service.agent_listeners(&threads).await,
            Some(HashSet::from([ThreadId::new("t1")]))
        );
        probe.fail.store(true, Ordering::SeqCst);
        assert_eq!(service.agent_listeners(&threads).await, None);
        service.stop();
    }

    /// What may still run in a finished subagent's checkout (ADR-250): a
    /// command its agent left running, whatever group or tree it is in, but
    /// not the live harness, its MCP servers, or a process that has ended.
    #[tokio::test]
    async fn only_what_an_agent_left_running_works_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let probe = Arc::new(FixedProbe::default());
        let process = |pid: u32, ppid: u32, name: &str, pgid: u32| ProcessRow {
            pid,
            ppid,
            name: Some(name.into()),
            pgid: Some(pgid),
            ..ProcessRow::default()
        };
        let idle = vec![
            process(100, 1, "claude", 100),
            // Its MCP server, and the browser that one started.
            process(110, 100, "npx", 100),
            process(111, 110, "chrome", 111),
            // An MCP server in a group of its own, as Codex starts them.
            process(112, 100, "docs-mcp", 112),
            // A helper of the harness's own.
            process(113, 100, "caffeinate", 100),
        ];
        let commands = |more: &[(u32, &str)]| {
            [
                (100, "claude"),
                (110, "npx @playwright/mcp"),
                (111, "chrome --headless"),
                (112, "docs-mcp --stdio"),
                (113, "caffeinate -i"),
            ]
            .iter()
            .chain(more)
            .map(|(pid, command)| (*pid, (*command).to_owned()))
            .collect::<HashMap<u32, String>>()
        };
        let workloads = Arc::new(FixedWorkloads::default());
        let service = service_with_workloads(
            dir.path(),
            Arc::clone(&probe),
            vec![agent_root("t1"), root("t2", 200)],
            Arc::clone(&workloads),
        );
        let t1 = [ThreadId::new("t1")];
        *probe.processes.lock().unwrap() = idle.clone();
        *probe.commands.lock().unwrap() = commands(&[]);
        assert_eq!(service.works_in(&t1, dir.path()).await, Some(false));

        // A command, one in a project named like an MCP server, and one that
        // was left behind by the shell that started it.
        for (row, command) in [
            (process(120, 100, "zsh", 120), "zsh -c 'make'"),
            (
                process(120, 100, "bash", 120),
                "bash -c 'cd /src/x-mcp && make'",
            ),
            (process(120, 100, "sh", 100), "sh -c make"),
        ] {
            probe.processes.lock().unwrap().push(row);
            *probe.commands.lock().unwrap() = commands(&[(120, command)]);
            assert_eq!(
                service.works_in(&t1, dir.path()).await,
                Some(true),
                "{command}"
            );
            // The shell of a command that ended, not yet reaped.
            *probe.commands.lock().unwrap() = commands(&[(120, "(sh)")]);
            assert_eq!(service.works_in(&t1, dir.path()).await, Some(false));
            *probe.processes.lock().unwrap() = idle.clone();
        }
        probe
            .processes
            .lock()
            .unwrap()
            .push(process(130, 1, "node", 130));
        *probe.commands.lock().unwrap() = commands(&[(130, "node server.js")]);
        assert_eq!(service.works_in(&t1, dir.path()).await, Some(false));
        *workloads.members.lock().unwrap() = HashMap::from([(100, kernel(&[100, 130]))]);
        assert_eq!(service.works_in(&t1, dir.path()).await, Some(true));

        // Another thread's work is not this one's.
        let t2 = [ThreadId::new("t2")];
        assert_eq!(service.works_in(&t2, dir.path()).await, Some(false));
        probe.fail.store(true, Ordering::SeqCst);
        assert_eq!(service.works_in(&t1, dir.path()).await, None);
        probe.fail.store(false, Ordering::SeqCst);

        // A shell whose command line cannot be read has not ended.
        probe.fail_commands.store(true, Ordering::SeqCst);
        assert_eq!(service.works_in(&t1, dir.path()).await, None);
    }

    /// A program that outlived its session is found by the folder it works in.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn with_no_session_left_any_program_in_the_folder_counts() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = service_with(data.path(), Arc::default(), Vec::new());
        let t1 = [ThreadId::new("t1")];
        assert_eq!(service.works_in(&t1, folder.path()).await, Some(false));
        let mut left = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(folder.path())
            .spawn()
            .unwrap();
        let works = service.works_in(&t1, folder.path()).await;
        assert_eq!(works, Some(true));

        // Nor does a new session hide it, which only has its own.
        let probe = vite_probe(5173);
        *probe.processes.lock().unwrap() = vec![ProcessRow {
            pid: 100,
            ppid: 1,
            name: Some("claude".into()),
            pgid: Some(100),
            ..ProcessRow::default()
        }];
        *probe.commands.lock().unwrap() = HashMap::from([(100, "claude".to_owned())]);
        let service = service_with(data.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        assert_eq!(service.works_in(&t1, folder.path()).await, Some(true));
        // The session's own harness works in the folder, and is no work.
        probe.processes.lock().unwrap()[0].pid = left.id();
        let service = service_with(data.path(), probe, vec![root("t1", left.id())]);
        assert_eq!(service.works_in(&t1, folder.path()).await, Some(false));
        left.kill().unwrap();
        left.wait().unwrap();

        // A folder that cannot be looked at is not known to be free.
        let gone = folder.path().join("gone");
        assert_eq!(service.works_in(&t1, &gone).await, None);
    }

    /// `opencode.cmd` on Windows: the session's process is `cmd.exe`, whose
    /// `node` shim starts `opencode serve`, which listens. That is the
    /// harness's own server: not listed, not a reason to keep the session,
    /// and Stop refuses it. A dev server the agent ran below it still is
    /// the thread's.
    #[tokio::test]
    async fn a_harness_behind_a_launcher_is_never_an_agent_server() {
        let dir = tempfile::tempdir().unwrap();
        let probe = Arc::new(FixedProbe::default());
        let process = |pid: u32, ppid: u32, name: &str| ProcessRow {
            pid,
            ppid,
            name: Some(name.into()),
            ..ProcessRow::default()
        };
        *probe.processes.lock().unwrap() = vec![
            process(100, 1, "cmd.exe"),
            process(101, 100, "node.exe"),
            process(102, 101, "opencode.exe"),
            process(103, 102, "powershell.exe"),
            process(104, 103, "node.exe"),
        ];
        let socket = |pid: u32, port: u16| Listening {
            pid,
            port,
            bind: scan::Bind::Loopback4,
        };
        *probe.listening.lock().unwrap() = vec![socket(102, 4096)];
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let t1 = ThreadId::new("t1");
        assert!(service.fresh(&t1).await.is_empty());
        assert_eq!(
            service.agent_listeners(std::slice::from_ref(&t1)).await,
            Some(HashSet::new()),
            "the harness's own server keeps no idle session"
        );
        let error = service.stop_listed(&t1, 4096).await.unwrap_err();
        assert_eq!(error.code, rein_protocol::ProtoErrorCode::Forbidden);
        assert!(service.snapshot.borrow().harness_pids.contains(&102));
        // What the agent ran is still its server.
        probe.listening.lock().unwrap().push(socket(104, 5173));
        let ports: Vec<u16> = service
            .fresh(&t1)
            .await
            .iter()
            .map(|server| server.port)
            .collect();
        assert_eq!(ports, [5173]);
        service.stop();
    }

    /// A port the session reported as its own (OpenCode's `base_url`) is
    /// the harness's whichever process holds it.
    #[tokio::test]
    async fn a_port_the_session_reports_as_its_own_is_never_an_agent_server() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        probe.listening.lock().unwrap().push(Listening {
            pid: 101,
            port: 4096,
            bind: scan::Bind::Loopback4,
        });
        let mut root = agent_root("t1");
        root.ports = vec![4096];
        let service = service_with(dir.path(), probe, vec![root]);
        service.start();
        let t1 = ThreadId::new("t1");
        let ports: Vec<u16> = service
            .fresh(&t1)
            .await
            .iter()
            .map(|server| server.port)
            .collect();
        assert_eq!(ports, [5173]);
        let error = service.stop_listed(&t1, 4096).await.unwrap_err();
        assert_eq!(error.code, rein_protocol::ProtoErrorCode::Forbidden);
        service.stop();
    }

    /// The scan keeps each listener's start time, and drops a sampled
    /// member whose pid now names a later process.
    #[tokio::test]
    async fn a_listener_s_start_time_is_the_one_the_scan_saw() {
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(5173);
        probe.processes.lock().unwrap().push(ProcessRow {
            pid: 150,
            ppid: 1,
            name: Some("node".into()),
            ..ProcessRow::default()
        });
        probe.listening.lock().unwrap().push(Listening {
            pid: 150,
            port: 3000,
            bind: scan::Bind::Loopback4,
        });
        *probe.identities.lock().unwrap() = HashMap::from([(101, 7), (150, 9)]);
        // The table's own start time wins where it has one (Linux).
        probe.processes.lock().unwrap()[1].identity = Some(6);
        let workloads = Arc::new(FixedWorkloads::default());
        let sampled = |start| {
            vec![Member {
                pid: 150,
                start: Some(start),
            }]
        };
        workloads.members.lock().unwrap().insert(100, sampled(9));
        let service = service_with_workloads(
            dir.path(),
            Arc::clone(&probe),
            vec![agent_root("t1")],
            Arc::clone(&workloads),
        );
        service.start();
        let t1 = ThreadId::new("t1");
        assert_eq!(service.fresh(&t1).await.len(), 2);
        assert_eq!(
            service.snapshot.borrow().identities,
            HashMap::from([(101, 6), (150, 9)])
        );
        // Sampled at another start time: pid 150 was reused since.
        workloads.members.lock().unwrap().insert(100, sampled(8));
        let ports: Vec<u16> = service
            .fresh(&t1)
            .await
            .iter()
            .map(|server| server.port)
            .collect();
        assert_eq!(ports, [5173]);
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
