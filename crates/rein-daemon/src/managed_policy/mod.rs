//! The administrator's machine-wide policy, as the daemon enforces it
//! (docs/managed-deployments.md).
//!
//! [`rein_managed_policy`] reads the file. Here it meets the daemon: each
//! settings store holds a [`ManagedSettings`] and refuses a locked change
//! itself, so an app, an agent's tool and the CLI all get the same answer;
//! [`providers`] limits which agents run; [`updates`] limits how rein
//! updates.
//!
//! `reind` reads the file once, as it starts. Nothing else does, so tests and
//! embedders are never managed by the machine they run on.

pub mod providers;
pub mod updates;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use rein_managed_policy::{ManagedPolicy, Section, UpdateMode};
use rein_protocol::{ManagedPolicySummary, ManagedUpdateMode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::cli::Command;

static CURRENT: OnceLock<Arc<ManagedPolicy>> = OnceLock::new();

/// The policy this process started under; none outside `reind`.
pub fn current() -> Arc<ManagedPolicy> {
    CURRENT.get().cloned().unwrap_or_default()
}

/// Reads this computer's policy for the rest of the process.
///
/// A policy that cannot be enforced stops the commands it could restrict.
/// The others (`doctor`, `service`, `token`) go on, so the computer can still
/// be looked at and repaired.
pub fn init(command: &Command) -> anyhow::Result<()> {
    let loaded = ManagedPolicy::load_system()
        .map_err(anyhow::Error::from)
        .and_then(|policy| {
            providers::check(&policy)?;
            Ok(policy)
        });
    match loaded {
        Ok(policy) => {
            if let Some(organization) = policy.organization()
                && matches!(command, Command::Serve)
            {
                tracing::info!(
                    organization,
                    locked = ?policy.locked_settings(),
                    drivers = ?policy.allowed_drivers(),
                    updates = ?policy.update_mode(),
                    update_feed = policy.update_feed().map(rein_managed_policy::UpdateFeed::as_str),
                    stable_only = policy.stable_only(),
                    "an administrator manages this computer"
                );
            }
            let _ = CURRENT.set(Arc::new(policy));
            Ok(())
        }
        Err(error)
            if matches!(
                command,
                Command::Serve
                    | Command::Up { .. }
                    | Command::Pair { .. }
                    | Command::Update { .. }
                    // The policy may name the only feed this may read.
                    | Command::FetchRelease { .. }
            ) =>
        {
            Err(error.context("this computer's managed policy cannot be enforced"))
        }
        Err(error) => {
            tracing::warn!("this computer's managed policy cannot be enforced: {error:#}");
            Ok(())
        }
    }
}

/// What a connected app is told, so it can explain a refusal.
pub fn summary(policy: &ManagedPolicy) -> Option<ManagedPolicySummary> {
    let managed_harnesses: Vec<_> = policy
        .drivers()
        .filter_map(|(name, _)| providers::parse(name))
        .collect();
    Some(ManagedPolicySummary {
        organization: policy.organization()?.to_owned(),
        support_url: policy.support_url().map(str::to_owned),
        locked_settings: policy.locked_settings(),
        allowed_harnesses: providers::allowed(policy),
        user_agents: providers::allows_user_agents(policy),
        managed_agents: policy
            .instances()
            .iter()
            .map(|instance| instance.id.clone())
            .collect(),
        managed_harnesses: (!managed_harnesses.is_empty()).then_some(managed_harnesses),
        managed_feed: policy.update_feed().map(|_| true),
        stable_only: policy.stable_only().then_some(true),
        updates: policy.update_mode().map(|mode| match mode {
            UpdateMode::Auto => ManagedUpdateMode::Auto,
            UpdateMode::Manual => ManagedUpdateMode::Manual,
            UpdateMode::Off => ManagedUpdateMode::Off,
        }),
    })
}

/// Whether the network listener is on: a locked value, else what a person
/// chose (`chosen`, when they ever did), else the administrator's default,
/// else off.
pub(crate) fn network_access(
    policy: &ManagedPolicy,
    chosen: impl FnOnce() -> Option<bool>,
) -> NetworkAccessChoice {
    let mut value = Map::new();
    policy.apply(Section::Network, &Map::new(), &mut value);
    let managed = value.get("enabled").and_then(Value::as_bool);
    let locked = policy
        .locked_settings()
        .iter()
        .any(|name| name == "network.access");
    match managed {
        Some(enabled) if locked => NetworkAccessChoice {
            enabled,
            locked: true,
        },
        managed => NetworkAccessChoice {
            enabled: chosen().or(managed).unwrap_or(false),
            locked: false,
        },
    }
}

/// See [`network_access`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NetworkAccessChoice {
    pub(crate) enabled: bool,
    pub(crate) locked: bool,
}

