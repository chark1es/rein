//! The daemon's own link to rein-connect, as Settings → Remote shows it.
//!
//! The daemon keeps one WebSocket to the relay so other devices can reach it
//! (ADR-010). This module is the read-only report of that link: whether it is
//! up and since when, when the next attempt is due, and why the last one
//! failed. Reasons are closed codes, never error text: a dial error can carry
//! the relay URL, whose query string holds an access token.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Where the daemon's relay link stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RelayLinkState {
    /// This daemon runs without the secure transport, so it never joins the
    /// relay.
    Off,
    /// No rein-connect session is stored; `reind login` starts the link
    /// without a restart.
    NotSignedIn,
    /// rein-connect refused the stored session (the refresh token is invalid
    /// or this computer was removed). The daemon stops retrying until the
    /// computer is signed in again.
    SignedOut,
    /// Dialling, or waiting for the next attempt.
    Connecting,
    /// The socket is up and the relay has been heard from recently.
    Connected,
}

/// Why the last relay attempt or connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RelayLinkError {
    /// The relay could not be reached (DNS, TCP or TLS failed).
    Unreachable,
    /// The relay did not answer the dial in time.
    Timeout,
    /// The relay answered the upgrade with an error status.
    Refused,
    /// Nothing arrived from the relay for two ping intervals, so the socket
    /// was treated as dead.
    Silent,
    /// The relay closed the socket.
    Closed,
    /// The relay closed the socket because it is restarting (close code 1012).
    Restarting,
    /// The access token could not be refreshed for a reason other than a
    /// refused session, usually a network failure.
    RefreshFailed,
}

/// The daemon's relay link, for `GetRelayStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RelayLinkStatus {
    /// Where the link stands.
    pub state: RelayLinkState,
    /// When the current socket came up, while `connected`.
    #[serde(default)]
    #[ts(optional)]
    pub connected_since: Option<DateTime<Utc>>,
    /// When the next attempt is due, while `connecting` and waiting.
    #[serde(default)]
    #[ts(optional)]
    pub next_retry_at: Option<DateTime<Utc>>,
    /// Why the last attempt or connection ended, when one did.
    #[serde(default)]
    #[ts(optional)]
    pub last_error: Option<RelayLinkError>,
    /// HTTP status of a refused upgrade, when `last_error` is `refused`.
    #[serde(default)]
    #[ts(optional)]
    pub http_status: Option<u16>,
    /// Failed attempts since the link was last up for long enough to count as
    /// stable.
    #[serde(default)]
    pub attempts: u32,
    /// The rein-connect base URL this computer is, or would be, signed in to,
    /// when the daemon knows one: what `reind login --connect` needs.
    #[serde(default)]
    #[ts(optional)]
    pub connect_url: Option<String>,
    /// A sign-in the desktop started for this computer (ADR-096), while it
    /// waits for approval or after it failed. Absent from older daemons and
    /// when no sign-in ran since the daemon started.
    #[serde(default)]
    #[ts(optional)]
    pub sign_in: Option<RelaySignIn>,
}

/// A sign-in of this computer that the desktop app started (ADR-096).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RelaySignIn {
    /// Where it stands.
    pub state: RelaySignInState,
    /// The rein-connect base URL it signs in to.
    pub connect_url: String,
    /// When the grant expires, while `waiting`.
    #[serde(default)]
    #[ts(optional)]
    pub expires_at: Option<DateTime<Utc>>,
    /// Why it ended, when `failed`.
    #[serde(default)]
    #[ts(optional)]
    pub error: Option<RelaySignInError>,
}

/// Where a desktop-started sign-in stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RelaySignInState {
    /// The grant exists and the daemon polls it until it is approved.
    Waiting,
    /// The grant was approved and the session saved; the relay link takes
    /// over from here.
    SignedIn,
    /// The grant ended without a session.
    Failed,
}

