//! Pull request stacks: which open pull requests depend on each other, and
//! whether a change to them is still the one a person confirmed.
//!
//! A pull request depends on another when it merges into that one's branch.
//! The rules here are the same for every forge; a client only supplies
//! [`StackPulls`].

use std::collections::{HashMap, HashSet};

use rein_protocol::{ForgePrStack, ForgeRepoRef, ForgeStackLayer, ForgeStackPin};

use crate::error::{ForgeError, Result};
use crate::pulls::full_sha;

/// The most layers one stack may have.
pub const MAX_LAYERS: usize = 50;

/// An open pull request whose branch is in the repository itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackPull {
    /// PR number.
    pub number: u32,
    /// Title.
    pub title: String,
    /// Whether it is a draft.
    pub draft: bool,
    /// Its own branch.
    pub head_branch: String,
    /// The full commit its branch ends at.
    pub head_sha: String,
    /// The branch it merges into.
    pub base_branch: String,
    /// Its branch lives on after the merge: the default branch, or one that
    /// refuses force pushes. Pull requests into it are ordinary ones and not
    /// layers on top of this one.
    pub long_lived: bool,
}

/// A recently merged pull request of the repository itself, whose branch was
/// not a long-lived one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedPull {
    /// PR number.
    pub number: u32,
    /// Its own branch.
    pub head_branch: String,
    /// The full commit that was merged.
    pub head_sha: String,
    /// The branch it merged into.
    pub base_branch: String,
    /// The commit its branch ends at now. `None` once it is deleted.
    pub branch_sha: Option<String>,
}

/// What a client reads to find a stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StackPulls {
    /// Open pull requests, without those from a fork: rein cannot rewrite a
    /// fork's branch, and nothing here can merge into one.
    pub open: Vec<StackPull>,
    /// Recently merged pull requests.
    pub merged: Vec<MergedPull>,
    /// Every open pull request is in `open`.
    pub complete: bool,
}

/// A stack, with what a restack needs to know about merged layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackRead {
    /// The stack.
    pub stack: ForgePrStack,
    /// Head commits recently merged into the stack's base branch. After a
    /// squash the base has their changes but not these commits, so a restack
    /// must leave them out.
    pub merged_heads: Vec<String>,
}

impl StackPulls {
    /// The stack around `number`.
    pub fn stack(&self, repo: &ForgeRepoRef, number: u32) -> Result<StackRead> {
        let by_number: HashMap<u32, &StackPull> =
            self.open.iter().map(|pull| (pull.number, pull)).collect();
        let Some(asked) = by_number.get(&number).copied() else {
            return Err(ForgeError::Unsupported(format!(
                "{}#{number} is not an open pull request from a branch of the repository, so it \
                 has no stack",
                repo.full_name()
            )));
        };
        // Two open pull requests from one branch leave no single layer below
        // whatever merges into it.
        let mut by_head: HashMap<&str, Option<&StackPull>> = HashMap::new();
        for pull in &self.open {
            if pull.long_lived || self.collects(&pull.head_branch) {
                continue;
            }
            by_head
                .entry(&pull.head_branch)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(pull));
        }
        let below = |pull: &StackPull| by_head.get(pull.base_branch.as_str()).copied().flatten();

        let mut bottom = asked;
        let mut seen = HashSet::from([asked.number]);
        while let Some(parent) = below(bottom) {
            if !seen.insert(parent.number) {
                return Err(ForgeError::Conflict(format!(
                    "{}#{number} is in a circle of pull requests that merge into each other",
                    repo.full_name()
                )));
            }
            bottom = parent;
        }

        let mut children: HashMap<u32, Vec<&StackPull>> = HashMap::new();
        for pull in &self.open {
            if let Some(parent) = below(pull) {
                children.entry(parent.number).or_default().push(pull);
            }
        }
        for list in children.values_mut() {
            list.sort_by_key(|pull| std::cmp::Reverse(pull.number));
        }
        // Depth first, so each layer follows the one below it. A layer has one
        // parent and the bottom has none, so no layer is reached twice.
        let mut layers: Vec<ForgeStackLayer> = Vec::new();
        let mut open: Vec<(&StackPull, Option<u32>, u32)> = vec![(bottom, None, 0)];
        while let Some((pull, parent, depth)) = open.pop() {
            if layers.len() == MAX_LAYERS {
                return Err(ForgeError::Unsupported(format!(
                    "more than {MAX_LAYERS} pull requests build on {}#{}; rein does not read them \
                     as a stack",
                    repo.full_name(),
                    bottom.number
                )));
            }
            layers.push(ForgeStackLayer {
                number: pull.number,
                title: pull.title.clone(),
                draft: pull.draft,
                head_branch: pull.head_branch.clone(),
                head_sha: pull.head_sha.clone(),
                base_branch: pull.base_branch.clone(),
                parent,
                depth,
                behind: None,
            });
            for child in children.get(&pull.number).into_iter().flatten() {
                open.push((*child, Some(pull.number), depth + 1));
            }
        }

