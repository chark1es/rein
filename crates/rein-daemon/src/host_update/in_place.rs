//! Restarting a standalone `reind` in place after a remote update (ADR-161).
//!
//! A daemon whose service would not start it again (started by hand in a
//! terminal or tmux, a systemd unit or launchd job with no restart policy, an
//! older Windows task) used to refuse remote updates. It now restarts itself
//! once its new binary is in place and answers `--version`, and the update
//! only counts once the new daemon has **proved it is serving**: after it has
//! taken the data folder and bound its listeners it writes a ready note
//! ([`announce_ready`]) to the file named by [`READY_ENV`]. Until that note
//! arrives, within [`READY_TIMEOUT`], something that runs the previous
//! version's code is watching and can put that version back:
//!
//! - **Unix:** the daemon `exec`s the installed binary with the same
//!   arguments and environment, so it keeps its PID, its terminal and its
//!   parent (a unit tracking the main PID, a tmux pane, a shell job). Every
//!   descriptor rein opens is close-on-exec, so the listeners and the
//!   data-folder lock close with the `exec` itself. Before that it starts a
//!   watcher from the backup of the binary it is running
//!   (`reind.previous __restart-watch`, [`watch_main`]). The watcher follows
//!   the PID: no ready note before the PID ends or the time runs out, and it
//!   puts the previous binary back and starts it again.
//! - **Windows:** the old process starts the installed binary as a detached
//!   child and keeps its handle; the child waits for the data-folder lock
//!   ([`HANDOFF_ENV`]) the old process gave up at the end of its shutdown.
//!   The old process is the watcher: on the ready note it exits; otherwise
//!   it ends the child, puts the previous binary back and starts that.
//!
//! Putting the previous binary back ([`give_back`]) takes the installation's
//! update lock and only acts while the binary at the install path is still
//! the target the commit installed, so it never undoes someone else's
//! install. It rewrites the install record, so the previous daemon's next
//! `Hello` reports the target as not applied.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

/// Set on a process started to take over from one that is exiting (Windows):
/// its data-folder lock waits up to [`HANDOFF_WAIT`] instead of failing at
/// once. Read and removed at startup, like the other launch variables.
pub const HANDOFF_ENV: &str = "REIN_RESTART_HANDOFF";

/// How long a handed-over start waits for the old process's lock.
pub const HANDOFF_WAIT: Duration = Duration::from_secs(30);

/// Names the file a restarted daemon writes once it serves ([`announce_ready`]).
/// Read and removed at startup, like the other launch variables.
pub const READY_ENV: &str = "REIN_RESTART_READY";

/// The ready note's file, in the data folder.
pub const READY_FILE: &str = "host-update-ready.json";

/// How long a restarted daemon has to say it serves: its lock wait
/// ([`HANDOFF_WAIT`]), opening its database and binding, with room to spare.
pub const READY_TIMEOUT: Duration = Duration::from_secs(90);

/// How long the new binary's `--version` may take before it counts as not
/// starting.
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

/// How long giving the previous binary back waits for the update lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// How often a watcher looks for the ready note.
const POLL: Duration = Duration::from_millis(100);

/// The hidden subcommand the Unix watcher runs as.
pub const WATCH_COMMAND: &str = "__restart-watch";

/// How this daemon comes back after its binary was replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartMode {
    /// It exits with the restart code and its service starts the new binary.
    Service,
    /// Nothing would start it again: it restarts itself ([`restart`]).
    InPlace,
}

/// How this daemon comes back after an update, for what started it.
pub fn restart_mode(supervision: crate::service::Supervision) -> RestartMode {
    match supervision {
        crate::service::Supervision::Started { restarts: true } => RestartMode::Service,
        _ => RestartMode::InPlace,
    }
}

