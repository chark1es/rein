//! Client-facing types for the rein-connect relay (ADR-010, ADR-011, ADR-018).
//!
//! These types are the JSON contract between the desktop, mobile and web
//! clients and `rein-connect`. The daemon also speaks them for pairing and for
//! its relay control channel. They live in `rein-protocol` for the same reason
//! every other wire type does (ADR-002): one definition, generated TypeScript.
//!
//! # Relay framing
//!
//! The relay is deliberately dumb. A [`RelayFrame`] carries an opaque payload
//! for one Noise session; connect routes it by `conn_id` and never inspects it
//! (ADR-010). Only [`RelayFrameKind::Open`], [`RelayFrameKind::Activity`] and
//! the guest control frames ([`RelayFrameKind::GuestHttp`],
//! [`RelayFrameKind::GuestHttpChunk`], [`RelayFrameKind::GuestHttpAdmit`],
//! [`RelayFrameKind::GuestHttpCancel`], [`RelayFrameKind::Hello`]) have a
//! payload the relay parses; everything else is opaque. An `Activity` payload
//! is read only to gate it (a daemon may publish, a phone may not) and to hand
//! the transition to Connect's alert service.
//!
//! Payload bytes travel as base64 in JSON because control frames and data
//! frames share one WebSocket. A peer that adds `binary=1`
//! ([`RELAY_BINARY_QUERY`]) to its `/relay` URL also reads `data` frames as
//! binary WebSocket messages ([`RelayFrame::encode_binary`]), and sends its
//! own that way once the relay has sent it one, so a current relay never
//! pays the base64 and JSON on the bulk of the traffic. The relay keeps every
//! other frame in JSON and writes each peer in the form that peer asked for,
//! so an older peer on either end still gets JSON (ADR-211).
//!
//! # Liveness, errors and restarts (ADR-089)
//!
//! - The relay sends a WebSocket ping every [`RELAY_PING_INTERVAL_SECS`] and
//!   drops a socket it has heard nothing from (no frame of any kind, pongs
//!   included) for [`RELAY_IDLE_TIMEOUT_SECS`].
//! - A [`RelayServerEvent::Error`] that carries a `conn_id` ends that session.
//!   An `open` the relay refuses is always answered this way, so a client fails
//!   the relay path at once; `daemon_offline` and `daemon_missing` mean the
//!   machine is not reachable through the relay right now.
//! - A data frame the relay cannot queue for a slow peer is dropped without an
//!   error; the Noise session layer retransmits. A session ends only when one
//!   end is gone or closes it.
//! - A relay that is restarting closes every socket with close code
//!   [`RELAY_RESTART_CLOSE_CODE`] and reason [`RELAY_RESTART_CLOSE_REASON`].
//!   A peer reconnects after a random 0–3 s delay and does not count the close
//!   as a failure.

use std::collections::BTreeMap;

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Base64 (URL-safe, no padding) for opaque byte payloads.
pub mod relay_base64 {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serialises bytes as URL-safe base64 without padding.
    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Deserialises URL-safe base64 without padding into bytes.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let value = String::deserialize(deserializer)?;
        URL_SAFE_NO_PAD
            .decode(value.as_bytes())
            .map_err(serde::de::Error::custom)
    }
}

/// Which relay frame this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RelayFrameKind {
    /// Ask the relay to route a new session to a machine. The payload is a
    /// JSON [`RelayOpen`] naming the machine.
    Open,
    /// Opaque Noise bytes for an established session.
    Data,
    /// One guest HTTP exchange forwarded to the daemon (ADR-044).
    ///
    /// The payload is a JSON [`GuestHttpRequest`] from the relay to the
    /// daemon, or a [`GuestHttpResponse`] back. Unlike `Data`, the relay reads
    /// the envelope enough to correlate the answer with the waiting browser
    /// request; it still never stores or logs a body.
    GuestHttp,
    /// One slice of a guest HTTP body (ADR-044).
    ///
    /// Large uploads and attachment downloads are split into frames so no
    /// single WebSocket message approaches the transport's frame limit. The
    /// payload is a JSON [`GuestHttpChunk`].
    GuestHttpChunk,
    /// One alertable thread transition from a daemon (ADR-051).
    ///
    /// Only a daemon may send it, and the payload is the fixed
    /// [`crate::AgentActivity`] shape: thread id, title, project name, state
    /// and time. Connect reads it to decide whether a phone should be woken;
    /// it never carries message text, tool output, paths or credentials.
    Activity,
    /// The daemon's go-ahead for a chunked guest body (ADR-044).
    ///
    /// The daemon checks the link, the browser binding and the pending budget
    /// before any body bytes arrive. Its payload is a JSON
    /// [`GuestHttpAdmission`]; a refusal arrives as a [`GuestHttpResponse`]
    /// instead, so no upload frame is ever sent for a rejected exchange.
    GuestHttpAdmit,
    /// Connect gave up on an exchange it never admitted (ADR-044).
    ///
    /// The payload is a JSON [`GuestHttpAdmission`] naming the exchange. It
    /// tells a daemon that was still deciding, or had already admitted an
    /// upload whose body Connect will never send, to drop that upload and the
    /// slot it holds instead of pinning it until its idle timeout.
    GuestHttpCancel,
    /// What a peer understands, sent once when its relay socket opens.
    ///
    /// Only a daemon sends this. The payload is a JSON [`RelayHello`]. A relay
    /// uses it to choose a protocol an older peer still speaks instead of
    /// inferring support from a timeout.
    Hello,
    /// Tear the session down. The payload is optional and opaque to the relay.
    Close,
    /// Round-trip probe. The relay echoes it back to the sender.
    Ping,
}

/// One HTTP request from an unauthenticated guest, carried over the relay.
///
/// The path is relative to the daemon's guest router (`/guest/<token>/...`).
/// The guest token in it is the only credential; the daemon hashes and checks
/// it, so the relay cannot mint access by forwarding a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GuestHttpRequest {
    /// Correlates the response. Chosen by the relay.
    pub request_id: String,
    /// HTTP method: `GET` or `POST`.
    pub method: String,
    /// Path and query, beginning with `/guest/<token>/`.
    pub path: String,
    /// The public path the browser used, when the relay fronts the daemon.
    ///
    /// The daemon scopes the binding cookie to this path instead of its own
    /// internal one, so a relay-prefixed link works in the browser.
    #[serde(default)]
    pub public_prefix: Option<String>,
    /// Whether the body follows in [`GuestHttpChunk`] frames.
    #[serde(default)]
    pub chunked: bool,
    /// Request headers worth forwarding.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Request body. Empty when `chunked` is set.
    #[serde(with = "relay_base64")]
    #[ts(type = "string")]
    pub body: Vec<u8>,
}

/// The daemon's answer to one [`GuestHttpRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GuestHttpResponse {
    /// The request this answers.
    pub request_id: String,
    /// HTTP status code.
    pub status: u16,
    /// Whether the body follows in [`GuestHttpChunk`] frames.
    #[serde(default)]
    pub chunked: bool,
    /// Response headers worth returning.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Response body. Empty when `chunked` is set.
    #[serde(with = "relay_base64")]
    #[ts(type = "string")]
    pub body: Vec<u8>,
    /// The daemon's `Set-Cookie`, when this answer binds a guest browser.
    ///
    /// It travels in its own field rather than as a header so the relay can
    /// name it explicitly: only Connect may turn it into a browser response,
    /// and only after it has checked every attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_cookie: Option<String>,
}

/// The feature name a daemon advertises when it sends
/// [`RelayFrameKind::GuestHttpAdmit`] before a guest upload body.
pub const RELAY_FEATURE_GUEST_ADMISSION: &str = "guest_http_admission";

/// The feature name a daemon advertises when it admits a device rein-connect
/// vouches for through the account (`ConnectDevice::account_trusted`,
/// ADR-097). A relay links the account's devices to a machine, and marks
/// them trusted, only once its daemon has said this; a daemon that has not
/// keeps the pairing and its code comparison.
pub const RELAY_FEATURE_ACCOUNT_LINKS: &str = "account_links";