        let (base_branch, merged_base) = self.landing(bottom);
        if merged_base.is_some() {
            layers[0].behind = Some(true);
        }
        let merged_heads = self
            .merged
            .iter()
            .filter(|pull| pull.base_branch == base_branch)
            .map(|pull| pull.head_sha.clone())
            .collect();
        Ok(StackRead {
            stack: ForgePrStack {
                repo: repo.clone(),
                number,
                base_branch,
                layers,
                merged_base,
                complete: self.complete,
            },
            merged_heads,
        })
    }

    /// Whether several pull requests were merged into `branch` lately. That is
    /// a branch work is collected on, like `develop`, even when the forge has
    /// no rule for it. Taking it for a layer would offer to rewrite it.
    fn collects(&self, branch: &str) -> bool {
        self.merged
            .iter()
            .filter(|pull| pull.base_branch == branch)
            .count()
            >= 2
    }

    /// Where the bottom layer has to land: its base, or, when that is the
    /// branch of a merged pull request, where that one landed.
    ///
    /// A branch that has new commits since its merge is in use again, so it
    /// still counts as a base.
    fn landing(&self, bottom: &StackPull) -> (String, Option<u32>) {
        let mut base = bottom.base_branch.clone();
        let mut first = None;
        let mut seen = HashSet::from([bottom.head_branch.clone()]);
        while seen.insert(base.clone()) {
            if self.collects(&base) {
                return (base, first);
            }
            let Some(merged) = self.merged.iter().find(|pull| {
                pull.head_branch == base
                    && pull
                        .branch_sha
                        .as_ref()
                        .is_none_or(|sha| sha.eq_ignore_ascii_case(&pull.head_sha))
            }) else {
                return (base, first);
            };
            first = first.or(Some(merged.number));
            base = merged.base_branch.clone();
        }
        // Merged pull requests that point at each other name no base.
        (bottom.base_branch.clone(), None)
    }
}

