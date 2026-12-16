//! Running a `shell` step.
//!
//! The command comes from the definition file, exactly as written, and is
//! handed to the shell as one argument (`sh -c <command>`), never assembled
//! from values. Values reach it as environment variables and standard input,
//! which a shell reads as data: `"$URL"` in sh or `$env:URL` in PowerShell can
//! hold `; rm -rf ~` without running it.
//!
//! The child runs as a [`ChildTree`], so a timeout, a cancel or the daemon
//! stopping ends everything it started (ADR-099). Output is the combined
//! stdout and stderr; only the last [`OUTPUT_TAIL_BYTES`] are kept.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::process_tree::ChildTree;

use super::definition::ShellKind;

/// The most output a step keeps, from its end.
pub const OUTPUT_TAIL_BYTES: usize = 256 * 1024;

/// How often the runner checks for exit, cancel and the deadline.
const POLL: Duration = Duration::from_millis(50);

/// How long output may still drain after the child is gone.
const DRAIN: Duration = Duration::from_secs(2);

/// One command to run.
#[derive(Clone, Debug)]
pub struct ShellJob {
    /// Which shell.
    pub shell: ShellKind,
    /// The command text.
    pub command: String,
    /// Working folder, already expanded.
    pub dir: PathBuf,
    /// Extra environment.
    pub env: BTreeMap<String, String>,
    /// Standard input.
    pub stdin: Option<String>,
    /// Time limit.
    pub timeout: Duration,
}

/// How a command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEnd {
    /// It exited.
    Exited {
        /// Exit code; -1 when a signal ended it.
        code: i32,
        /// Combined output tail.
        output: String,
    },
    /// The time limit passed; the tree was ended.
    TimedOut {
        /// Output so far.
        output: String,
    },
    /// The run was cancelled; the tree was ended.
    Cancelled,
    /// It could not start.
    Failed(String),
}

/// A bounded buffer that keeps the end of what was written.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    trimmed: bool,
}

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > OUTPUT_TAIL_BYTES {
            let cut = self.bytes.len() - OUTPUT_TAIL_BYTES;
            self.bytes.drain(..cut);
            self.trimmed = true;
        }
    }

    fn text(&self) -> String {
        let text = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.trimmed {
            format!("[… earlier output trimmed]\n{text}")
        } else {
            text
        }
    }
}

fn program(shell: ShellKind, command: &str) -> Command {
    let mut cmd = match shell {
        ShellKind::Sh => Command::new("sh"),
        ShellKind::Bash => Command::new("bash"),
        ShellKind::Pwsh => Command::new("pwsh"),
        ShellKind::PowerShell => Command::new("powershell.exe"),
    };
    match shell {
        ShellKind::Sh | ShellKind::Bash => {
            cmd.arg("-c").arg(command);
        }
        ShellKind::Pwsh | ShellKind::PowerShell => {
            cmd.args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(command);
        }
    }
    cmd
}

