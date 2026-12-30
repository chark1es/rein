//! Keeps this computer awake while its agents work (ADR-262).
//!
//! A laptop left alone goes to idle sleep in the middle of a turn: the turn
//! stalls and every other device loses the computer. While an agent works,
//! and for [`RELEASE_GRACE`] after the last one stops, the daemon holds the
//! system's own "do not sleep" lock. The screen may still turn off and lock,
//! and closing a laptop's lid still puts it to sleep.
//!
//! - macOS: `caffeinate -i -w <our pid>`, which ends with this process.
//! - Linux: `systemd-inhibit --what=sleep` around `cat`, which reads a pipe
//!   only this process holds open. The pipe closes when the hold is released
//!   and when this process ends in any way, `cat` ends with it, and logind
//!   drops the lock. No shell, no polling helper.
//! - Windows: `SetThreadExecutionState` on a thread of its own; the state
//!   belongs to that thread and ends with it.
//!
//! Inside WSL nothing is held: a lock in the distribution does not keep
//! Windows awake.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

/// How often the daemon looks whether an agent works.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// How long the lock outlives the last work, so the gap between two turns
/// does not release it.
const RELEASE_GRACE: Duration = Duration::from_secs(60);
/// The first wait before a lock that failed is asked for again; it doubles.
const RETRY_MIN: Duration = Duration::from_secs(5);
/// The longest such wait.
const RETRY_MAX: Duration = Duration::from_secs(10 * 60);
/// A lock that lasted this long worked: the next failure is a new one.
const SETTLED: Duration = Duration::from_secs(30);

/// Only queried for CI past the battery allowance. An unknown supply
/// gets the short budget. No helper runs on the five-second tick.
#[derive(Default)]
pub(crate) struct Power(tokio::sync::Mutex<Option<(Instant, bool)>>);

impl Power {
    pub(crate) async fn plugged_in(&self) -> bool {
        let mut sample = self.0.lock().await;
        if let Some((at, mains)) = *sample
            && at.elapsed() < Duration::from_secs(60)
        {
            return mains;
        }
        let mains = tokio::time::timeout(Duration::from_secs(2), mains_power())
            .await
            .unwrap_or(false);
        *sample = Some((Instant::now(), mains));
        mains
    }
}

#[cfg(target_os = "linux")]
async fn mains_power() -> bool {
    tokio::task::spawn_blocking(|| linux_mains(std::path::Path::new("/sys/class/power_supply")))
        .await
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn linux_mains(root: &std::path::Path) -> bool {
    let Ok(supplies) = std::fs::read_dir(root) else {
        return false;
    };
    // A desktop may expose an empty directory or just a peripheral.
    // An unreadable entry could still be the computer's battery.
    let mut battery_free = true;
    for entry in supplies {
        let Ok(supply) = entry else {
            battery_free = false;
            continue;
        };
        let path = supply.path();
        if std::fs::read_to_string(path.join("scope")).is_ok_and(|s| s.trim() == "Device") {
            continue;
        }
        let Ok(kind) = std::fs::read_to_string(path.join("type")) else {
            battery_free = false;
            continue;
        };
        if kind.trim() == "Battery" {
            battery_free = false;
        } else if matches!(kind.trim(), "Mains" | "USB" | "USB_C" | "USB_PD")
            && std::fs::read_to_string(path.join("online")).is_ok_and(|s| s.trim() == "1")
        {
            return true;
        }
    }
    battery_free
}

#[cfg(target_os = "macos")]
async fn mains_power() -> bool {
    tokio::process::Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .env("LC_ALL", "C")
        .kill_on_drop(true)
        .output()
        .await
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("AC Power"))
        })
}