/// What a restart in place needs, fixed when the commit asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    /// The install path, captured at startup: on Linux the running image's
    /// own path names the replaced file once the new one is in place.
    pub current: PathBuf,
    /// The version installed there now.
    pub target_version: String,
    /// The version this process runs.
    pub from_version: String,
    /// The SHA-256 of the binary the commit installed.
    pub target_sha256: String,
    /// The install record ([`super::standalone::RECORD_FILE`]).
    pub record: PathBuf,
    /// Where the new daemon says it serves ([`READY_FILE`]).
    pub ready: PathBuf,
}

/// What a daemon that serves writes to [`READY_ENV`]'s file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyNote {
    /// Its process id.
    pub pid: u32,
    /// The version it runs.
    pub version: String,
}

/// Says that this daemon serves, when it was started to take over from a
/// restart in place. `serve` calls it once its listeners are bound.
pub fn announce_ready() {
    let Some(path) = super::launch_env().ready_file else {
        return;
    };
    let note = ReadyNote {
        pid: std::process::id(),
        version: crate::version().to_owned(),
    };
    if let Err(error) = write_ready(&path, &note) {
        tracing::warn!(%error, path = %path.display(), "could not say that the restart finished");
    }
}

/// Writes `note` to `path` in one step (a whole file or none).
pub fn write_ready(path: &Path, note: &ReadyNote) -> std::io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(
        &temp,
        serde_json::to_vec(note).map_err(std::io::Error::other)?,
    )?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

fn read_ready(path: &Path) -> Option<ReadyNote> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The process a watcher follows.
pub trait Watched {
    /// Its process id: the ready note must carry it.
    fn pid(&self) -> u32;
    /// Whether it has ended.
    fn exited(&mut self) -> bool;
    /// Ends it, and waits briefly for it to go.
    fn end(&mut self);
}

/// How a watched start ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It said it serves.
    Ready {
        /// The version it runs.
        version: String,
    },
    /// It ended before it said so.
    Exited,
    /// It said nothing within the time.
    TimedOut,
    /// This watcher was told to stop first.
    Stopped,
}

/// Waits for the watched process to say it serves.
pub fn await_ready(
    ready: &Path,
    watched: &mut dyn Watched,
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
) -> Verdict {
    let deadline = Instant::now() + timeout;
    let ready_note = |watched: &dyn Watched| {
        read_ready(ready)
            .filter(|note| note.pid == watched.pid())
            .map(|note| Verdict::Ready {
                version: note.version,
            })
    };
    loop {
        if let Some(verdict) = ready_note(watched) {
            return verdict;
        }
        if watched.exited() {
            // It may have written the note just before it ended.
            return ready_note(watched).unwrap_or(Verdict::Exited);
        }
        if stopped() {
            return Verdict::Stopped;
        }
        if Instant::now() >= deadline {
            return Verdict::TimedOut;
        }
        std::thread::sleep(POLL);
    }
}

/// What [`give_back`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaveBack {
    /// The previous binary is back at the install path.
    RolledBack,
    /// The install path no longer holds the target (another install, or the
    /// daemon already put the previous one back): nothing was touched.
    NotOurs,
}

/// Puts the previous binary back after the target did not come up: under the
/// installation's update lock, only while the install path still holds the
/// target, and with the install record rewritten so the previous daemon
/// reports the target as not applied.
pub fn give_back(handoff: &Handoff) -> anyhow::Result<GaveBack> {
    let deadline = Instant::now() + LOCK_WAIT;
    let _lock = loop {
        if let Some(lock) = crate::update::UpdateLock::try_acquire(&handoff.current)? {
            break lock;
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "another update of {} held its lock too long",
                handoff.current.display()
            );
        }
        std::thread::sleep(POLL);
    };
    let installed = std::fs::read(&handoff.current)
        .with_context(|| format!("could not read {}", handoff.current.display()))?;
    if crate::update::sha256_hex(&installed) != handoff.target_sha256 {
        return Ok(GaveBack::NotOurs);
    }
    crate::update::rollback_binary(&handoff.current)?;
    let record = super::standalone::InstallRecord {
        from_version: handoff.from_version.clone(),
        target_version: handoff.target_version.clone(),
    };
    if let Err(error) = super::standalone::write_record(&handoff.record, &record) {
        tracing::warn!(%error, "could not record that the update did not apply");
    }
    Ok(GaveBack::RolledBack)
}

