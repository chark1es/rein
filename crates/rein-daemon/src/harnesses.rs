//! Harness selection.
//!
//! The daemon talks to [`rein_harness::Harness`] only; it never knows how a
//! vendor protocol works. Adapters are supplied through an injectable catalog so
//! tests use `FakeHarness` and production can plug in the registry the harness
//! crate grows. When the real registry lands this module is the single place
//! that adapts it.

use std::collections::HashMap;
use std::sync::Arc;

use rein_harness::{Detection, Harness, HarnessInstall};
use rein_protocol::{HarnessKind, ProtoError, ProtoErrorCode};

/// The set of adapters this daemon can start.
pub trait HarnessCatalog: Send + Sync {
    /// Returns the adapter for `kind` when it is registered.
    fn get(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>>;

    /// Why an administrator's policy keeps `kind` from running here; `None`
    /// when no policy does. A harness that is only missing is not denied.
    fn policy_denial(&self, _kind: HarnessKind) -> Option<String> {
        None
    }

    /// Explain a failed lookup without guessing which policy the caller uses.
    fn unavailable_reason(&self, kind: HarnessKind) -> String {
        format!("no {kind:?} adapter is available in this daemon build")
    }

    /// Harness kinds this build can run.
    fn available(&self) -> Vec<HarnessKind>;

    /// Detection information for one harness, when registered and installed.
    fn detect(&self, kind: HarnessKind) -> Option<HarnessInstall>;

    /// Like [`Self::detect`], telling a CLI that did not answer `--version`
    /// in time from one that is not installed.
    fn detect_install(&self, kind: HarnessKind) -> Detection {
        self.detect(kind)
            .map_or(Detection::Missing, Detection::Installed)
    }
}

/// What a person can do about a harness a policy denies.
pub(crate) const POLICY_DENIAL_HINT: &str = "Use another agent, or ask them to allow this one.";

/// Refuses `kind` when an administrator's policy denies it, before anything
/// reports it as missing or offers to install it.
pub(crate) fn check_policy(
    catalog: &dyn HarnessCatalog,
    kind: HarnessKind,
) -> Result<(), ProtoError> {
    match catalog.policy_denial(kind) {
        Some(reason) => Err(ProtoError::new(
            ProtoErrorCode::Forbidden,
            format!("{reason}."),
            POLICY_DENIAL_HINT,
        )),
        None => Ok(()),
    }
}

/// A deterministic catalog built from registered adapters.
#[derive(Clone, Default)]
pub struct StaticHarnessCatalog {
    harnesses: HashMap<HarnessKind, Arc<dyn Harness>>,
}

impl StaticHarnessCatalog {
    /// An empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// A catalog with one adapter.
    pub fn with(harness: Arc<dyn Harness>) -> Self {
        let mut catalog = Self::new();
        catalog.register(harness);
        catalog
    }

    /// Registers (or replaces) an adapter.
    pub fn register(&mut self, harness: Arc<dyn Harness>) {
        self.harnesses.insert(harness.kind(), harness);
    }

    /// Builder form of [`StaticHarnessCatalog::register`].
    pub fn and(mut self, harness: Arc<dyn Harness>) -> Self {
        self.register(harness);
        self
    }
}

impl HarnessCatalog for StaticHarnessCatalog {
    fn get(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>> {
        self.harnesses.get(&kind).cloned()
    }

    fn available(&self) -> Vec<HarnessKind> {
        // A generic ACP agent is not a startable kind by itself: a thread must
        // name a configured instance (`agent_id`). Host summaries and pickers
        // list those instances separately, so the bare kind is left out here.
        self.harnesses
            .keys()
            .copied()
            .filter(|kind| *kind != HarnessKind::Acp)
            .collect()
    }

    fn detect(&self, kind: HarnessKind) -> Option<HarnessInstall> {
        self.harnesses
            .get(&kind)
            .and_then(|harness| harness.detect())
    }

    fn detect_install(&self, kind: HarnessKind) -> Detection {
        self.harnesses
            .get(&kind)
            .map_or(Detection::Missing, |harness| harness.detect_install())
    }
}

/// Stable iteration order for harness kinds in diagnostics and host summaries.
pub fn all_harness_kinds() -> [HarnessKind; 4] {
    [
        HarnessKind::ClaudeCode,
        HarnessKind::Codex,
        HarnessKind::Opencode,
        HarnessKind::Antigravity,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_harness::FakeHarness;

    #[test]
    fn catalog_exposes_registered_harnesses() {
        let catalog = StaticHarnessCatalog::new().and(Arc::new(FakeHarness::new()));
        assert_eq!(catalog.available(), vec![HarnessKind::ClaudeCode]);
        assert!(catalog.get(HarnessKind::ClaudeCode).is_some());
        assert!(catalog.get(HarnessKind::Codex).is_none());
        assert!(catalog.detect(HarnessKind::ClaudeCode).is_some());
    }

    #[test]
    fn undetected_harness_reports_none() {
        let catalog = StaticHarnessCatalog::with(Arc::new(FakeHarness::undetected()));
        assert!(catalog.get(HarnessKind::ClaudeCode).is_some());
        assert!(catalog.detect(HarnessKind::ClaudeCode).is_none());
    }

    #[test]
    fn acp_is_not_a_startable_kind_on_its_own() {
        let catalog = StaticHarnessCatalog::with(Arc::new(rein_harness::GenericAcpHarness::new(
            Arc::new(rein_harness::StaticAcpAgents::new()),
        )));
        assert!(
            !catalog.available().contains(&HarnessKind::Acp),
            "a configured instance is what a thread starts, not the bare kind"
        );
        assert!(catalog.get(HarnessKind::Acp).is_some());
    }
}
