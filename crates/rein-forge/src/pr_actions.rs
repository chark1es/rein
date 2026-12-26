//! Shared rules of the pull request lifecycle actions.
//!
//! Each client reads a [`ForgePrLifecycle`] and performs a
//! [`ForgePrLifecycleAction`]. What they share is here: an action runs only
//! while a fresh read still offers it, and one decided from the code only at
//! the commit someone saw. The review page's own actions are in
//! [`crate::actions`].

use rein_protocol::{
    ForgeLifecycleMergeMethod, ForgeMergeBlock, ForgePrActionKind, ForgePrLifecycle,
    ForgePrLifecycleAction,
};

use crate::error::{ForgeError, Result};
use crate::pulls::{MergeMethod, check_head, full_sha};

impl From<ForgeLifecycleMergeMethod> for MergeMethod {
    fn from(method: ForgeLifecycleMergeMethod) -> Self {
        match method {
            ForgeLifecycleMergeMethod::Merge => Self::Merge,
            ForgeLifecycleMergeMethod::Squash => Self::Squash,
            ForgeLifecycleMergeMethod::Rebase => Self::Rebase,
        }
    }
}

/// Refuses an action the pull request, as it is `now`, does not offer.
///
/// `expected` must be a full commit id for every action, and the current head
/// for one that acts on the code.
pub(crate) fn guard(
    now: &ForgePrLifecycle,
    expected: &str,
    action: ForgePrLifecycleAction,
) -> Result<()> {
    let kind = action.kind();
    if kind.acts_on_head() {
        check_head(expected, &now.head_sha, "changed")?;
    } else {
        full_sha(expected)?;
    }
    if !now.actions.contains(&kind) {
        let why = match (kind, now.merge_blocked) {
            (ForgePrActionKind::Merge, Some(block)) => block_reason(block),
            _ => "does not allow this for your account in its current state",
        };
        return Err(ForgeError::Conflict(format!(
            "{}#{} {why}, so nothing was changed",
            now.repo.full_name(),
            now.number
        )));
    }
    let offered = match action {
        ForgePrLifecycleAction::Merge { method } => now.merge_methods.contains(&method),
        ForgePrLifecycleAction::EnableAutoMerge {
            method: Some(method),
        } => now.merge_methods.contains(&method),
        // Only a merge queue decides the method on its own.
        ForgePrLifecycleAction::EnableAutoMerge { method: None } => now.merge_queue.is_some(),
        ForgePrLifecycleAction::UpdateBranch { method } => now.update_methods.contains(&method),
        _ => true,
    };
    if offered {
        Ok(())
    } else {
        Err(ForgeError::InvalidRequest(format!(
            "{} does not allow that method, so nothing was changed; choose another",
            now.repo.full_name()
        )))
    }
}

/// Completes "<pull request> …".
fn block_reason(block: ForgeMergeBlock) -> &'static str {
    match block {
        ForgeMergeBlock::Draft => "is a draft",
        ForgeMergeBlock::Conflicts => "conflicts with its base branch",
        ForgeMergeBlock::Behind => "must be updated with its base branch first",
        ForgeMergeBlock::Reviews => "is missing an approval",
        ForgeMergeBlock::Checks => "has required checks that have not passed",
        ForgeMergeBlock::Discussions => "has unresolved discussions",
        ForgeMergeBlock::Rules => "is blocked by its base branch's rules",
        ForgeMergeBlock::Checking => "has no merge state from the forge yet",
    }
}

/// A title without its draft markers, or `None` when it has none.
pub(crate) fn ready_title(title: &str, markers: &[&str]) -> Option<String> {
    let mut rest = title.trim_start();
    let mut found = false;
    while let Some(marker) = markers.iter().find(|marker| {
        rest.get(..marker.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(marker))
    }) {
        rest = rest[marker.len()..].trim_start();
        found = true;
    }
    (found && !rest.is_empty()).then(|| rest.to_owned())
}

