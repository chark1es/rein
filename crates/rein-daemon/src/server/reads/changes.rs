//! Order overlapping tracker changes at admission, before any network wait.
use super::{ClientRequest, Gate, handlers::forge::Account, watch};
use crate::forge::repo_info_key;
use rein_protocol::ThreadId;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, Weak};

#[derive(PartialEq, Eq)]
enum Object {
    ForgeAccount(String),
    LinearAccount(String),
    JiraAccount(String, String),
    DeviceFlow(String),
    OriginLogin,
    Handoff(ThreadId),
    LinearProject(String),
    JiraProject(String),
    LinearIssue(String),
    JiraIssue(String, String),
    Forge(String, HashSet<u32>),
}

impl Object {
    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Forge(repo, numbers), Self::Forge(other, more)) => {
                repo == other && !numbers.is_disjoint(more)
            }
            (Self::JiraIssue(site, id), Self::JiraIssue(other, key)) => {
                // A numeric id and a project key can name the same issue.
                let numeric = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
                site == other && (id == key || numeric(id) != numeric(key))
            }
            _ => self == other,
        }
    }
}

#[derive(Default)]
struct Change {
    writes: Vec<Object>,
    // A use waits for preceding changes to its account or mapping.
    uses: Vec<Object>,
}

impl Change {
    fn of(request: &ClientRequest, gate: &Gate) -> Self {
        use ClientRequest::*;
        use Object::*;
        let mut change = Self::default();
        let writes = &mut change.writes;
        let jira = |account: &rein_protocol::JiraAccount| {
            JiraAccount(account.site.clone(), account.email.to_ascii_lowercase())
        };
        match request {
            ForgeDeviceFlowPoll { flow_id } => writes.push(DeviceFlow(flow_id.clone())),
            ForgeImportCli {
                forge: rein_protocol::ForgeKind::CursorOrigin,
                ..
            } => {
                writes.push(OriginLogin);
            }
            ForgeRemoveAccount { account_id } => {
                writes.push(ForgeAccount(account_id.clone()));
                if gate.state.forge.list_accounts().0.iter().any(|a| {
                    a.account_id == *account_id && a.forge == rein_protocol::ForgeKind::CursorOrigin
                }) {
                    writes.push(OriginLogin);
                }
            }
            ForgeHandPrToAgent {
                repo,
                number,
                thread_id,
                ..
            } => {
                writes.push(Forge(repo_info_key(repo), HashSet::from([*number])));
                writes.extend(thread_id.iter().cloned().map(Handoff));
            }
            ForgeRerunChecks { repo, number, .. }
            | ForgeApplyPrLifecycle { repo, number, .. }
            | ForgeWritePr { repo, number, .. }
            | ForgeActOnPr { repo, number, .. }
            | ForgeComment { repo, number, .. }
            | ForgeReply { repo, number, .. }
            | ForgeUpdateIssue { repo, number, .. }
            | ForgeCommentIssue { repo, number, .. } => {
                writes.push(Forge(repo_info_key(repo), HashSet::from([*number])));
            }
            ForgeRestackPrs { repo, pins, .. } | ForgeMergePrStack { repo, pins, .. } => {
                writes.push(Forge(
                    repo_info_key(repo),
                    pins.iter().map(|pin| pin.number).collect(),
                ));
            }
            LinearRemoveAccount { account_id } => writes.push(LinearAccount(account_id.clone())),
            LinearSetProjectTeam { project_id, .. } => {
                writes.push(LinearProject(project_id.clone()))
            }
            LinearCreateIssue { project_id, .. } => {
                change.uses.push(LinearProject(project_id.clone()))
            }
            LinearCommentIssue { issue_id, .. } => {
                writes.push(LinearIssue(issue_id.trim().to_ascii_lowercase()));
            }
            JiraConnect { site, email, .. } => {
                if let Ok(site) = rein_forge::jira::normalize_site(site) {
                    writes.push(JiraAccount(site, email.trim().to_ascii_lowercase()));
                }
            }
            JiraRemoveAccount { account_id } => {
                if let Some(account) = gate
                    .state
                    .jira
                    .list_accounts()
                    .iter()
                    .find(|a| a.account_id == *account_id)
                {
                    writes.push(jira(account));
                }
            }
            JiraSetProjectBinding { project_id, .. } => {
                writes.push(JiraProject(project_id.clone()))
            }
            JiraCreateIssue { project_id, .. } => change.uses.push(JiraProject(project_id.clone())),
            JiraUpdateIssue { issue_id, .. }
            | JiraTransitionIssue { issue_id, .. }
            | JiraCommentIssue { issue_id, .. } => {
                if let Account::Jira(account, _) = &gate.account {
                    writes.push(JiraIssue(
                        account.site.clone(),
                        issue_id.trim().to_ascii_uppercase(),
                    ));
                }
            }
            // Creation has no existing object to order, but uses an account.
            ForgeCreateIssue { .. } | ForgeOpenPr { .. } => {}
            _ => return change,
        }
        match &gate.account {
            Account::Forge(a) => change.uses.push(ForgeAccount(a.account_id.clone())),
            Account::Linear(a, _) => change.uses.push(LinearAccount(a.account_id.clone())),
            Account::Jira(a, _) => change.uses.push(jira(a)),
            _ => {}
        }
        change
    }