/// What a failed handoff ends as, for the process that watched it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The previous binary is back and started.
    Restarted,
    /// Nothing could be started (or nothing should be): the machine needs a
    /// person or its service.
    Failed,
}

/// After the target did not come up: puts the previous binary back and,
/// unless `start` is false (a stop was asked for), starts it with `args`.
pub fn recover(handoff: &Handoff, args: &[OsString], start: bool) -> Recovery {
    match give_back(handoff) {
        Ok(GaveBack::RolledBack) => tracing::warn!(
            target_version = %handoff.target_version,
            "reind {} did not start serving; the previous version was put back",
            handoff.target_version
        ),
        Ok(GaveBack::NotOurs) => {
            tracing::warn!("the install path no longer holds the update; leaving it as it is")
        }
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "could not put the previous reind back");
            return Recovery::Failed;
        }
    }
    if !start {
        return Recovery::Failed;
    }
    match start_detached(&handoff.current, args, None, false) {
        Ok(_) => Recovery::Restarted,
        Err(error) => {
            tracing::error!(%error, "the previous reind did not start");
            Recovery::Failed
        }
    }
}

/// Starts `program` as a new process that outlives this one, with an empty
/// stdin. `ready` names the file it says it serves in; `handoff` makes its
/// data-folder lock wait for this process (Windows).
pub fn start_detached(
    program: &Path,
    args: &[OsString],
    ready: Option<&Path>,
    handoff: bool,
) -> std::io::Result<std::process::Child> {
    let spawn = |flags: u32| {
        let mut command = std::process::Command::new(program);
        command.args(args).stdin(std::process::Stdio::null());
        if let Some(ready) = ready {
            command.env(READY_ENV, ready);
        }
        if handoff {
            command.env(HANDOFF_ENV, std::process::id().to_string());
        }
        if let Some(launcher) = super::launch_env().windows_launcher {
            command.env(crate::service::WINDOWS_LAUNCHER_ENV, launcher);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(flags);
        }
        #[cfg(not(windows))]
        let _ = flags;
        command.spawn()
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        };
        // Out of this process's job, so it outlives this process even when
        // the job ends with it; a job that forbids that still lets it start
        // inside.
        spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
    }
    #[cfg(not(windows))]
    {
        spawn(0)
    }
}

/// A child this process started.
pub struct ChildWatched(pub std::process::Child);

impl Watched for ChildWatched {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn exited(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }

    fn end(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Another process, by its id (the Unix watcher follows its parent).
#[cfg(unix)]
pub struct PidWatched(pub u32);

#[cfg(unix)]
impl Watched for PidWatched {
    fn pid(&self) -> u32 {
        self.0
    }

    fn exited(&mut self) -> bool {
        let Ok(pid) = libc::pid_t::try_from(self.0) else {
            return true;
        };
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        // An ended process its parent has not reaped yet still answers.
        #[cfg(target_os = "linux")]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some(state) = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
        {
            return state == "Z" || state == "X";
        }
        false
    }

    fn end(&mut self) {
        let Ok(pid) = libc::pid_t::try_from(self.0) else {
            return;
        };
        // SAFETY: plain kill of a process id.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.exited() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }
}

/// Restarts this process on the binary the commit installed. Never returns.
///
/// Called by `serve` after its shutdown, unless a stop signal arrived
/// meanwhile (then the daemon exits and its next start runs the new binary).
pub fn restart(handoff: &Handoff) -> ! {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let _ = std::fs::remove_file(&handoff.ready);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        if let Err(error) = spawn_watcher(handoff, &args) {
            // Better restarted unwatched than left down: the new binary did
            // answer `--version`.
            tracing::warn!(error = %format!("{error:#}"), "could not start the restart watcher");
        }
        let error = std::process::Command::new(&handoff.current)
            .args(&args)
            .env(READY_ENV, &handoff.ready)
            .exec();
        // The `exec` itself failed: put the previous binary back and become
        // it. Its ready note (its own version) tells the watcher to stand down.
        tracing::error!(%error, "the updated reind did not start; putting the previous one back");
        if give_back(handoff).is_ok() {
            let error = std::process::Command::new(&handoff.current)
                .args(&args)
                .env(READY_ENV, &handoff.ready)
                .exec();
            tracing::error!(%error, "the previous reind did not start either");
        }
        std::process::exit(crate::service::RESTART_EXIT_CODE);
    }
    #[cfg(not(unix))]
    {
        let code = match start_detached(&handoff.current, &args, Some(&handoff.ready), true) {
            Ok(child) => {
                let mut watched = ChildWatched(child);
                match await_ready(&handoff.ready, &mut watched, READY_TIMEOUT, &|| false) {
                    Verdict::Ready { .. } => 0,
                    verdict => {
                        tracing::error!(?verdict, "the updated reind did not start serving");
                        watched.end();
                        recovery_exit(recover(handoff, &args, true))
                    }
                }
            }
            Err(error) => {
                tracing::error!(%error, "the updated reind did not start");
                recovery_exit(recover(handoff, &args, true))
            }
        };
        std::process::exit(code);
    }
}

#[cfg(not(unix))]
fn recovery_exit(recovery: Recovery) -> i32 {
    match recovery {
        Recovery::Restarted => 0,
        Recovery::Failed => crate::service::RESTART_EXIT_CODE,
    }
}

/// The arguments of [`WATCH_COMMAND`].
#[derive(Clone, Debug, clap::Args)]
pub struct WatchArgs {
    /// Start the watcher as its own process and return once it runs, so it
    /// is not left a child of the daemon it watches.
    #[arg(long)]
    pub detach: bool,
    /// The daemon's process id.
    #[arg(long)]
    pub pid: u32,
    /// The install path.
    #[arg(long)]
    pub current: PathBuf,
    /// The version installed there.
    #[arg(long)]
    pub target_version: String,
    /// The version the daemon ran before.
    #[arg(long)]
    pub from_version: String,
    /// The SHA-256 of the installed binary.
    #[arg(long)]
    pub target_sha256: String,
    /// The install record.
    #[arg(long)]
    pub record: PathBuf,
    /// The ready note's file.
    #[arg(long)]
    pub ready: PathBuf,
    /// Seconds to wait for the ready note.
    #[arg(long, default_value_t = READY_TIMEOUT.as_secs())]
    pub timeout_secs: u64,
    /// The daemon's own arguments, to start the previous version with.
    #[arg(last = true)]
    pub args: Vec<OsString>,
}

impl WatchArgs {
    #[cfg(any(unix, test))]
    fn handoff(&self) -> Handoff {
        Handoff {
            current: self.current.clone(),
            target_version: self.target_version.clone(),
            from_version: self.from_version.clone(),
            target_sha256: self.target_sha256.clone(),
            record: self.record.clone(),
            ready: self.ready.clone(),
        }
    }

    fn to_args(&self, detach: bool) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![WATCH_COMMAND.into()];
        if detach {
            args.push("--detach".into());
        }
        for (flag, value) in [
            ("--pid", OsString::from(self.pid.to_string())),
            ("--current", self.current.clone().into()),
            ("--target-version", self.target_version.clone().into()),
            ("--from-version", self.from_version.clone().into()),
            ("--target-sha256", self.target_sha256.clone().into()),
            ("--record", self.record.clone().into()),
            ("--ready", self.ready.clone().into()),
            ("--timeout-secs", self.timeout_secs.to_string().into()),
        ] {
            args.push(flag.into());
            args.push(value);
        }
        args.push("--".into());
        args.extend(self.args.iter().cloned());
        args
    }
}

/// Starts the watcher from the backup of the running binary (the previous
/// version's code) and waits until it runs.
#[cfg(unix)]
fn spawn_watcher(handoff: &Handoff, args: &[OsString]) -> anyhow::Result<()> {
    let watch = WatchArgs {
        detach: true,
        pid: std::process::id(),
        current: handoff.current.clone(),
        target_version: handoff.target_version.clone(),
        from_version: handoff.from_version.clone(),
        target_sha256: handoff.target_sha256.clone(),
        record: handoff.record.clone(),
        ready: handoff.ready.clone(),
        timeout_secs: READY_TIMEOUT.as_secs(),
        args: args.to_vec(),
    };
    let previous = crate::update::previous_binary_path(&handoff.current);
    let mut child = std::process::Command::new(&previous)
        .args(watch.to_args(true))
        .stdin(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {}", previous.display()))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "the watcher exited with {status}");
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("the watcher did not start in time");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// [`WATCH_COMMAND`]: follows a daemon restarting in place until it says it
/// serves, and puts the previous version back when it does not.
pub async fn watch_main(args: WatchArgs) -> anyhow::Result<()> {
    if args.detach {
        let program = std::env::current_exe().context("could not find the watcher's binary")?;
        std::process::Command::new(program)
            .args(args.to_args(false))
            .stdin(std::process::Stdio::null())
            .spawn()
            .context("could not start the watcher")?;
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::signal::unix::{SignalKind, signal};

        // A stop (Ctrl+C in the terminal, the unit stopping) during the
        // handoff ends the update: the previous binary goes back and nothing
        // is started.
        let stopped = Arc::new(AtomicBool::new(false));
        for kind in [
            SignalKind::terminate(),
            SignalKind::interrupt(),
            SignalKind::hangup(),
        ] {
            if let Ok(mut stream) = signal(kind) {
                let stopped = Arc::clone(&stopped);
                tokio::spawn(async move {
                    stream.recv().await;
                    stopped.store(true, Ordering::SeqCst);
                });
            }
        }
        let handoff = args.handoff();
        let timeout = Duration::from_secs(args.timeout_secs);
        let pid = args.pid;
        let daemon_args = args.args.clone();
        tokio::task::spawn_blocking(move || {
            let mut watched = PidWatched(pid);
            let verdict = await_ready(&handoff.ready, &mut watched, timeout, &|| {
                stopped.load(Ordering::SeqCst)
            });
            match verdict {
                Verdict::Ready { version } => {
                    tracing::info!(%version, "the restarted reind is serving");
                }
                Verdict::Stopped => {
                    watched.end();
                    recover(&handoff, &daemon_args, false);
                }
                Verdict::Exited | Verdict::TimedOut => {
                    tracing::error!(?verdict, "the updated reind did not start serving");
                    watched.end();
                    recover(&handoff, &daemon_args, true);
                }
            }
        })
        .await?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("only Unix restarts in place through a watcher")
    }
}

/// Checks that the binary now at `current` runs and is `version`, before
/// this daemon stops for it. Its `--version` takes the installation lock's
/// path through startup recovery, which leaves everything alone while the
/// caller still holds that lock.
pub fn verify(current: &Path, version: &str) -> anyhow::Result<()> {
    use std::io::Read as _;
    let mut child = std::process::Command::new(current)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {}", current.display()))?;
    let deadline = Instant::now() + VERIFY_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().context("could not wait for it")? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("it did not answer --version in time");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut output);
    }
    if !status.success() {
        anyhow::bail!("--version exited with {status}");
    }
    if !output.split_whitespace().any(|word| word == version) {
        anyhow::bail!(
            "it reports {:?}, not {version}",
            output.trim().lines().next().unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Supervision;

    #[test]
    fn only_a_service_that_restarts_keeps_the_service_restart() {
        assert_eq!(
            restart_mode(Supervision::Started { restarts: true }),
            RestartMode::Service
        );
        assert_eq!(
            restart_mode(Supervision::Started { restarts: false }),
            RestartMode::InPlace
        );
        assert_eq!(restart_mode(Supervision::NotStarted), RestartMode::InPlace);
    }

    #[test]
    fn the_watcher_gets_every_value_back_and_the_daemon_arguments_verbatim() {
        use clap::Parser as _;
        let watch = WatchArgs {
            detach: false,
            pid: 42,
            current: "/opt/rein/reind".into(),
            target_version: "9.9.9".into(),
            from_version: "9.9.8".into(),
            target_sha256: "ab".into(),
            record: "/srv/rein/host-update.json".into(),
            ready: "/srv/rein/host-update-ready.json".into(),
            timeout_secs: 7,
            args: vec!["--data-dir".into(), "/srv/rein".into(), "serve".into()],
        };
        let mut argv: Vec<OsString> = vec!["reind".into()];
        argv.extend(watch.to_args(true));
        let cli = crate::Cli::try_parse_from(argv).expect("parses");
        let Some(crate::cli::Command::RestartWatch(parsed)) = cli.command else {
            panic!("not the watcher");
        };
        assert!(parsed.detach);
        assert_eq!(parsed.handoff(), watch.handoff());
        assert_eq!(parsed.timeout_secs, 7);
        assert_eq!(parsed.args, watch.args);
    }

    /// The previous build ("old") and the update ("new") as shell scripts
    /// that act like reind: `--version` prints the version, anything else
    /// serves according to `serve`. `old` notes its arguments when it starts.
    #[cfg(unix)]
    struct Install {
        dir: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl Install {
        fn new(serve: &str) -> (Self, Handoff) {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = tempfile::tempdir().unwrap();
            let current = dir.path().join("reind");
            let started = dir.path().join("old-started");
            let script = |version: &str, serve: &str| {
                format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo \"reind {version}\"; exit 0; fi\n{serve}\n"
                )
            };
            let old = script(
                "1.0.0",
                &format!("echo \"$@\" > '{}'\nexit 0", started.display()),
            );
            let new = script("2.0.0", serve);
            let previous = crate::update::previous_binary_path(&current);
            for (path, body) in [(&current, &new), (&previous, &old)] {
                std::fs::write(path, body).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let handoff = Handoff {
                current: current.clone(),
                target_version: "2.0.0".into(),
                from_version: "1.0.0".into(),
                target_sha256: crate::update::sha256_hex(new.as_bytes()),
                record: dir.path().join(super::super::standalone::RECORD_FILE),
                ready: dir.path().join(READY_FILE),
            };
            (Self { dir }, handoff)
        }

        fn start_new(&self, handoff: &Handoff) -> ChildWatched {
            ChildWatched(
                start_detached(
                    &handoff.current,
                    &["--data-dir".into(), "/srv/rein".into(), "serve".into()],
                    Some(&handoff.ready),
                    false,
                )
                .unwrap(),
            )
        }

        fn old_started(&self) -> Option<String> {
            let path = self.dir.path().join("old-started");
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    return Some(text.trim().to_owned());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            None
        }
    }

    /// The update answers `--version` and then fails to serve (a database
    /// it cannot open, an argument it rejects): the watcher sees it end, the
    /// previous binary goes back, is started with the same arguments, and
    /// the record says 2.0.0 did not apply.
    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_exits_before_serving_is_rolled_back_and_the_old_one_serves() {
        let (install, handoff) = Install::new("exit 3");
        verify(&handoff.current, "2.0.0").expect("the smoke test passes");
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(
            &handoff.ready,
            &mut watched,
            Duration::from_secs(10),
            &|| false,
        );
        assert_eq!(verdict, Verdict::Exited);
        assert_eq!(
            recover(
                &handoff,
                &["--data-dir".into(), "/srv/rein".into(), "serve".into()],
                true
            ),
            Recovery::Restarted
        );
        assert_eq!(
            install.old_started().as_deref(),
            Some("--data-dir /srv/rein serve")
        );
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
        assert_eq!(
            super::super::standalone::read_not_applied(&handoff.record, "1.0.0").as_deref(),
            Some("2.0.0")
        );
    }

    /// The update answers `--version` and then hangs before it serves: the
    /// watcher gives up at its limit, ends it, and the previous one serves.
    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_hangs_before_serving_is_ended_and_rolled_back() {
        let (install, handoff) = Install::new("exec sleep 600");
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(
            &handoff.ready,
            &mut watched,
            Duration::from_millis(600),
            &|| false,
        );
        assert_eq!(verdict, Verdict::TimedOut);
        watched.end();
        assert!(watched.exited());
        assert_eq!(recover(&handoff, &[], true), Recovery::Restarted);
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
    }

    /// A new binary that says it serves keeps its place.
    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_says_it_serves_is_kept() {
        let (install, handoff) = Install::new(
            "printf '{\"pid\":%s,\"version\":\"2.0.0\"}' $$ > \"$REIN_RESTART_READY\"\nexec sleep 600",
        );
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(
            &handoff.ready,
            &mut watched,
            Duration::from_secs(10),
            &|| false,
        );
        assert_eq!(
            verdict,
            Verdict::Ready {
                version: "2.0.0".into()
            }
        );
        watched.end();
        verify(&handoff.current, "2.0.0").expect("still the update");
    }

    /// A stop during the handoff puts the previous binary back and starts
    /// nothing.
    #[cfg(unix)]
    #[test]
    fn a_stop_during_the_handoff_rolls_back_and_starts_nothing() {
        let (install, handoff) = Install::new("exec sleep 600");
        let mut watched = install.start_new(&handoff);
        let verdict = await_ready(
            &handoff.ready,
            &mut watched,
            Duration::from_secs(10),
            &|| true,
        );
        assert_eq!(verdict, Verdict::Stopped);
        watched.end();
        assert_eq!(recover(&handoff, &[], false), Recovery::Failed);
        verify(&handoff.current, "1.0.0").expect("the previous version is back");
        assert!(
            !install.dir.path().join("old-started").exists(),
            "nothing started"
        );
    }

    /// Giving back never undoes another install: once the install path holds
    /// something other than the target, it is left alone.
    #[cfg(unix)]
    #[test]
    fn giving_back_leaves_another_install_alone() {
        let (_install, handoff) = Install::new("exit 0");
        std::fs::write(&handoff.current, "#!/bin/sh\necho reind 3.0.0\n").unwrap();
        assert_eq!(give_back(&handoff).unwrap(), GaveBack::NotOurs);
        assert!(
            crate::update::previous_binary_path(&handoff.current).exists(),
            "the backup is untouched"
        );
    }

    /// The Unix watcher follows its parent by process id, and sees it end
    /// even before anything reaps it.
    #[cfg(unix)]
    #[test]
    fn a_watched_process_id_ends_when_the_process_does() {
        let mut child = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let mut watched = PidWatched(child.id());
        assert!(!watched.exited());
        watched.end();
        assert!(watched.exited(), "ended, though not reaped yet");
        let _ = child.wait();
    }

    /// The smoke test reads the version the binary prints.
    #[cfg(unix)]
    #[test]
    fn verify_runs_the_new_binary_and_checks_its_version() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("reind");
        std::fs::write(&binary, "#!/bin/sh\necho \"reind 9.8.7\"\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        verify(&binary, "9.8.7").expect("the new binary answers");
        let wrong = verify(&binary, "9.8.8").expect_err("another version");
        assert!(format!("{wrong:#}").contains("9.8.8"), "{wrong:#}");

        std::fs::write(&binary, "#!/bin/sh\nexit 3\n").unwrap();
        assert!(verify(&binary, "9.8.7").is_err());
        assert!(verify(&dir.path().join("missing"), "9.8.7").is_err());
    }
}
