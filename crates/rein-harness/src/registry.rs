//! The adapter registry the daemon resolves harnesses through.
//!
//! Every built-in adapter (Claude Code, Codex, OpenCode and Antigravity) is
//! registered here; the daemon must never match on a concrete adapter type,
//! only on [`rein_protocol::HarnessKind`].

use std::sync::Arc;

use rein_protocol::HarnessKind;

use crate::{
    AntigravityHarness, ClaudeCodeHarness, CodexHarness, Harness, HarnessInstall, ManagedPrograms,
    OpenCodeHarness,
};

/// Returns one adapter instance per built-in harness.
///
/// Detected installs are resolved lazily by [`Harness::detect`], so the
/// registry is cheap to build at daemon start even when nothing is installed.
pub fn builtin_adapters() -> Vec<Arc<dyn Harness>> {
    builtin_adapters_with(&ManagedPrograms::new())
}

/// [`builtin_adapters`], where a harness with a program in `managed` starts
/// that program and never looks for another.
pub fn builtin_adapters_with(managed: &ManagedPrograms) -> Vec<Arc<dyn Harness>> {
    let program = |kind| managed.get(&kind).cloned();
    vec![
        Arc::new(program(HarnessKind::ClaudeCode).map_or_else(
            ClaudeCodeHarness::new,
            ClaudeCodeHarness::with_managed_program,
        )),
        Arc::new(
            program(HarnessKind::Codex)
                .map_or_else(CodexHarness::new, CodexHarness::with_managed_program),
        ),
        Arc::new(
            program(HarnessKind::Opencode)
                .map_or_else(OpenCodeHarness::new, OpenCodeHarness::with_managed_program),
        ),
        Arc::new(program(HarnessKind::Antigravity).map_or_else(
            AntigravityHarness::new,
            AntigravityHarness::with_managed_program,
        )),
    ]
}

/// The set of adapters the daemon can pick from.
#[derive(Clone)]
pub struct HarnessRegistry {
    adapters: Vec<Arc<dyn Harness>>,
}

impl HarnessRegistry {
    /// Builds a registry containing every built-in adapter.
    pub fn new() -> Self {
        Self {
            adapters: builtin_adapters(),
        }
    }

    /// Builds a registry from an explicit adapter list (tests, plugins).
    pub fn with_adapters(adapters: Vec<Arc<dyn Harness>>) -> Self {
        Self { adapters }
    }

    /// All registered adapters, in registration order.
    pub fn all(&self) -> &[Arc<dyn Harness>] {
        &self.adapters
    }

    /// Looks up the adapter for one harness kind.
    pub fn get(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>> {
        self.adapters
            .iter()
            .find(|adapter| adapter.kind() == kind)
            .cloned()
    }

    /// The harness kinds with a usable installation on this host.
    pub fn detected(&self) -> Vec<(HarnessKind, HarnessInstall)> {
        self.adapters
            .iter()
            .filter_map(|adapter| adapter.detect().map(|install| (adapter.kind(), install)))
            .collect()
    }

    /// The adapter for `kind`, but only when it is installed.
    pub fn detected_adapter(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>> {
        self.get(kind).filter(|adapter| adapter.detect().is_some())
    }
}

impl Default for HarnessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_exposes_claude_code() {
        let registry = HarnessRegistry::new();
        let adapter = registry
            .get(HarnessKind::ClaudeCode)
            .expect("claude adapter");
        assert_eq!(adapter.kind(), HarnessKind::ClaudeCode);
        assert!(registry.get(HarnessKind::Antigravity).is_some());
    }

    #[test]
    fn the_registry_exposes_codex() {
        let registry = HarnessRegistry::new();
        let adapter = registry.get(HarnessKind::Codex).expect("codex adapter");
        assert_eq!(adapter.kind(), HarnessKind::Codex);
    }

    #[test]
    fn the_registry_exposes_opencode() {
        let registry = HarnessRegistry::new();
        let adapter = registry
            .get(HarnessKind::Opencode)
            .expect("opencode adapter");
        assert_eq!(adapter.kind(), HarnessKind::Opencode);
    }

    #[test]
    fn a_pinned_program_reaches_its_own_adapter_only() {
        // Never there, so nothing on this machine is started.
        let path = if cfg!(windows) {
            r"C:\rein-test-missing\cli.exe"
        } else {
            "/rein-test-missing/cli"
        };
        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Opencode,
            HarnessKind::Antigravity,
        ] {
            let program =
                crate::HarnessProgram::managed(kind, path, Vec::new(), Default::default())
                    .expect("a valid pin");
            let managed = ManagedPrograms::from([(kind, program.clone())]);
            for adapter in builtin_adapters_with(&managed) {
                if adapter.kind() == kind {
                    assert_eq!(adapter.managed_program(), Some(&program));
                    assert_eq!(adapter.detect(), None, "{kind:?} used another copy");
                    assert_eq!(adapter.detect_install(), crate::Detection::Missing);
                } else {
                    assert_eq!(adapter.managed_program(), None);
                }
            }
        }
    }
}
