//! The Unix restart watcher, run as the real binary (ADR-161).
//!
//! A daemon restarting in place starts a watcher (`__restart-watch
//! --detach`) while it still serves, hands over to it right before it
//! `exec`s its update, and the watcher puts the previous binary back and
//! starts it if the update never says it serves. These run the real watcher
//! exactly as the daemon starts it. The "daemon" is a shell process that
//! hands over and `exec`s the update like reind does; the previous version is
//! a script that leaves a marker with its arguments when it is started, so a
//! relaunch (or one that should not happen) shows.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use sha2::Digest as _;

fn sha256_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn executable(path: &Path, body: &[u8]) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// An install whose update answers `--version` and then dies, with a
/// previous version that marks when it is started.
struct Install {
    dir: tempfile::TempDir,
    update: Vec<u8>,
    previous: Vec<u8>,
}

impl Install {
    fn new() -> Self {
        Self::with_update(
            b"#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'reind 99.0.0'; exit 0; fi\nexit 3\n"
                .to_vec(),
        )
    }

    /// An install whose update is `update`.
    fn with_update(update: Vec<u8>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let previous = format!(
            "#!/bin/sh\necho \"$@\" > '{}'\n",
            dir.path().join("relaunched").display()
        )
        .into_bytes();
        executable(&dir.path().join("reind"), &update);
        executable(&dir.path().join("reind.previous"), &previous);
        Self {
            dir,
            update,
            previous,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The watcher's command line for the daemon `pid`, as the daemon runs it.
    fn watcher(&self, pid: u32) -> Command {
        self.watcher_acking_in(pid, &self.path("host-update-watcher.json"))
    }

    fn watcher_acking_in(&self, pid: u32, ack: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_reind"));
        command
            .args(["__restart-watch", "--detach", "--pid"])
            .arg(pid.to_string())
            .arg("--current")
            .arg(self.path("reind"))
            .args(["--target-version", "99.0.0", "--from-version"])
            .arg(env!("CARGO_PKG_VERSION"))
            .arg("--target-sha256")
            .arg(sha256_hex(&self.update))
            .arg("--record")
            .arg(self.path("host-update.json"))
            .arg("--ready")
            .arg(self.path("host-update-ready.json"))
            .arg("--handover")
            .arg(self.path("host-update-handover.json"))
            .arg("--ack")
            .arg(ack)
            .args([
                "--timeout-secs",
                "30",
                "--",
                "--data-dir",
                "/srv/rein",
                "serve",
            ])
            .env("REIN_DATA_DIR", self.path("data"))
            .env("REIN_LOG", "warn");
        command
    }

    /// The watcher's own process id, from its acknowledgement.
    fn watcher_pid(&self) -> i32 {
        let note: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.path("host-update-watcher.json")).expect("the watcher said so"),
        )
        .unwrap();
        i32::try_from(note["pid"].as_u64().unwrap()).unwrap()
    }

