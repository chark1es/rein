//! How rein updates itself on a managed computer: `reind update`, and an
//! update another rein asks for (ADR-095). The desktop app holds to the same
//! policy in its own updater.
//!
//! Which feed is read, and which versions of it count, are decided in
//! [`crate::update::ReleaseClient::for_policy`]. The checks here are for the
//! ways a binary arrives without that client: a rollback, and a copy another
//! computer sends over SSH.

use std::sync::Arc;

use anyhow::Context as _;
use async_trait::async_trait;
use rein_managed_policy::{ManagedPolicy, UpdateMode};
use rein_protocol::{HostUpdateFailure, HostUpdateStage, SelfUpdateMethod};

use crate::host_update::{AvailableListener, Backend, Capability, Failure, Progress};

/// Refuses `reind update` in every form, `--check` and `--rollback` included,
/// when the policy turns updates off. `--force` does not get past it.
pub fn check_command(policy: &ManagedPolicy) -> anyhow::Result<()> {
    if policy.allows_updates() {
        return Ok(());
    }
    anyhow::bail!("{}", policy.updates_message())
}

/// Refuses a version the policy does not allow.
pub fn check_version(policy: &ManagedPolicy, version: &str) -> anyhow::Result<()> {
    if policy.allows_version(version) {
        return Ok(());
    }
    anyhow::bail!("{}", policy.prerelease_message(version))
}

/// Refuses `reind update --rollback` to a pre-release. `kept` asks the kept
/// binary for its version, and only runs when the policy needs to know; one
/// that does not answer is refused.
pub fn check_rollback(
    policy: &ManagedPolicy,
    kept: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    if !policy.stable_only() {
        return Ok(());
    }
    let version = kept().with_context(|| {
        format!(
            "{}, and the previous reind did not say which version it is",
            policy.updates_message()
        )
    })?;
    check_version(policy, &version)
}

/// Refuses a `reind` of `version` that another computer copied here to take
/// this one's place. Where it was downloaded is unknown, so a policy that
/// names a feed never takes one.
pub fn check_copied(policy: &ManagedPolicy, version: &str) -> anyhow::Result<()> {
    check_command(policy)?;
    if let Some(feed) = policy.update_feed() {
        anyhow::bail!(
            "{}: rein comes only from {} here, not from another computer",
            policy.updates_message(),
            feed.as_str()
        );
    }
    check_version(policy, version)
}

/// `backend` held to the policy. `None` is a daemon that needs no backend,
/// because the policy lets it neither check nor install.
pub(crate) fn restrict(
    backend: Option<Arc<dyn Backend>>,
    policy: &Arc<ManagedPolicy>,
) -> Arc<dyn Backend> {
    match (policy.update_mode(), backend) {
        (None | Some(UpdateMode::Auto), Some(backend)) => backend,
        (Some(UpdateMode::Manual), Some(backend)) => Arc::new(ManualBackend(backend)),
        (_, backend) => Arc::new(NoUpdates {
            _backend: backend,
            message: policy.updates_message(),
        }),
    }
}

/// Updates only when a person asks: it names no newer release by itself,
/// because looking for one is the background check.
struct ManualBackend(Arc<dyn Backend>);

#[async_trait]
impl Backend for ManualBackend {
    fn capability(&self) -> Capability {
        self.0.capability()
    }

    async fn prepare(&self, request_id: &str, progress: Progress) -> HostUpdateStage {
        self.0.prepare(request_id, progress).await
    }

    async fn commit(&self, request_id: &str, progress: Progress) -> Result<String, Failure> {
        self.0.commit(request_id, progress).await
    }

    async fn cancel(&self, request_id: &str) {
        self.0.cancel(request_id).await;
    }

    fn watch_available(&self, _listener: AvailableListener) {}
}

/// No updates at all.
struct NoUpdates {
    /// Kept: the desktop app's channel lives as long as its backend.
    _backend: Option<Arc<dyn Backend>>,
    message: String,
}

impl NoUpdates {
    fn failure(&self) -> Failure {
        (
            HostUpdateFailure::Unavailable { blocked: None },
            Some(self.message.clone()),
        )
    }
}

#[async_trait]
impl Backend for NoUpdates {
    fn capability(&self) -> Capability {
        // No `blocked` reason: an older app could not read a new one, and the
        // hello's policy summary already says who manages updates.
        Capability {
            method: SelfUpdateMethod::None,
            ..Capability::default()
        }
    }

    async fn prepare(&self, _request_id: &str, _progress: Progress) -> HostUpdateStage {
        let (failure, detail) = self.failure();
        HostUpdateStage::Failed { failure, detail }
    }

    async fn commit(&self, _request_id: &str, _progress: Progress) -> Result<String, Failure> {
        Err(self.failure())
    }

    async fn cancel(&self, _request_id: &str) {}
}
