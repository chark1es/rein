//! Running `git clone --progress` and reading its progress.
//!
//! git redraws progress lines with a bare carriage return on stderr, so every
//! `\r` or `\n` ends one line. A clone has no total deadline: a big repository
//! may take an hour on a slow link. It stops only when git prints nothing for
//! [`STALL_TIMEOUT`], or when the person cancels it.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use rein_protocol::{CloneStage, ProtoError, ProtoErrorCode};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::Instant;

/// git has printed nothing for this long: the clone shows as stalled.
pub const STALLED_AFTER: Duration = Duration::from_secs(20);
/// git has printed nothing for this long: the clone is stopped.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Lines of git's own messages kept for the error text.
const TAIL_LINES: usize = 20;

/// One parsed progress line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgressLine {
    /// The stage git is in.
    pub stage: CloneStage,
    /// How far that stage is, 0 to 100.
    pub percent: Option<u8>,
    /// Bytes received so far (receiving only).
    pub bytes: Option<u64>,
    /// Bytes per second (receiving only).
    pub speed: Option<u64>,
}

/// What a running clone reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// A progress line.
    Progress(ProgressLine),
    /// git went quiet for [`STALLED_AFTER`] (true) or spoke again (false).
    Stalled(bool),
}

/// Why a clone did not finish.
#[derive(Debug)]
pub enum CloneFailure {
    /// The person cancelled it.
    Cancelled,
    /// git printed nothing for the stall timeout and was stopped.
    Stalled(Duration),
    /// git failed or could not start.
    Git(ProtoError),
}

impl CloneFailure {
    /// The failure as a protocol error.
    pub fn into_error(self) -> ProtoError {
        match self {
            Self::Cancelled => {
                ProtoError::plain(ProtoErrorCode::Conflict, "the clone was cancelled")
            }
            Self::Stalled(after) => ProtoError::new(
                ProtoErrorCode::Internal,
                format!(
                    "git made no progress for {} and was stopped",
                    describe(after)
                ),
                "Check that this host can reach the repository, then try again.",
            ),
            Self::Git(error) => error,
        }
    }
}

fn describe(after: Duration) -> String {
    let seconds = after.as_secs();
    if seconds >= 60 && seconds % 60 == 0 {
        let minutes = seconds / 60;
        format!("{minutes} minute{}", if minutes == 1 { "" } else { "s" })
    } else {
        format!("{seconds} seconds")
    }
}

const STAGES: &[(&str, CloneStage)] = &[
    ("remote: Enumerating objects", CloneStage::Counting),
    ("remote: Counting objects", CloneStage::Counting),
    ("remote: Compressing objects", CloneStage::Counting),
    ("Receiving objects", CloneStage::Receiving),
    ("Resolving deltas", CloneStage::Resolving),
    ("Updating files", CloneStage::Checkout),
    ("Checking out files", CloneStage::Checkout),
];

/// Parses one progress line, such as
/// `Receiving objects:  45% (2250/5000), 12.34 MiB | 3.21 MiB/s`.
pub fn parse_progress(line: &str) -> Option<ProgressLine> {
    let line = line.trim();
    let (prefix, stage) = STAGES.iter().find(|(prefix, _)| line.starts_with(prefix))?;
    let rest = line[prefix.len()..].trim_start_matches(':').trim_start();
    let percent = rest
        .split_once('%')
        .and_then(|(number, _)| number.trim().parse::<u8>().ok())
        .map(|percent| percent.min(100));
    let (bytes, speed) = rest
        .split_once("), ")
        .map(|(_, tail)| parse_transfer(tail))
        .unwrap_or((None, None));
    Some(ProgressLine {
        stage: *stage,
        percent,
        bytes,
        speed,
    })
}

/// `12.34 MiB | 3.21 MiB/s, done.` → bytes and bytes per second.
fn parse_transfer(tail: &str) -> (Option<u64>, Option<u64>) {
    let tail = tail.trim();
    let tail = tail.strip_suffix(", done.").unwrap_or(tail).trim();
    let (amount, rate) = match tail.split_once('|') {
        Some((amount, rate)) => (amount, Some(rate)),
        None => (tail, None),
    };
    let speed = rate.and_then(|rate| {
        let rate = rate.trim();
        parse_size(rate.strip_suffix("/s").unwrap_or(rate))
    });
    (parse_size(amount), speed)
}

