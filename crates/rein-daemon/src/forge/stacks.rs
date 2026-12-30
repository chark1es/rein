//! Pull request stacks: reading one, rebasing its layers and merging its
//! bottom layers.
//!
//! Both writes read the stack again and compare it with the pins a person
//! confirmed ([`check_pins`]) before anything happens. A merge is the same
//! guarded action the PR page performs for one pull request
//! ([`ForgeService::apply_pr_lifecycle`]), once per layer, and it never
//! rewrites a branch: what merges is the commit the person saw. A restack is
//! [`rebase::restack`].
//!
//! A change that stops half way is an answer, not an error: it names what each
//! layer became.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rein_forge::ForgeError;
use rein_forge::stacks::{StackRead, check_pins};
use rein_protocol::{
    ForgeLifecycleMergeMethod, ForgeMergeBlock, ForgeMergeable, ForgePrLifecycleAction,
    ForgePrStack, ForgePrState, ForgeRepoRef, ForgeStackAction, ForgeStackOutcome, ForgeStackPin,
    ForgeStackStep, ForgeStackStepStatus, Project,
};
use serde_json::json;

use super::{ForgeService, ForgeServiceError};
use crate::git_actions::{Deadline, RemotePin, same_repo};

mod rebase;

/// The whole budget of one restack. The page waits a little longer, so the
/// answer always reaches it.
const RESTACK_BUDGET: Duration = Duration::from_secs(300);
/// No further layer starts to merge once this has passed. The page waits long
/// enough for the last one to finish.
const MERGE_BUDGET: Duration = Duration::from_secs(240);
/// How often a layer is read while the forge still works out whether it can
/// merge into its new base, and the pause between reads.
const SETTLE_READS: usize = 8;
const SETTLE_PAUSE: Duration = Duration::from_millis(1500);

type Result<T> = std::result::Result<T, ForgeServiceError>;

/// Repositories with a stack change under way.
static BUSY: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Keeps a second stack change out of a repository while one runs.
struct Turn(String);