#[cfg(windows)]
async fn mains_power() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = std::mem::MaybeUninit::<SYSTEM_POWER_STATUS>::uninit();
    // SAFETY: the API initializes this caller-owned buffer on success.
    unsafe {
        GetSystemPowerStatus(status.as_mut_ptr()) != 0 && status.assume_init().ACLineStatus == 1
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn mains_power() -> bool {
    false
}

/// What the computer is kept awake for.
#[async_trait::async_trait]
pub(crate) trait Work: Send + Sync {
    /// Whether the person wants this computer kept awake.
    async fn enabled(&self) -> bool;
    /// Whether an agent works right now.
    async fn working(&self) -> bool;
}

/// Asks the system for its lock.
pub(crate) trait Inhibitor: Send + Sync {
    /// Takes the lock; dropping the result releases it.
    fn hold(&self) -> std::io::Result<Box<dyn Hold>>;
}

/// A lock that is held.
pub(crate) trait Hold: Send {
    /// Why the lock ended by itself, or `None` while it is held.
    fn ended(&mut self) -> Option<String>;
}

/// Keeps the computer awake while `work` asks for it, until the task is
/// aborted, which releases the lock.
pub(crate) async fn run(work: Arc<dyn Work>, inhibitor: Arc<dyn Inhibitor>) {
    let mut keeper = Keeper::default();
    let mut ticker = tokio::time::interval(CHECK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let enabled = work.enabled().await;
        let working = enabled && work.working().await;
        keeper.look(enabled, working, Instant::now(), inhibitor.as_ref());
    }
}

/// Decides when the lock is held.
#[derive(Default)]
struct Keeper {
    /// The lock, and since when it is held.
    held: Option<(Box<dyn Hold>, Instant)>,
    worked_at: Option<Instant>,
    failures: u32,
    retry_at: Option<Instant>,
    /// The failure was logged; the ones after it are not news.
    warned: bool,
}

impl Keeper {
    fn look(&mut self, enabled: bool, working: bool, now: Instant, inhibitor: &dyn Inhibitor) {
        if working {
            self.worked_at = Some(now);
        }
        let wanted = enabled
            && self
                .worked_at
                .is_some_and(|at| now.duration_since(at) < RELEASE_GRACE);
        if !wanted {
            self.worked_at = None;
            if self.held.take().is_some() {
                tracing::info!("no agent works any more; this computer may sleep");
            }
            return;
        }
        if let Some((hold, since)) = self.held.as_mut() {
            let lasted = now.duration_since(*since) >= SETTLED;
            if lasted {
                self.failures = 0;
                self.warned = false;
            }
            let Some(reason) = hold.ended() else {
                return;
            };
            self.held = None;
            self.failed(now, &reason);
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        match inhibitor.hold() {
            Ok(hold) => {
                self.held = Some((hold, now));
                self.retry_at = None;
                if self.warned {
                    tracing::debug!("asked again to keep this computer awake");
                } else {
                    tracing::info!("an agent works; keeping this computer awake");
                }
            }
            Err(error) => self.failed(now, &error.to_string()),
        }
    }

    /// Notes a lock that could not be taken or ended by itself.
    fn failed(&mut self, now: Instant, reason: &str) {
        let wait = RETRY_MIN
            .saturating_mul(1 << self.failures.min(10))
            .min(RETRY_MAX);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + wait);
        if self.warned {
            tracing::debug!(reason, ?wait, "still cannot keep this computer awake");
        } else {
            self.warned = true;
            tracing::warn!(
                reason,
                "cannot keep this computer awake; it may sleep while agents work"
            );
        }
    }
}

/// This system's lock, or `None` where rein cannot keep the computer awake.
pub(crate) fn system_inhibitor() -> Option<Arc<dyn Inhibitor>> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        supported().then(|| Arc::new(helper::Helper) as Arc<dyn Inhibitor>)
    }
    #[cfg(windows)]
    {
        supported().then(|| Arc::new(execution_state::ExecutionState) as Arc<dyn Inhibitor>)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        None
    }
}

/// Whether rein can keep this computer awake at all, so a client offers the
/// setting only where it does something.
pub(crate) fn supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "linux", windows)) && !crate::hosts::is_wsl()
}