/// One settings store's view of the policy.
///
/// Without a policy for the store's section, every method leaves the store's
/// own behaviour, and the bytes it writes, exactly as they were.
#[derive(Clone, Debug)]
pub struct ManagedSettings {
    policy: Arc<ManagedPolicy>,
    section: Section,
}

impl ManagedSettings {
    /// The policy as it applies to `section`.
    pub fn new(policy: &Arc<ManagedPolicy>, section: Section) -> Self {
        Self {
            policy: Arc::clone(policy),
            section,
        }
    }

    /// Whether the policy names any setting of this store.
    pub fn active(&self) -> bool {
        self.policy.manages(self.section)
    }

    /// `loaded`, which the store read from `stored` (its file's bytes, when
    /// there are any), with the policy over it.
    pub fn effective<T: Serialize + DeserializeOwned>(
        &self,
        stored: Option<&[u8]>,
        loaded: T,
    ) -> Result<T, String> {
        if !self.active() {
            return Ok(loaded);
        }
        let mut value = object(&loaded)?;
        self.policy.apply(self.section, &saved(stored), &mut value);
        serde_json::from_value(Value::Object(value))
            .map_err(|error| format!("the managed policy's values do not fit: {error}"))
    }

    /// Report lock refusals at the protocol boundary before path validation
    /// or a disk write. Stores also enforce their policy for non-UI callers.
    pub(crate) fn authorize<T: Serialize>(
        &self,
        next: &T,
    ) -> Result<(), rein_protocol::ProtoError> {
        use rein_protocol::{ProtoError, ProtoErrorCode};
        if !self.active() {
            return Ok(());
        }
        let value =
            object(next).map_err(|message| ProtoError::plain(ProtoErrorCode::Internal, message))?;
        if let Some(message) = self.policy.refusal(self.section, &value) {
            return Err(ProtoError::plain(ProtoErrorCode::Forbidden, message));
        }
        Ok(())
    }

    /// Refuses `next` when it changes a locked setting.
    pub fn check<T: Serialize>(&self, next: &T) -> Result<(), String> {
        if !self.active() {
            return Ok(());
        }
        match self.policy.refusal(self.section, &object(next)?) {
            Some(refusal) => Err(refusal),
            None => Ok(()),
        }
    }

    /// The bytes to save at `path` for `next`, without the policy's values.
    pub fn encode<T: Serialize>(&self, path: &Path, next: &T) -> Result<Vec<u8>, String> {
        let encoded = if self.active() {
            let stored = saved(std::fs::read(path).ok().as_deref());
            let value = self.policy.to_store(self.section, &stored, object(next)?);
            serde_json::to_vec_pretty(&value)
        } else {
            serde_json::to_vec_pretty(next)
        };
        encoded.map_err(|error| error.to_string())
    }
}

fn object<T: Serialize>(value: &T) -> Result<Map<String, Value>, String> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("the settings are not an object".to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

/// What a person saved: a file that is missing or unreadable holds nothing,
/// as its store reads it.
fn saved(bytes: Option<&[u8]>) -> Map<String, Value> {
    bytes
        .and_then(|bytes| serde_json::from_slice(bytes).ok())
        .unwrap_or_default()
}