/// Refuses a change to a stack that is not the one the person confirmed.
///
/// `whole` asks for a pin on every layer (a restack rewrites them all);
/// without it the pins must be the bottom layers in order, each on top of the
/// one before (the part of the stack a merge takes).
pub fn check_pins(
    stack: &ForgePrStack,
    base_branch: &str,
    pins: &[ForgeStackPin],
    whole: bool,
) -> Result<()> {
    let refuse = |why: String| {
        Err(ForgeError::Conflict(format!(
            "{why}, so nothing was changed; read the stack again"
        )))
    };
    if pins.is_empty() {
        return Err(ForgeError::InvalidRequest(
            "name the pull requests to change".into(),
        ));
    }
    if !stack.complete {
        return Err(ForgeError::Unsupported(
            "the repository has more open pull requests than rein reads, so it cannot tell \
             whether it sees the whole stack; nothing was changed"
                .into(),
        ));
    }
    if stack.base_branch != base_branch {
        return refuse(format!(
            "the stack now lands on {}, not {base_branch}",
            stack.base_branch
        ));
    }
    let mut named = HashSet::new();
    for pin in pins {
        let expected = full_sha(&pin.head_sha)?;
        if !named.insert(pin.number) {
            return Err(ForgeError::InvalidRequest(format!(
                "#{} is named twice",
                pin.number
            )));
        }
        let Some(layer) = stack.layers.iter().find(|layer| layer.number == pin.number) else {
            return refuse(format!("#{} is not in the stack any more", pin.number));
        };
        if !layer.head_sha.eq_ignore_ascii_case(&expected) {
            return refuse(format!(
                "#{} now ends at {}, not {expected}",
                pin.number, layer.head_sha
            ));
        }
        if layer.base_branch != pin.base_branch {
            return refuse(format!(
                "#{} now merges into {}, not {}",
                pin.number, layer.base_branch, pin.base_branch
            ));
        }
    }
    if whole {
        if let Some(layer) = stack
            .layers
            .iter()
            .find(|layer| !named.contains(&layer.number))
        {
            return refuse(format!("#{} was added to the stack", layer.number));
        }
        return Ok(());
    }
    let mut below = None;
    for pin in pins {
        let layer = stack.layers.iter().find(|layer| layer.number == pin.number);
        if layer.is_none_or(|layer| layer.parent != below) {
            return refuse(format!(
                "#{} does not sit directly on {}",
                pin.number,
                below.map_or_else(|| base_branch.to_owned(), |number| format!("#{number}"))
            ));
        }
        below = Some(pin.number);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rein_protocol::ForgeKind;

    use super::*;

    fn repo() -> ForgeRepoRef {
        ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "acme".into(),
            repo: "widget".into(),
        }
    }

    fn sha(number: u32) -> String {
        format!("{number:040x}")
    }

    fn pull(number: u32, head: &str, base: &str) -> StackPull {
        StackPull {
            number,
            title: format!("PR {number}"),
            draft: false,
            head_branch: head.into(),
            head_sha: sha(number),
            base_branch: base.into(),
            long_lived: false,
        }
    }

    fn merged(number: u32, head: &str, base: &str) -> MergedPull {
        MergedPull {
            number,
            head_branch: head.into(),
            head_sha: sha(number),
            base_branch: base.into(),
            branch_sha: Some(sha(number)),
        }
    }

    fn pulls(open: Vec<StackPull>, merged: Vec<MergedPull>) -> StackPulls {
        StackPulls {
            open,
            merged,
            complete: true,
        }
    }

    fn shape(stack: &ForgePrStack) -> Vec<(u32, Option<u32>, u32)> {
        stack
            .layers
            .iter()
            .map(|layer| (layer.number, layer.parent, layer.depth))
            .collect()
    }

    fn pins(stack: &ForgePrStack, numbers: &[u32]) -> Vec<ForgeStackPin> {
        numbers
            .iter()
            .map(|number| {
                let layer = stack.layers.iter().find(|l| l.number == *number).unwrap();
                ForgeStackPin {
                    number: *number,
                    head_sha: layer.head_sha.clone(),
                    base_branch: layer.base_branch.clone(),
                }
            })
            .collect()
    }

    fn three() -> StackPulls {
        pulls(
            vec![
                pull(3, "c", "b"),
                pull(1, "a", "main"),
                pull(9, "other", "main"),
                pull(2, "b", "a"),
            ],
            Vec::new(),
        )
    }

    #[test]
    fn every_layer_finds_the_same_stack() {
        for number in [1, 2, 3] {
            let stack = three().stack(&repo(), number).unwrap().stack;
            assert_eq!(
                shape(&stack),
                [(1, None, 0), (2, Some(1), 1), (3, Some(2), 2)]
            );
            assert_eq!(stack.base_branch, "main");
        }
        let alone = three().stack(&repo(), 9).unwrap().stack;
        assert_eq!(shape(&alone), [(9, None, 0)]);
    }

    #[test]
    fn a_layer_with_two_dependents_keeps_both() {
        let read = pulls(
            vec![
                pull(1, "a", "main"),
                pull(2, "b", "a"),
                pull(3, "c", "a"),
                pull(4, "d", "b"),
            ],
            Vec::new(),
        );
        assert_eq!(
            shape(&read.stack(&repo(), 3).unwrap().stack),
            [
                (1, None, 0),
                (2, Some(1), 1),
                (4, Some(2), 2),
                (3, Some(1), 1)
            ]
        );
    }

    #[test]
    fn a_long_lived_branch_is_no_layer() {
        // The release pull request from main must not turn every pull request
        // into main into its dependents.
        let mut release = pull(1, "main", "production");
        release.long_lived = true;
        let read = pulls(vec![release, pull(2, "a", "main")], Vec::new());
        assert_eq!(
            shape(&read.stack(&repo(), 2).unwrap().stack),
            [(2, None, 0)]
        );
        assert_eq!(
            shape(&read.stack(&repo(), 1).unwrap().stack),
            [(1, None, 0)]
        );
    }

    #[test]
    fn a_branch_that_collects_merges_is_no_layer() {
        // develop, without any rule on the forge: its own pull request is a
        // release, open or just merged, and never the bottom of a stack.
        let into_develop = [merged(5, "x", "develop"), merged(6, "y", "develop")];
        let open = pulls(
            vec![pull(1, "develop", "main"), pull(2, "a", "develop")],
            into_develop.to_vec(),
        );
        assert_eq!(
            shape(&open.stack(&repo(), 2).unwrap().stack),
            [(2, None, 0)]
        );
        let mut done = into_develop.to_vec();
        done.push(merged(1, "develop", "main"));
        let released = pulls(vec![pull(2, "a", "develop")], done);
        let stack = released.stack(&repo(), 2).unwrap().stack;
        assert_eq!(
            (stack.base_branch.as_str(), stack.merged_base),
            ("develop", None)
        );
    }

    #[test]
    fn a_circle_and_an_unknown_number_are_refused() {
        let circle = pulls(vec![pull(1, "a", "b"), pull(2, "b", "a")], Vec::new());
        assert!(matches!(
            circle.stack(&repo(), 1),
            Err(ForgeError::Conflict(_))
        ));
        assert!(matches!(
            three().stack(&repo(), 77),
            Err(ForgeError::Unsupported(_))
        ));
    }

    #[test]
    fn a_branch_with_two_pull_requests_is_nobodys_parent() {
        let read = pulls(
            vec![
                pull(1, "a", "main"),
                pull(2, "a", "next"),
                pull(3, "b", "a"),
            ],
            Vec::new(),
        );
        assert_eq!(
            shape(&read.stack(&repo(), 3).unwrap().stack),
            [(3, None, 0)]
        );
    }

    #[test]
    fn a_merged_layer_hands_its_base_on() {
        let read = pulls(
            vec![pull(3, "c", "b")],
            vec![
                merged(2, "b", "a"),
                merged(1, "a", "main"),
                merged(8, "x", "main"),
            ],
        );
        let read = read.stack(&repo(), 3).unwrap();
        assert_eq!(read.stack.base_branch, "main");
        assert_eq!(read.stack.merged_base, Some(2));
        assert_eq!(read.stack.layers[0].behind, Some(true));
        // #2 merged into another branch, so main does not have its commits.
        assert_eq!(read.merged_heads, [sha(1), sha(8)]);
    }

    #[test]
    fn a_branch_used_again_after_its_merge_is_still_a_base() {
        let mut reused = merged(2, "b", "main");
        reused.branch_sha = Some(sha(99));
        let read = pulls(vec![pull(3, "c", "b")], vec![reused]);
        let stack = read.stack(&repo(), 3).unwrap().stack;
        assert_eq!((stack.base_branch.as_str(), stack.merged_base), ("b", None));
    }

    #[test]
    fn a_merge_takes_only_the_bottom_in_order() {
        let stack = three().stack(&repo(), 1).unwrap().stack;
        for good in [&[1][..], &[1, 2], &[1, 2, 3]] {
            check_pins(&stack, "main", &pins(&stack, good), false).unwrap();
        }
        for bad in [&[2][..], &[1, 3], &[2, 1]] {
            assert!(matches!(
                check_pins(&stack, "main", &pins(&stack, bad), false),
                Err(ForgeError::Conflict(_))
            ));
        }
        assert!(matches!(
            check_pins(&stack, "main", &[], false),
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(matches!(
            check_pins(&stack, "main", &pins(&stack, &[1, 1]), false),
            Err(ForgeError::InvalidRequest(_))
        ));
    }

    #[test]
    fn a_restack_needs_every_layer_as_it_was_seen() {
        let stack = three().stack(&repo(), 1).unwrap().stack;
        let all = pins(&stack, &[1, 2, 3]);
        check_pins(&stack, "main", &all, true).unwrap();
        assert!(check_pins(&stack, "main", &all[..2], true).is_err());
        assert!(check_pins(&stack, "next", &all, true).is_err());

        let mut moved = all.clone();
        moved[1].head_sha = sha(77);
        let error = check_pins(&stack, "main", &moved, true).unwrap_err();
        assert!(
            error.to_string().contains("#2 now ends at"),
            "the message names the layer: {error}"
        );

        let mut retargeted = all.clone();
        retargeted[2].base_branch = "a".into();
        assert!(check_pins(&stack, "main", &retargeted, true).is_err());

        let mut short = all.clone();
        short[0].head_sha = "abc123".into();
        assert!(matches!(
            check_pins(&stack, "main", &short, true),
            Err(ForgeError::InvalidRequest(_))
        ));

        let mut partial = stack;
        partial.complete = false;
        assert!(matches!(
            check_pins(&partial, "main", &all, true),
            Err(ForgeError::Unsupported(_))
        ));
    }
}
