//! Device providers: Expo Simulators and Simlock pools (ADR-153).
//!
//! A person with admin access adds one with an access token of its own. Its
//! devices are listed beside the computer's, with `<provider id>/<slot>` as
//! their id. A device exists only while rein holds a session or a lease for
//! it, so a listed one that is off says how long it may run once started, in
//! [`DeviceLease`]. One that costs money is started only by
//! [`crate::DevicesRequest::StartBilled`], which carries the limit the person
//! was shown.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// Most device providers one computer keeps.
pub const DEVICE_PROVIDERS_MAX: usize = 4;

/// The longest an Expo Simulators session may run, in minutes: Expo's own
/// limit.
pub const EAS_SESSION_MAX_MINUTES: u32 = 115;

/// The longest rein renews one Simlock lease, in minutes.
pub const SIMLOCK_LEASE_MAX_MINUTES: u32 = 24 * 60;

/// Most sessions or leases one provider may hold at once.
pub const DEVICE_PROVIDER_SLOTS_MAX: u32 = 8;

/// Longest access token accepted, in bytes.
pub const DEVICE_PROVIDER_TOKEN_MAX: usize = 4096;

/// Where a provider's devices come from, and the limits a person set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceProviderSetup {
    /// Expo Simulators: cloud simulators and emulators billed to an Expo
    /// account.
    Eas {
        /// The Expo project the sessions run under (`extra.eas.projectId`).
        app_id: String,
        /// Expo stops a session after this many minutes, at most
        /// [`EAS_SESSION_MAX_MINUTES`].
        max_minutes: u32,
        /// Expo stops a session after this many minutes without input.
        idle_minutes: u32,
        /// Sessions that may run at once.
        max_sessions: u32,
        /// Whether an agent may start a session without a person starting it.
        #[serde(default)]
        agents_may_start: bool,
    },
    /// A Simlock worker or gateway the person runs.
    Simlock {
        /// Its address: HTTPS, or plain HTTP on this computer only.
        url: String,
        /// rein gives a device back after this many minutes, at most
        /// [`SIMLOCK_LEASE_MAX_MINUTES`].
        max_minutes: u32,
        /// Devices that may be leased at once.
        max_leases: u32,
    },
}

/// One saved provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceProviderConfig {
    /// The id its devices' ids start with. The daemon chooses it.
    pub id: String,
    /// The name to show.
    pub label: String,
    /// Where its devices come from.
    pub setup: DeviceProviderSetup,
}

/// A saved provider, as a connection that may change it sees it. The token
/// itself is never sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceProviderEntry {
    /// The provider.
    pub provider: DeviceProviderConfig,
    /// Whether an access token is saved for it.
    pub has_token: bool,
}

/// How long a provider's device may run, on its [`crate::DeviceSummary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceLease {
    /// Whether running it is billed to an account of the person's. Such a
    /// device is started with [`crate::DevicesRequest::StartBilled`].
    pub billed: bool,
    /// It ends after this many minutes.
    pub max_minutes: u32,
    /// It ends after this many minutes without input, when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub idle_minutes: Option<u32>,
}

/// An access token on its way to the daemon, which keeps it in its secret
/// store. Never logged: its `Debug` says nothing.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(transparent)]
pub struct DeviceProviderToken(pub String);

impl std::fmt::Debug for DeviceProviderToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceProviderToken(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_reads_as_tagged_json_and_agents_may_not_start_by_default() {
        let setup: DeviceProviderSetup = serde_json::from_value(serde_json::json!({
            "kind": "eas",
            "app_id": "a415eac6-231a-4b38-b481-3255a59f13b8",
            "max_minutes": 30,
            "idle_minutes": 5,
            "max_sessions": 1
        }))
        .unwrap();
        assert!(matches!(
            setup,
            DeviceProviderSetup::Eas {
                agents_may_start: false,
                max_minutes: 30,
                ..
            }
        ));
    }

    #[test]
    fn a_token_is_plain_json_and_never_printed() {
        let token: DeviceProviderToken = serde_json::from_str("\"slk_secret\"").unwrap();
        assert_eq!(token.0, "slk_secret");
        assert_eq!(serde_json::to_string(&token).unwrap(), "\"slk_secret\"");
        assert!(!format!("{token:?}").contains("secret"));
        let request = crate::DevicesRequest::SaveProvider {
            id: None,
            label: "Pool".into(),
            setup: DeviceProviderSetup::Simlock {
                url: "https://pool.example.com".into(),
                max_minutes: 60,
                max_leases: 1,
            },
            token: Some(token),
        };
        assert!(!format!("{request:?}").contains("slk_secret"));
    }
}