/// What a peer understands, sent on its relay hello.
///
/// Features are opt-in names rather than a version number: a relay keeps
/// working with a peer that does not name a feature, and only the path that
/// needs it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RelayHello {
    /// Feature names the peer implements. Unknown names are ignored.
    #[serde(default)]
    pub features: Vec<String>,
}

/// The daemon's go-ahead for one chunked guest body.
///
/// A refusal is a [`GuestHttpResponse`] with the reason, so a link, a binding
/// or a full pending budget never costs the browser an upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GuestHttpAdmission {
    /// The exchange whose body may now be sent.
    pub request_id: String,
}

/// One slice of a guest HTTP body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GuestHttpChunk {
    /// The exchange this slice belongs to.
    pub request_id: String,
    /// Zero-based slice number, in order.
    #[ts(type = "number")]
    pub seq: u64,
    /// True on the last slice.
    pub last: bool,
    /// Raw bytes of the body.
    #[serde(with = "relay_base64")]
    #[ts(type = "string")]
    pub body: Vec<u8>,
}

/// The `/relay` query parameter (`binary=1`) a peer adds when it reads
/// binary data frames (ADR-211). An older relay ignores it.
pub const RELAY_BINARY_QUERY: &str = "binary";

/// First byte of a binary relay data frame: the frame kind, `data`. Other
/// values are reserved; a relay refuses them.
pub const RELAY_BINARY_DATA: u8 = 1;

/// Why a binary relay message could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayBinaryError {
    /// Shorter than its own header.
    Truncated,
    /// A kind other than `data`.
    UnknownKind,
    /// An empty or over-long `conn_id`, or one that is not UTF-8.
    BadConnId,
}

impl RelayBinaryError {
    /// A stable description for the relay's `invalid_frame` error.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Truncated => "binary relay frame is shorter than its header",
            Self::UnknownKind => "binary relay frames carry only data",
            Self::BadConnId => "binary relay frame has a bad conn_id",
        }
    }
}

/// A single relay frame.
///
/// `conn_id` is chosen by the client, must be unique among the device's live
/// sessions and at most [`RELAY_MAX_CONN_ID_BYTES`] long (a longer one is
/// refused with `conn_id_too_long`). The relay uses it as the routing key and
/// writes no payload to disk or logs (ADR-010).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RelayFrame {
    /// Routing key for one client/daemon session.
    pub conn_id: String,
    /// Frame kind.
    pub kind: RelayFrameKind,
    /// Opaque bytes (base64 in JSON). Parsed only for [`RelayFrameKind::Open`].
    #[serde(with = "relay_base64")]
    #[ts(type = "string")]
    pub payload: Vec<u8>,
}

impl RelayFrame {
    /// Builds a frame carrying opaque bytes.
    pub fn data(conn_id: impl Into<String>, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            conn_id: conn_id.into(),
            kind: RelayFrameKind::Data,
            payload: payload.into(),
        }
    }

    /// Encodes a `data` frame as one binary WebSocket message (ADR-211):
    ///
    /// ```text
    /// offset  size  field
    /// 0       1     kind (1 = data)
    /// 1       1     conn_id length n (1..=128)
    /// 2       n     conn_id, UTF-8
    /// 2+n     ..    payload (one opaque Noise packet)
    /// ```
    ///
    /// `None` for any other kind, or a `conn_id` that cannot be written: those
    /// go as JSON.
    pub fn encode_binary(&self) -> Option<Vec<u8>> {
        let id = self.conn_id.as_bytes();
        if self.kind != RelayFrameKind::Data || id.is_empty() || id.len() > RELAY_MAX_CONN_ID_BYTES
        {
            return None;
        }
        let mut out = Vec::with_capacity(2 + id.len() + self.payload.len());
        out.push(RELAY_BINARY_DATA);
        out.push(id.len() as u8);
        out.extend_from_slice(id);
        out.extend_from_slice(&self.payload);
        Some(out)
    }

    /// Reads one binary relay message written by [`Self::encode_binary`].
    pub fn decode_binary(bytes: &[u8]) -> Result<Self, RelayBinaryError> {
        let [kind, len, rest @ ..] = bytes else {
            return Err(RelayBinaryError::Truncated);
        };
        if *kind != RELAY_BINARY_DATA {
            return Err(RelayBinaryError::UnknownKind);
        }
        let len = usize::from(*len);
        if len == 0 || len > RELAY_MAX_CONN_ID_BYTES {
            return Err(RelayBinaryError::BadConnId);
        }
        if rest.len() < len {
            return Err(RelayBinaryError::Truncated);
        }
        let (id, payload) = rest.split_at(len);
        let conn_id = std::str::from_utf8(id).map_err(|_| RelayBinaryError::BadConnId)?;
        Ok(Self {
            conn_id: conn_id.to_owned(),
            kind: RelayFrameKind::Data,
            payload: payload.to_vec(),
        })
    }

    /// Builds a close frame with no payload.
    pub fn close(conn_id: impl Into<String>) -> Self {
        Self {
            conn_id: conn_id.into(),
            kind: RelayFrameKind::Close,
            payload: Vec::new(),
        }
    }

    /// Builds an open frame for `machine_id` on the default client route.
    pub fn open(conn_id: impl Into<String>, machine_id: impl Into<String>) -> Self {
        Self::open_service(conn_id, machine_id, RelayService::Secure)
    }

    /// Builds an open frame for `machine_id` on `service`.
    ///
    /// A daemon-to-daemon MCP session must use [`RelayService::SecureMcp`] so
    /// the target daemon routes it to `/secure-mcp` and never to the client
    /// `/secure` route.
    pub fn open_service(
        conn_id: impl Into<String>,
        machine_id: impl Into<String>,
        service: RelayService,
    ) -> Self {
        let payload = serde_json::to_vec(&RelayOpen {
            machine_id: machine_id.into(),
            device_id: None,
            service,
        })
        .expect("RelayOpen is always serialisable");
        Self {
            conn_id: conn_id.into(),
            kind: RelayFrameKind::Open,
            payload,
        }
    }
}

/// WebSocket close code a restarting relay sends: 1012, "service restart".
pub const RELAY_RESTART_CLOSE_CODE: u16 = 1012;

/// Close reason that goes with [`RELAY_RESTART_CLOSE_CODE`].
pub const RELAY_RESTART_CLOSE_REASON: &str = "relay_restarting";

/// The longest `conn_id` a relay accepts on any frame.
pub const RELAY_MAX_CONN_ID_BYTES: usize = 128;

/// How often the relay pings each socket.
pub const RELAY_PING_INTERVAL_SECS: u64 = 15;

/// How long a socket may stay silent before the relay drops it.
pub const RELAY_IDLE_TIMEOUT_SECS: u64 = 45;

/// Which route an opened relay session is for.
///
/// The relay forwards the value unchanged; the target daemon chooses the
/// listener. `Secure` is the original client protocol route. `SecureMcp` is
/// the peer-only MCP tunnel route, which refuses user device keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RelayService {
    /// The client `/secure` route.
    #[default]
    Secure,
    /// The peer-only `/secure-mcp` route.
    SecureMcp,
}

impl RelayService {
    /// Stable spelling used in audits and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secure => "secure",
            Self::SecureMcp => "secure_mcp",
        }
    }
}

/// The payload of a [`RelayFrameKind::Open`] frame.
///
/// A client sends `machine_id` and the service route; the relay fills
/// `device_id` from the authenticated socket before forwarding the open to the
/// daemon, so a client can never impersonate another device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RelayOpen {
    /// Machine the session targets.
    pub machine_id: String,
    /// Device opening the session. Set by the relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// Route the session must reach. Defaults to `secure` for older clients.
    #[serde(default)]
    pub service: RelayService,
}

