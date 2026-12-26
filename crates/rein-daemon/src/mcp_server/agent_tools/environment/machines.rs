//! The computers on the person's account, and asking to link or unlink one.

use std::time::Duration;

use chrono::{DateTime, Utc};
use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{ConnectErrorBody, HostId, MachineSummary};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AgentToolsProvider, structured};
use super::EnvironmentServices;
use super::host::{load_words, remote_load};
use crate::hosts::host_id_for;
use crate::mcp_peers::Peer;
use crate::remote::connect::ConnectStatusError;
use crate::subagents::wire::RemoteMachineLoad;

/// The longest reason a pairing request may give, in characters.
pub(super) const MAX_REASON_CHARS: usize = 200;

/// How long a listing waits for rein-connect before it answers with what this
/// computer already knows.
const ACCOUNT_WAIT: Duration = Duration::from_secs(10);

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListArgs {
    #[serde(default)]
    include_load: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PairArgs {
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UnlinkArgs {
    machine: String,
}

/// Another computer of the account.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Linked {
    machine: HostId,
    name: String,
    online: bool,
    /// Off: switched off under Settings → Hosts.
    enabled: bool,
    last_seen: Option<DateTime<Utc>>,
    machine_id: Option<String>,
    /// Its daemon's device, which unlinking revokes. Never shown.
    device_id: Option<String>,
}

/// Where a list of computers came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Account {
    SignedOut,
    Read,
    /// rein-connect did not answer: only the computers known from before.
    Unreachable,
}

impl Account {
    fn word(self) -> &'static str {
        match self {
            Self::SignedOut => "signed_out",
            Self::Read => "read",
            Self::Unreachable => "unreachable",
        }
    }
}

/// The account's other computers. rein-connect's list also has the ones that
/// are switched off; the peers fill in what it left out, or stand alone when
/// it could not be read.
fn linked(peers: &[Peer], account: Option<&[MachineSummary]>, own: Option<&str>) -> Vec<Linked> {
    let mut found: Vec<Linked> = account
        .unwrap_or_default()
        .iter()
        .filter(|machine| own != Some(machine.id.as_str()))
        .map(|machine| {
            let peer = peers
                .iter()
                .find(|peer| peer.machine_id.as_deref() == Some(machine.id.as_str()));
            Linked {
                machine: peer.map_or_else(
                    || match machine.hosts.first() {
                        Some(host) => host_id_for(&host.name, host.distro.as_deref()),
                        None => host_id_for(&machine.name, None),
                    },
                    |peer| peer.host.clone(),
                ),
                name: machine.name.clone(),
                online: machine.online,
                enabled: machine.main_host_enabled(),
                last_seen: machine.last_seen_at.or(machine.last_seen),
                machine_id: Some(machine.id.clone()),
                device_id: machine
                    .daemon_device_id
                    .clone()
                    .or_else(|| peer.and_then(|peer| peer.device_id.clone())),
            }
        })
        .collect();
    for peer in peers {
        // A computer the account no longer lists was just unlinked; one that
        // never had a machine id was not found through the account.
        if peer.machine_id.is_some() && account.is_some() {
            continue;
        }
        found.push(Linked {
            machine: peer.host.clone(),
            name: peer.name.clone(),
            online: peer.online,
            enabled: true,
            last_seen: None,
            machine_id: peer.machine_id.clone(),
            device_id: peer.device_id.clone(),
        });
    }
    found.sort_by_key(|machine| machine.name.to_lowercase());
    found
}

