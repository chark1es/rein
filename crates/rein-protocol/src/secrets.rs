//! Secret references and private secret cards (ADR-151).
//!
//! Two features share these types:
//!
//! - **Secret references.** A value such as `op://vault/item/field` in an MCP
//!   server's environment or headers, or in an ACP agent's environment, is read
//!   through the 1Password CLI on the daemon when that process starts. Settings
//!   → Secrets shows whether `op` is there and signed in ([`SecretsStatus`]).
//! - **Secret cards.** An agent rein runs calls `request_secret`. The thread
//!   shows a private card ([`SecretRequest`]); the person types the values and
//!   the agent gets a path to an owner-only file. The card's record keeps the
//!   label and the outcome ([`SecretRequestStatus`]), never a value.
//!
//! A value only ever travels inside [`SecretValues`], whose `Debug` prints
//! nothing but field names, so a request logged with `{:?}` cannot leak one.

use std::collections::BTreeMap;

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// How the daemon reaches 1Password, read from its own environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OnePasswordMode {
    /// The `op` CLI with the 1Password app or a manual `op signin`.
    Desktop,
    /// `OP_SERVICE_ACCOUNT_TOKEN` is set.
    ServiceAccount,
    /// `OP_CONNECT_HOST` and `OP_CONNECT_TOKEN` are set.
    Connect,
    /// Both a service account and Connect are set; `op` refuses to pick one.
    Conflict,
}

/// Whether this computer can read `op://` references.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct OnePasswordStatus {
    /// Whether an `op` executable is on the daemon's `PATH`.
    pub installed: bool,
    /// What `op --version` printed, when it ran.
    #[serde(default)]
    #[ts(optional)]
    pub version: Option<String>,
    /// Which sign-in the daemon's environment selects.
    pub mode: OnePasswordMode,
    /// Whether `op whoami` answered. `None` when it cannot say: Connect has
    /// no `whoami`, and nothing is asked when `op` is missing.
    #[serde(default)]
    #[ts(optional)]
    pub signed_in: Option<bool>,
    /// The signed-in account's sign-in address (`my.1password.com`), when
    /// `op whoami` named one.
    #[serde(default)]
    #[ts(optional)]
    pub account: Option<String>,
    /// Why it is not ready, in plain words, without any value.
    #[serde(default)]
    #[ts(optional)]
    pub problem: Option<String>,
}

/// Answer to [`crate::ClientRequest::GetSecretsStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SecretsStatus {
    /// The 1Password CLI on this computer.
    pub one_password: OnePasswordStatus,
    /// How many secret files agents can read right now (each lasts a day).
    pub delivered_files: u32,
    /// Why this computer takes no secrets, when its secret files folder
    /// could not be opened safely at start. Secret cards are off until it
    /// can be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub files_problem: Option<String>,
}

/// How an answered card reaches the agent.
///
/// rein delivers a file: the value is written to an owner-only file the
/// agent's commands read, and the agent is told the path, never the value.
/// T3 Code also offers a one-use reference for its own tools; rein has no tool
/// that takes one, so it is not offered (ADR-151).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SecretDelivery {
    /// A `0600` file the agent's commands read, deleted after a day.
    #[default]
    File,
}

/// One input on a secret card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SecretRequestField {
    /// Key the answer is filed under (`[A-Za-z][A-Za-z0-9_]{0,31}`).
    pub name: String,
    /// What the person sees above the input.
    pub label: String,
    /// Hint inside the input.
    #[serde(default)]
    #[ts(optional)]
    pub placeholder: Option<String>,
    /// `false` shows the typed value (an email address); `true` masks it.
    #[serde(default = "default_true")]
    pub secret: bool,
}

fn default_true() -> bool {
    true
}

/// A secret card an agent opened in its thread.
///
/// Everything here is what the agent wrote, shown as text. It never holds a
/// value: those go straight from the person to a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SecretRequest {
    /// Opaque id the answer names.
    pub request_id: String,
    /// Card title, such as "GitHub webhook secret".
    pub label: String,
    /// What it is for and where to get it.
    pub reason: String,
    /// An `http(s)` page where the value can be found, shown as a link.
    #[serde(default)]
    #[ts(optional)]
    pub url: Option<String>,
    /// One input per value, at least one.
    pub fields: Vec<SecretRequestField>,
    /// How an answer reaches the agent.
    #[serde(default)]
    pub delivery: SecretDelivery,
    /// When the agent asked.
    pub created_at: DateTime<Utc>,
    /// When the card stops waiting and the agent hears "timed out".
    pub expires_at: DateTime<Utc>,
    /// The subagent thread that asked, when this is its card shown on the
    /// parent. Such a card ends with its own resolution, never with the
    /// parent's turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub asked_in: Option<crate::ThreadId>,
}

/// Where a secret card ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SecretRequestStatus {
    /// Waiting for the person.
    Pending,
    /// The values were saved for the agent.
    Saved,
    /// The person chose not to give them.
    Declined,
    /// The turn ended, the agent stopped waiting or the daemon restarted.
    Cancelled,
    /// Nobody answered in time.
    TimedOut,
}

/// The values a person typed, one per field name.
///
/// Its `Debug` names the fields and never the values, so a request that is
/// logged whole cannot leak one.
/// (A newtype struct travels as its map: serde writes newtypes as their
/// inner value.)
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SecretValues(pub BTreeMap<String, String>);

impl std::fmt::Debug for SecretValues {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_map()
            .entries(self.0.keys().map(|key| (key, "[redacted]")))
            .finish()
    }
}

/// The person's answer to a secret card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SecretAnswer {
    /// Save these values for the agent: one per field, none empty.
    Save {
        /// Values by field name.
        values: SecretValues,
    },
    /// Give the agent nothing.
    Decline,
}

/// Answer to [`crate::ClientRequest::CheckSecretReference`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SecretReferenceCheck {
    /// Whether `op` read a non-empty value. The value itself never leaves the
    /// daemon.
    pub ok: bool,
    /// Why it could not, in plain words.
    #[serde(default)]
    #[ts(optional)]
    pub problem: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_a_value() {
        // Built at runtime, never a literal that looks like a credential.
        let value: String = ["sk", "live", &"x".repeat(24)].join("_");
        let answer = SecretAnswer::Save {
            values: SecretValues(BTreeMap::from([("token".to_owned(), value.clone())])),
        };
        let printed = format!("{answer:?}");
        assert!(printed.contains("token"));
        assert!(!printed.contains(&value), "{printed}");
    }

    #[test]
    fn answers_travel_tagged() {
        let json = serde_json::to_value(SecretAnswer::Decline).expect("encode");
        assert_eq!(json, serde_json::json!({"type": "decline"}));
        let save: SecretAnswer =
            serde_json::from_value(serde_json::json!({"type": "save", "values": {"a": "b"}}))
                .expect("decode");
        assert_eq!(
            save,
            SecretAnswer::Save {
                values: SecretValues(BTreeMap::from([("a".into(), "b".into())]))
            }
        );
    }

    #[test]
    fn a_field_masks_unless_told_otherwise() {
        let field: SecretRequestField =
            serde_json::from_value(serde_json::json!({"name": "token", "label": "Token"}))
                .expect("decode");
        assert!(field.secret);
    }
}