/// Events the relay sends to a connected device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayServerEvent {
    /// A routed frame, either from a peer or from the relay itself.
    Frame {
        /// The frame.
        frame: RelayFrame,
    },
    /// Machine presence changed. Broadcast to every device of the owner.
    Presence {
        /// Presence details.
        presence: PresenceUpdate,
    },
    /// A device was paired with this machine. Sent to the daemon.
    DevicePaired {
        /// Machine id.
        machine_id: String,
        /// The newly paired device, including its Noise static public key.
        device: ConnectDevice,
    },
    /// A device was revoked. Sent to every daemon the device was paired with.
    DeviceRevoked {
        /// Machine id.
        machine_id: String,
        /// Revoked device id.
        device_id: String,
    },
    /// The complete paired-device list, sent to a daemon when it connects.
    Snapshot {
        /// Machine id.
        machine_id: String,
        /// Every live paired device.
        devices: Vec<ConnectDevice>,
    },
    /// Something the account syncs between machines changed on rein-connect
    /// (ADR-135): another machine pushed, or the account's sync switch
    /// moved. Sent only to the owner's daemons, never to the one that made
    /// the change. The daemon pulls at once; older daemons ignore it and
    /// still pull on their own timer.
    SyncChanged {
        /// What changed.
        kind: LibrarySyncKind,
        /// The account's cursor for that kind after the change, when there
        /// is one. A daemon already at or past it has nothing to pull.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        seq: Option<String>,
        /// The account's "Sync skills and MCP servers" switch, when this
        /// notice is about it moving. Off, the daemon builds and sends
        /// nothing from then on; on, it pulls at once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        library_sync: Option<bool>,
        /// The switch's revision with `library_sync`: it grows with every
        /// write of the switch, so a notice older than what a daemon already
        /// knows (two notices can arrive out of order) is ignored.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        revision: Option<i64>,
    },
    /// A machine of the account was renamed (ADR-141). Broadcast to every
    /// device of the owner, its own daemon included, which takes the name if
    /// a person renamed it through rein-connect. Older daemons and apps
    /// ignore it and read the name with the machine list.
    MachineRenamed {
        /// The machine and its new name.
        renamed: MachineRenamed,
    },
    /// A relay-level error, scoped to a session when `conn_id` is present.
    ///
    /// An error with a `conn_id` ends that session; one without is
    /// informational. A refused `open` always names its `conn_id`.
    Error {
        /// Session the error refers to, when applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conn_id: Option<String>,
        /// The error body.
        error: ConnectErrorBody,
    },
}

/// What a [`RelayServerEvent::SyncChanged`] is about: one library the
/// account's "Sync skills and MCP servers" switch covers (ADR-135), or the
/// vault (ADR-248), which has its own switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LibrarySyncKind {
    /// The skills registry.
    Skills,
    /// MCP servers.
    Mcp,
    /// The end-to-end-encrypted vault (memory, projects, instructions;
    /// ADR-248). A notice with `library_sync` set is about the vault switch
    /// (`users.vault_sync`), not the library switch. Older daemons cannot
    /// read the kind and ignore the notice.
    Vault,
}

impl LibrarySyncKind {
    /// Every kind the library switch covers, for a change of that switch.
    /// The vault is not one: it has its own switch.
    pub const ALL: [Self; 2] = [Self::Skills, Self::Mcp];
}

/// The error code connect answers a library sync with while the account's
/// sync switch is off, or moved since the daemon read it (ADR-135).
pub const LIBRARY_SYNC_OFF: &str = "library_sync_off";

/// The header a daemon's skill push carries: the switch revision it read
/// as on right before sending (ADR-135). rein-connect refuses the push
/// before reading its body unless the switch is on at exactly that
/// revision, and stores nothing from it once the switch moved.
pub const LIBRARY_SYNC_REVISION_HEADER: &str = "x-rein-library-sync-revision";

/// The fixed error envelope every connect endpoint returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConnectErrorBody {
    /// Stable machine-readable code, e.g. `pairing_expired`.
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// What the caller can do about it.
    pub hint: Option<String>,
}

impl ConnectErrorBody {
    /// Builds an error body.
    pub fn new(code: impl Into<String>, message: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint,
        }
    }
}

/// What kind of client a device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectDeviceKind {
    /// A daemon, one per machine (or per WSL distribution).
    Daemon,
    /// The Tauri desktop application.
    Desktop,
    /// The Tauri mobile application.
    Mobile,
    /// The browser build.
    Web,
}

impl ConnectDeviceKind {
    /// The database/wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
            Self::Web => "web",
        }
    }

    /// Parses a stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "daemon" => Some(Self::Daemon),
            "desktop" => Some(Self::Desktop),
            "mobile" => Some(Self::Mobile),
            "web" => Some(Self::Web),
            _ => None,
        }
    }
}

/// A paired device as the API exposes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConnectDevice {
    /// Device id (UUID v7).
    pub id: String,
    /// Device kind.
    pub kind: ConnectDeviceKind,
    /// Human display name.
    pub name: String,
    /// Machine this device belongs to: the daemon's machine, or the machine a
    /// client is paired with.
    pub machine_id: Option<String>,
    /// Ed25519 proof-of-possession key, base64url.
    pub proof_public_key: String,
    /// X25519 Noise static public key, base64url. Required for daemons and for
    /// clients that want the relay fallback.
    pub noise_static_public_key: Option<String>,
    /// Free-form platform label (`linux`, `macos`, `windows`, `ios`, `android`,
    /// `web`).
    pub platform: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last relay connection, if any.
    pub last_seen: Option<DateTime<Utc>>,
    /// Revocation time, if revoked.
    pub revoked_at: Option<DateTime<Utc>>,
    /// Scopes the device was paired with on this machine. An empty list is a
    /// record without recorded authority, which the daemon reads as `view`
    /// only: missing authorisation is never widened.
    #[serde(default)]
    pub scopes: Vec<PairScope>,
    /// The link is vouched for by the account (ADR-097): the device is signed
    /// in to the same rein-connect account as the machine, so the daemon
    /// admits it without a code comparison. Absent (false) from relays older
    /// than account links, whose links still wait for the code.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub account_trusted: bool,
    /// When the account link stops vouching for the device unless
    /// rein-connect lists it again (ADR-097): the latest expiry among the
    /// device's live sessions. Set only on account links. A daemon treats the
    /// link as void after it, on its own clock, whether or not it hears from
    /// the relay. Absent from older relays and on pairings, which do not
    /// lapse this way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub link_expires_at: Option<DateTime<Utc>>,
    /// The computer this client app runs on (ADR-100): set on a desktop app
    /// that approved its own computer's sign-in (ADR-096), so device lists
    /// show the app and that computer's daemon as one computer. It grants
    /// nothing. Absent from older relays and on every other device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host_machine_id: Option<String>,
}

/// A user account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConnectUser {
    /// User id (UUID v7).
    pub id: String,
    /// Primary email, when the provider released one.
    pub email: Option<String>,
    /// Display name.
    pub display_name: Option<String>,
    /// Avatar URL.
    pub avatar_url: Option<String>,
}

/// rein-issued session tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConnectSessionTokens {
    /// Short-lived EdDSA access token, bound to the device key by DPoP-style
    /// proof on every request.
    pub access_token: String,
    /// Rotating refresh token. Persist the successor before using it: reuse
    /// outside the grace window revokes the family (ADR-011).
    pub refresh_token: String,
    /// Access-token lifetime in seconds.
    pub expires_in: i64,
    /// Always `Bearer`.
    pub token_type: String,
}

/// Response to `GET /v1/me`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConnectMeResponse {
    /// The signed-in user.
    pub user: ConnectUser,
    /// The caller's devices. A device still waiting for approval (ADR-121)
    /// gets only itself.
    pub devices: Vec<ConnectDevice>,
    /// Devices of the account waiting for approval (ADR-121), with their
    /// codes. An app already in gets all of them; a waiting device gets only
    /// its own; a computer that is already in gets none. Absent from older relays.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<DeviceApproval>>", optional)]
    pub waiting: Vec<DeviceApproval>,
    /// Ids (no codes) of the account's devices still waiting for approval
    /// (ADR-121), for every caller that is already in, so a computer can
    /// leave them out of what it trusts: MCP sync never seals a secret to a
    /// device nobody approved (ADR-136). Absent from older relays.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<String>>", optional)]
    pub pending_approval: Vec<String>,
    /// Whether the account asks for new devices to be approved by an
    /// existing one (ADR-121). Absent (false) from older relays.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub require_device_approval: bool,
    /// The account's "Sync skills and MCP servers" switch (ADR-135), on by
    /// default. Its presence is how a relay says it has the switch: one
    /// that predates it leaves it out, always syncs, and cannot store a
    /// change, so an app offers the switch only when it is here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub library_sync: Option<bool>,
    /// The switch's revision: it grows with every write, so an app that
    /// already saw a newer one ignores this answer (ADR-135).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub library_sync_revision: Option<i64>,
}