/// The one computer `wanted` names, by host id, account id or name.
fn resolve<'a>(found: &'a [Linked], wanted: &str) -> Result<&'a Linked, ToolError> {
    let wanted = wanted.trim();
    let by_id: Vec<&Linked> = found
        .iter()
        .filter(|machine| {
            machine.machine.as_str() == wanted || machine.machine_id.as_deref() == Some(wanted)
        })
        .collect();
    let matches = if by_id.is_empty() {
        found
            .iter()
            .filter(|machine| machine.name.eq_ignore_ascii_case(wanted))
            .collect()
    } else {
        by_id
    };
    match matches.as_slice() {
        [one] => Ok(one),
        [] => Err(ToolError::tool(format!(
            "no linked computer is called `{wanted}`; machines_list has them"
        ))),
        _ => Err(ToolError::invalid(format!(
            "more than one computer matches `{wanted}`: {}",
            matches
                .iter()
                .map(|machine| format!(
                    "{} ({})",
                    machine.name,
                    machine
                        .machine_id
                        .as_deref()
                        .unwrap_or(machine.machine.as_str())
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn row(machine: &Linked) -> Value {
    let mut row = json!({
        "machine": machine.machine,
        "name": machine.name,
        "this_computer": false,
        "online": machine.online,
        "switched_off": !machine.enabled,
    });
    if let Some(id) = &machine.machine_id {
        row["account_id"] = json!(id);
    }
    if let Some(at) = machine.last_seen {
        row["last_seen"] = json!(at);
    }
    row
}

/// The code of rein-connect's own refusal. A bare status, as a proxy's error
/// page has, carries none.
fn refusal_code(error: &anyhow::Error) -> Option<String> {
    error.chain().find_map(|cause| {
        if let Some(status) = cause.downcast_ref::<ConnectStatusError>() {
            return status.code().map(str::to_owned);
        }
        // `ConnectClient::revoke_device` reports a refusal as text:
        // "rein-connect returned status 403 Forbidden: {body}".
        let text = cause.to_string();
        let (_, body) = text
            .strip_prefix("rein-connect returned status ")?
            .split_once(": ")?;
        serde_json::from_str::<ConnectErrorBody>(body)
            .ok()
            .map(|body| body.code)
    })
}

/// What a refused removal means: `Some` is an answer, `None` a failure worth
/// trying again.
fn removal_status(error: &anyhow::Error) -> Option<&'static str> {
    match refusal_code(error)?.as_str() {
        "scope_required" => Some("needs_person"),
        "device_not_found" => Some("already_unlinked"),
        _ => None,
    }
}

impl AgentToolsProvider {
    async fn environment_linked(&self, services: &EnvironmentServices) -> (Vec<Linked>, Account) {
        let peers = services.peers.peers();
        if !services.connect.is_logged_in() {
            return (linked(&peers, None, None), Account::SignedOut);
        }
        let own = services.connect.machine_id();
        match tokio::time::timeout(ACCOUNT_WAIT, services.connect.machines()).await {
            Ok(Ok(machines)) => (
                linked(&peers, Some(&machines), own.as_deref()),
                Account::Read,
            ),
            _ => (linked(&peers, None, own.as_deref()), Account::Unreachable),
        }
    }

    /// One linked computer's load, or why it was not read. A computer that
    /// is off, or that this one has no link to, is not asked.
    async fn environment_linked_load(
        &self,
        services: &EnvironmentServices,
        machine: &Linked,
    ) -> Result<RemoteMachineLoad, String> {
        if !machine.enabled {
            return Err("it is switched off".into());
        }
        if !machine.online {
            return Err("it is offline".into());
        }
        let known = services
            .peers
            .peers()
            .iter()
            .any(|peer| peer.host == machine.machine);
        let Some(subagents) = self.subagents.as_ref().filter(|_| known) else {
            return Err("this computer has no link to it now".into());
        };
        subagents
            .remote_machine_load(machine.machine.as_str())
            .await
            .map(|found| found.load)
            .map_err(|error| error.to_string())
    }

    pub(super) async fn environment_machines(
        &self,
        services: &EnvironmentServices,
        args: ListArgs,
    ) -> CallToolResult {
        let (found, account) = self.environment_linked(services).await;
        let loads = if args.include_load {
            futures::future::join_all(
                found
                    .iter()
                    .map(|machine| self.environment_linked_load(services, machine)),
            )
            .await
        } else {
            Vec::new()
        };
        let name = services.hosts.computer_name();
        let mut rows = vec![json!({
            "machine": self.host,
            "name": name,
            "this_computer": true,
            "online": true,
            "switched_off": !services.hosts.is_enabled(&self.host),
        })];
        if args.include_load {
            rows[0]["load"] = self.environment_own_load(services).await;
        }
        let mut lines = vec![format!("{name} — this computer ({})", self.host.as_str())];
        for (index, machine) in found.iter().enumerate() {
            let mut row = row(machine);
            let load = loads.get(index).map(|load| match load {
                Ok(load) => {
                    row["load"] = remote_load(load);
                    load_words(load.capacity)
                }
                Err(reason) => {
                    row["load_unavailable"] = json!(reason);
                    format!("its load was not read: {reason}")
                }
            });
            rows.push(row);
            lines.push(format!(
                "{} — {} ({}){}",
                machine.name,
                match (machine.enabled, machine.online) {
                    (false, _) => "switched off",
                    (true, true) => "online",
                    (true, false) => "offline",
                },
                machine.machine.as_str(),
                load.map(|load| format!("; {load}")).unwrap_or_default()
            ));
        }
        match account {
            Account::Read => {}
            Account::SignedOut => {
                lines.push("This computer is not signed in to a rein account.".into());
            }
            Account::Unreachable => lines.push(
                "rein-connect did not answer, so this list may be out of date or incomplete."
                    .into(),
            ),
        }
        structured(
            lines.join("\n"),
            json!({"machines": rows, "account": account.word()}),
        )
    }

    pub(super) async fn environment_pair(
        &self,
        services: &EnvironmentServices,
        scope: &McpScope,
        args: PairArgs,
    ) -> Result<CallToolResult, ToolError> {
        let reason = args.reason.trim();
        if reason.is_empty() || reason.chars().count() > MAX_REASON_CHARS {
            return Err(ToolError::invalid(format!(
                "reason must be 1 to {MAX_REASON_CHARS} characters"
            )));
        }
        if self.redactor.redact(reason) != reason {
            return Err(ToolError::invalid(
                "reason holds something that looks like a credential; leave it out",
            ));
        }
        self.environment_ask(
            services,
            scope,
            "machine_pair_request",
            json!({
                "request": "Link another computer",
                "agent_says": reason,
                "then": "You add it yourself in Settings → Hosts → Add host. The agent never sees a pairing code.",
            }),
        )
        .await?;
        // Approving opens nothing by itself, and the answer says so: a
        // pairing code or sign-in belongs on the person's screen only.
        Ok(structured(
            "The person agreed. No computer is linked yet: ask them to finish in Settings → Hosts → Add host, then check machines_list.",
            json!({
                "status": "approved",
                "linked": false,
                "next": "The person finishes in Settings → Hosts → Add host.",
            }),
        ))
    }

    pub(super) async fn environment_unlink(
        &self,
        services: &EnvironmentServices,
        scope: &McpScope,
        args: UnlinkArgs,
    ) -> Result<CallToolResult, ToolError> {
        let wanted = args.machine.trim();
        let (found, account) = self.environment_linked(services).await;
        check_account(account)?;
        if wanted == self.host.as_str()
            || services.connect.machine_id().as_deref() == Some(wanted)
            || wanted.eq_ignore_ascii_case(&services.hosts.computer_name())
        {
            return Err(ToolError::invalid(
                "that is this computer, which an agent running on it cannot unlink; name another by its id",
            ));
        }
        let machine = resolve(&found, wanted)?.clone();
        let Some(device_id) = machine.device_id.clone() else {
            return Err(ToolError::tool(format!(
                "{} is not linked through the person's account, so it cannot be unlinked here",
                machine.name
            )));
        };
        self.environment_ask(
            services,
            scope,
            "machine_unlink",
            json!({
                "request": "Unlink a computer from your account",
                "computer": machine.name,
                "id": machine.machine_id,
                "effect": "It is signed out of your account, with the rein app on it, until you sign in there again.",
            }),
        )
        .await?;
        // Approved for this computer: a list that changed meanwhile must not
        // turn the approval on another one.
        let (found, account) = self.environment_linked(services).await;
        check_account(account)?;
        let status = if found
            .iter()
            .any(|now| now.device_id.as_deref() == Some(device_id.as_str()))
        {
            match services.connect.revoke_device(&device_id).await {
                Ok(()) => "unlinked",
                Err(error) => match removal_status(&error) {
                    Some(status) => status,
                    None => {
                        tracing::warn!(%error, "could not unlink a computer an agent asked about");
                        return Err(ToolError::tool(
                            "rein-connect did not remove the computer. Check machines_list before trying again.",
                        ));
                    }
                },
            }
        } else {
            "already_unlinked"
        };
        let name = &machine.name;
        let text = match status {
            "unlinked" => format!("Unlinked {name} from the person's account."),
            "already_unlinked" => format!("{name} was already unlinked."),
            _ => format!(
                "{name} is still linked. The person approved, but rein-connect lets only their own apps remove a computer: ask them to remove it in Settings → Hosts."
            ),
        };
        Ok(structured(
            text,
            json!({"status": status, "machine": machine.machine, "name": name}),
        ))
    }
}

/// Unlinking needs the account's own list: the computers known from before
/// may be gone, or be someone else's by now.
fn check_account(account: Account) -> Result<(), ToolError> {
    match account {
        Account::Read => Ok(()),
        Account::SignedOut => Err(ToolError::tool(
            "This computer is not signed in to a rein account, so no computer is linked through it",
        )),
        Account::Unreachable => Err(ToolError::tool(
            "rein-connect did not answer, so nothing changed. Try again later.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str, machine_id: Option<&str>) -> Peer {
        Peer {
            host: HostId::new(format!("host_{name}")),
            name: name.into(),
            noise_public: [7; 32],
            endpoints: vec!["192.168.1.9:7000".into()],
            machine_id: machine_id.map(str::to_owned),
            relay: None,
            device_id: Some(format!("dev_{name}")),
            online: true,
        }
    }

    fn summary(id: &str, name: &str, enabled: bool) -> MachineSummary {
        serde_json::from_value(json!({
            "id": id,
            "name": name,
            "online": false,
            "last_seen": null,
            "daemon_device_id": format!("dev_{id}"),
            "hosts": [{"id": "h", "name": name, "kind": "host", "distro": null, "enabled": enabled}],
            "addresses": ["192.168.1.9:7000"],
        }))
        .expect("machine")
    }

    #[test]
    fn the_account_list_adds_switched_off_computers_and_leaves_this_one_out() {
        let peers = [peer("studio", Some("m1")), peer("gone", Some("m9"))];
        let account = [
            summary("m1", "Studio", true),
            summary("m2", "Attic", false),
            summary("m0", "Here", true),
        ];
        let found = linked(&peers, Some(&account), Some("m0"));
        let names: Vec<&str> = found.iter().map(|machine| machine.name.as_str()).collect();
        assert_eq!(names, ["Attic", "Studio"], "gone was unlinked meanwhile");
        assert!(!found[0].enabled);
        assert_eq!(found[1].machine.as_str(), "host_studio");

        // Without the account's list, what this computer knows stands alone.
        let found = linked(&peers, None, Some("m0"));
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].device_id.as_deref(), Some("dev_studio"));
    }

    #[test]
    fn a_row_shows_no_address_key_or_device() {
        let found = linked(&[], Some(&[summary("m1", "Studio", true)]), None);
        let text = row(&found[0]).to_string();
        assert!(!text.contains("192.168"), "{text}");
        assert!(!text.contains("dev_m1"), "{text}");
    }

    #[test]
    fn a_name_two_computers_share_is_not_guessed() {
        let account = [
            summary("m1", "Studio", true),
            summary("m2", "studio", true),
            summary("m3", "Attic", true),
        ];
        let found = linked(&[], Some(&account), None);
        assert!(resolve(&found, "Studio").is_err());
        assert_eq!(resolve(&found, " m2 ").expect("by id").name, "studio");
        assert_eq!(resolve(&found, "attic").expect("by name").name, "Attic");
        assert!(resolve(&found, "nowhere").is_err());
    }

    #[test]
    fn only_rein_connects_own_refusals_are_an_answer() {
        let typed = |status, code| {
            anyhow::Error::new(ConnectStatusError::for_test(status, code)).context("revoke")
        };
        let needs_person = Some("needs_person");
        assert_eq!(
            removal_status(&typed(403, Some("scope_required"))),
            needs_person
        );
        assert_eq!(
            removal_status(&typed(404, Some("device_not_found"))),
            Some("already_unlinked")
        );
        assert_eq!(removal_status(&typed(403, None)), None);

        // The form `revoke_device` fails with today.
        let body = json!({"code": "scope_required", "message": "no: admin"});
        let text = anyhow::anyhow!("rein-connect returned status 403 Forbidden: {body}");
        assert_eq!(removal_status(&text), needs_person);
        let proxy = anyhow::anyhow!("rein-connect returned status 403 Forbidden: <html>");
        assert_eq!(removal_status(&proxy), None);
        assert_eq!(removal_status(&anyhow::anyhow!("offline")), None);
    }
}