    fn wait_for(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn relaunched(&self) -> Option<String> {
        std::fs::read_to_string(self.path("relaunched"))
            .ok()
            .map(|text| text.trim().to_owned())
    }

    fn installed(&self) -> Vec<u8> {
        std::fs::read(self.path("reind")).unwrap()
    }
}

/// A shell "daemon" that, after `delay`, writes the handover note and
/// `exec`s the update with its arguments, as reind's restart in place does.
fn daemon_that_hands_over(install: &Install, delay: &str) -> Child {
    let script = format!(
        "sleep {delay}\n\
         printf '{{\"pid\":%s,\"kind\":\"exec\"}}' $$ > '{handover}'\n\
         exec '{current}' --data-dir /srv/rein serve",
        handover = install.path("host-update-handover.json").display(),
        current = install.path("reind").display(),
    );
    Command::new("sh").arg("-c").arg(script).spawn().unwrap()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn the_watcher_puts_the_previous_reind_back_and_starts_it_when_the_update_dies() {
    let install = Install::new();
    let mut daemon = daemon_that_hands_over(&install, "0.5");
    let status = install.watcher(daemon.id()).status().unwrap();
    assert!(status.success(), "the watcher said it watches: {status}");
    assert!(alive(install.watcher_pid()), "the watcher itself runs");

    // The update dies before it serves; the previous version comes back and
    // is started with the daemon's arguments.
    install.wait_for("the previous reind to start", || {
        install.relaunched().is_some()
    });
    assert_eq!(
        install.relaunched().as_deref(),
        Some("--data-dir /srv/rein serve")
    );
    assert!(
        install.installed() == install.previous,
        "the previous reind is back at the install path"
    );
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(install.path("host-update.json")).unwrap()).unwrap();
    assert_eq!(record["targetVersion"], "99.0.0");
    assert_eq!(record["fromVersion"], env!("CARGO_PKG_VERSION"));
    let status = daemon.wait().unwrap();
    assert_eq!(status.code(), Some(3), "the update itself ran and died");
}

/// GPT r2 P2-1: Ctrl+C reaches the whole process group, the watcher and the
/// daemon (before and after its handover) at once. The stop wins: the update
/// goes back and nothing is started again.
#[test]
fn ctrl_c_during_the_restart_starts_nothing() {
    for handed_over in [false, true] {
        let install = Install::new();
        // Its own process group, as a terminal's foreground job is.
        let script = if handed_over {
            format!(
                "printf '{{\"pid\":%s,\"kind\":\"exec\"}}' $$ > '{}'\nexec sleep 600",
                install.path("host-update-handover.json").display()
            )
        } else {
            "exec sleep 600".to_owned()
        };
        let mut daemon = Command::new("sh")
            .arg("-c")
            .arg(script)
            .process_group(0)
            .spawn()
            .unwrap();
        let group = i32::try_from(daemon.id()).unwrap();
        let status = install
            .watcher(daemon.id())
            .process_group(group)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        let watcher = install.watcher_pid();
        if handed_over {
            install.wait_for("the handover note", || {
                install.path("host-update-handover.json").exists()
            });
        }
        // SAFETY: a signal to the test's own process group.
        assert_eq!(unsafe { libc::kill(-group, libc::SIGINT) }, 0);
        let _ = daemon.wait();
        install.wait_for("the watcher to end", || !alive(watcher));
        // Anything it would have started has had time to mark.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            install.relaunched(),
            None,
            "nothing started after Ctrl+C (handed over: {handed_over})"
        );
        assert!(
            install.installed() == install.previous,
            "the update went back (handed over: {handed_over})"
        );
    }
}

/// GPT r2 P1-3: a launcher whose watcher ends before it says it watches
/// fails, so the commit puts the previous binary back instead of
/// restarting unwatched.
#[test]
fn a_watcher_that_ends_before_it_watches_fails_its_launcher() {
    let install = Install::new();
    let mut daemon = Command::new("sleep").arg("30").spawn().unwrap();
    // It cannot write its acknowledgement, and ends.
    let begun = Instant::now();
    let status = install
        .watcher_acking_in(
            daemon.id(),
            &install.path("missing/host-update-watcher.json"),
        )
        .status()
        .unwrap();
    assert!(!status.success(), "the launcher reports the failure");
    assert!(
        begun.elapsed() < Duration::from_secs(9),
        "it did not wait for a watcher that ended"
    );
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert_eq!(install.relaunched(), None);
    assert!(install.installed() == install.update, "nothing was touched");
}

/// The stop the old daemon took after its handover note: a "daemon" that
/// writes the `exec` note, then the stop note over it (a stop that landed
/// between the two), and `exec`s an update that would serve. The watcher
/// stops it, puts the previous version back and starts nothing.
#[test]
fn a_stop_note_after_the_exec_note_stops_the_update() {
    let install = Install::with_update(
        b"#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'reind 99.0.0'; exit 0; fi\nexec sleep 600\n"
            .to_vec(),
    );
    let handover = install.path("host-update-handover.json");
    let script = format!(
        "sleep 0.5\n\
         printf '{{\"pid\":%s,\"kind\":\"exec\"}}' $$ > '{handover}'\n\
         sleep 0.5\n\
         printf '{{\"pid\":%s,\"kind\":\"stop\"}}' $$ > '{handover}'\n\
         exec '{current}' --data-dir /srv/rein serve",
        handover = handover.display(),
        current = install.path("reind").display(),
    );
    let mut daemon = Command::new("sh").arg("-c").arg(script).spawn().unwrap();
    let status = install.watcher(daemon.id()).status().unwrap();
    assert!(status.success(), "{status}");
    let watcher = install.watcher_pid();
    let _ = daemon.wait();
    install.wait_for("the watcher to end", || !alive(watcher));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(install.relaunched(), None, "nothing started after the stop");
    assert!(
        install.installed() == install.previous,
        "the update went back"
    );
}