/// A helper process that holds the lock for as long as it runs.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod helper {
    use std::process::{Child, Command, Stdio};

    use super::{Hold, Inhibitor};

    pub(super) struct Helper;

    impl Inhibitor for Helper {
        fn hold(&self) -> std::io::Result<Box<dyn Hold>> {
            Ok(Box::new(Running(spawn(command(std::process::id()))?)))
        }
    }

    /// The helper, as a program and its arguments. Never a shell.
    #[cfg(target_os = "macos")]
    pub(super) fn command(pid: u32) -> Command {
        let mut command = Command::new("/usr/bin/caffeinate");
        // `-i`: idle sleep only, not the display. `-w`: ends with this process.
        command.args(["-i", "-w"]).arg(pid.to_string());
        command
    }

    /// The helper, as a program and its arguments. Never a shell.
    #[cfg(target_os = "linux")]
    pub(super) fn command(_pid: u32) -> Command {
        let mut command = Command::new("systemd-inhibit");
        command.args([
            // Not `idle`, which would also keep the screen from locking.
            "--what=sleep",
            "--who=rein",
            "--why=Agents are working",
            "--mode=block",
            // Waits for the end of the pipe `spawn` gives it.
            "cat",
        ]);
        command
    }

    /// Starts a helper whose standard input stays open until the hold is
    /// dropped or this process ends.
    pub(super) fn spawn(mut command: Command) -> std::io::Result<Child> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }

    pub(super) struct Running(pub(super) Child);

    impl Hold for Running {
        fn ended(&mut self) -> Option<String> {
            match self.0.try_wait() {
                Ok(None) => None,
                Ok(Some(status)) => Some(format!("the helper ended: {status}")),
                Err(error) => Some(format!("the helper cannot be watched: {error}")),
            }
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            // Closing the pipe ends `cat`; the kill ends the program that
            // holds the lock without waiting for it.
            drop(self.0.stdin.take());
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Windows' lock, held by a thread of its own.
#[cfg(windows)]
mod execution_state {
    use std::sync::mpsc;
    use std::thread::JoinHandle;

    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    use super::{Hold, Inhibitor};

    pub(super) struct ExecutionState;

    impl Inhibitor for ExecutionState {
        fn hold(&self) -> std::io::Result<Box<dyn Hold>> {
            let (release, released) = mpsc::channel::<()>();
            let (answer, answered) = mpsc::channel::<bool>();
            let thread = std::thread::Builder::new()
                .name("rein-keep-awake".to_owned())
                .spawn(move || {
                    // SAFETY: the call takes flags and touches no memory.
                    let before =
                        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                    let _ = answer.send(before != 0);
                    // Until the sender is dropped.
                    let _ = released.recv();
                    // SAFETY: as above.
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
                })?;
            let held = Held {
                release: Some(release),
                thread: Some(thread),
            };
            if answered.recv() != Ok(true) {
                return Err(std::io::Error::other("Windows refused the request"));
            }
            Ok(Box::new(held))
        }
    }

    struct Held {
        release: Option<mpsc::Sender<()>>,
        thread: Option<JoinHandle<()>>,
    }

    impl Hold for Held {
        fn ended(&mut self) -> Option<String> {
            None
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            drop(self.release.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_desktop_without_a_system_battery_uses_mains() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(linux_mains(root));
        let battery = root.join("BAT0");
        assert!(!linux_mains(&battery));
        std::fs::create_dir(&battery).unwrap();
        assert!(!linux_mains(root));
        std::fs::write(battery.join("type"), "Battery\n").unwrap();
        std::fs::write(battery.join("scope"), "Device\n").unwrap();
        assert!(linux_mains(root));
        std::fs::write(battery.join("scope"), "System\n").unwrap();
        assert!(!linux_mains(root));
        let charger = root.join("AC");
        std::fs::create_dir(&charger).unwrap();
        std::fs::write(charger.join("type"), "Mains\n").unwrap();
        std::fs::write(charger.join("online"), "1\n").unwrap();
        assert!(linux_mains(root));
    }

    /// A daemon and a system the test switches.
    #[derive(Default)]
    struct Fake {
        enabled: AtomicBool,
        working: AtomicBool,
        /// The system refuses the lock.
        refuses: AtomicBool,
        /// The lock ends by itself.
        ends: AtomicBool,
        asked: AtomicUsize,
        held: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Work for Fake {
        async fn enabled(&self) -> bool {
            self.enabled.load(Ordering::SeqCst)
        }

        async fn working(&self) -> bool {
            self.working.load(Ordering::SeqCst)
        }
    }

    struct FakeInhibitor(Arc<Fake>);
    struct FakeHold(Arc<Fake>);

    impl Inhibitor for FakeInhibitor {
        fn hold(&self) -> std::io::Result<Box<dyn Hold>> {
            self.0.asked.fetch_add(1, Ordering::SeqCst);
            if self.0.refuses.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("no"));
            }
            self.0.held.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeHold(Arc::clone(&self.0))))
        }
    }

    impl Hold for FakeHold {
        fn ended(&mut self) -> Option<String> {
            self.0
                .ends
                .load(Ordering::SeqCst)
                .then(|| "it ended".to_owned())
        }
    }

    impl Drop for FakeHold {
        fn drop(&mut self) {
            self.0.held.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Fake {
        fn start() -> (Arc<Self>, tokio::task::JoinHandle<()>) {
            let fake = Arc::new(Self::default());
            fake.enabled.store(true, Ordering::SeqCst);
            let work: Arc<dyn Work> = fake.clone();
            let task = tokio::spawn(run(work, Arc::new(FakeInhibitor(Arc::clone(&fake)))));
            (fake, task)
        }

        fn works(&self, working: bool) {
            self.working.store(working, Ordering::SeqCst);
        }

        fn held(&self) -> bool {
            self.held.load(Ordering::SeqCst) == 1
        }
    }

    /// Lets `seconds` pass, and the look that falls on the last one run.
    async fn pass(seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds) + Duration::from_millis(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn one_lock_spans_back_to_back_turns_and_ends_after_the_grace() {
        let (fake, task) = Fake::start();
        pass(20).await;
        assert!(!fake.held(), "nothing works");

        fake.works(true);
        pass(5).await;
        assert!(fake.held());
        // A gap shorter than the grace, then another long turn.
        fake.works(false);
        pass(30).await;
        assert!(fake.held());
        fake.works(true);
        pass(600).await;
        assert!(fake.held());
        assert_eq!(
            fake.asked.load(Ordering::SeqCst),
            1,
            "one lock for all of it"
        );

        fake.works(false);
        pass(50).await;
        assert!(fake.held(), "within the grace");
        pass(20).await;
        assert!(!fake.held(), "nothing works any more");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn turning_the_setting_off_releases_at_once() {
        let (fake, task) = Fake::start();
        fake.works(true);
        pass(5).await;
        assert!(fake.held());
        fake.enabled.store(false, Ordering::SeqCst);
        pass(5).await;
        assert!(!fake.held());
        fake.enabled.store(true, Ordering::SeqCst);
        pass(5).await;
        assert!(fake.held(), "the turn still runs");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_the_daemon_releases_the_lock() {
        let (fake, task) = Fake::start();
        fake.works(true);
        pass(5).await;
        assert!(fake.held());
        task.abort();
        let _ = task.await;
        assert!(!fake.held());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_lock_is_asked_for_ever_more_slowly() {
        let (fake, task) = Fake::start();
        fake.refuses.store(true, Ordering::SeqCst);
        fake.works(true);
        pass(60 * 60).await;
        let asked = fake.asked.load(Ordering::SeqCst);
        assert!((5..=16).contains(&asked), "asked {asked} times in an hour");
        fake.refuses.store(false, Ordering::SeqCst);
        pass(RETRY_MAX.as_secs() + 5).await;
        assert!(fake.held(), "it recovers");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_lock_that_ends_by_itself_backs_off_too() {
        let (fake, task) = Fake::start();
        fake.ends.store(true, Ordering::SeqCst);
        fake.works(true);
        pass(60 * 60).await;
        let asked = fake.asked.load(Ordering::SeqCst);
        assert!((5..=16).contains(&asked), "asked {asked} times in an hour");
        fake.ends.store(false, Ordering::SeqCst);
        pass(RETRY_MAX.as_secs() + 5).await;
        assert!(fake.held());
        task.abort();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_helper_never_runs_through_a_shell_and_leaves_the_screen_alone() {
        let command = helper::command(42);
        let program = command.get_program().to_string_lossy().into_owned();
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if cfg!(target_os = "macos") {
            assert_eq!(program, "/usr/bin/caffeinate");
            assert_eq!(args, ["-i", "-w", "42"]);
        } else {
            assert_eq!(program, "systemd-inhibit");
            assert_eq!(args[0], "--what=sleep");
            assert_eq!(args.last().map(String::as_str), Some("cat"));
        }
    }

    /// What ends the Linux helper when the daemon crashes: the pipe closes.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_helper_ends_when_its_pipe_closes() {
        let mut child = helper::spawn(std::process::Command::new("cat")).expect("cat");
        assert!(child.try_wait().expect("running").is_none());
        // `Child::wait` would close the pipe itself; watch instead.
        drop(child.stdin.take());
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while child.try_wait().expect("watch").is_none() {
            assert!(std::time::Instant::now() < deadline, "cat never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn dropping_the_hold_ends_the_helper() {
        let mut hold =
            helper::Running(helper::spawn(std::process::Command::new("cat")).expect("cat"));
        assert_eq!(hold.ended(), None);
        let pid = hold.0.id();
        drop(hold);
        // SAFETY: signal 0 only asks whether the process exists.
        assert_ne!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0);
    }
}