/// `12.34 MiB` → bytes. git prints `bytes`, `KiB`, `MiB`, `GiB` or `TiB`.
fn parse_size(text: &str) -> Option<u64> {
    let mut parts = text.split_whitespace();
    let number: f64 = parts.next()?.parse().ok()?;
    let scale = match parts.next()? {
        "bytes" | "byte" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    if parts.next().is_some() || !number.is_finite() || number < 0.0 {
        return None;
    }
    Some((number * scale).round() as u64)
}

/// The whole clone's percent from one stage's: receiving is most of a clone,
/// then resolving deltas and writing files. The remote's own counting has no
/// share, since its length says nothing about the download.
pub fn overall_percent(stage: CloneStage, percent: Option<u8>) -> Option<u8> {
    let percent = u32::from(percent?);
    let (start, span) = match stage {
        CloneStage::Connecting | CloneStage::Counting => return None,
        CloneStage::Receiving => (0, 80),
        CloneStage::Resolving => (80, 12),
        CloneStage::Checkout => (92, 8),
    };
    u8::try_from(start + span * percent / 100).ok()
}

/// Runs `git clone --progress -- <url> <target>` in `parent`.
///
/// `on_tick` sees each progress line and stall change. Setting `cancel` to
/// true stops git and every process it started. The caller decides which
/// marked metadata can be removed once Git stops.
#[cfg_attr(test, allow(clippy::too_many_arguments))]
pub async fn run(
    parent: &Path,
    url: &str,
    target: &Path,
    owner: &str,
    #[cfg(test)] config: Option<&Path>,
    stall_timeout: Duration,
    mut cancel: watch::Receiver<bool>,
    mut on_tick: impl FnMut(Tick),
) -> Result<(), CloneFailure> {
    let target_text = target.display().to_string();
    let mut command = Command::new(crate::worktrees::git::program());
    command.args(["clone", "--progress"]);
    #[cfg(test)]
    if let Some(config) = config {
        command.env("GIT_CONFIG_GLOBAL", config);
    }
    command
        .arg("--config")
        .arg(format!("rein.incomplete={owner}"));
    command
        .args(["--", url, &target_text])
        .current_dir(parent)
        // No prompt can be answered: a credential or host-key question would
        // otherwise hang the clone until the stall timeout.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // Report progress from the first object, in English, which is what
        // the parser reads. LANGUAGE leaves LC_CTYPE alone for hooks.
        .env("GIT_PROGRESS_DELAY", "0")
        .env("LANGUAGE", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // Its own process group, so Cancel also stops the transport helper and
    // index-pack that git starts.
    #[cfg(unix)]
    command.process_group(0);
    if *cancel.borrow() {
        return Err(CloneFailure::Cancelled);
    }
    crate::server::check_effect().map_err(CloneFailure::Git)?;
    let mut child = command.spawn().map_err(|error| {
        CloneFailure::Git(ProtoError::new(
            ProtoErrorCode::Internal,
            format!("could not run git: {error}"),
            "Install git on the host and make sure it is on the daemon's PATH.",
        ))
    })?;
    let Some(mut stderr) = child.stderr.take() else {
        stop(&mut child).await;
        return Err(CloneFailure::Git(ProtoError::plain(
            ProtoErrorCode::Internal,
            "could not read git's progress",
        )));
    };

    let stalled_after = STALLED_AFTER.min(stall_timeout);
    let mut buffer = [0_u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    let mut tail: VecDeque<String> = VecDeque::new();
    let mut last_output = Instant::now();
    let mut stalled = false;
    loop {
        let quiet = last_output.elapsed();
        let wake = if stalled {
            stall_timeout.saturating_sub(quiet)
        } else {
            stalled_after.saturating_sub(quiet)
        };
        tokio::select! {
            read = stderr.read(&mut buffer) => {
                let count = match read {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                last_output = Instant::now();
                if stalled {
                    stalled = false;
                    on_tick(Tick::Stalled(false));
                }
                pending.extend_from_slice(&buffer[..count]);
                while let Some(end) = pending.iter().position(|byte| *byte == b'\r' || *byte == b'\n') {
                    let line: Vec<u8> = pending.drain(..=end).collect();
                    let line = String::from_utf8_lossy(&line[..line.len() - 1]).trim().to_owned();
                    take_line(line, &mut tail, &mut on_tick);
                }
            }
            () = cancelled(&mut cancel) => {
                stop(&mut child).await;
                return Err(CloneFailure::Cancelled);
            }
            () = tokio::time::sleep(wake) => {
                let quiet = last_output.elapsed();
                if quiet >= stall_timeout {
                    stop(&mut child).await;
                    return Err(CloneFailure::Stalled(stall_timeout));
                }
                if quiet >= stalled_after && !stalled {
                    stalled = true;
                    on_tick(Tick::Stalled(true));
                }
            }
        }
    }
    if !pending.is_empty() {
        let line = String::from_utf8_lossy(&pending).trim().to_owned();
        take_line(line, &mut tail, &mut on_tick);
    }
    let status = tokio::select! {
        status = child.wait() => status,
        () = cancelled(&mut cancel) => {
            stop(&mut child).await;
            return Err(CloneFailure::Cancelled);
        }
    };
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(CloneFailure::Git(git_error(&tail))),
        Err(error) => Err(CloneFailure::Git(ProtoError::plain(
            ProtoErrorCode::Internal,
            format!("could not wait for git: {error}"),
        ))),
    }
}

fn take_line(line: String, tail: &mut VecDeque<String>, on_tick: &mut impl FnMut(Tick)) {
    if line.is_empty() {
        return;
    }
    if let Some(progress) = parse_progress(&line) {
        on_tick(Tick::Progress(progress));
        return;
    }
    if tail.len() == TAIL_LINES {
        tail.pop_front();
    }
    tail.push_back(line);
}

/// Resolves when `cancel` becomes true; never, once its sender is gone.
async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|cancelled| *cancelled).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// git's own reason: its last `fatal:` or `error:` line, else its last line.
/// git echoes the URL, so credentials in it are redacted first.
fn git_error(tail: &VecDeque<String>) -> ProtoError {
    let message = tail
        .iter()
        .rev()
        .find_map(|line| {
            line.strip_prefix("fatal: ")
                .or_else(|| line.strip_prefix("error: "))
        })
        .or_else(|| tail.back().map(String::as_str))
        .unwrap_or("git clone failed")
        .trim();
    let message = crate::git_actions::redact_url_credentials(message);
    ProtoError::new(
        ProtoErrorCode::InvalidRequest,
        message,
        "Check the URL and that this host can reach it; private repositories need git credentials on the host.",
    )
}

/// Stops git and everything it started, then reaps it.
async fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: signals the process group this function's caller created
        // for git with `process_group(0)`; the group id is git's own pid.
        let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_stage_of_a_clone() {
        assert_eq!(
            parse_progress("remote: Enumerating objects: 1234, done."),
            Some(ProgressLine {
                stage: CloneStage::Counting,
                percent: None,
                bytes: None,
                speed: None
            })
        );
        assert_eq!(
            parse_progress("remote: Compressing objects:  45% (9/20)")
                .unwrap()
                .percent,
            Some(45)
        );
        assert_eq!(
            parse_progress("Receiving objects:  23% (1150/5000), 12.50 MiB | 3.25 MiB/s"),
            Some(ProgressLine {
                stage: CloneStage::Receiving,
                percent: Some(23),
                bytes: Some(13_107_200),
                speed: Some(3_407_872),
            })
        );
        assert_eq!(
            parse_progress("Receiving objects: 100% (5000/5000), 1.25 GiB | 10.00 MiB/s, done."),
            Some(ProgressLine {
                stage: CloneStage::Receiving,
                percent: Some(100),
                bytes: Some(1_342_177_280),
                speed: Some(10_485_760),
            })
        );
        // A small clone reports no amount at all.
        assert_eq!(
            parse_progress("Receiving objects: 100% (5/5), done."),
            Some(ProgressLine {
                stage: CloneStage::Receiving,
                percent: Some(100),
                bytes: None,
                speed: None,
            })
        );
        assert_eq!(
            parse_progress("Receiving objects:  50% (2/4), 512 bytes | 512.00 KiB/s")
                .unwrap()
                .bytes,
            Some(512)
        );
        assert_eq!(
            parse_progress("Resolving deltas:  80% (160/200)").map(|line| line.stage),
            Some(CloneStage::Resolving)
        );
        assert_eq!(
            parse_progress("Updating files:  40% (400/1000)").map(|line| line.stage),
            Some(CloneStage::Checkout)
        );
        assert_eq!(parse_progress("Cloning into 'api'..."), None);
        assert_eq!(parse_progress("fatal: repository not found"), None);
    }

    #[test]
    fn overall_percent_weights_the_download() {
        assert_eq!(overall_percent(CloneStage::Counting, Some(50)), None);
        assert_eq!(overall_percent(CloneStage::Receiving, None), None);
        assert_eq!(overall_percent(CloneStage::Receiving, Some(50)), Some(40));
        assert_eq!(overall_percent(CloneStage::Receiving, Some(100)), Some(80));
        assert_eq!(overall_percent(CloneStage::Resolving, Some(100)), Some(92));
        assert_eq!(overall_percent(CloneStage::Checkout, Some(100)), Some(100));
    }

    #[test]
    fn git_error_prefers_the_fatal_line() {
        let tail: VecDeque<String> = [
            "Cloning into 'x'...",
            "remote: Repository not found.",
            "fatal: repository 'https://example.invalid/x/' not found",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            git_error(&tail).message,
            "repository 'https://example.invalid/x/' not found"
        );
        assert_eq!(git_error(&VecDeque::new()).message, "git clone failed");
    }

    #[test]
    fn git_error_redacts_credentials_in_the_url() {
        // Built at run time: a credential-shaped literal would trip secret
        // scanners even as a fake.
        let secret = ["not", "a", "real", "token"].join("-");
        let url = format!("https://{}:{secret}@example.invalid/acme/x.git/", "someone");
        let tail: VecDeque<String> = [format!(
            "fatal: unable to access '{url}': The requested URL returned error: 403"
        )]
        .into_iter()
        .collect();
        let error = git_error(&tail);
        assert!(!error.message.contains(&secret), "{}", error.message);
        assert!(
            error.message.contains("example.invalid"),
            "{}",
            error.message
        );
    }

    #[test]
    fn stall_durations_read_naturally() {
        assert_eq!(describe(Duration::from_secs(300)), "5 minutes");
        assert_eq!(describe(Duration::from_secs(60)), "1 minute");
        assert_eq!(describe(Duration::from_secs(2)), "2 seconds");
    }
}
