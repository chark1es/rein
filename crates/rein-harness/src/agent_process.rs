//! How every agent harness process starts (ADR-140).
//!
//! - **Unix:** the harness leads a new process group whose id is its own
//!   pid, so one signal reaches everything it starts.
//! - **Linux:** the harness also starts with an `oom_score_adj` of
//!   [`AGENT_OOM_SCORE_ADJ`], written in the child between fork and exec.
//!   The kernel copies the score into every process the harness starts
//!   from then on (its tools, MCP servers, builds), so the whole agent tree
//!   is what the OOM killer picks before the daemon and the rest of the
//!   machine, with no moment where an early child escapes it. Raising a
//!   score needs no privilege; a harness already above it is left alone.
//!
//! The daemon itself keeps the score it was started with, and so does every
//! other process it starts (terminals, git, dev servers, previews): only
//! agents are moved.

use std::time::Duration;

use rein_protocol::HarnessKind;
use tokio::sync::Semaphore;

use crate::HarnessError;

/// An agent tree's OOM score adjustment: well above an ordinary process's 0,
/// below the 1000 that would make it the only candidate.
pub const AGENT_OOM_SCORE_ADJ: i32 = 300;

/// Makes `command` start as an agent harness: its own process group (Unix)
/// and, on Linux, the OOM score above.
pub(crate) fn as_agent(command: &mut std::process::Command) {
    scrub_inherited_secrets(command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // New process group whose id is the child's pid.
        command.process_group(0);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: the hook only calls open, read, write and close on a fixed
        // path with stack buffers: all async-signal-safe, no allocation and
        // no locks, as a hook between fork and exec requires. A failure is
        // ignored: the harness then starts with the score it inherited.
        unsafe {
            command.pre_exec(|| {
                raise_own_oom_score();
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Inherited variables no agent gets: the operator's one-time pairing secret
/// for this daemon, under its rein name and its 1.x name, and the service's
/// log file.
///
/// Anyone holding the secret can pair a device with full control, and an
/// agent runs whatever a prompt tells it to, so it must not be able to read
/// it from its environment (t3code #26652). A `reind serve` an agent starts
/// with `REIN_LOG_FILE` would write into, and rotate, the service's own log.
/// The daemon also takes both out of its own environment when it starts;
/// this keeps them out of agents started by an embedder that did not.
pub const AGENT_ENV_BLOCKLIST: [&str; 3] =
    ["REIN_PAIRING_PSK", "H4RN_PAIRING_PSK", "REIN_LOG_FILE"];

/// Removes [`AGENT_ENV_BLOCKLIST`] from what `command` inherits. A value the
/// caller set on `command` itself is kept.
fn scrub_inherited_secrets(command: &mut std::process::Command) {
    for key in AGENT_ENV_BLOCKLIST {
        let explicit = command
            .get_envs()
            .any(|(name, value)| name == key && value.is_some());
        if !explicit {
            command.env_remove(key);
        }
    }
}

/// Raises the calling process's `oom_score_adj` to [`AGENT_OOM_SCORE_ADJ`]
/// unless it is already at least that. Runs between fork and exec.
#[cfg(target_os = "linux")]
fn raise_own_oom_score() {
    const PATH: &std::ffi::CStr = c"/proc/self/oom_score_adj";
    // SAFETY: a NUL-terminated path; the descriptor is closed below.
    let fd = unsafe { libc::open(PATH.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if fd < 0 {
        return;
    }
    let mut buffer = [0u8; 16];
    // SAFETY: a valid descriptor and a buffer of the length given.
    let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
    let current = usize::try_from(read)
        .ok()
        .and_then(|read| parse_adjustment(&buffer[..read.min(buffer.len())]));
    if current.is_none_or(|current| current < AGENT_OOM_SCORE_ADJ) {
        let mut text = [0u8; 8];
        let length = format_adjustment(AGENT_OOM_SCORE_ADJ, &mut text);
        // SAFETY: a valid descriptor and `length` initialised bytes. The file
        // takes a whole new value at offset 0 whatever was read before.
        unsafe {
            libc::pwrite(fd, text.as_ptr().cast(), length, 0);
        }
    }
    // SAFETY: the descriptor opened above, closed once.
    unsafe {
        libc::close(fd);
    }
}

/// Parses an `oom_score_adj` value: an optional `-`, digits, then anything
/// (a newline). No allocation, so it is safe between fork and exec.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_adjustment(bytes: &[u8]) -> Option<i32> {
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut value: i32 = 0;
    let mut any = false;
    for byte in digits {
        if !byte.is_ascii_digit() {
            break;
        }
        any = true;
        value = value.checked_mul(10)?.checked_add(i32::from(byte - b'0'))?;
    }
    any.then_some(if negative { -value } else { value })
}

/// Writes a non-negative `value` as decimal digits into `out`; returns the
/// length. No allocation, so it is safe between fork and exec.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn format_adjustment(value: i32, out: &mut [u8; 8]) -> usize {
    let mut digits = [0u8; 8];
    let mut rest = value.unsigned_abs();
    let mut count = 0;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        rest /= 10;
        count += 1;
        if rest == 0 || count == digits.len() {
            break;
        }
    }
    for (slot, digit) in out.iter_mut().zip(digits[..count].iter().rev()) {
        *slot = *digit;
    }
    count
}

/// A watcher in the agent's process group that ends the group when the
/// daemon dies (ADR-021, Unix).
///
/// The daemon holds the only write end of a pipe whose read end is the
/// watcher's stdin. The watcher is a tiny `/bin/sh` started into the agent's
/// process group as its sibling, so the agent itself starts exactly as asked
/// (its pid, argv, pipes and a missing binary's spawn error are unchanged).
///
/// - **The agent ends normally:** [`Liveness`] is dropped with the agent's
///   [`Child`] and writes one line first, so the watcher reads it and exits
///   without signalling anything.
/// - **The daemon dies** (a crash, `SIGKILL`, an abort): the kernel closes the
///   write end with nothing written, the watcher's `read` sees end of file,
///   and it sends `TERM` to the whole group, then `KILL` 5 s later. It ignores
///   `TERM`, `INT` and `HUP` itself so a Stop's interrupt or the group `TERM`
///   cannot end it early.
///
/// `PATH` is only `/usr/bin:/bin`, so a hung directory on the person's `PATH`
/// (an NFS or autofs mount) cannot stall `sleep` before the `KILL`.
#[cfg(unix)]
pub(crate) struct Liveness {
    write: Option<std::os::fd::OwnedFd>,
    #[cfg_attr(not(test), allow(dead_code))]
    watcher: Option<u32>,
}

#[cfg(unix)]
const WATCHER_SCRIPT: &str =
    "trap '' TERM INT HUP\nif read -r _; then exit 0; fi\nkill -TERM 0\nsleep 5\nkill -KILL 0\n";

#[cfg(unix)]
impl Liveness {
    /// Starts a watcher in process group `group`. A watcher that cannot start
    /// (the agent already exited, `/bin/sh` is missing) leaves the agent
    /// running unwatched, as before: the startup sweep still covers it.
    fn watch(group: u32) -> Self {
        let unwatched = Self {
            write: None,
            watcher: None,
        };
        let Ok(group) = i32::try_from(group) else {
            return unwatched;
        };
        if group <= 1 {
            return unwatched;
        }
        let (read, write) = match cloexec_pipe() {
            Ok(pipe) => pipe,
            Err(error) => {
                tracing::warn!(%error, "could not create the agent liveness pipe");
                return unwatched;
            }
        };
        let mut command = std::process::Command::new("/bin/sh");
        {
            use std::os::unix::process::CommandExt as _;
            command
                .arg("-c")
                .arg(WATCHER_SCRIPT)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .current_dir("/")
                .stdin(std::process::Stdio::from(read))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .process_group(group);
        }
        // Tokio reaps a dropped child in the background, so the handle is not
        // kept: the watcher exits on its own once it reads the line.
        match tokio::process::Command::from(command).spawn() {
            Ok(child) => Self {
                watcher: child.id(),
                write: Some(write),
            },
            Err(error) => {
                tracing::debug!(%error, "agent liveness watcher not started");
                unwatched
            }
        }
    }

    /// Tells the watcher the daemon is still here and it may go.
    fn disarm(&mut self) {
        if let Some(write) = self.write.take() {
            use std::io::Write as _;
            // One byte into an empty pipe never blocks. A watcher that already
            // went makes this fail with EPIPE, which changes nothing.
            let _ = std::fs::File::from(write).write_all(b"\n");
        }
    }

    /// Closes the write end without the line: what the kernel does when the
    /// daemon dies.
    #[cfg(test)]
    fn sever(&mut self) {
        self.write.take();
    }
}

#[cfg(unix)]
impl Drop for Liveness {
    fn drop(&mut self) {
        self.disarm();
    }
}

/// A pipe whose two ends close on exec, so no other process the daemon
/// starts inherits the write end and keeps a dead daemon's watchers waiting.
#[cfg(unix)]
fn cloexec_pipe() -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::FromRawFd as _;
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    {
        // SAFETY: a two-element out array, as pipe2 requires.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    {
        // SAFETY: a two-element out array, as pipe requires.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: a descriptor the call above just returned.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    // SAFETY: two fresh descriptors this function owns from here.
    Ok(unsafe {
        (
            std::os::fd::OwnedFd::from_raw_fd(fds[0]),
            std::os::fd::OwnedFd::from_raw_fd(fds[1]),
        )
    })
}

/// Where the daemon writes down each agent it starts, so the next daemon can
/// end the ones a crash left running (ADR-202, Unix). The daemon installs
/// one at startup with [`set_ledger`]; without one nothing is written.
pub trait Ledger: Send + Sync {
    /// Records `pid`, the leader of its own process group, launched with the
    /// environment marker `marker`. Returns a key for [`Ledger::remove`], or
    /// `None` when nothing was recorded.
    fn record(&self, pid: u32, marker: &str) -> Option<u64>;
    /// Forgets an agent once it has been ended or reaped.
    fn remove(&self, key: u64);
}

static LEDGER: std::sync::OnceLock<std::sync::Arc<dyn Ledger>> = std::sync::OnceLock::new();

/// Installs the process-wide agent ledger. Returns `false` when one was
/// already installed (the first stays).
pub fn set_ledger(ledger: std::sync::Arc<dyn Ledger>) -> bool {
    LEDGER.set(ledger).is_ok()
}

/// One agent's ledger entry: removed when the agent's [`Child`] goes.
#[cfg_attr(not(unix), allow(dead_code))]
struct LedgerEntry {
    ledger: std::sync::Arc<dyn Ledger>,
    key: u64,
}

impl Drop for LedgerEntry {
    fn drop(&mut self) {
        self.ledger.remove(self.key);
    }
}

tokio::task_local! {
    static FAMILY: String;
    static LAUNCH: std::sync::Arc<dyn Send + Sync>;
}

/// Run adapter startup with the root thread's budget, including a native
/// fork's separately spawned startup task. No environment key can override it.
pub async fn in_family<F: std::future::Future>(id: String, start: F) -> F::Output {
    FAMILY.scope(id, start).await
}

/// Keep the daemon's CLI update permit through startup and through any
/// outstanding system call if the caller cancels startup (ADR-305).
pub async fn in_launch<F: std::future::Future>(
    family: String,
    permit: impl Send + Sync + 'static,
    start: F,
) -> F::Output {
    LAUNCH
        .scope(std::sync::Arc::new(permit), in_family(family, start))
        .await
}

/// Slow calls leave the normal launch queue, but still count against a
/// hard limit on blocking workers. Neither queue waits indefinitely.
struct LaunchPool {
    slots: Semaphore,
    workers: Semaphore,
    wait: Duration,
    slow: Duration,
    deadline: Duration,
}

static LAUNCHES: LaunchPool = LaunchPool {
    slots: Semaphore::const_new(8),
    workers: Semaphore::const_new(16),
    wait: Duration::from_secs(3),
    slow: Duration::from_secs(1),
    deadline: Duration::from_secs(15),
};

#[derive(Clone, Copy)]
enum Stage {
    Prepare,
    Spawn,
}

impl LaunchPool {
    async fn run<T: Send + 'static>(
        &'static self,
        harness: HarnessKind,
        stage: Stage,
        launch: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, HarnessError> {
        let (slot, worker) = tokio::time::timeout(self.wait, async {
            let slot = self.slots.acquire().await.expect("launch slots stay open");
            let worker = self
                .workers
                .acquire()
                .await
                .expect("launch workers stay open");
            (slot, worker)
        })
        .await
        .map_err(|_| HarnessError::Spawn {
            harness,
            message:
                "All agent launch workers are busy. Check for disconnected folders and try again."
                    .into(),
        })?;
        let family = FAMILY.try_with(Clone::clone).ok();
        // A folder check cannot launch a child. Only a spawn in progress
        // must keep the CLI update permit after a timeout (ADR-305).
        let permit = match stage {
            Stage::Prepare => None,
            Stage::Spawn => LAUNCH.try_with(std::sync::Arc::downgrade).ok(),
        };
        let (send, mut receive) = tokio::sync::oneshot::channel();
        let task = tokio::task::spawn_blocking(move || {
            let _worker = worker;
            let _permit = match permit {
                Some(weak) => match weak.upgrade() {
                    Some(permit) => Some(permit),
                    None => return,
                },
                None => None,
            };
            if send.is_closed() {
                return;
            }
            let result = match family {
                Some(family) => FAMILY.sync_scope(family, launch),
                None => launch(),
            };
            // After cancellation the worker drops the supervised child here.
            // If cancellation races a successful send, the receiver owns it.
            let _ = send.send(result);
        });
        let deadline = tokio::time::Instant::now() + self.deadline;
        let received = match tokio::time::timeout(self.slow, &mut receive).await {
            Ok(result) => result,
            Err(_) => {
                drop(slot);
                tokio::time::timeout_at(deadline, receive).await.map_err(|_| HarnessError::Spawn {
                    harness,
                    message: "Starting the agent timed out. Check that the working folder and the agent program are accessible, then try again.".into(),
                })?
            }
        };
        match received {
            Ok(result) => Ok(result),
            Err(_) => {
                if let Err(error) = task.await
                    && error.is_panic()
                {
                    std::panic::resume_unwind(error.into_panic());
                }
                Err(HarnessError::Spawn {
                    harness,
                    message: "The agent launch worker stopped. Try again.".into(),
                })
            }
        }
    }
}

/// Run launch preparation that cannot start a child.
pub(crate) async fn prepare<T: Send + 'static>(
    harness: HarnessKind,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, HarnessError> {
    LAUNCHES.run(harness, Stage::Prepare, work).await
}

/// A process launch keeps the thread's resource family and update permit.
pub(crate) async fn on_worker<T: Send + 'static>(
    harness: HarnessKind,
    launch: impl FnOnce() -> T + Send + 'static,
) -> Result<T, HarnessError> {
    LAUNCHES.run(harness, Stage::Spawn, launch).await
}

/// Check the folder off the async workers too. Even a stat can block on
/// a disconnected mount.
pub(crate) async fn check_workspace(
    harness: rein_protocol::HarnessKind,
    path: &std::path::Path,
) -> Result<(), crate::HarnessError> {
    let workspace = path.to_owned();
    if prepare(harness, move || workspace.is_dir()).await? {
        Ok(())
    } else {
        Err(crate::HarnessError::Spawn {
            harness,
            message: format!(
                "workspace {} is not a directory on this host",
                path.display()
            ),
        })
    }
}

/// A supervised agent whose workload lives until it is reaped or dropped.
pub struct Child {
    child: tokio::process::Child,
    tree: Option<std::sync::Arc<rein_resources::Tree>>,
    /// Dropped after the agent is ended: it lets the watcher go quietly.
    /// Held only for its `Drop`.
    #[cfg(unix)]
    #[cfg_attr(not(test), allow(dead_code))]
    liveness: Liveness,
    /// Dropped last: the agent is forgotten only once it has been ended.
    /// Held only for its `Drop`.
    #[allow(dead_code)]
    ledger: Option<LedgerEntry>,
}

impl Drop for Child {
    fn drop(&mut self) {
        // End the tree before kill_on_drop can orphan the leader's children.
        if let Some(tree) = self.tree.take() {
            #[cfg(not(unix))]
            tree.end();
            #[cfg(unix)]
            if let Some(scan) = tree.end_and_take_scan() {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    // A crash while the scan is pending still needs the ledger.
                    let entry = self.ledger.take();
                    runtime.spawn_blocking(move || {
                        scan();
                        drop(entry);
                    });
                } else {
                    scan();
                }
            }
        }
    }
}

impl std::ops::Deref for Child {
    type Target = tokio::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for Child {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl Child {
    pub(crate) fn workload(&self) -> std::sync::Weak<rein_resources::Tree> {
        self.tree
            .as_ref()
            .map(std::sync::Arc::downgrade)
            .unwrap_or_default()
    }

    /// Report the actual exit. A previous descendant's allocation failure
    /// need not have caused this process to exit.
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let result = self.child.wait().await;
        if let Some(tree) = self.tree.take() {
            tree.failure();
            #[cfg(not(unix))]
            tree.end();
            #[cfg(unix)]
            if let Some(scan) = tree.end_and_take_scan()
                && let Err(error) = tokio::task::spawn_blocking(scan).await
            {
                // The agent's exit was already collected; report it anyway.
                tracing::warn!(%error, "the search for an agent's detached jobs did not finish");
            }
        }
        result
    }
}

/// Local text generation shares the originating thread's workload. Standalone
/// generation requests share a single auxiliary budget under the device limit.
pub fn spawn_auxiliary(command: std::process::Command) -> std::io::Result<Child> {
    spawn_with_family(command, Some("auxiliary-text-generation"))
}

pub(crate) fn spawn(command: std::process::Command) -> std::io::Result<Child> {
    spawn_with_family(command, None)
}

fn spawn_with_family(
    mut command: std::process::Command,
    fallback: Option<&str>,
) -> std::io::Result<Child> {
    as_agent(&mut command);
    // Every process this launch starts inherits the marker, so a job that
    // leaves its tree can still be found and ended (ADR-202).
    #[cfg(unix)]
    let marker = {
        let marker = format!("{:032x}", rand::random::<u128>());
        command.env(rein_resources::launch::ENV, &marker);
        marker
    };
    let tree = match FAMILY.try_with(|id| rein_resources::Tree::prepare(id)) {
        Ok(tree) => Some(tree?),
        Err(_) => fallback.map(rein_resources::Tree::prepare).transpose()?,
    };
    #[cfg(unix)]
    if let Some(tree) = &tree {
        tree.mark_launch(&marker);
    }
    if let Some(tree) = &tree {
        for key in ["CARGO_BUILD_JOBS", "RAYON_NUM_THREADS", "RUST_TEST_THREADS"] {
            if std::env::var_os(key).is_none() && !command.get_envs().any(|(k, _)| k == key) {
                command.env(key, tree.workers().to_string());
            }
        }
        #[cfg(unix)]
        tree.configure(&mut command)?;
    }
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED,
        };
        let flags = if tree.is_some() {
            CREATE_SUSPENDED | BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | flags);
    }
    let child = command
        .spawn()
        .inspect_err(|error| tracing::warn!(%error, "agent process launch failed"))?;
    // The agent leads its own group (its pid is the group id), so the
    // watcher joins that group as soon as the agent exists.
    #[cfg(unix)]
    let liveness = Liveness::watch(child.id().unwrap_or(0));
    #[cfg(unix)]
    let ledger = LEDGER.get().and_then(|ledger| {
        let key = ledger.record(child.id()?, &marker)?;
        Some(LedgerEntry {
            ledger: std::sync::Arc::clone(ledger),
            key,
        })
    });
    #[cfg(not(unix))]
    let ledger = None;
    if let Some(tree) = &tree {
        let pid = child
            .id()
            .ok_or_else(|| std::io::Error::other("missing workload pid"))?;
        #[cfg(windows)]
        tree.attach(pid, child.raw_handle(), true)?;
        #[cfg(unix)]
        tree.attach(pid, false)?;
    }
    Ok(Child {
        child,
        tree,
        #[cfg(unix)]
        liveness,
        ledger,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_never_inherit_the_pairing_secret() {
        let mut command = std::process::Command::new("agent");
        command.env("KEEP", "1");
        as_agent(&mut command);
        // The service's log file too: a `reind serve` an agent runs would
        // write into, and rotate, the service's own log.
        assert!(AGENT_ENV_BLOCKLIST.contains(&"REIN_LOG_FILE"));
        for key in AGENT_ENV_BLOCKLIST {
            assert!(
                command
                    .get_envs()
                    .any(|(name, value)| name == key && value.is_none()),
                "{key} is removed from what the agent inherits"
            );
        }
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == "KEEP" && value.is_some())
        );

        // A caller that sets one on purpose keeps it.
        let mut command = std::process::Command::new("agent");
        let value = format!("explicit-{}", std::process::id());
        command.env("REIN_PAIRING_PSK", &value);
        as_agent(&mut command);
        assert!(command.get_envs().any(|(name, set)| {
            name == "REIN_PAIRING_PSK" && set == Some(std::ffi::OsStr::new(&value))
        }));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_stalled_folder_leaves_room_for_a_healthy_one_and_releases_its_update_permit() {
        static POOL: LaunchPool = LaunchPool {
            slots: Semaphore::const_new(1),
            workers: Semaphore::const_new(2),
            wait: Duration::from_secs(1),
            slow: Duration::from_millis(10),
            deadline: Duration::from_millis(500),
        };
        let (entered, blocked) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let (permit, released) = tokio::sync::oneshot::channel::<()>();
        let stuck = tokio::spawn(in_launch(
            "stalled".into(),
            permit,
            POOL.run(HarnessKind::Acp, Stage::Prepare, move || {
                entered.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }),
        ));
        blocked.await.unwrap();
        assert_eq!(
            POOL.run(HarnessKind::Acp, Stage::Spawn, || 42)
                .await
                .unwrap(),
            42
        );
        assert!(
            stuck
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert!(released.await.is_err());
        assert_eq!(POOL.workers.available_permits(), 1);
        release.send(()).unwrap();
    }

    #[tokio::test]
    async fn a_full_launch_pool_explains_the_wait_and_never_starts_the_queued_process() {
        static FULL: LaunchPool = LaunchPool {
            slots: Semaphore::const_new(1),
            workers: Semaphore::const_new(0),
            wait: Duration::from_millis(10),
            slow: Duration::from_secs(1),
            deadline: Duration::from_secs(2),
        };
        let (permit, released) = tokio::sync::oneshot::channel::<()>();
        let error = in_launch(
            "queued".into(),
            permit,
            FULL.run(HarnessKind::Acp, Stage::Spawn, || panic!("no worker")),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("launch workers are busy"));
        assert_eq!(FULL.slots.available_permits(), 1);
        assert!(released.await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_cancelled_launch_keeps_the_permit_until_the_late_child_is_dropped() {
        use std::time::Duration;
        use tokio::sync::oneshot;

        let (entered, blocked) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let (permit, mut released) = oneshot::channel::<()>();
        let (started, pid) = oneshot::channel();
        let task = tokio::spawn(in_launch(
            "blocked-launch".into(),
            permit,
            on_worker(HarnessKind::Acp, move || {
                entered.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5))
                    .expect("the runtime stayed responsive");
                let mut command = std::process::Command::new("sh");
                command.args(["-c", "exec sleep 60"]);
                let child = spawn(command).unwrap();
                assert!(child.workload().upgrade().is_some());
                started.send(child.id().unwrap()).unwrap();
                child
            }),
        ));
        blocked.await.unwrap();
        // A timer and the cancelling task both need the only async worker.
        tokio::time::sleep(Duration::from_millis(1)).await;
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        assert!(matches!(
            released.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        release.send(()).unwrap();
        let pid = pid.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), released)
                .await
                .unwrap()
                .is_err()
        );
        assert!(
            tokio::task::spawn_blocking(move || gone_within(pid as i32, Duration::from_secs(5)))
                .await
                .unwrap()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_scoped_adapter_launch_limits_tools_and_releases_its_guard() {
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", r#"sh -c 'printf %s "$RAYON_NUM_THREADS"'"#])
            .stdout(std::process::Stdio::piped());
        let mut child = in_family("adapter-test".into(), async { spawn(command) })
            .await
            .unwrap();
        let guard = std::sync::Arc::downgrade(child.tree.as_ref().unwrap());
        let mut text = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut child.stdout.take().unwrap(), &mut text)
            .await
            .unwrap();
        assert!(!text.is_empty());
        assert!(child.wait().await.unwrap().success());
        assert!(guard.upgrade().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_text_generation_is_supervised_and_preserves_exit_status() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exit 17"]);
        let mut child = spawn_auxiliary(command).unwrap();
        assert!(child.workload().upgrade().is_some());
        assert_eq!(child.wait().await.unwrap().code(), Some(17));
    }

    /// Whether `pid` is gone or only a zombie (a killed orphan is reaped by
    /// init a moment later) within `limit`.
    #[cfg(unix)]
    pub(crate) fn gone_within(pid: i32, limit: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + limit;
        loop {
            // SAFETY: signal 0 only checks that the process exists.
            let exists = unsafe { libc::kill(pid, 0) } == 0;
            let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| stat.contains(") Z "));
            if !exists || zombie {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Starts `script` as an agent; returns it and the first line it prints
    /// (a background job's pid).
    #[cfg(unix)]
    async fn agent_with_job(script: &str) -> (Child, i32) {
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", script])
            .stdout(std::process::Stdio::piped());
        let mut child = spawn(command).expect("sh");
        let stdout = child.stdout.take().expect("stdout");
        let mut line = String::new();
        tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(stdout), &mut line)
            .await
            .expect("job pid");
        (child, line.trim().parse().expect("pid"))
    }

    /// The daemon dies (its end of the pipe closes with nothing written):
    /// the agent's whole group is gone within 10 s, even a leader and a job
    /// that both ignore `TERM`.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_agent_group_ends_within_ten_seconds_when_the_daemon_dies() {
        let (mut child, job) = agent_with_job("trap '' TERM; sleep 600 & echo $!; wait").await;
        assert!(child.liveness.watcher.is_some(), "no watcher started");
        let severed = std::time::Instant::now();
        child.liveness.sever();
        let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.child.wait())
            .await
            .expect("the agent still runs 10 s after the daemon died")
            .expect("wait");
        assert!(!status.success());
        let left = std::time::Duration::from_secs(10).saturating_sub(severed.elapsed());
        assert!(
            gone_within(job, left + std::time::Duration::from_millis(500)),
            "the agent's job outlived the daemon"
        );
    }

    /// The agent ends normally: the watcher goes quietly and signals nothing,
    /// so a job the agent left in its group is not touched by it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_disarmed_watcher_exits_and_leaves_the_group_alone() {
        let (mut child, job) = agent_with_job("sleep 600 & echo $!; wait").await;
        let watcher = i32::try_from(child.liveness.watcher.expect("watcher")).expect("pid");
        child.liveness.disarm();
        assert!(
            gone_within(watcher, std::time::Duration::from_secs(5)),
            "the watcher kept running after it was told the daemon lives"
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(job, 0) } == 0;
        let group = i32::try_from(child.id().expect("pid")).expect("pid");
        // SAFETY: the test's own agent group.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        assert!(alive, "a disarmed watcher signalled the group");
    }

    /// Every agent launch carries its own random marker, which its tools
    /// inherit.
    #[cfg(unix)]
    #[tokio::test]
    async fn each_launch_carries_its_own_marker() {
        async fn marker() -> String {
            let mut command = std::process::Command::new("sh");
            command
                .args(["-c", r#"sh -c 'printf %s "$REIN_AGENT_LAUNCH"'"#])
                .stdout(std::process::Stdio::piped());
            let child = spawn(command).expect("sh");
            let mut child = child;
            let mut text = String::new();
            tokio::io::AsyncReadExt::read_to_string(
                &mut child.stdout.take().expect("stdout"),
                &mut text,
            )
            .await
            .expect("read");
            assert!(child.wait().await.expect("wait").success());
            text
        }
        let (first, second) = (marker().await, marker().await);
        assert_eq!(first.len(), 32, "{first:?}");
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    /// The daemon's ledger hears of each agent with its marker, and forgets
    /// it once the agent's handle goes.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_ledger_records_an_agent_until_its_handle_goes() {
        #[derive(Default)]
        struct Recorder(std::sync::Mutex<Vec<(u64, u32, String, bool)>>);
        impl Ledger for Recorder {
            fn record(&self, pid: u32, marker: &str) -> Option<u64> {
                let mut rows = self.0.lock().unwrap();
                let key = rows.len() as u64;
                rows.push((key, pid, marker.to_owned(), true));
                Some(key)
            }
            fn remove(&self, key: u64) {
                self.0.lock().unwrap()[key as usize].3 = false;
            }
        }
        let recorder = std::sync::Arc::new(Recorder::default());
        assert!(set_ledger(recorder.clone()), "a ledger was already set");
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", r#"printf %s "$REIN_AGENT_LAUNCH"; sleep 30"#])
            .stdout(std::process::Stdio::piped());
        let mut child = spawn(command).expect("sh");
        let pid = child.id().expect("pid");
        let mut marker = vec![0u8; 32];
        tokio::io::AsyncReadExt::read_exact(&mut child.stdout.take().expect("stdout"), &mut marker)
            .await
            .expect("marker");
        let row = |pid| {
            recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|row| row.1 == pid)
                .cloned()
                .expect("recorded")
        };
        let recorded = row(pid);
        assert_eq!(recorded.2.as_bytes(), marker.as_slice());
        assert!(recorded.3, "removed while the agent runs");
        drop(child);
        assert!(!row(pid).3, "still recorded after the agent went");
    }

    /// The watcher starts beside the agent, never as a wrapper around it, so
    /// a missing binary stays a spawn error rather than a shell's exit 127.
    #[tokio::test]
    async fn a_missing_agent_binary_is_still_a_spawn_error() {
        let command = std::process::Command::new("/nonexistent/rein-test-agent");
        match spawn(command) {
            Ok(_) => panic!("a missing binary started"),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
        }
    }

    #[test]
    fn adjustments_parse_and_format_without_allocating() {
        assert_eq!(parse_adjustment(b"0\n"), Some(0));
        assert_eq!(parse_adjustment(b"-500\n"), Some(-500));
        assert_eq!(parse_adjustment(b"1000"), Some(1000));
        assert_eq!(parse_adjustment(b"\n"), None);
        assert_eq!(parse_adjustment(b""), None);
        let mut out = [0u8; 8];
        let length = format_adjustment(AGENT_OOM_SCORE_ADJ, &mut out);
        assert_eq!(&out[..length], b"300");
        let length = format_adjustment(0, &mut out);
        assert_eq!(&out[..length], b"0");
    }

    /// The harness and a process it starts (its grandchild here) both start
    /// at the agent score, while the daemon's own score, which every other
    /// child it starts inherits, does not move.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_agent_tree_starts_with_the_agent_score_and_the_daemon_keeps_its_own() {
        let read_own = || {
            std::fs::read_to_string("/proc/self/oom_score_adj")
                .expect("readable")
                .trim()
                .parse::<i32>()
                .expect("number")
        };
        let daemon_before = read_own();
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            "cat /proc/self/oom_score_adj; sh -c 'cat /proc/self/oom_score_adj'",
        ]);
        as_agent(&mut command);
        let child = command.output().expect("sh");
        assert!(child.status.success());
        let text = String::from_utf8(child.stdout).expect("utf-8");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let expected = daemon_before.max(AGENT_OOM_SCORE_ADJ).to_string();
        assert_eq!(lines[0], expected, "the harness");
        assert_eq!(lines[1], expected, "a process the harness started");
        assert_eq!(read_own(), daemon_before, "the daemon was not moved");
        // A plain child of the daemon (a terminal, git) starts at its score.
        let plain = std::process::Command::new("cat")
            .arg("/proc/self/oom_score_adj")
            .output()
            .expect("cat");
        assert_eq!(
            String::from_utf8_lossy(&plain.stdout).trim(),
            daemon_before.to_string()
        );
    }
}