/// Whether `pid` catches `signal` (Linux reports it in its status).
#[cfg(target_os = "linux")]
fn catches(pid: u32, signal: i32) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return false;
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("SigCgt:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| mask & (1 << (signal - 1)) != 0)
}

/// Opus r3 P2-2 / r4 P2-2: the updated reind is told to stop before it
/// serves (here while it still waits for its data folder; later it may be
/// migrating it), and only it is (`kill <pid>`). It says it stopped, and the
/// watcher takes that as a stop, not a failed start: nothing is started,
/// and the update stays installed for the next start, so the previous
/// version never runs on a data folder the update may have migrated.
#[cfg(target_os = "linux")]
#[test]
fn a_stop_sent_only_to_the_update_before_it_serves_starts_nothing() {
    use std::os::unix::io::AsRawFd as _;
    // The real reind, through a script that `exec`s it (its process id stays).
    let install = Install::with_update(
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_reind")).into_bytes(),
    );
    let data = install.path("data");
    std::fs::create_dir_all(&data).unwrap();
    // Held here, so the update waits for it as a handed-over start does.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.join(".h4rn-daemon.lock"))
        .unwrap();
    // SAFETY: an advisory lock on a file this test opened.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let script = format!(
        "printf '{{\"pid\":%s,\"kind\":\"exec\"}}' $$ > '{handover}'\n\
         REIN_RESTART_READY='{ready}' REIN_RESTART_HANDOFF=1 HOME='{home}' \
         exec '{current}' --data-dir '{data}' serve",
        handover = install.path("host-update-handover.json").display(),
        ready = install.path("host-update-ready.json").display(),
        home = install.path("home").display(),
        current = install.path("reind").display(),
        data = data.display(),
    );
    let mut daemon = Command::new("sh")
        .arg("-c")
        .arg(script)
        .env("REIN_LOG", "warn")
        .spawn()
        .unwrap();
    // The watcher has its own process group: only the update gets the stop.
    let status = install
        .watcher(daemon.id())
        .process_group(0)
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
    let watcher = install.watcher_pid();
    install.wait_for("the update to listen for a stop", || {
        catches(daemon.id(), libc::SIGTERM)
    });
    // SAFETY: a signal to the test's own child.
    assert_eq!(
        unsafe { libc::kill(i32::try_from(daemon.id()).unwrap(), libc::SIGTERM) },
        0
    );
    let status = daemon.wait().unwrap();
    assert_eq!(status.code(), Some(0), "it stopped, it did not fail");
    let note: serde_json::Value =
        serde_json::from_slice(&std::fs::read(install.path("host-update-ready.json")).unwrap())
            .unwrap();
    assert_eq!(note["stage"], "stopped");
    install.wait_for("the watcher to end", || !alive(watcher));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(install.relaunched(), None, "nothing started after the stop");
    assert!(
        install.installed() == install.update,
        "the update stays installed"
    );
    drop(lock);
}

/// Opus r3 nit: a daemon started with `nohup` ignores a hangup, and so does
/// its watcher, so a closed terminal never makes the watcher stop a healthy
/// update. Without `nohup` a hangup stops both, as before.
#[test]
fn a_watcher_ignores_a_hangup_its_daemon_ignores() {
    for ignored in [true, false] {
        let install = Install::new();
        let daemon = Ended(Command::new("sleep").arg("600").spawn().unwrap());
        let mut command = install.watcher(daemon.0.id());
        if ignored {
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    libc::signal(libc::SIGHUP, libc::SIG_IGN);
                    Ok(())
                });
            }
        }
        let status = command.status().unwrap();
        assert!(status.success(), "{status}");
        let watcher = install.watcher_pid();
        // SAFETY: a signal to the watcher this test started.
        assert_eq!(unsafe { libc::kill(watcher, libc::SIGHUP) }, 0);
        if ignored {
            std::thread::sleep(Duration::from_millis(1_000));
            assert!(alive(watcher), "the hangup was ignored");
            assert!(install.installed() == install.update, "nothing touched");
            // SAFETY: ends the watcher this test started.
            unsafe { libc::kill(watcher, libc::SIGKILL) };
        } else {
            install.wait_for("the watcher to stop", || !alive(watcher));
            assert!(install.installed() == install.previous, "a stop");
        }
        assert_eq!(install.relaunched(), None, "nothing started");
    }
}

/// A child ended when the test ends, failed or not.
struct Ended(Child);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