/// A device waiting for another device of the account to approve it
/// (ADR-121).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceApproval {
    /// The waiting device.
    pub device_id: String,
    /// The code both screens show, so the person can tell which device it
    /// is. Not a secret.
    pub code: String,
    /// When the request lapses and the device is removed.
    #[ts(type = "string")]
    pub expires_at: DateTime<Utc>,
}

/// `PUT /v1/account/settings` (ADR-121).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountSettingsRequest {
    /// Ask for new devices to be approved by an existing one.
    pub require_device_approval: bool,
}

/// `PUT /v1/me/library-sync` (ADR-135): the account's "Sync skills and MCP
/// servers" switch, on its own, so writing it can never touch another
/// account setting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LibrarySyncRequest {
    /// Sync skills and MCP servers between the account's machines.
    pub library_sync: bool,
}

/// The switch as rein-connect has it: what `PUT /v1/me/library-sync`
/// stored, or what `GET /v1/me/library-sync` reads (a daemon asks right
/// before every push). Only a relay that has the switch answers with this
/// body, so the app treats a write as confirmed only when it reads it back
/// here. A skill pull answer names the switch it was served under in the
/// same shape ([`crate::SkillSyncPullResponse::library_sync`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LibrarySyncResponse {
    /// The switch as rein-connect now has it.
    pub library_sync: bool,
    /// Grows with every write of the switch (ADR-135). A daemon's push
    /// carries it ([`LIBRARY_SYNC_REVISION_HEADER`]); an app ignores an
    /// answer older than one it already has.
    #[serde(default)]
    #[ts(type = "number")]
    pub revision: i64,
}

/// Whether a machine host is the primary OS or a WSL distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MachineHostKind {
    /// The machine's own operating system.
    Host,
    /// A WSL distribution reached through the Windows host's daemon.
    Wsl,
}

/// One addressable host on a machine (ADR-019).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineHost {
    /// Host id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Host kind.
    pub kind: MachineHostKind,
    /// WSL distribution name, when `kind = wsl`.
    pub distro: Option<String>,
    /// Whether the account owner left this host switched on (ADR-057).
    ///
    /// A disabled host drops out of host menus and pickers, refuses relay
    /// sessions when it is the machine's main host, sends no phone alerts and
    /// is skipped by peer discovery. A Connect server older than the switch
    /// does not send the field, so a missing value reads as enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Body of `PUT /v1/machines/:id/hosts/:host_id/enabled` (ADR-057).
///
/// The switch is account-wide: every signed-in device of the owner sees the
/// same answer, because Connect stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineHostEnabledUpdate {
    /// The new state.
    pub enabled: bool,
}

/// Body of `PUT /v1/machines/:id/name` (ADR-141).
///
/// The machine's daemon sends it after a person renamed the computer through
/// it; any app signed in to the account sends it for a computer that is out of
/// reach, and the daemon takes the name when it next connects. `None` (or a
/// blank name) names the machine after its daemon's own host again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineRenameRequest {
    /// The new name, under [`crate::normalize_computer_name`]'s rules.
    #[serde(default)]
    pub name: Option<String>,
}

/// Answer to `PUT /v1/machines/:id/name`, and the body of
/// [`RelayServerEvent::MachineRenamed`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineRenamed {
    /// The machine.
    pub machine_id: String,
    /// Its name now.
    pub name: String,
}

/// One host a daemon reports for its machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineHostInput {
    /// Display name.
    pub name: String,
    /// Host kind.
    pub kind: MachineHostKind,
    /// WSL distribution name, when `kind = wsl`.
    pub distro: Option<String>,
}

/// Body of `PUT /v1/machines/:id/hosts`.
///
/// A daemon replaces the full list on each report: WSL distributions come and
/// go, and a merge would leave stale hosts behind (ADR-019).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineHostsUpdate {
    /// Complete host list for the machine.
    pub hosts: Vec<MachineHostInput>,
}

/// A machine and its live presence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineSummary {
    /// Machine id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Whether the daemon currently has a relay connection.
    pub online: bool,
    /// Last daemon activity.
    pub last_seen: Option<DateTime<Utc>>,
    /// When the relay last heard from the daemon's socket (any frame, ping or
    /// pong). For an offline machine this is when it went quiet, so a client
    /// can say "offline since 14:02". Absent from older relays and for a
    /// machine whose daemon never connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_seen_at: Option<DateTime<Utc>>,
    /// When the daemon's current relay connection opened. Present only while
    /// the machine is online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub online_since: Option<DateTime<Utc>>,
    /// The daemon device that owns this machine.
    pub daemon_device_id: Option<String>,
    /// Addressable hosts, including WSL distributions.
    pub hosts: Vec<MachineHost>,
    /// Advertised connection candidates (LAN, tailnet, relay), most preferred
    /// first. A client probes them in this order after the relay tells it the
    /// machine is online.
    #[serde(default)]
    pub addresses: Vec<String>,
    /// The asking device reaches this machine through its account (ADR-097):
    /// rein-connect linked them because both are signed in to it, so the
    /// client uses the daemon key rein-connect publishes with no code
    /// comparison. Absent (false) from older relays and for machines the
    /// device is not linked to.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub account_trusted: bool,
}

impl MachineSummary {
    /// The machine's main host: the daemon's own host.
    ///
    /// That is the first `kind = host` entry. A daemon that runs inside WSL
    /// reports itself as a distribution, so its first entry is its own.
    pub fn main_host(&self) -> Option<&MachineHost> {
        self.hosts
            .iter()
            .find(|host| host.kind == MachineHostKind::Host)
            .or_else(|| self.hosts.first())
    }

    /// Whether the machine's main host is switched on.
    ///
    /// A machine whose main host is disabled cannot be connected to, does not
    /// alert and is not a peer (ADR-057). Its WSL distributions have their own
    /// switches and do not decide this.
    pub fn main_host_enabled(&self) -> bool {
        self.main_host().is_none_or(|host| host.enabled)
    }
}

/// Body of `PUT /v1/machines/:id/addresses`.
///
/// The daemon replaces the full list on each report: a laptop changes networks
/// and a tailnet address appears or disappears, so a merge would leave stale
/// candidates that clients keep probing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineAddressesUpdate {
    /// Complete address list for the machine, preferred first.
    pub addresses: Vec<String>,
}

/// Body of `POST /v1/audit`.
///
/// The daemon writes the entry locally first and mirrors it here when the relay
/// is reachable. Metadata must never contain prompts, payloads or secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AuditIngestRequest {
    /// Action name, e.g. `thread.created`.
    pub action: String,
    /// Target type, e.g. `thread`.
    pub target_type: Option<String>,
    /// Target id.
    pub target_id: Option<String>,
    /// Extra structured metadata. Never contains payloads or secrets.
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// When it happened; the relay uses its own clock when absent.
    pub at: Option<DateTime<Utc>>,
}

/// A presence change broadcast to the owner's devices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PresenceUpdate {
    /// Machine whose presence changed.
    pub machine_id: String,
    /// Online or offline.
    pub online: bool,
    /// When the daemon was last seen.
    pub last_seen: Option<DateTime<Utc>>,
    /// When the relay last heard from the daemon's socket. On an offline
    /// update this is the last frame before the socket went quiet or closed,
    /// not the moment the relay noticed. Absent from older relays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_seen_at: Option<DateTime<Utc>>,
    /// When the daemon's current relay connection opened. Present only on an
    /// online update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub online_since: Option<DateTime<Utc>>,
}

/// What a paired device may do on a machine.
///
/// A pairing grants a set of scopes, connect records them next to the
/// device-machine link, signs them into the device's access token, and relays
/// them to the daemon, which enforces them per request. `view` is always held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PairScope {
    /// Read threads, diffs, usage and status. Always granted.
    View,
    /// Start and message threads, answer approvals and control runs.
    Approve,
    /// Attach to and type into terminals.
    Terminal,
    /// Browse, read and edit workspace files.
    Files,
    /// Change configuration: MCP, skills, proxy, forge accounts and policy.
    Admin,
}