/// Runs `job` on the calling thread until it ends, `cancel` is set or its
/// time limit passes. Call it from `spawn_blocking`.
pub fn run_blocking(job: &ShellJob, cancel: &AtomicBool) -> ShellEnd {
    if !job.dir.is_dir() {
        return ShellEnd::Failed(format!(
            "The folder {} does not exist on this computer.",
            job.dir.display()
        ));
    }
    if cancel.load(Ordering::Relaxed) {
        return ShellEnd::Cancelled;
    }
    let mut command = program(job.shell, &job.command);
    command
        .current_dir(&job.dir)
        .envs(&job.env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if job.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let run = job
        .env
        .get("REIN_RUN_ID")
        .map_or("standalone", String::as_str);
    let workload = match rein_harness::resources::Tree::prepare(&format!("workflow:{run}")) {
        Ok(workload) => workload,
        Err(error) => return ShellEnd::Failed(error.to_string()),
    };
    let mut tree = match ChildTree::spawn_workload(&mut command, &workload) {
        Ok(tree) => tree,
        Err(error) => {
            return ShellEnd::Failed(format!("The command could not start: {error}"));
        }
    };
    let tail = Arc::new(Mutex::new(Tail::default()));
    let child = tree.child();
    let writer = match (job.stdin.clone(), child.stdin.take()) {
        (Some(input), Some(mut pipe)) => Some(std::thread::spawn(move || {
            use std::io::Write as _;
            let _ = pipe.write_all(input.as_bytes());
        })),
        _ => None,
    };
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|mut pipe| {
        let tail = Arc::clone(&tail);
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => tail
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(&buffer[..read]),
                }
            }
        })
    })
    .collect();

    let deadline = Instant::now() + job.timeout;
    enum Ending {
        Exit(std::process::ExitStatus),
        Timeout,
        Cancel,
        WaitFailed(String),
    }
    let ending = loop {
        match tree.try_wait() {
            Ok(Some(status)) => break Ending::Exit(status),
            Ok(None) if cancel.load(Ordering::Relaxed) => {
                tree.kill();
                break Ending::Cancel;
            }
            Ok(None) if Instant::now() >= deadline => {
                tree.kill();
                break Ending::Timeout;
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => {
                tree.kill();
                break Ending::WaitFailed(error.to_string());
            }
        }
    };
    let failure = workload.failure();
    workload.end();
    // A background process the command left behind can hold the pipes open:
    // it can keep stdin open without reading it, or keep writing output. Give
    // the writer and the readers a moment, then report what arrived; a thread
    // still blocked is left to end when that process does.
    let drain_until = Instant::now() + DRAIN;
    for helper in writer.into_iter().chain(readers) {
        while !helper.is_finished() && Instant::now() < drain_until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if helper.is_finished() {
            let _ = helper.join();
        }
    }
    let output = tail
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .text();
    match ending {
        Ending::Exit(status)
            if !status.success()
                && let Some(reason) = failure =>
        {
            ShellEnd::Failed(format!("{status}. {reason}\n{output}"))
        }
        Ending::Exit(status) => ShellEnd::Exited {
            code: status.code().unwrap_or(-1),
            output,
        },
        Ending::Timeout => ShellEnd::TimedOut { output },
        Ending::Cancel => ShellEnd::Cancelled,
        Ending::WaitFailed(error) => {
            ShellEnd::Failed(format!("Waiting for the command failed: {error}"))
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn job(command: &str) -> ShellJob {
        ShellJob {
            shell: ShellKind::Sh,
            command: command.into(),
            dir: std::env::temp_dir(),
            env: BTreeMap::new(),
            stdin: None,
            timeout: Duration::from_secs(10),
        }
    }

    #[test]
    fn values_reach_the_command_as_data() {
        let marker = tempfile::tempdir().expect("dir");
        let pwned = marker.path().join("pwned");
        let mut job = job(r#"printf '%s' "$VALUE""#);
        // A value that would run a second command if it were spliced into
        // the command text.
        let hostile = format!("x\"; touch {} ; echo \"", pwned.display());
        job.env.insert("VALUE".into(), hostile.clone());
        let end = run_blocking(&job, &AtomicBool::new(false));
        assert_eq!(
            end,
            ShellEnd::Exited {
                code: 0,
                output: hostile
            }
        );
        assert!(!pwned.exists(), "the value ran as a command");
    }

    #[test]
    fn stdin_and_exit_codes_are_reported() {
        let mut job = job("cat; exit 3");
        job.stdin = Some("from stdin".into());
        assert_eq!(
            run_blocking(&job, &AtomicBool::new(false)),
            ShellEnd::Exited {
                code: 3,
                output: "from stdin".into()
            }
        );
    }

    #[test]
    fn a_timeout_and_a_cancel_end_the_command() {
        let mut slow = job("sleep 30");
        slow.timeout = Duration::from_millis(200);
        let started = Instant::now();
        assert!(matches!(
            run_blocking(&slow, &AtomicBool::new(false)),
            ShellEnd::TimedOut { .. }
        ));
        assert!(started.elapsed() < Duration::from_secs(10));
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::Relaxed);
        });
        assert_eq!(run_blocking(&job("sleep 30"), &cancel), ShellEnd::Cancelled);
    }

    #[test]
    fn long_output_keeps_its_end() {
        let end = run_blocking(
            &job("i=0; while [ $i -lt 40000 ]; do echo line-$i-xxxxxxxx; i=$((i+1)); done"),
            &AtomicBool::new(false),
        );
        let ShellEnd::Exited { output, .. } = end else {
            panic!("exited");
        };
        assert!(output.starts_with("[… earlier output trimmed]"));
        assert!(output.trim_end().ends_with("line-39999-xxxxxxxx"));
        assert!(output.len() <= OUTPUT_TAIL_BYTES + 64);
    }

    #[test]
    fn a_background_child_holding_stdin_does_not_hang_the_step() {
        // The shell exits at once; the sleeper keeps stdin open and never
        // reads it, so writing more than a pipe holds would block forever.
        // A plain `&` child gets /dev/null as stdin under a noninteractive
        // shell, so the pipe is handed on through fd 3 explicitly.
        let mut job = job("exec 3<&0; sleep 8 <&3 >/dev/null 2>&1 & exit 0");
        job.stdin = Some("x".repeat(4 * 1024 * 1024));
        let started = Instant::now();
        assert!(matches!(
            run_blocking(&job, &AtomicBool::new(false)),
            ShellEnd::Exited { code: 0, .. }
        ));
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_cancel_before_the_start_runs_nothing() {
        let marker = tempfile::tempdir().expect("dir");
        let ran = marker.path().join("ran");
        let job = job(&format!("touch '{}'", ran.display()));
        assert_eq!(
            run_blocking(&job, &AtomicBool::new(true)),
            ShellEnd::Cancelled
        );
        assert!(!ran.exists());
    }

    #[test]
    fn a_missing_folder_is_reported() {
        let mut job = job("true");
        job.dir = PathBuf::from("/definitely/not/here");
        assert!(matches!(
            run_blocking(&job, &AtomicBool::new(false)),
            ShellEnd::Failed(message) if message.contains("does not exist")
        ));
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// The Windows default shell reads values as data too: `$env:VALUE`
    /// holding PowerShell syntax is printed, not run, and the exit code comes
    /// back.
    #[test]
    fn powershell_reads_a_hostile_value_as_data() {
        let marker = tempfile::tempdir().expect("dir");
        let pwned = marker.path().join("pwned");
        let hostile = format!(
            "x'; New-Item -ItemType File -Path '{}'; $(Remove-Item nothing) `\"",
            pwned.display()
        );
        let mut env = BTreeMap::new();
        env.insert("VALUE".to_owned(), hostile.clone());
        let job = ShellJob {
            shell: ShellKind::platform_default(),
            command: "[Console]::Out.Write($env:VALUE); exit 3".into(),
            dir: std::env::temp_dir(),
            env,
            stdin: None,
            timeout: Duration::from_secs(60),
        };
        assert_eq!(
            run_blocking(&job, &AtomicBool::new(false)),
            ShellEnd::Exited {
                code: 3,
                output: hostile
            }
        );
        assert!(!pwned.exists(), "the value ran as a command");
    }
}
