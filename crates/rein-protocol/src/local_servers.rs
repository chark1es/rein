//! Dev servers a thread started, and the preview tunnel that reaches them
//! from another device (ADR-158).
//!
//! The daemon lists the TCP ports that processes descended from a thread's
//! harness session and its terminals listen on, on loopback or on every
//! interface. A client follows a thread's list with
//! [`LocalServersRequest::Watch`]; the daemon pushes
//! [`crate::ServerFrame::LocalServersChanged`] while the list changes and
//! scans nothing while no connection watches.
//!
//! A client on another device opens a byte stream to one listed port with
//! [`LocalServersRequest::OpenTunnel`]. The bytes then travel as binary
//! [`crate::BinaryKind::TunnelData`] frames on the stream id the daemon
//! returned, inside the same end-to-end encrypted connection, with
//! [`crate::BinaryKind::TunnelAck`] frames granting credit both ways. The
//! daemon dials only `127.0.0.1` or `::1`, only on a port its discovery lists
//! for that thread, and only while the computer's **Preview tunnel** setting
//! is on and the device holds the `terminal` scope.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::ids::{TerminalId, ThreadId};

/// Bytes a tunnel may have in flight in one direction before the receiver
/// acknowledges them with a [`crate::BinaryKind::TunnelAck`] frame.
///
/// A sender that exceeds it has broken the protocol and the tunnel closes.
pub const TUNNEL_WINDOW: u64 = 256 * 1024;

/// Largest payload of one [`crate::BinaryKind::TunnelData`] frame.
///
/// Well under the secure transport's 512 KiB frame, so a tunnel never forces
/// a session to close on an oversized frame.
pub const TUNNEL_CHUNK: usize = 32 * 1024;

/// What started a listening server, inside its thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalServerSource {
    /// A process the thread's harness session started (a command the agent
    /// ran).
    Agent,
    /// A process started from one of the thread's terminals.
    Terminal {
        /// The terminal it runs under.
        terminal_id: TerminalId,
    },
}

/// One TCP port a thread's processes listen on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalServer {
    /// The port. A browser on the same computer opens `http://localhost:<port>`.
    pub port: u16,
    /// The server listens on every interface (`0.0.0.0` or `::`), not only on
    /// loopback.
    #[serde(default)]
    pub all_interfaces: bool,
    /// The listening process's executable name, when the system reports it
    /// (`node`, `python3`).
    #[serde(default)]
    pub process_name: Option<String>,
    /// The listening process.
    pub pid: u32,
    /// What started it.
    pub source: LocalServerSource,
}

/// Whether this computer looks for listening ports at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LocalServerDiscovery {
    /// Ports are listed.
    On,
    /// `REIN_PORT_DISCOVERY=0` is set in the daemon's environment.
    OffByEnvironment,
    /// The daemon cannot read listening ports on this operating system.
    Unsupported,
}

/// Whether this connection may open a tunnel to a listed port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TunnelAvailability {
    /// It may.
    Available,
    /// The computer's **Preview tunnel** setting is off.
    TurnedOff,
    /// This device was paired without the `terminal` permission.
    NotPermitted,
}

/// One thread's listening servers as one connection sees them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalServersView {
    /// The thread.
    pub thread_id: ThreadId,
    /// Its servers, by port.
    pub servers: Vec<LocalServer>,
    /// Whether ports are looked for.
    pub discovery: LocalServerDiscovery,
    /// Whether this connection may tunnel to them.
    pub tunnel: TunnelAvailability,
    /// Whether this connection may stop them with
    /// [`LocalServersRequest::Stop`] (ADR-203): the daemon understands it and
    /// the device holds the `terminal` scope. An older daemon omits it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub stoppable: bool,
}

/// The computer's preview tunnel setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PreviewTunnelSettings {
    /// Whether other devices may open a page served on this computer. On by
    /// default.
    pub enabled: bool,
}

/// Why a tunnel closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TunnelCloseReason {
    /// One side closed the connection.
    Closed,
    /// The computer's **Preview tunnel** setting was turned off.
    TurnedOff,
    /// The sender went past [`TUNNEL_WINDOW`] or sent a malformed frame.
    ProtocolError,
    /// Reading or writing the server's socket failed.
    Failed {
        /// The system's words.
        message: String,
    },
}