    fn conflicts(&self, earlier: &Self) -> bool {
        // A destination switch waits for filings already using it. Account
        // changes order with each other, but must be able to revoke access
        // during a slow push or stack merge. Each effect rechecks its grant.
        self.writes.iter().any(|key| {
            earlier.writes.iter().any(|other| key.overlaps(other))
                || (matches!(key, Object::LinearProject(_) | Object::JiraProject(_))
                    && earlier.uses.contains(key))
        }) || self
            .uses
            .iter()
            .any(|key| earlier.writes.iter().any(|other| key.overlaps(other)))
    }
}

struct Pending {
    change: Change,
    done: watch::Sender<()>,
}

// One entry per admitted change. The job alone owns its keys, and dropping
// it closes the channel even when the job is cancelled before dispatch.
#[derive(Default)]
pub(in crate::server) struct Changes(Mutex<Vec<Weak<Pending>>>);

#[derive(Default)]
pub(in crate::server) struct Turn {
    before: Vec<watch::Receiver<()>>,
    _active: Option<Arc<Pending>>,
}

impl Changes {
    pub(in crate::server) fn arrive(&self, body: &ClientRequest, gate: &Gate) -> Turn {
        self.register(Change::of(body, gate))
    }

    fn register(&self, change: Change) -> Turn {
        if change.writes.is_empty() && change.uses.is_empty() {
            return Turn::default();
        }
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut before = Vec::new();
        // Keep every earlier conflict. Cancellation of an intermediate job
        // must not let a later change jump ahead of the first one.
        active.retain(|earlier| {
            let Some(earlier) = earlier.upgrade() else {
                return false;
            };
            if change.conflicts(&earlier.change) {
                before.push(earlier.done.subscribe());
            }
            true
        });
        let pending = Arc::new(Pending {
            change,
            done: watch::channel(()).0,
        });
        active.push(Arc::downgrade(&pending));
        Turn {
            before,
            _active: Some(pending),
        }
    }
}

impl Turn {
    pub(super) async fn wait(&self) {
        for earlier in &self.before {
            let _ = earlier.clone().changed().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Object::*;

    #[test]
    fn independent_edits_can_share_an_account() {
        let changes = Changes::default();
        let account = || JiraAccount("site".into(), "me".into());
        let edit = |id: &str| {
            changes.register(Change {
                writes: vec![JiraIssue("site".into(), id.into())],
                uses: vec![account()],
            })
        };
        let first = edit("OPS-1");
        let other = edit("OPS-2");
        assert!(other.before.is_empty());
        let again = edit("OPS-1");
        assert_eq!(again.before.len(), 1);
        drop(again);
        let alias = edit("12345");
        assert_eq!(alias.before.len(), 2);
        drop((first, other));
        assert!(alias.before.iter().all(|r| r.has_changed().is_err()));
    }

    #[test]
    fn removal_passes_running_writes_but_later_uses_and_reconnects_wait() {
        let accounts: [fn() -> Object; 3] = [
            || ForgeAccount("a".into()),
            || LinearAccount("a".into()),
            || JiraAccount("site".into(), "me".into()),
        ];
        for account in accounts {
            let changes = Changes::default();
            let use_account = || {
                changes.register(Change {
                    writes: vec![],
                    uses: vec![account()],
                })
            };
            let change_account = || {
                changes.register(Change {
                    writes: vec![account()],
                    uses: vec![],
                })
            };
            let _running = use_account();
            let removal = change_account();
            assert!(removal.before.is_empty());
            let later = use_account();
            let reconnect = change_account();
            for turn in [&later, &reconnect] {
                assert_eq!(turn.before.len(), 1);
                assert!(turn.before[0].has_changed().is_ok());
            }
            drop(removal);
            assert!(later.before[0].has_changed().is_err());
            assert!(reconnect.before[0].has_changed().is_err());
        }
    }

    #[test]
    fn cancelling_a_stack_change_keeps_earlier_layers_ordered() {
        let changes = Changes::default();
        let edit = |numbers: &[u32]| {
            changes.register(Change {
                writes: vec![Forge("repo".into(), numbers.iter().copied().collect())],
                uses: vec![],
            })
        };
        let first = edit(&[7]);
        let stack = edit(&[6, 7]);
        let last = edit(&[7, 8]);
        assert_eq!(stack.before.len(), 1);
        assert_eq!(last.before.len(), 2);
        assert!(edit(&[9]).before.is_empty());
        drop(stack);
        assert!(last.before[0].has_changed().is_ok());
        assert!(last.before[1].has_changed().is_err());
        drop(first);
        assert!(last.before[0].has_changed().is_err());
    }
}
