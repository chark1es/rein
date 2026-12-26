//! Which agents run on a managed computer.
//!
//! Every way a thread, a subagent, a workflow, a model list or an installer
//! reaches a built-in harness goes through the [`HarnessCatalog`], so a
//! driver the policy leaves out is simply not in it. A driver whose program
//! the policy pins is in it as an adapter that starts only that program
//! ([`programs`]).

use std::sync::Arc;

use rein_harness::{Detection, Harness, HarnessInstall, HarnessProgram, ManagedPrograms};
use rein_managed_policy::ManagedPolicy;
use rein_protocol::{AcpAgentSpec, AcpWorkingDir, HarnessKind};

use crate::harnesses::HarnessCatalog;

/// Refuses a policy that names a driver this build does not know: allowing
/// only it would look like a working restriction. A pinned program this build
/// could not run as written is refused for the same reason.
pub fn check(policy: &ManagedPolicy) -> anyhow::Result<()> {
    for name in policy.allowed_drivers().unwrap_or_default() {
        if parse(name).is_none() {
            anyhow::bail!("providers.allowedDrivers: this rein has no driver `{name}`");
        }
    }
    programs(policy)?;
    Ok(())
}

/// The programs the policy pins for the built-in drivers.
pub fn programs(policy: &ManagedPolicy) -> anyhow::Result<ManagedPrograms> {
    policy
        .drivers()
        .map(|(name, driver)| {
            let kind = parse(name).ok_or_else(|| {
                anyhow::anyhow!("providers.drivers: this rein has no driver `{name}`")
            })?;
            let program = HarnessProgram::managed(
                kind,
                &driver.path,
                driver.args.clone(),
                driver.env.clone(),
            )
            .map_err(|error| anyhow::anyhow!("providers.drivers.{name}: {error}"))?;
            Ok((kind, program))
        })
        .collect()
}

/// What the skill service may treat as present: the drivers the policy allows,
/// and for a pinned one the program at its pin and no other.
pub(crate) fn skill_access(
    policy: &ManagedPolicy,
    programs: &ManagedPrograms,
) -> rein_skills::HarnessAccess {
    rein_skills::HarnessAccess {
        allowed: allowed(policy),
        programs: programs
            .iter()
            .map(|(kind, program)| (*kind, program.path().to_path_buf()))
            .collect(),
    }
}

pub(super) fn parse(name: &str) -> Option<HarnessKind> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
}

/// Whether the policy lets `kind` run.
pub fn allows(policy: &ManagedPolicy, kind: HarnessKind) -> bool {
    allowed(policy).is_none_or(|allowed| allowed.contains(&kind))
}

/// The only harnesses that may run; `None` allows every one.
pub(super) fn allowed(policy: &ManagedPolicy) -> Option<Vec<HarnessKind>> {
    policy
        .allowed_drivers()
        .map(|names| names.iter().filter_map(|name| parse(name)).collect())
}

/// `catalog` without the drivers the policy leaves out.
pub fn restrict(
    catalog: Arc<dyn HarnessCatalog>,
    policy: &Arc<ManagedPolicy>,
) -> Arc<dyn HarnessCatalog> {
    match allowed(policy) {
        None => catalog,
        Some(allowed) => Arc::new(RestrictedCatalog { catalog, allowed }),
    }
}

struct RestrictedCatalog {
    catalog: Arc<dyn HarnessCatalog>,
    allowed: Vec<HarnessKind>,
}

impl HarnessCatalog for RestrictedCatalog {
    fn get(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>> {
        self.allowed
            .contains(&kind)
            .then(|| self.catalog.get(kind))
            .flatten()
    }

    fn policy_denial(&self, kind: HarnessKind) -> Option<String> {
        if self.allowed.contains(&kind) {
            self.catalog.policy_denial(kind)
        } else {
            Some(format!(
                "The administrator has disabled {} on this computer",
                kind.slug()
            ))
        }
    }

    fn unavailable_reason(&self, kind: HarnessKind) -> String {
        self.policy_denial(kind)
            .unwrap_or_else(|| self.catalog.unavailable_reason(kind))
    }

    fn available(&self) -> Vec<HarnessKind> {
        let mut available = self.catalog.available();
        available.retain(|kind| self.allowed.contains(kind));
        available
    }

    fn detect(&self, kind: HarnessKind) -> Option<HarnessInstall> {
        self.allowed
            .contains(&kind)
            .then(|| self.catalog.detect(kind))
            .flatten()
    }

    fn detect_install(&self, kind: HarnessKind) -> Detection {
        if self.allowed.contains(&kind) {
            self.catalog.detect_install(kind)
        } else {
            Detection::Missing
        }
    }
}

/// The administrator's own agents, as the ACP agent list holds them.
pub(crate) fn managed_agents(policy: &ManagedPolicy) -> Vec<AcpAgentSpec> {
    policy
        .instances()
        .iter()
        .map(|instance| AcpAgentSpec {
            id: instance.id.clone(),
            name: instance.name.clone(),
            command: instance.command.clone(),
            args: instance.args.clone(),
            env: instance.env.clone(),
            working_dir: match &instance.working_directory {
                Some(path) => AcpWorkingDir::FixedPath { path: path.clone() },
                None => AcpWorkingDir::ThreadWorkspace,
            },
        })
        .collect()
}

/// Whether people may configure and run ACP agents of their own.
pub(crate) fn allows_user_agents(policy: &ManagedPolicy) -> bool {
    policy.allows_user_instances() && allows(policy, HarnessKind::Acp)
}