/// The error for a branch that is not the pull request's any more.
pub(crate) fn branch_moved(branch: &str) -> ForgeError {
    ForgeError::Conflict(format!(
        "{branch} has commits this pull request does not, so it was not deleted"
    ))
}

/// The error for a branch another open pull request merges into. Deleting it
/// would close that pull request on some forges.
pub(crate) fn branch_in_use(branch: &str) -> ForgeError {
    ForgeError::Conflict(format!(
        "an open pull request merges into {branch}, so it was not deleted"
    ))
}

#[cfg(test)]
mod tests {
    use rein_protocol::{ForgeKind, ForgeRepoRef, ForgeUpdateMethod};

    use super::*;

    const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";

    fn now(actions: &[ForgePrActionKind]) -> ForgePrLifecycle {
        ForgePrLifecycle {
            repo: ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: "https://github.com".into(),
                owner: "acme".into(),
                repo: "widget".into(),
            },
            number: 42,
            head_sha: HEAD.into(),
            actions: actions.to_vec(),
            merge_methods: vec![ForgeLifecycleMergeMethod::Squash],
            default_merge_method: None,
            merge_blocked: None,
            update_methods: vec![ForgeUpdateMethod::Merge],
            auto_merge: None,
            merge_queue: None,
            held_workflows: Vec::new(),
        }
    }

    #[test]
    fn only_an_offered_action_and_method_passes() {
        let merge = |method| ForgePrLifecycleAction::Merge { method };
        let ready = now(&[ForgePrActionKind::Merge, ForgePrActionKind::UpdateBranch]);
        assert!(guard(&ready, HEAD, merge(ForgeLifecycleMergeMethod::Squash)).is_ok());
        assert!(matches!(
            guard(&ready, HEAD, merge(ForgeLifecycleMergeMethod::Rebase)),
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(matches!(
            guard(
                &ready,
                HEAD,
                ForgePrLifecycleAction::UpdateBranch {
                    method: ForgeUpdateMethod::Rebase
                }
            ),
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(matches!(
            guard(&ready, HEAD, ForgePrLifecycleAction::Revert),
            Err(ForgeError::Conflict(_))
        ));
        let mut blocked = now(&[]);
        blocked.merge_blocked = Some(ForgeMergeBlock::Reviews);
        let error = guard(&blocked, HEAD, merge(ForgeLifecycleMergeMethod::Squash)).unwrap_err();
        assert!(error.to_string().contains("missing an approval"), "{error}");
    }

    #[test]
    fn a_moved_head_stops_only_what_was_decided_from_the_code() {
        let other = "0".repeat(40);
        let open = now(&[ForgePrActionKind::DeleteBranch, ForgePrActionKind::Close]);
        assert!(matches!(
            guard(&open, &other, ForgePrLifecycleAction::DeleteBranch),
            Err(ForgeError::Conflict(_))
        ));
        assert!(guard(&open, &other, ForgePrLifecycleAction::Close).is_ok());
        assert!(matches!(
            guard(&open, "9f2c1d0", ForgePrLifecycleAction::Close),
            Err(ForgeError::InvalidRequest(_))
        ));
    }

    #[test]
    fn auto_merge_without_a_method_needs_a_queue() {
        let action = ForgePrLifecycleAction::EnableAutoMerge { method: None };
        let mut open = now(&[ForgePrActionKind::EnableAutoMerge]);
        assert!(guard(&open, HEAD, action).is_err());
        open.merge_queue = Some(rein_protocol::ForgeMergeQueue {
            queued: false,
            position: None,
        });
        assert!(guard(&open, HEAD, action).is_ok());
    }

    #[test]
    fn a_ready_title_loses_every_marker() {
        let markers = ["Draft:", "[Draft]"];
        assert_eq!(ready_title("Draft: fix", &markers).as_deref(), Some("fix"));
        assert_eq!(
            ready_title("draft: [Draft] fix", &markers).as_deref(),
            Some("fix")
        );
        assert_eq!(ready_title("fix Draft: x", &markers), None);
        assert_eq!(ready_title("Draft:", &markers), None);
    }
}
