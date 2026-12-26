//! What a parent agent can spawn, and checking what it asked for (T3 Code's
//! `orchestrator_capabilities`; ADR-157).
//!
//! The parent agent decides what to run: harness, model, effort, fast tier,
//! computer, project and isolation. `subagent_capabilities` lists, for this
//! computer and each of the account's other computers it can reach, the
//! harnesses installed there and each one's models with the options it
//! reports, all from the harness's own model list (never a hard-coded id).
//! A spawn is checked against the same list on the computer that runs it, so
//! a wrong model or effort is refused with a message the agent can act on.
//! A configured ACP agent is a target of its own, beside the built-in
//! harnesses, with the models and modes it advertised.

use std::sync::Arc;
use std::time::Duration;

use rein_protocol::{HarnessKind, HarnessModel, HarnessModelStatus, RuntimeMode};
use serde::{Deserialize, Serialize};

use super::agents::Target;
use super::follow::CallError;
use super::{Inner, SubagentError, SubagentManager};

/// How long another computer gets to list what it can run.
const REMOTE_WAIT: Duration = Duration::from_secs(8);

/// How long a capabilities read waits for a harness whose models were never
/// read before.
const DETECT_WAIT: Duration = Duration::from_secs(5);

/// One model a harness can run, with the options it reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapability {
    /// The id `spawn_subagent` takes as `model`.
    pub id: String,
    /// The harness's label, when it differs from the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The model the harness runs when none is named.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    /// The effort levels `effort` takes for this model, in the harness's
    /// order. Empty when the harness lists none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    /// The level it runs at when none is named, when the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// The harness says this model has no effort control.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub effort_unsupported: bool,
    /// Whether it offers the fast tier, when a session on this computer has
    /// reported it; absent while unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

/// `model` as a capability, with what is known about its fast tier.
pub(super) fn model_capability(model: &HarnessModel, fast: Option<bool>) -> ModelCapability {
    ModelCapability {
        id: model.id.clone(),
        label: model
            .display_name
            .clone()
            .filter(|label| label != &model.id),
        default: model.is_default,
        efforts: model.efforts.clone(),
        default_effort: model.default_effort.clone(),
        effort_unsupported: model.effort_unsupported,
        fast,
    }
}

/// One harness installed on a computer, or one ACP agent configured there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCapability {
    /// The id `spawn_subagent` takes as `harness`.
    pub harness: String,
    /// For `acp`, the configured agent this entry is: the id
    /// `spawn_subagent` takes as `agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// That agent's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The permission modes it can run in; `plan` is among them when it has
    /// a plan mode. Empty while an agent's are unknown, and from a computer
    /// on an older rein.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<RuntimeMode>,
    /// Where its model list stands: `ready`, `detecting`, `error`,
    /// `unavailable`, `updating` while an update replaces its CLI
    /// (ADR-227), or `unchecked` for an ACP agent rein has not asked yet.
    /// Models are checked only against a `ready` list.
    pub models_status: String,
    /// Its models, from its own list.
    pub models: Vec<ModelCapability>,
}

/// What one computer can run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerCapability {
    /// Its name, which `host` takes.
    pub name: String,
    /// Its host id, which `host` takes too.
    pub host: String,
    /// This computer, where the parent runs.
    pub here: bool,
    /// Whether it answered now. An unreachable computer lists no harnesses.
    pub reachable: bool,
    /// Why it could not be read, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its harnesses.
    pub harnesses: Vec<HarnessCapability>,
}

/// The slug a harness goes by in the tools (`claude-code`, `codex`, ...).
pub(super) fn tool_slug(kind: HarnessKind) -> &'static str {
    kind.slug()
}

pub(super) fn status_word(status: HarnessModelStatus) -> &'static str {
    match status {
        HarnessModelStatus::Detecting => "detecting",
        HarnessModelStatus::Ready => "ready",
        HarnessModelStatus::Error => "error",
        HarnessModelStatus::Unavailable => "unavailable",
    }
}

impl SubagentManager {
    /// What this computer and each of the account's other computers can run,
    /// for the parent agent's `subagent_capabilities`.
    pub async fn capabilities(&self) -> Vec<ComputerCapability> {
        self.inner.computer_capabilities().await
    }
}

