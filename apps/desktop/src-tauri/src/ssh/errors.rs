//! Turning what `ssh` printed into a reason the app can word (ADR-142).
//!
//! The app shows a kind, not `ssh`'s text: each kind has its own sentence and
//! next step in every language. The raw text travels along as `detail` for
//! the "Details" disclosure.

use serde::Serialize;

/// Why an SSH step failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// What was typed is not a destination rein passes to `ssh`.
    InvalidTarget,
    /// This computer was already added over SSH with that destination.
    AlreadyAdded,
    /// No computer added over SSH has that id (it was removed meanwhile).
    NotFound,
    /// No `ssh` program on this computer.
    SshMissing,
    /// The host's key is not known yet; the person may confirm it.
    HostKeyUnknown,
    /// The host's key differs from the one on record: never offered.
    HostKeyChanged,
    /// Signing in would need a password, a passphrase or a 2FA prompt.
    AuthNeeded,
    /// The name did not resolve.
    HostNotFound,
    /// Nothing answered, or it refused or timed out.
    Unreachable,
    /// The host runs something that is not a POSIX shell for `sh -s`, or
    /// the account may not run commands.
    ShellUnsupported,
    /// The host's OS or CPU has no rein release.
    Unsupported,
    /// No release could be fetched or verified on this computer.
    ReleaseUnavailable,
    /// Copying reind to the host failed, or its checksum did not match.
    InstallFailed,
    /// reind did not start on the host.
    StartFailed,
    /// The forward could not be opened or did not reach the daemon.
    ForwardFailed,
    /// The host's reind could not open a pairing.
    PairFailed,
    /// The reind on the host is older than the first release that pairs
    /// over SSH, and no newer one could be installed: the person updates it.
    ReindTooOld,
    /// The daemon on the host is running a turn, or does not say whether it
    /// is, so rein neither replaced its binary nor restarted it.
    DaemonBusy,
    /// The keys this desktop keeps for the computer (its SSH key ledger, or
    /// a key in the OS keychain) could not be read: nothing was changed, so
    /// a revoke is never skipped on a bad read. Trying again may work.
    KeysUnreadable,
    /// Pair again reached a rein with another key than the one this computer
    /// was added with: a different daemon answers there, and the keys paired
    /// with the first one could no longer be revoked through this row.
    DaemonChanged,
    /// Anything else; `detail` says what.
    Other,
}

/// A failed step, as the app receives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Failure {
    /// What went wrong, for the app's words.
    pub kind: FailureKind,
    /// `ssh`'s or reind's own text, trimmed, for Details.
    pub detail: String,
}

impl Failure {
    /// A failure with its detail.
    pub fn new(kind: FailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: trim_detail(&detail.into()),
        }
    }
}

/// The longest detail kept: enough for the last lines of `ssh -v`-free
/// output, never a whole log.
const MAX_DETAIL: usize = 2_000;

fn trim_detail(text: &str) -> String {
    let text = text.trim();
    if text.len() <= MAX_DETAIL {
        return text.to_owned();
    }
    let mut start = text.len() - MAX_DETAIL;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// Reads why `ssh` exited. Only exit status 255 is `ssh`'s own failure; any
/// other status came from the remote command, which the caller words.
pub fn classify(stderr: &str) -> FailureKind {
    let text = stderr.to_ascii_lowercase();
    if text.contains("remote host identification has changed")
        || (text.contains("host key for") && text.contains("has changed"))
    {
        FailureKind::HostKeyChanged
    } else if text.contains("host key verification failed")
        || (text.contains("no ") && text.contains("host key is known for"))
    {
        FailureKind::HostKeyUnknown
    } else if text.contains("permission denied")
        || text.contains("too many authentication failures")
        || text.contains("no more authentication methods")
    {
        FailureKind::AuthNeeded
    } else if text.contains("could not resolve hostname")
        || text.contains("name or service not known")
        || text.contains("nodename nor servname")
    {
        FailureKind::HostNotFound
    } else if text.contains("connection refused")
        || text.contains("connection timed out")
        || text.contains("operation timed out")
        || text.contains("no route to host")
        || text.contains("network is unreachable")
        || text.contains("connection closed by")
        || text.contains("connection reset")
    {
        FailureKind::Unreachable
    } else {
        FailureKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_messages_map_to_their_kinds() {
        let cases = [
            (
                "@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n",
                FailureKind::HostKeyChanged,
            ),
            (
                "No ED25519 host key is known for box and you have requested strict checking.\r\nHost key verification failed.\r\n",
                FailureKind::HostKeyUnknown,
            ),
            (
                "me@box: Permission denied (publickey,password).\r\n",
                FailureKind::AuthNeeded,
            ),
            (
                "ssh: Could not resolve hostname nowhere: Name or service not known\r\n",
                FailureKind::HostNotFound,
            ),
            (
                "ssh: connect to host box port 22: Connection refused\r\n",
                FailureKind::Unreachable,
            ),
            (
                "ssh: connect to host box port 22: Operation timed out\r\n",
                FailureKind::Unreachable,
            ),
            ("something new\n", FailureKind::Other),
        ];
        for (stderr, kind) in cases {
            assert_eq!(classify(stderr), kind, "{stderr}");
        }
    }

    #[test]
    fn details_are_trimmed_to_their_end() {
        let long = format!("{}tail", "é".repeat(MAX_DETAIL));
        let failure = Failure::new(FailureKind::Other, long);
        assert!(failure.detail.starts_with('…'));
        assert!(failure.detail.ends_with("tail"));
        assert!(failure.detail.len() <= MAX_DETAIL + '…'.len_utf8());
    }
}