/// Why a desktop-started sign-in ended without a session. Closed codes, never
/// error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RelaySignInError {
    /// The code expired before it was approved.
    Expired,
    /// The request was denied.
    Denied,
    /// rein-connect revoked this computer's key while the code waited; a new
    /// key is ready and the next sign-in uses it.
    Revoked,
    /// rein-connect could not be reached, or answered with an error.
    Unreachable,
}

/// What `StartConnectSignIn` did (ADR-096).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ConnectSignInOutcome {
    /// A device grant was started. The daemon polls it in the background; the
    /// desktop approves it with `POST /v1/auth/device/approve`, or the person
    /// opens `verification_uri_complete` in a browser.
    Started {
        /// Connect-side grant id.
        grant_id: String,
        /// The code that goes with the grant.
        user_code: String,
        /// Provider page where the code can be entered by hand.
        verification_uri: String,
        /// The same page with the code filled in, when the provider offers it.
        #[serde(default)]
        #[ts(optional)]
        verification_uri_complete: Option<String>,
        /// Seconds until the grant expires.
        #[ts(type = "number")]
        expires_in: i64,
    },
    /// This computer already holds a session on that rein-connect for that
    /// account; nothing was started.
    AlreadySignedIn,
    /// This computer is signed in to another rein-connect or another account.
    /// Nothing was started; only an explicit `replace` signs it in again.
    SignedInElsewhere {
        /// The rein-connect this computer is signed in to.
        connect_url: String,
        /// Whether that is another rein-connect or another account on the
        /// same one.
        conflict: ConnectSignInConflict,
    },
}

/// How an existing sign-in differs from the one asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectSignInConflict {
    /// Another rein-connect deployment.
    DifferentRelay,
    /// The same rein-connect, another account.
    DifferentAccount,
}

impl RelayLinkStatus {
    /// A status with only a state.
    pub fn new(state: RelayLinkState) -> Self {
        Self {
            state,
            connected_since: None,
            next_retry_at: None,
            last_error: None,
            http_status: None,
            attempts: 0,
            connect_url: None,
            sign_in: None,
        }
    }
}

impl Default for RelayLinkStatus {
    fn default() -> Self {
        Self::new(RelayLinkState::Off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimal_status_round_trips_and_older_payloads_still_parse() {
        let status = RelayLinkStatus::new(RelayLinkState::NotSignedIn);
        let json = serde_json::to_value(&status).expect("serialise");
        assert_eq!(json["state"], "not_signed_in");
        // A payload carrying only the state (what a minimal daemon would send)
        // fills every optional field with its default.
        let parsed: RelayLinkStatus =
            serde_json::from_str(r#"{"state":"connecting"}"#).expect("parse minimal payload");
        assert_eq!(parsed.state, RelayLinkState::Connecting);
        assert_eq!(parsed.attempts, 0);
        assert!(parsed.last_error.is_none());
    }

    #[test]
    fn a_sign_in_outcome_is_tagged_and_older_statuses_carry_none() {
        let started = ConnectSignInOutcome::Started {
            grant_id: "g".into(),
            user_code: "c".into(),
            verification_uri: "https://idp.test/device".into(),
            verification_uri_complete: None,
            expires_in: 600,
        };
        let json = serde_json::to_value(&started).expect("serialise");
        assert_eq!(json["outcome"], "started");
        let elsewhere = ConnectSignInOutcome::SignedInElsewhere {
            connect_url: "https://other.test".into(),
            conflict: ConnectSignInConflict::DifferentAccount,
        };
        let json = serde_json::to_value(&elsewhere).expect("serialise");
        assert_eq!(json["conflict"], "different_account");
        let parsed: RelayLinkStatus =
            serde_json::from_str(r#"{"state":"not_signed_in"}"#).expect("parse");
        assert!(parsed.sign_in.is_none());
    }

    #[test]
    fn reasons_use_stable_snake_case_codes() {
        let json = serde_json::to_string(&RelayLinkError::RefreshFailed).expect("serialise");
        assert_eq!(json, "\"refresh_failed\"");
    }
}