/// One local-servers or tunnel operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalServersRequest {
    /// Follow one thread's servers on this connection, alongside the other
    /// threads it follows; `None` stops following every thread.
    ///
    /// A connection follows a few threads at once: the one whose panel is
    /// open, and the threads whose forwarded pages are still in use. Watching
    /// a thread it already follows starts that thread's watch again.
    ///
    /// Answered with [`crate::ResponseBody::LocalServers`] (or
    /// [`crate::ResponseBody::Ack`] for `None`); changes arrive as
    /// [`crate::ServerFrame::LocalServersChanged`].
    Watch {
        /// The thread, or `None` to stop.
        #[serde(default)]
        thread_id: Option<ThreadId>,
        /// Nobody is looking (the app's window is hidden): the list is kept
        /// current at a slow pace instead of every couple of seconds, until
        /// the thread is watched again without it (ADR-205). Older daemons
        /// ignore it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        background: bool,
    },
    /// Stop following one thread's servers on this connection. Answered with
    /// [`crate::ResponseBody::Ack`], also for a thread it did not follow.
    Unwatch {
        /// The thread.
        thread_id: ThreadId,
    },
    /// Open a byte stream to a port the thread's list names.
    ///
    /// Answered with [`crate::ResponseBody::TunnelOpened`] once the daemon is
    /// connected to the server, so a dead port fails here and not later.
    OpenTunnel {
        /// The thread whose list names the port.
        thread_id: ThreadId,
        /// The port.
        port: u16,
    },
    /// Close a tunnel this connection opened.
    CloseTunnel {
        /// The stream id from `TunnelOpened`.
        stream_id: u32,
    },
    /// Read the preview tunnel setting.
    GetSettings,
    /// Turn the preview tunnel on or off. Off closes every open tunnel.
    SetTunnelEnabled {
        /// The new setting.
        enabled: bool,
    },
    /// Stop the server the thread's list names on this port (ADR-203). The
    /// daemon checks again that the thread owns it, never signals the
    /// harness or itself, and ends the server's process group: SIGTERM, then
    /// SIGKILL after 3 s (Windows: `taskkill /T`, then `/F`). Answered with
    /// [`crate::ResponseBody::Ack`] once it has gone, also when it was gone
    /// already. Sent only to a daemon whose view says `stoppable`.
    Stop {
        /// The thread whose list names the port.
        thread_id: ThreadId,
        /// The port.
        port: u16,
    },
}

impl LocalServersRequest {
    /// The pairing scope a remote device needs to send this request.
    ///
    /// Reading the list is a read of thread state. A tunnel is a TCP
    /// connection into the computer, so it needs what a terminal needs.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Terminal, View};
        match self {
            Self::Watch { .. } | Self::Unwatch { .. } | Self::GetSettings => View,
            // Stopping a server is what a terminal could do with `kill`.
            Self::OpenTunnel { .. } | Self::CloseTunnel { .. } | Self::Stop { .. } => Terminal,
            Self::SetTunnelEnabled { .. } => Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::PairScope;

    #[test]
    fn a_tunnel_needs_the_terminal_scope_and_the_setting_needs_admin() {
        let thread = || ThreadId::new("t1");
        assert_eq!(
            LocalServersRequest::Watch {
                thread_id: Some(thread()),
                background: false,
            }
            .required_scope(),
            PairScope::View
        );
        assert_eq!(
            LocalServersRequest::Unwatch {
                thread_id: thread()
            }
            .required_scope(),
            PairScope::View
        );
        assert_eq!(
            LocalServersRequest::OpenTunnel {
                thread_id: thread(),
                port: 5173
            }
            .required_scope(),
            PairScope::Terminal
        );
        assert_eq!(
            LocalServersRequest::CloseTunnel { stream_id: 1 }.required_scope(),
            PairScope::Terminal
        );
        assert_eq!(
            LocalServersRequest::SetTunnelEnabled { enabled: false }.required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            LocalServersRequest::Stop {
                thread_id: thread(),
                port: 5173
            }
            .required_scope(),
            PairScope::Terminal
        );
    }

    #[test]
    fn a_view_from_an_older_daemon_cannot_stop() {
        let json = serde_json::json!({
            "thread_id": "t1",
            "servers": [],
            "discovery": "on",
            "tunnel": "available"
        });
        let view: LocalServersView = serde_json::from_value(json).unwrap();
        assert!(!view.stoppable);
    }

    #[test]
    fn a_server_without_the_newer_fields_still_reads() {
        let json = serde_json::json!({
            "port": 5173,
            "pid": 42,
            "source": {"kind": "agent"}
        });
        let server: LocalServer = serde_json::from_value(json).unwrap();
        assert_eq!(server.port, 5173);
        assert!(!server.all_interfaces);
        assert_eq!(server.process_name, None);
    }

    // The window fits several chunks, and a chunk fits one secure frame.
    const _: () = assert!(TUNNEL_WINDOW >= 4 * TUNNEL_CHUNK as u64);
    const _: () = assert!(TUNNEL_CHUNK < 512 * 1024 - crate::BINARY_HEADER_LEN);
}
