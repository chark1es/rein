//! The control channel to the bundled daemon (ADR-095).
//!
//! The shell starts `reind serve` with `REIN_DESKTOP_CONTROL=stdio` and keeps
//! its stdin and stdout, the way T3 Code's desktop app keeps a control fd to
//! its server. Only this process can write to the daemon's stdin or read its
//! stdout, so only the app that started the daemon can be asked to update.
//!
//! - shell → daemon, on stdin: one [`FromShell`] JSON object per line;
//! - daemon → shell, on stdout: [`CONTROL_PREFIX`] and one [`ToShell`] per
//!   line. Every other stdout line is the daemon's log.
//!
//! These mirror `rein-daemon`'s `host_update::desktop` (this crate is outside
//! the workspace); the tests on both sides use the same lines. A stage is
//! sent as the protocol's `HostUpdateStage` JSON.

use serde::{Deserialize, Serialize};

/// Marks a control line on the daemon's stdout.
pub const CONTROL_PREFIX: &str = "\u{1e}rein-control ";

/// The channel version this shell speaks.
pub const CONTROL_VERSION: u32 = 1;

/// The variable that tells the daemon to use the channel, and its value.
pub const CONTROL_ENV: (&str, &str) = ("REIN_DESKTOP_CONTROL", "stdio");

/// What the daemon asks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToShell {
    /// Check and download.
    Prepare { request_id: String },
    /// Install what was prepared under this id.
    Commit { request_id: String },
    /// Stop or forget a preparation.
    Cancel { request_id: String },
    /// The loopback listener is bound and accepting connections (ADR-178).
    Ready {
        port: u16,
        #[serde(default)]
        journal_id: Option<String>,
    },
}

/// What the shell tells the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromShell {
    /// Sent right after the daemon starts.
    Hello {
        version: u32,
        enabled: bool,
        not_applied_version: Option<String>,
        /// The newer release this app's updater knows of (ADR-138); an older
        /// daemon ignores the field.
        available_version: Option<String>,
    },
    /// The newer release this app's updater knows of changed (ADR-138). An
    /// older daemon drops the line.
    Available { version: Option<String> },
    /// A stage of one request.
    Report { request_id: String, state: Stage },
}

/// The protocol's `HostUpdateStage`, as far as the shell sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    Checking,
    Downloading {
        percent: Option<u8>,
    },
    ReadyToInstall {
        target_version: String,
    },
    Installing {
        target_version: String,
    },
    UpToDate,
    Failed {
        failure: Failure,
        detail: Option<String>,
    },
}

/// The protocol's `HostUpdateFailure`, as far as the shell sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Failure {
    /// This build cannot update itself.
    Unavailable {
        blocked: Option<&'static str>,
    },
    Busy,
    NotApplied {
        version: String,
    },
    CheckFailed,
    DownloadFailed,
    InstallFailed,
    NotPrepared,
}

impl Failure {
    /// A build with no updater: the daemon's `dev_build` reason.
    pub fn dev_build() -> Self {
        Self::Unavailable {
            blocked: Some("dev_build"),
        }
    }
}

/// One line for the daemon's stdin.
pub fn encode(message: &FromShell) -> Vec<u8> {
    let mut line = serde_json::to_vec(message).expect("control messages serialize");
    line.push(b'\n');
    line
}

/// A line of the daemon's stdout: `Some` for a control message, `None` for
/// a log line (or a control line this shell does not understand).
pub fn decode(line: &[u8]) -> Option<ToShell> {
    let text = std::str::from_utf8(line).ok()?;
    let json = text
        .trim_end_matches(['\r', '\n'])
        .strip_prefix(CONTROL_PREFIX)?;
    serde_json::from_str(json).ok()
}

/// Whether a stdout line is a control line, understood or not; those never
/// go to the log.
pub fn is_control(line: &[u8]) -> bool {
    line.starts_with(CONTROL_PREFIX.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_framing_matches_the_daemon() {
        // `rein-daemon`'s `host_update::desktop` tests write and read these
        // same lines.
        assert_eq!(
            decode(b"\x1erein-control {\"type\":\"prepare\",\"request_id\":\"r1\"}\n"),
            Some(ToShell::Prepare {
                request_id: "r1".into()
            })
        );
        assert_eq!(
            decode(b"\x1erein-control {\"type\":\"commit\",\"request_id\":\"r1\"}\r\n"),
            Some(ToShell::Commit {
                request_id: "r1".into()
            })
        );
        assert_eq!(
            decode(b"\x1erein-control {\"type\":\"ready\",\"port\":47800,\"journal_id\":\"jrn_abc\"}\n"),
            Some(ToShell::Ready {
                port: 47800,
                journal_id: Some("jrn_abc".into()),
            })
        );
        assert_eq!(
            decode(b"\x1erein-control {\"type\":\"ready\",\"port\":47800}\n"),
            Some(ToShell::Ready {
                port: 47800,
                journal_id: None,
            })
        );
        assert_eq!(decode(b"2026-12-06T10:00:00Z INFO reind ready"), None);
        assert!(!is_control(b"2026-12-06T10:00:00Z INFO reind ready"));
        assert!(is_control(b"\x1erein-control {\"type\":\"future\"}"));
        assert_eq!(decode(b"\x1erein-control {\"type\":\"future\"}"), None);

        assert_eq!(
            encode(&FromShell::Hello {
                version: CONTROL_VERSION,
                enabled: true,
                not_applied_version: Some("2.3.0".into()),
                available_version: Some("2.6.0".into()),
            }),
            b"{\"type\":\"hello\",\"version\":1,\"enabled\":true,\"not_applied_version\":\"2.3.0\",\"available_version\":\"2.6.0\"}\n"
        );
        assert_eq!(
            encode(&FromShell::Available {
                version: Some("2.6.0".into())
            }),
            b"{\"type\":\"available\",\"version\":\"2.6.0\"}\n"
        );
        assert_eq!(
            encode(&FromShell::Available { version: None }),
            b"{\"type\":\"available\",\"version\":null}\n"
        );
        assert_eq!(
            encode(&FromShell::Report {
                request_id: "r1".into(),
                state: Stage::Downloading { percent: Some(40) },
            }),
            b"{\"type\":\"report\",\"request_id\":\"r1\",\"state\":{\"stage\":\"downloading\",\"percent\":40}}\n"
        );
        assert_eq!(
            encode(&FromShell::Report {
                request_id: "r1".into(),
                state: Stage::Failed {
                    failure: Failure::NotApplied {
                        version: "2.3.0".into()
                    },
                    detail: None,
                },
            }),
            b"{\"type\":\"report\",\"request_id\":\"r1\",\"state\":{\"stage\":\"failed\",\"failure\":{\"kind\":\"not_applied\",\"version\":\"2.3.0\"},\"detail\":null}}\n"
        );
        assert_eq!(
            serde_json::to_value(Failure::dev_build()).unwrap(),
            serde_json::json!({ "kind": "unavailable", "blocked": "dev_build" })
        );
    }
}
