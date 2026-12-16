//! Restarting a standalone `reind` in place after a remote update (ADR-161).
//!
//! A daemon whose service would not start it again (started by hand in a
//! terminal or tmux, a systemd unit or launchd job with no restart policy, an
//! older Windows task) used to refuse remote updates. It now restarts itself
//! once its new binary is in place and verified:
//!
//! - **Unix:** `exec` of the installed path with the same arguments and
//!   environment. The process keeps its PID, its terminal and its parent, so
//!   a unit that tracks the main PID, a tmux pane and a shell's job all see
//!   the same process carry on. Every descriptor rein opens is
//!   close-on-exec, so the listening sockets and the data-folder lock are
//!   released by the `exec` itself and the new image binds them again.
//! - **Windows:** a new process of the installed binary, detached from this
//!   one's console and job, told through [`HANDOFF_ENV`] to wait for the
//!   data-folder lock while this process exits.
//!
//! A start that fails puts the previous binary back and starts that instead;
//! the install record written before the replace then tells the next
//! `Hello` that the version did not apply. Only when that start fails too
//! does the process exit, with [`crate::service::RESTART_EXIT_CODE`].

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// Set on a process started to take over from one that is exiting (Windows):
/// its data-folder lock waits up to [`HANDOFF_WAIT`] instead of failing at
/// once. Read and removed at startup, like the other launch variables.
pub const HANDOFF_ENV: &str = "REIN_RESTART_HANDOFF";

/// How long a handed-over start waits for the old process's lock.
pub const HANDOFF_WAIT: Duration = Duration::from_secs(30);

/// How long the new binary's `--version` may take before it counts as not
/// starting.
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

/// How a restarted daemon comes back after its binary was replaced.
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

/// What a restart does to the process; a test fakes it.
pub trait Starter {
    /// Starts `program` with `args`. On Unix it replaces this process and
    /// returns only on failure; on Windows it returns once the new process
    /// started.
    fn start(&self, program: &Path, args: &[OsString]) -> std::io::Result<()>;

    /// Puts the previous binary back at `current`.
    fn rollback(&self, current: &Path) -> anyhow::Result<()>;
}

/// How a restart ended, when the process is still here to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The new binary started (Windows: this process exits next).
    Started,
    /// The new binary did not start; the previous one is back and started.
    RolledBack,
    /// Neither started: this process exits with the restart code.
    Failed,
}

/// Starts the installed binary, or the previous one when it does not start.
pub fn restart_with(starter: &dyn Starter, current: &Path, args: &[OsString]) -> Outcome {
    let error = match starter.start(current, args) {
        Ok(()) => return Outcome::Started,
        Err(error) => error,
    };
    tracing::error!(
        %error,
        path = %current.display(),
        "the updated reind did not start; putting the previous one back"
    );
    if let Err(error) = starter.rollback(current) {
        tracing::error!(error = %format!("{error:#}"), "could not put the previous reind back");
        return Outcome::Failed;
    }
    match starter.start(current, args) {
        Ok(()) => Outcome::RolledBack,
        Err(error) => {
            tracing::error!(%error, "the previous reind did not start either");
            Outcome::Failed
        }
    }
}

/// The real process: `exec` on Unix, a detached process on Windows.
pub struct ProcessStarter {
    /// The Windows task launcher variable this process was started with, set
    /// again on the new one ([`crate::service::WINDOWS_LAUNCHER_ENV`]).
    pub windows_launcher: Option<String>,
}

impl Starter for ProcessStarter {
    #[cfg(unix)]
    fn start(&self, program: &Path, args: &[OsString]) -> std::io::Result<()> {
        use std::os::unix::process::CommandExt as _;
        let mut command = std::process::Command::new(program);
        command.args(args);
        // `exec` returns only when it failed.
        Err(command.exec())
    }

    #[cfg(windows)]
    fn start(&self, program: &Path, args: &[OsString]) -> std::io::Result<()> {
        use std::os::windows::process::CommandExt as _;
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        };
        let spawn = |flags: u32| {
            let mut command = std::process::Command::new(program);
            command
                .args(args)
                .env(HANDOFF_ENV, std::process::id().to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(flags);
            if let Some(launcher) = &self.windows_launcher {
                command.env(crate::service::WINDOWS_LAUNCHER_ENV, launcher);
            }
            command.spawn().map(|_| ())
        };
        // Out of this process's job, so it outlives this process even when
        // the job ends with it; a job that forbids that still lets it start
        // inside.
        spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
    }