impl PairScope {
    /// Every scope a paired device can hold.
    ///
    /// A guest link is not one of them: it has no device identity and carries
    /// its own token (ADR-044), so pairing never grants guest access.
    pub const ALL: [Self; 5] = [
        Self::View,
        Self::Approve,
        Self::Terminal,
        Self::Files,
        Self::Admin,
    ];

    /// The set a device gets when nobody narrows it: every scope (ADR-289).
    ///
    /// `terminal` and `approve` already run commands as the user the daemon
    /// runs as, so holding `admin` back would not be a real boundary. A
    /// device that should do less is paired with fewer scopes.
    pub const DEFAULT: [Self; 5] = Self::ALL;

    /// What a direct pairing gets when the scopes chosen for it are unknown:
    /// an operator's `REIN_PAIRING_PSK`, or a pairing file that records none.
    /// An unknown grant is never read as the full one.
    pub const MINIMAL: [Self; 2] = [Self::View, Self::Approve];

    /// The database/wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Approve => "approve",
            Self::Terminal => "terminal",
            Self::Files => "files",
            Self::Admin => "admin",
        }
    }

    /// Parses a stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == value)
    }

    /// Sorts, de-duplicates and adds the always-held `view`.
    pub fn normalize(scopes: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let mut set: std::collections::BTreeSet<Self> = scopes.into_iter().collect();
        set.insert(Self::View);
        set.into_iter().collect()
    }
}

/// A relay-provisioned device the host has not admitted yet.
///
/// This covers typed codes and QR pairings: in both the host learns the device
/// key from the relay, so it must confirm before the key is allowlisted. The
/// daemon computes `sas` from its own key and the device key connect gave it.
/// The person compares it with the string the new device shows after claiming;
/// a mismatch means the relay substituted a key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingConfirmation {
    /// Connect device id of the new device.
    pub device_id: String,
    /// Its display name.
    pub device_name: String,
    /// Twelve digits in groups of four, derived in Rust.
    pub sas: String,
    /// When the daemon first saw the device.
    pub paired_at: DateTime<Utc>,
    /// Names this device with the key its digits were made from. Opaque.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub confirmation_id: Option<String>,
}

/// Alphabet of the pairing short code: Crockford base32 (no I, L, O, U).
pub const SHORT_CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Characters in a pairing short code (40 bits).
pub const SHORT_CODE_LEN: usize = 8;

/// Normalises a typed short code to its canonical 8 characters.
///
/// Upper-cases, drops hyphens and whitespace and applies Crockford's folding
/// (`I`, `L` read as `1`; `O` reads as `0`). Returns `None` when the result is
/// not exactly [`SHORT_CODE_LEN`] alphabet characters.
pub fn normalize_short_code(input: &str) -> Option<String> {
    let mut out = String::with_capacity(SHORT_CODE_LEN);
    for ch in input.chars() {
        if ch == '-' || ch.is_whitespace() {
            continue;
        }
        let ch = match ch.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            other => other,
        };
        if !ch.is_ascii() || !SHORT_CODE_ALPHABET.contains(&(ch as u8)) {
            return None;
        }
        out.push(ch);
    }
    (out.len() == SHORT_CODE_LEN).then_some(out)
}

/// Pairing state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    /// Waiting for a device to claim it.
    Pending,
    /// Claimed exactly once.
    Claimed,
    /// Expired before being claimed.
    Expired,
    /// Revoked by the owner.
    Revoked,
}

/// A pairing record as the API exposes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingInfo {
    /// Pairing id.
    pub id: String,
    /// Target machine.
    pub machine_id: String,
    /// Current state.
    pub state: PairingState,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Expiry time (default five minutes).
    pub expires_at: DateTime<Utc>,
    /// Device that claimed it, once claimed.
    pub claimed_by_device_id: Option<String>,
    /// Scopes the claiming device will hold. Always contains `view`.
    #[serde(default)]
    pub scopes: Vec<PairScope>,
}

/// The QR payload a daemon prints and a new device scans.
///
/// Wire form:
/// `rein://pair?c=<connect url>&m=<machine id>&k=<daemon noise pubkey>&s=<secret>&e=<expiry unix secs>`
///
/// The secret is the trust anchor for the first Noise handshake: connect only
/// relays it, and never learns the daemon's Noise private key (ADR-010).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingPayload {
    /// Public base URL of the connect deployment.
    pub connect_url: String,
    /// Machine id.
    pub machine_id: String,
    /// Daemon Noise static public key, base64url.
    pub daemon_noise_public_key: String,
    /// One-time pairing secret, base64url.
    pub secret: String,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
    /// Scopes the pairing grants, as a hint for the confirmation screen. Not
    /// authoritative: connect records and enforces the real set.
    #[serde(default)]
    pub scopes: Vec<PairScope>,
}

impl PairingPayload {
    /// Renders the `rein://pair?...` string.
    pub fn to_url(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("c", &self.connect_url);
        query.append_pair("m", &self.machine_id);
        query.append_pair("k", &self.daemon_noise_public_key);
        query.append_pair("s", &self.secret);
        query.append_pair("e", &self.expires_at.timestamp().to_string());
        if !self.scopes.is_empty() {
            let hint: Vec<&str> = self.scopes.iter().map(|scope| scope.as_str()).collect();
            query.append_pair("p", &hint.join(","));
        }
        format!("rein://pair?{}", query.finish())
    }

    /// Parses a `rein://pair?...` string. The `h4rn://pair?...` links and QR
    /// codes 1.x relays and daemons printed parse the same way (ADR-066).
    pub fn parse(value: &str) -> Result<Self, PairingPayloadError> {
        let url = url::Url::parse(value).map_err(|_| PairingPayloadError::InvalidUrl)?;
        if !crate::legacy::is_app_scheme(url.scheme()) || url.host_str() != Some("pair") {
            return Err(PairingPayloadError::InvalidScheme);
        }
        let mut params: BTreeMap<String, String> = BTreeMap::new();
        for (key, value) in url.query_pairs() {
            params.insert(key.into_owned(), value.into_owned());
        }
        let take = |key: &str| {
            params
                .get(key)
                .cloned()
                .ok_or(PairingPayloadError::MissingField(key.to_string()))
        };
        let expires = take("e")?
            .parse::<i64>()
            .map_err(|_| PairingPayloadError::InvalidExpiry)?;
        let expires_at =
            DateTime::from_timestamp(expires, 0).ok_or(PairingPayloadError::InvalidExpiry)?;
        Ok(Self {
            connect_url: take("c")?,
            machine_id: take("m")?,
            daemon_noise_public_key: take("k")?,
            secret: take("s")?,
            expires_at,
            scopes: params
                .get("p")
                .map(|hint| hint.split(',').filter_map(PairScope::parse).collect())
                .unwrap_or_default(),
        })
    }
}

/// Why a pairing payload could not be parsed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PairingPayloadError {
    /// Not a URL.
    #[error("pairing payload is not a URL")]
    InvalidUrl,
    /// Not `rein://pair`.
    #[error("pairing payload must use the rein://pair scheme")]
    InvalidScheme,
    /// A required query parameter is missing.
    #[error("pairing payload is missing `{0}`")]
    MissingField(String),
    /// `e` is not a Unix timestamp.
    #[error("pairing payload expiry is invalid")]
    InvalidExpiry,
}

/// Response to `POST /v1/pairings`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingCreateResponse {
    /// The stored pairing.
    pub pairing: PairingInfo,
    /// The string to render as a QR code.
    pub qr: String,
    /// Single-use 8-character Crockford base32 code (no separator), a typed
    /// alternative to the QR. Shown once: only a hash is stored.
    pub short_code: String,
}

/// Body of `POST /v1/pairings`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingCreateRequest {
    /// Machine to pair a new device with.
    pub machine_id: String,
    /// Scopes to grant the paired device. `view` is always added. Omitted
    /// means [`PairScope::DEFAULT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scopes: Option<Vec<PairScope>>,
}

