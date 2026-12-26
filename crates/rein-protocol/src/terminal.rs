//! Terminal (PTY) wire types (ADR-007, T3 Code §4).
//!
//! A terminal is a daemon-owned PTY with a headless VT grid. JSON frames open,
//! attach, resize, acknowledge and close a terminal; PTY output and input travel
//! in binary frames using the header in [`crate::binary`].
//!
//! Sequence rules:
//! - every output chunk from one terminal carries a monotonically increasing
//!   `seq`, starting at 1;
//! - `Attach` returns a snapshot plus `start_seq`, the last sequence the snapshot
//!   already contains. A client discards chunks with `seq <= start_seq` and
//!   applies everything newer;
//! - a resync snapshot (sent as [`crate::BinaryKind::PtySnapshot`]) carries the
//!   sequence it replaces in its binary header, so it composes with the same
//!   rule. A viewer advertising `snapshot_parts` can also receive a large
//!   snapshot as consecutive [`crate::BinaryKind::PtySnapshotPart`]
//!   frames. Apply them together once complete. On attach `snapshot_follows`
//!   announces parts at `start_seq`, before any live output.
//!
//! Backpressure is per viewer: [`CREDIT_MAX_CHUNKS`] chunks and
//! [`CREDIT_MAX_BYTES`] bytes may be outstanding between the daemon and one
//! viewer at first, and more once its acks show a link that carries more
//! (ADR-258). A viewer that falls outside the window is resynced from a
//! snapshot rather than slowing the other viewers or the PTY.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{HostId, TerminalId, ThreadId};

/// Number of chunks a viewer may leave unacknowledged, until its acks earn it
/// a larger window.
pub const CREDIT_MAX_CHUNKS: u32 = 8;

/// Number of bytes a viewer may leave unacknowledged (64 KiB), until its acks
/// earn it a larger window.
pub const CREDIT_MAX_BYTES: u32 = 64 * 1024;

/// The state of one daemon-owned terminal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct TerminalInfo {
    /// Stable terminal id for this daemon process.
    pub terminal_id: TerminalId,
    /// Numeric id carried in the binary frame header for this terminal.
    #[ts(type = "number")]
    pub stream_id: u32,
    /// Owning thread, when the terminal was opened from one.
    pub thread_id: Option<ThreadId>,
    /// Host that runs the PTY.
    pub host: HostId,
    /// Working directory the shell started in.
    pub cwd: String,
    /// Executable that was spawned, for display in the pane header.
    pub shell: String,
    /// Effective column count (smallest attached viewer).
    pub cols: u16,
    /// Effective row count (smallest attached viewer).
    pub rows: u16,
    /// Whether the child process is still running.
    pub alive: bool,
    /// Number of viewers currently attached.
    pub viewers: u32,
    /// Exit status once the process ended.
    pub exit: Option<TerminalExit>,
}

/// A shell the daemon found on its host, offered when opening a terminal.
///
/// The daemon reports the host default first (with `default` set), then every
/// other shell it detected. A client opens one by passing `path` and `args` to
/// `TerminalOpen`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TerminalShell {
    /// Stable id for this entry on this host, such as `zsh` or `ubuntu-wsl`.
    pub id: String,
    /// Short display name, such as `zsh`, `PowerShell 7` or `Ubuntu (WSL)`.
    pub name: String,
    /// Executable to spawn.
    pub path: String,
    /// Arguments to pass to the executable.
    pub args: Vec<String>,
    /// Whether this is the shell `TerminalOpen` uses when `shell` is `None`.
    pub default: bool,
}

/// How a terminal process ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TerminalExit {
    /// Process exit code, or `-1` when it was killed by a signal.
    pub status: i32,
    /// Signal name on Unix, when the process was signalled.
    pub signal: Option<String>,
    /// When the process was reaped.
    pub at: DateTime<Utc>,
}

/// An ephemeral notice that a terminal exited.
///
/// Terminal exit is not part of the durable thread event log: a fresh client
/// learns the status from [`TerminalInfo::exit`] when it lists or attaches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TerminalExitNotice {
    /// Terminal that exited.
    pub terminal_id: TerminalId,
    /// Owning thread, when known.
    pub thread_id: Option<ThreadId>,
    /// Status and signal.
    pub exit: TerminalExit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_serialises_ids_transparently() {
        let info = TerminalInfo {
            terminal_id: TerminalId::new("term_1"),
            stream_id: 7,
            thread_id: Some(ThreadId::new("th_1")),
            host: HostId::new("host_atlas"),
            cwd: "/home/you/code/rein".into(),
            shell: "/bin/bash".into(),
            cols: 120,
            rows: 32,
            alive: true,
            viewers: 1,
            exit: None,
        };
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["terminal_id"], "term_1");
        assert_eq!(value["thread_id"], "th_1");
        assert_eq!(value["cols"], 120);
    }

    #[test]
    fn exit_notice_carries_a_status() {
        let notice = TerminalExitNotice {
            terminal_id: TerminalId::new("term_1"),
            thread_id: None,
            exit: TerminalExit {
                status: 1,
                signal: None,
                at: Utc::now(),
            },
        };
        let json = serde_json::to_string(&notice).unwrap();
        assert!(json.contains("\"status\":1"));
    }

    #[test]
    fn credit_window_matches_the_research() {
        assert_eq!(CREDIT_MAX_CHUNKS, 8);
        assert_eq!(CREDIT_MAX_BYTES, 65_536);
    }
}