impl Inner {
    async fn computer_capabilities(self: &Arc<Self>) -> Vec<ComputerCapability> {
        let host = self.threads.local_host();
        let name = self
            .here
            .get()
            .map(|here| (here.name)())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| host.as_str().to_owned());
        let mut computers = vec![ComputerCapability {
            name,
            host: host.as_str().to_owned(),
            here: true,
            reachable: true,
            error: None,
            harnesses: self.local_capabilities().await,
        }];
        let peers = self.followers.peers();
        let reads = peers.into_iter().map(|peer| {
            let this = Arc::clone(self);
            async move {
                let mut computer = ComputerCapability {
                    name: peer.name.clone(),
                    host: peer.host.as_str().to_owned(),
                    here: false,
                    reachable: false,
                    error: None,
                    harnesses: Vec::new(),
                };
                if !peer.online {
                    computer.error = Some("offline".into());
                    return computer;
                }
                match this
                    .call(
                        &peer.host,
                        "capabilities",
                        serde_json::json!({}),
                        REMOTE_WAIT,
                    )
                    .await
                {
                    Ok(value) => match serde_json::from_value::<Vec<HarnessCapability>>(value) {
                        Ok(harnesses) => {
                            computer.reachable = true;
                            computer.harnesses = harnesses;
                        }
                        Err(error) => {
                            computer.error = Some(format!("an unreadable answer: {error}"))
                        }
                    },
                    Err(CallError::Refused(error)) => computer.error = Some(error.message),
                    Err(CallError::NotSent(reason) | CallError::Lost(reason)) => {
                        computer.error = Some(format!("can't reach it: {reason}"));
                    }
                }
                computer
            }
        });
        computers.extend(futures::future::join_all(reads).await);
        computers
    }

    /// The harnesses installed on this computer and their models, from the
    /// daemon's model lists. A list never read before is waited on briefly.
    ///
    /// A harness whose CLI an update is replacing (ADR-227) is never run to
    /// find out: it is listed as `updating`, with no models, so nothing is
    /// checked against it and its child's session waits for the update.
    pub(super) async fn local_capabilities(&self) -> Vec<HarnessCapability> {
        let available: Vec<HarnessKind> = self
            .catalog
            .available()
            .into_iter()
            .filter(|kind| *kind != HarnessKind::Acp)
            .collect();
        let updating: Vec<HarnessKind> = available
            .iter()
            .copied()
            .filter(|kind| self.threads.harness_updating(*kind))
            .collect();
        let kinds: Vec<HarnessKind> = available
            .iter()
            .copied()
            .filter(|kind| !updating.contains(kind) && self.catalog.detect(*kind).is_some())
            .collect();
        let listed = |kind: HarnessKind| updating.contains(&kind) || kinds.contains(&kind);
        let row =
            |kind: HarnessKind, status: &str, models: Vec<ModelCapability>| HarnessCapability {
                harness: tool_slug(kind).to_owned(),
                agent: None,
                agent_name: None,
                modes: rein_harness::thread_controls(kind).modes,
                models_status: status.to_owned(),
                models,
            };
        let fast = self.fast_answers().await;
        let Some(models) = self.models.get() else {
            return available
                .into_iter()
                .filter(|kind| listed(*kind))
                .map(|kind| {
                    let status = if updating.contains(&kind) {
                        "updating"
                    } else {
                        "unavailable"
                    };
                    row(kind, status, Vec::new())
                })
                .chain(self.agent_capabilities())
                .collect();
        };
        let deadline = tokio::time::Instant::now() + DETECT_WAIT;
        let catalogs = loop {
            // Only the harnesses not being updated: reading a list never
            // read before runs the CLI.
            let catalogs: Vec<_> = kinds
                .iter()
                .flat_map(|kind| models.list(false, Some(*kind), None, false))
                .collect();
            let detecting = catalogs.iter().any(|catalog| {
                kinds.contains(&catalog.harness) && catalog.status == HarnessModelStatus::Detecting
            });
            if !detecting || tokio::time::Instant::now() >= deadline {
                break catalogs;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        available
            .into_iter()
            .filter(|kind| listed(*kind))
            .map(|kind| {
                if updating.contains(&kind) {
                    return row(kind, "updating", Vec::new());
                }
                let catalog = catalogs
                    .iter()
                    .find(|catalog| catalog.harness == kind && catalog.agent_id.is_none());
                row(
                    kind,
                    catalog
                        .map(|catalog| status_word(catalog.status))
                        .unwrap_or("unavailable"),
                    catalog
                        .map(|catalog| {
                            catalog
                                .models
                                .iter()
                                .map(|model| {
                                    let fast = fast.get(&(kind, model.id.clone())).copied();
                                    model_capability(model, fast)
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                )
            })
            .chain(self.agent_capabilities())
            .collect()
    }

    /// What this computer's sessions reported about each model's fast tier.
    async fn fast_answers(&self) -> std::collections::HashMap<(HarnessKind, String), bool> {
        let mut answers = std::collections::HashMap::new();
        let threads = self
            .threads
            .list_threads(&rein_protocol::ThreadFilter {
                include_children: true,
                ..rein_protocol::ThreadFilter::default()
            })
            .await;
        for thread in threads {
            for (model, fast) in thread.fast_models.into_iter().flatten() {
                answers.insert((thread.harness, model), fast);
            }
        }
        answers
    }

    /// Checks what the caller chose against this computer's list for
    /// `target`: a chosen model must be one it lists, a chosen effort one
    /// the model takes, and a chosen fast tier only where it is not known to
    /// be missing. What was inherited or defaulted is not checked, so a
    /// parent's own setting never stops its child. A list that is not ready
    /// checks nothing. `model` is the resolved model (`default` runs the
    /// harness's own).
    pub(super) async fn check_target(
        &self,
        target: &Target,
        model: &str,
        chosen: Chosen,
        effort: Option<&str>,
        fast: bool,
    ) -> Result<(), SubagentError> {
        if !chosen.any() {
            return Ok(());
        }
        let capabilities = self.local_capabilities().await;
        check_target(&capabilities, target, model, chosen, effort, fast)
    }
}

/// Which parts of a target the caller named, rather than inherited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chosen {
    /// The model.
    #[serde(default)]
    pub model: bool,
    /// The effort level.
    #[serde(default)]
    pub effort: bool,
    /// The fast tier.
    #[serde(default)]
    pub fast: bool,
}

impl Chosen {
    /// What a spawn request names explicitly.
    pub(super) fn of(request: &rein_protocol::SpawnSubagentRequest) -> Self {
        let named = |value: &Option<String>| {
            value
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        };
        Self {
            model: named(&request.model),
            effort: named(&request.reasoning_effort),
            fast: request.fast == Some(true),
        }
    }

    fn any(self) -> bool {
        self.model || self.effort || self.fast
    }
}

/// [`Inner::check_target`] against a capabilities list.
pub(super) fn check_target(
    capabilities: &[HarnessCapability],
    target: &Target,
    model: &str,
    chosen: Chosen,
    effort: Option<&str>,
    fast: bool,
) -> Result<(), SubagentError> {
    let effort = effort.filter(|_| chosen.effort);
    let fast = fast && chosen.fast;
    let slug = tool_slug(target.harness);
    let Some(listed) = capabilities
        .iter()
        .find(|entry| entry.harness == slug && entry.agent == target.agent_id)
    else {
        // The installed check refuses a missing harness with its own message.
        return Ok(());
    };
    // An ACP agent is named by its own id, not by the harness it shares.
    let slug = target.agent_id.as_deref().unwrap_or(slug);
    if listed.models_status != "ready" || listed.models.is_empty() {
        return Ok(());
    }
    let model = model.trim();
    let named = super::names_a_model(Some(model));
    let entry = if named && chosen.model {
        match listed.models.iter().find(|entry| entry.id == model) {
            Some(entry) => Some(entry),
            None => {
                return Err(SubagentError::Invalid(format!(
                    "{slug} has no model \"{model}\" on this computer; its models: {}. Call \
                     subagent_capabilities for the list, or omit model",
                    model_names(listed)
                )));
            }
        }
    } else if named {
        // An inherited model this list does not name is the harness's to
        // judge; nothing more is checked against it.
        listed.models.iter().find(|entry| entry.id == model)
    } else {
        listed.models.iter().find(|entry| entry.default)
    };
    if let Some(effort) = effort.map(str::trim).filter(|effort| !effort.is_empty())
        && let Some(entry) = entry
    {
        if entry.effort_unsupported {
            return Err(SubagentError::Invalid(format!(
                "{} on {slug} has no effort setting; omit effort",
                entry.id
            )));
        }
        if !entry.efforts.is_empty() && !entry.efforts.iter().any(|level| level == effort) {
            return Err(SubagentError::Invalid(format!(
                "{} on {slug} takes effort {}, not \"{effort}\"",
                entry.id,
                entry.efforts.join(", ")
            )));
        }
    }
    if fast && entry.is_some_and(|entry| entry.fast == Some(false)) {
        return Err(SubagentError::Invalid(format!(
            "{} on {slug} has no fast tier; omit fast",
            entry.map(|entry| entry.id.as_str()).unwrap_or(model)
        )));
    }
    Ok(())
}

fn model_names(listed: &HarnessCapability) -> String {
    const SHOWN: usize = 12;
    let mut names: Vec<&str> = listed
        .models
        .iter()
        .take(SHOWN)
        .map(|entry| entry.id.as_str())
        .collect();
    if listed.models.len() > SHOWN {
        names.push("…");
    }
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(harness: HarnessKind) -> Target {
        Target {
            harness,
            agent_id: None,
            same_as_parent: false,
        }
    }

    fn codex() -> Vec<HarnessCapability> {
        vec![HarnessCapability {
            harness: "codex".into(),
            agent: None,
            agent_name: None,
            modes: Vec::new(),
            models_status: "ready".into(),
            models: vec![
                ModelCapability {
                    id: "gpt-a".into(),
                    label: None,
                    default: true,
                    efforts: vec!["low".into(), "high".into()],
                    default_effort: Some("low".into()),
                    effort_unsupported: false,
                    fast: Some(false),
                },
                ModelCapability {
                    id: "gpt-b".into(),
                    label: None,
                    default: false,
                    efforts: Vec::new(),
                    default_effort: None,
                    effort_unsupported: true,
                    fast: None,
                },
            ],
        }]
    }

    const ALL: Chosen = Chosen {
        model: true,
        effort: true,
        fast: true,
    };

    #[test]
    fn what_was_inherited_is_not_checked() {
        let caps = codex();
        let inherited = Chosen::default();
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "gpt-old",
                inherited,
                Some("max"),
                true
            )
            .is_ok()
        );
        // A chosen effort on an inherited model the list does not know.
        let effort_only = Chosen {
            effort: true,
            ..Chosen::default()
        };
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "gpt-old",
                effort_only,
                Some("max"),
                false
            )
            .is_ok()
        );
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "gpt-a",
                effort_only,
                Some("max"),
                false
            )
            .is_err()
        );
    }

    #[test]
    fn a_target_is_checked_against_the_harness_reported_models() {
        let caps = codex();
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "gpt-a",
                ALL,
                Some("high"),
                false
            )
            .is_ok()
        );
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "default",
                ALL,
                Some("low"),
                false
            )
            .is_ok()
        );
        // An unknown model names the real ones and the tool to ask.
        let error = check_target(&caps, &on(HarnessKind::Codex), "gpt-z", ALL, None, false)
            .expect_err("unknown model")
            .to_string();
        assert!(error.contains("gpt-a, gpt-b"), "{error}");
        assert!(error.contains("subagent_capabilities"), "{error}");
        // An effort the model does not take, or a model without effort.
        let error = check_target(
            &caps,
            &on(HarnessKind::Codex),
            "gpt-a",
            ALL,
            Some("max"),
            false,
        )
        .expect_err("bad effort")
        .to_string();
        assert!(error.contains("low, high"), "{error}");
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "gpt-b",
                ALL,
                Some("low"),
                false
            )
            .is_err()
        );
        // Fast where it is known missing; unknown is left to the harness.
        assert!(check_target(&caps, &on(HarnessKind::Codex), "gpt-a", ALL, None, true).is_err());
        assert!(check_target(&caps, &on(HarnessKind::Codex), "gpt-b", ALL, None, true).is_ok());
    }

    #[test]
    fn a_list_that_is_not_ready_checks_nothing() {
        let mut caps = codex();
        caps[0].models_status = "detecting".into();
        assert!(
            check_target(
                &caps,
                &on(HarnessKind::Codex),
                "anything",
                ALL,
                Some("max"),
                true
            )
            .is_ok()
        );
        assert!(check_target(&caps, &on(HarnessKind::Opencode), "x", ALL, None, false).is_ok());
    }
}