    #[cfg(not(any(unix, windows)))]
    fn start(&self, _program: &Path, _args: &[OsString]) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "this platform cannot restart in place",
        ))
    }

    fn rollback(&self, current: &Path) -> anyhow::Result<()> {
        crate::update::rollback_binary(current)
    }
}

/// Restarts this process on the binary at `current`, captured when it
/// started: on Linux the running image's own path names the replaced file
/// once the new one is in place. Never returns.
pub fn restart(current: &Path) -> ! {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let starter = ProcessStarter {
        windows_launcher: super::launch_env().windows_launcher,
    };
    match restart_with(&starter, current, &args) {
        // Windows: the new process waits for this one's lock.
        Outcome::Started | Outcome::RolledBack => std::process::exit(0),
        Outcome::Failed => std::process::exit(crate::service::RESTART_EXIT_CODE),
    }
}

/// Checks that the binary now at `current` runs and is `version`, before
/// this daemon stops for it. Its `--version` takes the installation lock's
/// path through startup recovery, which leaves everything alone while the
/// caller still holds that lock.
pub fn verify(current: &Path, version: &str) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use std::io::Read as _;
    let mut child = std::process::Command::new(current)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {}", current.display()))?;
    let deadline = std::time::Instant::now() + VERIFY_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().context("could not wait for it")? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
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
    use std::sync::Mutex;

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

    /// A starter whose starts answer from a script, in order.
    struct Script {
        starts: Mutex<Vec<std::io::Result<()>>>,
        rollback: Option<String>,
        log: Mutex<Vec<String>>,
    }

    impl Script {
        fn new(starts: Vec<std::io::Result<()>>, rollback: Option<&str>) -> Self {
            Self {
                starts: Mutex::new(starts),
                rollback: rollback.map(str::to_owned),
                log: Mutex::new(Vec::new()),
            }
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Starter for Script {
        fn start(&self, program: &Path, args: &[OsString]) -> std::io::Result<()> {
            self.log.lock().unwrap().push(format!(
                "start {} {}",
                program.display(),
                args.iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
            self.starts.lock().unwrap().remove(0)
        }

        fn rollback(&self, current: &Path) -> anyhow::Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("rollback {}", current.display()));
            match &self.rollback {
                Some(error) => Err(anyhow::anyhow!(error.clone())),
                None => Ok(()),
            }
        }
    }

    fn args() -> Vec<OsString> {
        vec!["--data-dir".into(), "/srv/rein".into()]
    }

    #[test]
    fn the_installed_binary_starts_with_the_same_arguments() {
        let script = Script::new(vec![Ok(())], None);
        assert_eq!(
            restart_with(&script, Path::new("/opt/reind"), &args()),
            Outcome::Started
        );
        assert_eq!(script.log(), ["start /opt/reind --data-dir /srv/rein"]);
    }

    #[test]
    fn a_new_binary_that_does_not_start_is_rolled_back_and_the_old_one_started() {
        let script = Script::new(
            vec![Err(std::io::Error::other("exec format error")), Ok(())],
            None,
        );
        assert_eq!(
            restart_with(&script, Path::new("/opt/reind"), &args()),
            Outcome::RolledBack
        );
        assert_eq!(
            script.log(),
            [
                "start /opt/reind --data-dir /srv/rein",
                "rollback /opt/reind",
                "start /opt/reind --data-dir /srv/rein",
            ]
        );
    }

    #[test]
    fn a_rollback_that_fails_starts_nothing_more() {
        let script = Script::new(
            vec![Err(std::io::Error::other("exec format error"))],
            Some("no previous binary"),
        );
        assert_eq!(
            restart_with(&script, Path::new("/opt/reind"), &args()),
            Outcome::Failed
        );
        assert_eq!(script.log().len(), 2);

        let both = Script::new(
            vec![
                Err(std::io::Error::other("exec format error")),
                Err(std::io::Error::other("still broken")),
            ],
            None,
        );
        assert_eq!(
            restart_with(&both, Path::new("/opt/reind"), &args()),
            Outcome::Failed
        );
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