/// Body of `POST /v1/pairings/claim-code`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingClaimCodeRequest {
    /// The typed short code; case, hyphens and spaces are ignored.
    pub code: String,
    /// Claiming device's Ed25519 proof key, base64url.
    pub device_public_key: String,
    /// Claiming device's X25519 Noise static key, base64url.
    pub noise_static_public_key: Option<String>,
    /// Optional new display name for the claiming device.
    pub device_name: Option<String>,
}

/// Body of `POST /v1/pairings/claim`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingClaimRequest {
    /// Scanned `rein://pair?...` payload.
    pub payload: String,
    /// Claiming device's Ed25519 proof key, base64url. It must match the key
    /// the authenticated device registered with.
    pub device_public_key: String,
    /// Claiming device's X25519 Noise static key, base64url.
    pub noise_static_public_key: Option<String>,
    /// Optional new display name for the claiming device.
    pub device_name: Option<String>,
}

/// Response to `POST /v1/pairings/claim`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairingClaimResponse {
    /// The claimed pairing.
    pub pairing: PairingInfo,
    /// The machine, now reachable by the device.
    pub machine: MachineSummary,
    /// The daemon's Noise static public key, base64url. A QR carries it; a
    /// typed code does not, so the response does.
    pub daemon_noise_public_key: String,
}

/// Device identity a login flow will register.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceRegistration {
    /// Human display name.
    pub name: String,
    /// Device kind.
    pub kind: ConnectDeviceKind,
    /// Ed25519 proof key, base64url.
    pub proof_public_key: String,
    /// X25519 Noise static key, base64url.
    pub noise_static_public_key: Option<String>,
    /// Platform label.
    pub platform: Option<String>,
    /// For daemons: the machine name to create on first login.
    pub machine_name: Option<String>,
}

/// Body of `POST /v1/auth/:provider/start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LoginStartRequest {
    /// OIDC redirect URI. Must be one of the deployment's registered URIs.
    pub redirect_uri: String,
    /// Device to register or reuse after the callback.
    pub device: DeviceRegistration,
}

/// Response to `POST /v1/auth/:provider/start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LoginStartResponse {
    /// Provider id.
    pub provider: String,
    /// Where to send the browser.
    pub authorize_url: String,
    /// Opaque state value; also echoed by the provider.
    pub state: String,
    /// Seconds until the flow expires.
    pub expires_in: i64,
}

/// Body of `POST /v1/auth/:provider/complete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LoginCompleteRequest {
    /// State value from the authorize redirect.
    pub state: String,
    /// Authorization code from the provider.
    pub code: String,
    /// Redirect URI used for the authorize request. Must match the start.
    pub redirect_uri: String,
}

/// Response to a completed login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LoginCompleteResponse {
    /// rein-issued tokens.
    pub tokens: ConnectSessionTokens,
    /// The user.
    pub user: ConnectUser,
    /// The registered device.
    pub device: ConnectDevice,
}

/// Body of `POST /v1/auth/device/start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantStartRequest {
    /// Provider id.
    pub provider: String,
    /// Device to register when the grant is approved.
    pub device: DeviceRegistration,
}

/// Response to `POST /v1/auth/device/start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantStartResponse {
    /// Connect-side grant id used when polling.
    pub grant_id: String,
    /// Code the user types at the provider.
    pub user_code: String,
    /// Provider verification URL.
    pub verification_uri: String,
    /// Provider verification URL with the code pre-filled, when offered.
    pub verification_uri_complete: Option<String>,
    /// Seconds until the grant expires.
    pub expires_in: i64,
    /// Poll interval in seconds.
    pub interval: i64,
}

/// Body of `POST /v1/auth/device/approve` (ADR-096).
///
/// A signed-in desktop approves the device grant its own computer's daemon
/// started, so signing in on the desktop also makes the computer reachable
/// without a second trip through the browser, and lets any signed-in app
/// approve a headless computer by the code it printed (ADR-121). Only a
/// pending `daemon` grant whose code matches can be approved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantApproveRequest {
    /// Connect-side grant id from the daemon's `device/start`. The desktop
    /// app approving its own computer names it (ADR-096). Omitted when a
    /// person approves a computer by the code it printed (ADR-121): the
    /// relay finds the pending computer sign-in with that code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub grant_id: Option<String>,
    /// The user code the same start returned, or the one the computer
    /// printed.
    pub user_code: String,
}

/// `POST /v1/auth/device/lookup`: which computer is waiting with this code
/// (ADR-121). Any signed-in app of the account may ask, before it approves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantLookupRequest {
    /// The code the computer printed.
    pub user_code: String,
}

/// The computer waiting for approval with a code (ADR-121).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantLookupResponse {
    /// Connect-side grant id, passed back to approve.
    pub grant_id: String,
    /// The name the computer gives itself (its host name).
    #[serde(default)]
    pub machine_name: Option<String>,
    /// Its platform label (`linux`, `macos`, `windows`), when it said.
    #[serde(default)]
    pub platform: Option<String>,
    /// The code, as the computer shows it.
    pub user_code: String,
    /// When the request lapses.
    #[ts(type = "string")]
    pub expires_at: DateTime<Utc>,
}

/// Response to `POST /v1/auth/device/approve`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantApproveResponse {
    /// The daemon device the approval registered, with its machine.
    pub device: ConnectDevice,
}

/// State of a device grant poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceGrantStatus {
    /// The user has not approved yet.
    Pending,
    /// Polling too fast; wait `retry_after` seconds.
    SlowDown,
    /// Approved; tokens are present.
    Approved,
    /// The user denied the request.
    Denied,
    /// The user code expired.
    Expired,
}

/// Body of `POST /v1/auth/device/poll`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantPollRequest {
    /// Grant id from the start response.
    pub grant_id: String,
}

/// Response to `POST /v1/auth/device/poll`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceGrantPollResponse {
    /// Poll state.
    pub status: DeviceGrantStatus,
    /// Tokens, when `status = approved`.
    pub tokens: Option<ConnectSessionTokens>,
    /// User, when `status = approved`.
    pub user: Option<ConnectUser>,
    /// Device, when `status = approved`.
    pub device: Option<ConnectDevice>,
    /// Seconds to wait before polling again, when `status = slow_down`.
    pub retry_after: Option<i64>,
}

/// Body of `POST /v1/auth/refresh`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RefreshRequest {
    /// Current refresh token.
    pub refresh_token: String,
    /// The name the app reports for this device now (ADR-100): the
    /// computer's host name, the phone's model, or "Chrome on Windows".
    /// rein-connect takes it unless a person renamed the device. Older
    /// clients and daemons send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub device_name: Option<String>,
    /// The platform the app reports now (`windows`, `android`, ...), taken
    /// with the name. Older clients and daemons send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub platform: Option<String>,
    /// The machine a desktop app's own local daemon says it is signed in as
    /// (its hello's `daemon_machine_id`), so a computer that signed in
    /// before ADR-100 is grouped with its app without signing in again.
    /// rein-connect records it only for a `desktop` device and only for a
    /// machine of the same account; it grants nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host_machine_id: Option<String>,
}

/// Body of `POST /v1/auth/logout`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LogoutRequest {
    /// Refresh token to revoke at the provider, when available.
    pub refresh_token: Option<String>,
}

/// The word `DELETE /v1/me` must be sent, typed by the person, before Connect
/// deletes an account (ADR-068). It is the same in every language.
pub const ACCOUNT_DELETE_CONFIRMATION: &str = "DELETE";

/// Body of `DELETE /v1/me`: deletes the caller's account and everything
/// Connect keeps for it (ADR-068).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountDeleteRequest {
    /// Must be exactly [`ACCOUNT_DELETE_CONFIRMATION`], so a stray or replayed
    /// call without it can never delete an account.
    pub confirm: String,
}

/// A configured OIDC provider, safe to expose before login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderInfo {
    /// Stable provider id used in URLs.
    pub id: String,
    /// Display name for the login button.
    pub display_name: String,
    /// Issuer URL.
    pub issuer: String,
    /// Whether the provider advertises the device authorization grant.
    pub device_grant: bool,
    /// Redirect URIs this deployment accepts for the provider.
    pub redirect_uris: Vec<String>,
}