impl Turn {
    fn take(repo: &ForgeRepoRef) -> Result<Self> {
        let key = format!("{}/{}", repo.base_url, repo.full_name()).to_ascii_lowercase();
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        if busy.get_or_insert_default().insert(key.clone()) {
            Ok(Self(key))
        } else {
            Err(ForgeError::Conflict(format!(
                "another stack change is still running in {}; wait for it to finish",
                repo.full_name()
            ))
            .into())
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(busy) = busy.as_mut() {
            busy.remove(&self.0);
        }
    }
}

impl ForgeService {
    /// The stack a PR belongs to.
    pub async fn pr_stack(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrStack> {
        Ok(self.read_stack(account_id, repo, number).await?.1.stack)
    }

    async fn read_stack(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(String, StackRead)> {
        self.with_client(account_id, repo, |client| async move {
            client.pr_stack(repo, number).await
        })
        .await
    }

    /// Rebases every layer onto the one below it and publishes all of them, or
    /// none, through a project's checkout of the repository.
    pub async fn restack_prs(
        &self,
        account_id: Option<&str>,
        projects: &[Project],
        repo: &ForgeRepoRef,
        number: u32,
        base_branch: &str,
        pins: &[ForgeStackPin],
    ) -> Result<ForgeStackOutcome> {
        let _turn = Turn::take(repo)?;
        let (account, read) = self.read_stack(account_id, repo, number).await?;
        let stack = read.stack;
        check_pins(&stack, base_branch, pins, true)?;
        let (checkout, remote, pin) = self.stack_checkout(projects, repo).await?;
        let plan = plan(&stack, read.merged_heads);
        let done = tokio::task::spawn_blocking(crate::server::checked_worker(move || {
            rebase::restack(
                &checkout,
                &remote,
                &pin,
                &plan,
                Deadline::after(RESTACK_BUDGET),
            )
        }))
        .await
        .map_err(|error| ForgeServiceError::Local(format!("the restack failed: {error}")))??;

        let mut steps: Vec<ForgeStackStep> = stack
            .layers
            .iter()
            .zip(done.heads.iter().zip(&done.published))
            .map(|(layer, (head, published))| {
                let (status, message) = match published {
                    rebase::Published::Moved => (ForgeStackStepStatus::Done, None),
                    rebase::Published::Unchanged => (ForgeStackStepStatus::Unchanged, None),
                    rebase::Published::Unknown => {
                        (ForgeStackStepStatus::Unconfirmed, done.doubt.clone())
                    }
                };
                ForgeStackStep {
                    number: layer.number,
                    status,
                    commit: message.is_none().then(|| head.clone()),
                    message,
                }
            })
            .collect();
        let sure = done.doubt.is_none();
        let mut warnings = Vec::new();
        if stack.merged_base.is_some() && sure {
            // Its branch is on the stack's base now, so its pull request has
            // to compare with that branch too.
            let bottom = &stack.layers[0];
            match self
                .retarget(
                    &account,
                    repo,
                    bottom.number,
                    &bottom.base_branch,
                    base_branch,
                )
                .await
            {
                Ok(()) => steps[0].status = ForgeStackStepStatus::Done,
                Err(error) => warnings.push(not_retargeted(bottom.number, base_branch, &error)),
            }
        }
        self.audit.record(
            "stack.restacked",
            &account,
            repo,
            stack.layers[0].number,
            json!({
                "base": base_branch,
                "layers": stack.layers.iter().zip(&steps).map(|(layer, step)| json!({
                    "number": layer.number,
                    "from": layer.head_sha,
                    "to": step.commit,
                    "status": step.status,
                })).collect::<Vec<_>>(),
            }),
        );
        Ok(ForgeStackOutcome {
            action: ForgeStackAction::Restack,
            complete: sure && warnings.is_empty(),
            steps,
            warnings,
        })
    }

    /// Merges the bottom layers `pins` names, in order, and stops at the first
    /// one that does not merge.
    pub async fn merge_pr_stack(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        base_branch: &str,
        pins: &[ForgeStackPin],
        method: ForgeLifecycleMergeMethod,
    ) -> Result<ForgeStackOutcome> {
        let Some(bottom) = pins.first() else {
            return Err(
                ForgeError::InvalidRequest("name the pull requests to merge".into()).into(),
            );
        };
        if method == ForgeLifecycleMergeMethod::Rebase && pins.len() > 1 {
            // The second layer still has the first one's old commits, and the
            // forge would add them to the base again.
            return Err(ForgeError::InvalidRequest(
                "several layers cannot merge with a rebase in one go; choose merge or squash, or \
                 merge one layer at a time and restack in between"
                    .into(),
            )
            .into());
        }
        let _turn = Turn::take(repo)?;
        let deadline = Deadline::after(MERGE_BUDGET);
        let (account, read) = self.read_stack(account_id, repo, bottom.number).await?;
        let stack = read.stack;
        check_pins(&stack, base_branch, pins, false)?;
        if let Some(merged) = stack.merged_base {
            return Err(ForgeError::Conflict(format!(
                "#{} still merges into the branch of #{merged}, which is merged; restack first",
                bottom.number
            ))
            .into());
        }
        self.check_layers(&account, repo, pins, method).await?;

        let mut steps: Vec<ForgeStackStep> = Vec::with_capacity(pins.len());
        for (index, pin) in pins.iter().enumerate() {
            if index > 0 && deadline.remaining().is_zero() {
                steps.push(step(
                    pin.number,
                    ForgeStackStepStatus::NotStarted,
                    Some("the merges below it took too long; merge the rest again".into()),
                ));
                break;
            }
            let ready = self.ready_layer(&account, repo, pin, base_branch).await;
            let sent = ready.is_ok();
            let merged = match ready {
                Ok(()) => {
                    self.apply_pr_lifecycle(
                        Some(&account),
                        repo,
                        pin.number,
                        &pin.head_sha,
                        ForgePrLifecycleAction::Merge { method },
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            let error = match merged {
                Ok(outcome) => {
                    steps.push(ForgeStackStep {
                        number: pin.number,
                        status: ForgeStackStepStatus::Done,
                        commit: outcome.commit,
                        message: None,
                    });
                    continue;
                }
                Err(error) => error,
            };
            let status = if sent && may_have_happened(&error) {
                ForgeStackStepStatus::Unconfirmed
            } else if index == 0 {
                // Nothing was changed, so this is a plain refusal.
                return Err(error);
            } else {
                ForgeStackStepStatus::Failed
            };
            steps.push(step(pin.number, status, Some(error.to_string())));
            break;
        }
        for pin in &pins[steps.len()..] {
            steps.push(step(pin.number, ForgeStackStepStatus::NotStarted, None));
        }

        let merged: HashSet<u32> = steps
            .iter()
            .filter(|step| step.status == ForgeStackStepStatus::Done)
            .map(|step| step.number)
            .collect();
        let warnings = self
            .retarget_dependents(&account, repo, &stack, &merged)
            .await;
        Ok(ForgeStackOutcome {
            action: ForgeStackAction::Merge,
            complete: merged.len() == pins.len() && warnings.is_empty(),
            steps,
            warnings,
        })
    }

    /// Refuses a merge that would stop half way for a reason that shows now.
    ///
    /// A layer above the first one merges into another branch for now, so its
    /// review coverage is required now but the verdict is judged at its turn.
    async fn check_layers(
        &self,
        account: &str,
        repo: &ForgeRepoRef,
        pins: &[ForgeStackPin],
        method: ForgeLifecycleMergeMethod,
    ) -> Result<()> {
        for pin in pins {
            let now = self.pr_lifecycle(Some(account), repo, pin.number).await?;
            let why = if !now.head_sha.eq_ignore_ascii_case(pin.head_sha.trim()) {
                "has new commits"
            } else if now.merge_queue.is_some() {
                "merges through a queue, which takes one pull request at a time"
            } else {
                match now.merge_blocked {
                    Some(ForgeMergeBlock::Draft) => "is a draft",
                    Some(ForgeMergeBlock::Checking) if now.merge_methods.is_empty() => {
                        "has reviews that could not all be read"
                    }
                    Some(ForgeMergeBlock::Conflicts) => "conflicts with the layer below it",
                    _ if !now.merge_methods.contains(&method) => {
                        "cannot merge that way in this repository"
                    }
                    _ => continue,
                }
            };
            return Err(ForgeError::Conflict(format!(
                "#{} {why}, so nothing was merged",
                pin.number
            ))
            .into());
        }
        Ok(())
    }

    /// Makes sure a layer is about to merge into the base branch and nothing
    /// else, and gives the forge time to look at it there.
    async fn ready_layer(
        &self,
        account: &str,
        repo: &ForgeRepoRef,
        pin: &ForgeStackPin,
        base_branch: &str,
    ) -> Result<()> {
        if pin.base_branch != base_branch {
            self.retarget(account, repo, pin.number, &pin.base_branch, base_branch)
                .await?;
        }
        for read in 1..=SETTLE_READS {
            let pr = self.get_pr_quiet(Some(account), repo, pin.number).await?;
            let now = &pr.summary;
            let why = if now.reviews_incomplete == Some(true) {
                "has reviews that could not all be read".to_owned()
            } else if now.state != ForgePrState::Open {
                "is not open and ready any more".to_owned()
            } else if now.base_branch != base_branch {
                format!("merges into {} now, not {base_branch}", now.base_branch)
            } else if now
                .head_sha
                .as_deref()
                .is_none_or(|head| !head.eq_ignore_ascii_case(pin.head_sha.trim()))
            {
                "has new commits".to_owned()
            } else if pr.mergeable == ForgeMergeable::Unknown && read < SETTLE_READS {
                tokio::time::sleep(SETTLE_PAUSE).await;
                continue;
            } else {
                // Conflicts and rules are the merge's own answer to give.
                return Ok(());
            };
            return Err(ForgeError::Conflict(format!(
                "#{} {why}, so it was not merged",
                pin.number
            ))
            .into());
        }
        Ok(())
    }

    /// Points what is left on top of merged layers at the base branch, so
    /// nothing merges into, or closes with, a branch that is finished.
    async fn retarget_dependents(
        &self,
        account: &str,
        repo: &ForgeRepoRef,
        stack: &ForgePrStack,
        merged: &HashSet<u32>,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        for layer in &stack.layers {
            let on_merged = layer.parent.is_some_and(|parent| merged.contains(&parent));
            if !on_merged || merged.contains(&layer.number) {
                continue;
            }
            if let Err(error) = self
                .retarget(
                    account,
                    repo,
                    layer.number,
                    &layer.base_branch,
                    &stack.base_branch,
                )
                .await
            {
                warnings.push(not_retargeted(layer.number, &stack.base_branch, &error));
            }
        }
        warnings
    }

    async fn retarget(
        &self,
        account: &str,
        repo: &ForgeRepoRef,
        number: u32,
        from: &str,
        to: &str,
    ) -> Result<()> {
        let (account, moved) = self
            .with_client(Some(account), repo, |client| async move {
                client.retarget_pr(repo, number, from, to).await
            })
            .await?;
        if moved {
            self.audit.record(
                "pr.retargeted",
                &account,
                repo,
                number,
                json!({"from": from, "to": to}),
            );
        }
        Ok(())
    }

    /// A project's checkout whose first remote is `repo`, and that remote.
    ///
    /// The same remote every other write goes by (see
    /// [`Self::repo_is_designated`]). A remote that pushes elsewhere, as one
    /// that fetches from the parent and pushes to a fork, does not count.
    async fn stack_checkout(
        &self,
        projects: &[Project],
        repo: &ForgeRepoRef,
    ) -> Result<(PathBuf, String, RemotePin)> {
        let paths: Vec<PathBuf> = projects
            .iter()
            .filter(|project| project.git)
            .map(|project| PathBuf::from(&project.path))
            .collect();
        let hosts = self.hosts();
        let wanted = repo.clone();
        let found = tokio::task::spawn_blocking(move || {
            paths.into_iter().find_map(|path| {
                let (remote, pin) = first_remote(&path, &hosts, &wanted)?;
                Some((path, remote, pin))
            })
        })
        .await
        .map_err(|error| ForgeServiceError::Local(format!("git check failed: {error}")))?;
        found.ok_or_else(|| {
            ForgeError::Conflict(format!(
                "a restack rebases in a checkout, and no project on this computer has {} as its \
                 repository; add it as a project first",
                repo.full_name()
            ))
            .into()
        })
    }
}

fn first_remote(
    path: &Path,
    hosts: &rein_forge::ForgeHosts,
    wanted: &ForgeRepoRef,
) -> Option<(String, RemotePin)> {
    let remote = super::detect_repos(path, hosts).ok()?.into_iter().next()?;
    let pin = RemotePin::read(path, &remote.remote).ok()?;
    let fetched = rein_forge::detect_remote(&remote.remote, &pin.fetch, hosts)?;
    let pushes_to = rein_forge::detect_remote(&remote.remote, &pin.push, hosts)?;
    (same_repo(&remote.repo, wanted)
        && same_repo(&fetched.repo, wanted)
        && same_repo(&pushes_to.repo, wanted))
    .then_some((remote.remote, pin))
}

fn plan(stack: &ForgePrStack, merged_heads: Vec<String>) -> rebase::Plan {
    let position = |number: u32| stack.layers.iter().position(|layer| layer.number == number);
    rebase::Plan {
        base: stack.base_branch.clone(),
        branches: stack
            .layers
            .iter()
            .map(|layer| rebase::Branch {
                number: layer.number,
                name: layer.head_branch.clone(),
                head: layer.head_sha.clone(),
                parent: layer.parent.and_then(position),
            })
            .collect(),
        merged_heads,
    }
}

fn step(number: u32, status: ForgeStackStepStatus, message: Option<String>) -> ForgeStackStep {
    ForgeStackStep {
        number,
        status,
        commit: None,
        message,
    }
}

fn not_retargeted(number: u32, base: &str, error: &ForgeServiceError) -> String {
    format!("#{number} could not be pointed at {base}: {error}")
}

/// Whether a failed merge may have gone through after all: the answer was
/// lost, or it was not one the forge gives when it refuses.
fn may_have_happened(error: &ForgeServiceError) -> bool {
    match error {
        ForgeServiceError::Forge(
            ForgeError::Unanswered(_) | ForgeError::Network(_) | ForgeError::Parse(_),
        ) => true,
        ForgeServiceError::Forge(ForgeError::Http { status, .. }) => *status >= 500,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