/// One audit entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AuditEntry {
    /// Monotonic id, used as the page cursor.
    pub id: i64,
    /// Acting device, when the action came from one.
    pub actor_device_id: Option<String>,
    /// Action name, e.g. `device.paired`.
    pub action: String,
    /// Target type, e.g. `device`.
    pub target_type: Option<String>,
    /// Target id.
    pub target_id: Option<String>,
    /// Extra structured metadata. Never contains payloads or secrets.
    pub metadata: serde_json::Value,
    /// When it happened.
    pub at: DateTime<Utc>,
}

/// A page of audit entries, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AuditPage {
    /// Entries.
    pub entries: Vec<AuditEntry>,
    /// Cursor to pass as `before_id` for the next page.
    pub next_before_id: Option<i64>,
}

/// Request body for renaming a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceRenameRequest {
    /// New display name.
    pub name: String,
}

/// One metered usage record (ADR-024).
///
/// The daemon writes these locally first and syncs them to connect in Phase 5;
/// the schema is fixed now so the ledger does not need a migration when
/// metering lands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageEvent {
    /// Thread the turn belonged to.
    pub thread_id: Option<String>,
    /// Run within the thread.
    pub run_id: Option<String>,
    /// Harness slug (`claude-code`, `codex`, `opencode`, `antigravity`).
    pub harness: Option<String>,
    /// Model id as the harness reported it.
    pub model: Option<String>,
    /// Provider or proxy that served the call.
    pub provider: Option<String>,
    /// Prompt tokens, including cached input.
    pub tokens_in: Option<i64>,
    /// Completion tokens.
    pub tokens_out: Option<i64>,
    /// Input tokens served from cache.
    pub tokens_cached: Option<i64>,
    /// Cost in millionths of a US dollar, matching `rein-protocol::Usage`.
    pub cost_micros: Option<i64>,
    /// Time to first token, milliseconds.
    pub ttft_ms: Option<i64>,
    /// Output tokens per second.
    pub tps: Option<f64>,
    /// When the turn finished.
    pub ts: DateTime<Utc>,
    /// Raw provider usage payload, for reconciliation.
    pub raw: Option<serde_json::Value>,
}

/// One phone registering for push alerts (ADR-051, ADR-052).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PushDeviceRegistration {
    /// The caller's connect device id. A registration is refused for any other.
    pub device_id: String,
    /// The phone's push token: an FCM registration token on Android, an APNs
    /// device token on iOS.
    pub token: String,
    /// `android` or `ios`. Omitted means `android`, because every registration
    /// from a client that predates iOS was an Android install.
    #[serde(default)]
    pub platform: Option<String>,
    /// Android package name, so delivery can be restricted to this app.
    #[serde(default)]
    pub package_name: Option<String>,
    /// App version, for diagnostics only.
    #[serde(default)]
    pub app_version: Option<String>,
    /// Whether this phone wants an alert when a turn completes (ADR-269).
    ///
    /// `false` mutes only those: approvals, questions, failures and limits
    /// always alert. Older clients omit it; unset means yes.
    #[serde(default)]
    pub finished: Option<bool>,
    /// Whether this phone's build handles the quiet frame that removes one
    /// thread's notification (ADR-269).
    ///
    /// The native shell says so, not the interface, which can be newer than
    /// the shell it runs in. Older clients omit it; unset means no, and the
    /// relay never sends the frame.
    #[serde(default)]
    pub clears: Option<bool>,
}

/// What this relay can do about push, and how many devices this account has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConnectPushStatus {
    /// Whether the Android (FCM) sender is configured.
    ///
    /// Kept for clients from before `platform_configured`, which are all
    /// Android; a client that knows `platform_configured` reads that instead.
    pub configured: bool,
    /// Registered installs on this account.
    pub devices: usize,
    /// Whether the caller's own device has a registration row.
    ///
    /// A phone asks about itself, so the account-wide count cannot answer
    /// "will this phone get an alert". Older relays omit it; unset means no.
    #[serde(default)]
    pub registered: bool,
    /// Whether a sender for the caller's own platform is configured.
    ///
    /// A relay can have FCM for Android and no APNs key for iOS, so the
    /// account-wide `configured` flag alone would tell an iPhone that alerts
    /// will arrive when they cannot. Older relays omit it; unset means the
    /// client falls back to `configured` (the Android answer).
    #[serde(default)]
    pub platform_configured: Option<bool>,
    /// Whether the caller's own device is alerted when a turn completes
    /// (ADR-269); `true` for one that is not registered.
    ///
    /// Older relays omit it: they cannot mute those alerts, so unset means
    /// every alert arrives whatever the phone asked for.
    #[serde(default)]
    pub finished: Option<bool>,
    /// Whether a muted finish removes the thread's notification from the
    /// caller's own device (ADR-269): the relay can send that frame and the
    /// device registered a build that handles it.
    ///
    /// Older relays omit it; unset means the notification stays.
    #[serde(default)]
    pub clears: Option<bool>,
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    #[test]
    fn finished_alerts_are_unset_from_an_older_phone_or_relay() {
        let phone: PushDeviceRegistration = serde_json::from_value(serde_json::json!({
            "device_id": "d1",
            "token": "t",
        }))
        .expect("an older phone's registration still parses");
        assert_eq!(phone.finished, None);
        assert_eq!(phone.clears, None);
        let relay: ConnectPushStatus = serde_json::from_value(serde_json::json!({
            "configured": true,
            "devices": 1,
            "registered": true,
            "platform_configured": true,
        }))
        .expect("an older relay's status still parses");
        assert_eq!(relay.finished, None);
        assert_eq!(relay.clears, None);
    }

    #[test]
    fn account_trust_is_absent_from_older_relays_and_omitted_when_false() {
        let device: ConnectDevice = serde_json::from_value(serde_json::json!({
            "id": "d1",
            "kind": "mobile",
            "name": "phone",
            "machine_id": null,
            "proof_public_key": "p",
            "noise_static_public_key": "n",
            "platform": "android",
            "created_at": "2026-12-07T00:00:00Z",
            "last_seen": null,
            "revoked_at": null,
        }))
        .expect("an older device record still parses");
        assert!(!device.account_trusted);
        assert_eq!(device.link_expires_at, None, "no expiry: as before");
        let json = serde_json::to_value(&device).unwrap();
        assert!(json.get("account_trusted").is_none(), "{json}");
        assert!(json.get("link_expires_at").is_none(), "{json}");

        let expires = chrono::Utc.with_ymd_and_hms(2027, 1, 6, 0, 0, 0).unwrap();
        let trusted = ConnectDevice {
            account_trusted: true,
            link_expires_at: Some(expires),
            ..device
        };
        let json = serde_json::to_value(&trusted).unwrap();
        assert_eq!(json["account_trusted"], true);
        assert_eq!(json["link_expires_at"], "2027-01-06T00:00:00Z");
        let back: ConnectDevice = serde_json::from_value(json).unwrap();
        assert_eq!(back.link_expires_at, Some(expires));
    }

    #[test]
    fn a_device_from_an_older_relay_has_no_host_and_a_refresh_names_nothing() {
        let device: ConnectDevice = serde_json::from_value(serde_json::json!({
            "id": "d1",
            "kind": "desktop",
            "name": "STUDIO-PC",
            "machine_id": null,
            "proof_public_key": "p",
            "noise_static_public_key": "n",
            "platform": "windows",
            "created_at": "2026-12-07T00:00:00Z",
            "last_seen": null,
            "revoked_at": null,
        }))
        .expect("an older device record still parses");
        assert_eq!(device.host_machine_id, None);
        let json = serde_json::to_value(&device).unwrap();
        assert!(json.get("host_machine_id").is_none(), "{json}");
        let hosted = ConnectDevice {
            host_machine_id: Some("m1".to_string()),
            ..device
        };
        assert_eq!(
            serde_json::to_value(&hosted).unwrap()["host_machine_id"],
            "m1"
        );

        // An older client or daemon sends only the token, and nothing else
        // goes out when there is no name to report.
        let older: RefreshRequest =
            serde_json::from_value(serde_json::json!({"refresh_token": "r"})).unwrap();
        assert_eq!(older.device_name, None);
        assert_eq!(older.platform, None);
        assert_eq!(older.host_machine_id, None);
        assert_eq!(
            serde_json::to_value(&older).unwrap(),
            serde_json::json!({"refresh_token": "r"})
        );
    }

    #[test]
    fn a_host_from_an_older_connect_reads_as_enabled() {
        let host: MachineHost = serde_json::from_value(serde_json::json!({
            "id": "h1",
            "name": "atlas",
            "kind": "host",
            "distro": null,
        }))
        .expect("an older host row still parses");
        assert!(host.enabled);
    }

    #[test]
    fn only_the_main_host_decides_whether_a_machine_is_enabled() {
        let host = |kind, enabled| MachineHost {
            id: "h".into(),
            name: "h".into(),
            kind,
            distro: None,
            enabled,
        };
        let mut machine = MachineSummary {
            id: "m".into(),
            name: "atlas".into(),
            online: true,
            last_seen: None,
            last_seen_at: None,
            online_since: None,
            daemon_device_id: None,
            hosts: vec![
                host(MachineHostKind::Host, true),
                host(MachineHostKind::Wsl, false),
            ],
            addresses: Vec::new(),
            account_trusted: false,
        };
        assert!(
            machine.main_host_enabled(),
            "a disabled distro leaves the machine on"
        );
        machine.hosts[0].enabled = false;
        machine.hosts[1].enabled = true;
        assert!(!machine.main_host_enabled());

        // A daemon inside WSL reports itself as its only, distro, host.
        machine.hosts = vec![host(MachineHostKind::Wsl, false)];
        assert!(!machine.main_host_enabled());
        machine.hosts.clear();
        assert!(
            machine.main_host_enabled(),
            "nothing listed, nothing switched off"
        );
    }

    #[test]
    fn relay_frames_encode_payloads_as_base64() {
        let frame = RelayFrame::data("conn-1", b"hello".to_vec());
        let json = serde_json::to_value(&frame).unwrap();
        assert_eq!(json["payload"], "aGVsbG8");
        let decoded: RelayFrame = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.payload, b"hello");
    }

    #[test]
    fn short_codes_normalise_crockford_style() {
        assert_eq!(
            normalize_short_code("abcd-efgh").as_deref(),
            Some("ABCDEFGH")
        );
        assert_eq!(
            normalize_short_code(" 0o1i lz-23 ").as_deref(),
            Some("00111Z23")
        );
        assert_eq!(normalize_short_code("ABCD-EFG"), None, "too short");
        assert_eq!(normalize_short_code("ABCD-EFGHJ"), None, "too long");
        assert_eq!(
            normalize_short_code("ABCD-EFGU"),
            None,
            "U is not in the alphabet"
        );
        assert_eq!(normalize_short_code("ABCD-EFG\u{e9}"), None);
    }

    #[test]
    fn a_binary_data_frame_round_trips_and_is_smaller_than_json() {
        let payload: Vec<u8> = (0..1200u32).map(|index| (index * 7) as u8).collect();
        let frame = RelayFrame::data("0123456789abcdef0123456789abcdef", payload.clone());
        let bytes = frame.encode_binary().expect("data encodes");
        assert_eq!(bytes[0], RELAY_BINARY_DATA);
        assert_eq!(usize::from(bytes[1]), 32);
        assert_eq!(bytes.len(), 2 + 32 + payload.len());
        assert_eq!(RelayFrame::decode_binary(&bytes).unwrap(), frame);
        let json = serde_json::to_string(&RelayServerEvent::Frame { frame }).unwrap();
        assert!(
            json.len() > bytes.len() * 4 / 3,
            "{} vs {}",
            json.len(),
            bytes.len()
        );
    }

    #[test]
    fn only_data_frames_with_a_usable_conn_id_go_binary() {
        assert_eq!(RelayFrame::close("c1").encode_binary(), None);
        assert_eq!(RelayFrame::open("c1", "m1").encode_binary(), None);
        assert_eq!(RelayFrame::data("", vec![1]).encode_binary(), None);
        assert_eq!(
            RelayFrame::data("x".repeat(RELAY_MAX_CONN_ID_BYTES + 1), vec![1]).encode_binary(),
            None
        );
        // An empty payload is still a frame.
        let empty = RelayFrame::data("c", Vec::new());
        assert_eq!(
            RelayFrame::decode_binary(&empty.encode_binary().unwrap()).unwrap(),
            empty
        );
    }

    #[test]
    fn a_malformed_binary_frame_is_refused() {
        assert_eq!(
            RelayFrame::decode_binary(&[]),
            Err(RelayBinaryError::Truncated)
        );
        assert_eq!(
            RelayFrame::decode_binary(&[RELAY_BINARY_DATA]),
            Err(RelayBinaryError::Truncated)
        );
        assert_eq!(
            RelayFrame::decode_binary(&[2, 1, b'c']),
            Err(RelayBinaryError::UnknownKind)
        );
        assert_eq!(
            RelayFrame::decode_binary(&[RELAY_BINARY_DATA, 0]),
            Err(RelayBinaryError::BadConnId)
        );
        assert_eq!(
            RelayFrame::decode_binary(&[RELAY_BINARY_DATA, 200, b'c']),
            Err(RelayBinaryError::BadConnId)
        );
        assert_eq!(
            RelayFrame::decode_binary(&[RELAY_BINARY_DATA, 4, b'c']),
            Err(RelayBinaryError::Truncated)
        );
        assert_eq!(
            RelayFrame::decode_binary(&[RELAY_BINARY_DATA, 1, 0xff]),
            Err(RelayBinaryError::BadConnId)
        );
    }

    #[test]
    fn scopes_always_include_view_and_sort() {
        let scopes = PairScope::normalize([PairScope::Files, PairScope::Approve, PairScope::Files]);
        assert_eq!(
            scopes,
            vec![PairScope::View, PairScope::Approve, PairScope::Files]
        );
        assert_eq!(PairScope::normalize([]), vec![PairScope::View]);
        assert_eq!(PairScope::parse("admin"), Some(PairScope::Admin));
        assert_eq!(PairScope::parse("root"), None);
        // A guest link carries a token, not a device scope (ADR-044), so
        // pairing can never grant one.
        assert_eq!(PairScope::parse("guest"), None);
        assert!(!PairScope::ALL.iter().any(|scope| scope.as_str() == "guest"));
        // Nobody narrowed it: everything, like T3 Code (ADR-289).
        assert_eq!(PairScope::DEFAULT, PairScope::ALL);
    }

    #[test]
    fn pairing_payload_roundtrips() {
        let payload = PairingPayload {
            connect_url: "https://connect.example.com".to_string(),
            machine_id: "0199aaaa-0000-7000-8000-000000000000".to_string(),
            daemon_noise_public_key: "abc_DEF-123".to_string(),
            secret: "s3cr3t_value".to_string(),
            expires_at: Utc.with_ymd_and_hms(2026, 11, 12, 12, 0, 0).unwrap(),
            scopes: vec![PairScope::View, PairScope::Approve],
        };
        let url = payload.to_url();
        assert!(url.starts_with("rein://pair?c=https%3A%2F%2Fconnect.example.com&"));
        let parsed = PairingPayload::parse(&url).unwrap();
        assert_eq!(parsed, payload);
        // A link a 1.x relay printed still pairs.
        let legacy = url.replacen("rein://", "h4rn://", 1);
        assert_eq!(PairingPayload::parse(&legacy).unwrap(), payload);
    }

    #[test]
    fn pairing_payload_rejects_foreign_schemes() {
        assert_eq!(
            PairingPayload::parse("https://example.com/pair?c=x").unwrap_err(),
            PairingPayloadError::InvalidScheme
        );
        assert!(matches!(
            PairingPayload::parse("rein://pair?m=x"),
            Err(PairingPayloadError::MissingField(_))
        ));
    }

    #[test]
    fn relay_open_places_machine_in_payload() {
        let frame = RelayFrame::open("c1", "machine-1");
        assert_eq!(frame.kind, RelayFrameKind::Open);
        let open: RelayOpen = serde_json::from_slice(&frame.payload).unwrap();
        assert_eq!(open.machine_id, "machine-1");
        assert_eq!(open.device_id, None);
    }
}
