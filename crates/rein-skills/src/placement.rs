//! Where one skill goes so every harness sees it exactly once (ADR-130).
//!
//! This module is pure: it gets what is in each skill folder for one skill
//! name, which harnesses read which folder and which harnesses should see the
//! skill, and returns what to do with each folder. The service applies the
//! plan.
//!
//! The rules it encodes:
//!
//! - The shared `~/.agents/skills` folder is preferred: one folder serves
//!   Codex, OpenCode and Antigravity, and a folder the `skills` CLI already put
//!   there is reused rather than copied.
//! - A harness that does not read the shared folder (Claude Code) gets a link
//!   to it when links work, otherwise a copy.
//! - "Exactly once" counts every folder a harness reads. A link to the shared
//!   folder and the shared folder itself are one folder (same files).
//! - rein removes only what it placed. A folder someone else put there is
//!   set aside (restorable) only to hide the skill from a harness it is
//!   turned off for, never to tidy up a duplicate on its own; duplicates of
//!   other people's folders are shown to the person instead.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use rein_protocol::HarnessKind;

/// What one folder slot (`<root>/<skill>`) holds today.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Nothing.
    Empty,
    /// A copy rein placed.
    ReinCopy,
    /// A link to the shared folder rein placed.
    ReinLink,
    /// A folder or link someone else put there.
    Foreign {
        /// The real folder it resolves to; `None` for a broken link.
        identity: Option<Identity>,
        /// Whether it is a link (moving it aside moves only the link).
        link: bool,
    },
}

/// Which real folder a harness ends up reading.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Identity {
    /// The skill's folder in the shared root.
    Shared,
    /// Any other folder, by its resolved path.
    Path(PathBuf),
}

/// One root and what its slot for this skill holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootSlot {
    /// The root directory.
    pub root: PathBuf,
    /// Whether this is the shared root.
    pub shared: bool,
    /// What is there.
    pub slot: Slot,
    /// Detected harnesses that read this root.
    pub readers: Vec<HarnessKind>,
}

/// What to do with one slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Leave it as it is.
    Keep,
    /// Put a copy here (the slot is empty).
    PlaceCopy,
    /// Put a link to the shared folder here (the slot is empty).
    PlaceLink,
    /// Remove what rein placed.
    Remove,
    /// Replace rein's copy with a link, or rein's link with a copy.
    Replace(Placed),
    /// Set someone else's folder aside, restorably.
    SetAside,
    /// Set someone else's folder aside and put rein's own in its place.
    SetAsideAndPlace(Placed),
}

/// The kind of folder rein places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    /// A copy of the files.
    Copy,
    /// A link to the shared folder.
    Link,
}

/// The plan for one skill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// One action per input slot, in input order.
    pub actions: Vec<Action>,
    /// Harnesses that should see the skill but see it from more than one
    /// folder after the plan (someone else's folders rein will not move).
    pub duplicated: Vec<HarnessKind>,
    /// Harnesses that should see the skill and will not.
    pub missing: Vec<HarnessKind>,
    /// Harnesses it is off for that still see it (OpenCode reads Claude
    /// Code's folder, so it cannot be hidden from OpenCode alone).
    pub unavoidable: Vec<HarnessKind>,
    /// Harnesses that get a copy because links do not work here.
    pub copy_fallback: Vec<HarnessKind>,
}

const MISSING: u32 = 1000;
const TWICE: u32 = 100;
const VISIBLE_WHEN_OFF: u32 = 50;
const SET_ASIDE: u32 = 10;

/// A folder with the skill that is not one of the slots (it sits under
/// another folder name) and that rein leaves alone: who reads it, and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sighting {
    /// Detected harnesses that read it.
    pub readers: Vec<HarnessKind>,
    /// The real folder.
    pub identity: Identity,
}

/// Plans one skill. `wanted` harnesses should see it exactly once; `off`
/// harnesses should not see it. Harnesses in neither set are ignored.
/// `fixed` are folders outside the slots that harnesses read regardless.
pub fn plan(
    slots: &[RootSlot],
    fixed: &[Sighting],
    wanted: &HashSet<HarnessKind>,
    off: &HashSet<HarnessKind>,
    links: bool,
) -> Plan {
    let options: Vec<Vec<Action>> = slots
        .iter()
        .map(|slot| choices(slot, wanted, off))
        .collect();
    let mut best: Option<(u32, Vec<Action>)> = None;
    let mut current = Vec::with_capacity(slots.len());
    let context = Context {
        slots,
        fixed,
        wanted,
        off,
        links,
    };
    search(&context, &options, &mut current, &mut best);
    let actions = best
        .map(|(_, actions)| actions)
        .unwrap_or_else(|| vec![Action::Keep; slots.len()]);
    let outcome = evaluate(&context, &actions);
    Plan {
        actions,
        duplicated: outcome.duplicated,
        missing: outcome.missing,
        unavoidable: outcome.unavoidable,
        copy_fallback: outcome.copy_fallback,
    }
}

struct Context<'a> {
    slots: &'a [RootSlot],
    fixed: &'a [Sighting],
    wanted: &'a HashSet<HarnessKind>,
    off: &'a HashSet<HarnessKind>,
    links: bool,
}

fn search(
    context: &Context<'_>,
    options: &[Vec<Action>],
    current: &mut Vec<Action>,
    best: &mut Option<(u32, Vec<Action>)>,
) {
    if current.len() == context.slots.len() {
        let cost = evaluate(context, current).cost;
        // Strictly better only: the first plan found (keep-first order)
        // wins a tie, so nothing moves without a reason.
        if best.as_ref().is_none_or(|(best, _)| cost < *best) {
            *best = Some((cost, current.clone()));
        }
        return;
    }
    for action in &options[current.len()] {
        current.push(*action);
        search(context, options, current, best);
        current.pop();
    }
}

/// The actions worth trying for one slot, keep first.
fn choices(
    slot: &RootSlot,
    wanted: &HashSet<HarnessKind>,
    off: &HashSet<HarnessKind>,
) -> Vec<Action> {
    let read_by_off = slot.readers.iter().any(|reader| off.contains(reader));
    match &slot.slot {
        Slot::Empty => {
            if slot.shared {
                vec![Action::Keep, Action::PlaceCopy]
            } else {
                vec![Action::Keep, Action::PlaceLink, Action::PlaceCopy]
            }
        }
        Slot::ReinCopy => {
            if slot.shared {
                vec![Action::Keep, Action::Remove]
            } else {
                vec![Action::Keep, Action::Remove, Action::Replace(Placed::Link)]
            }
        }
        Slot::ReinLink => vec![Action::Keep, Action::Remove, Action::Replace(Placed::Copy)],
        Slot::Foreign { identity, .. } => {
            // Someone else's folder moves only to hide the skill from a
            // harness it is off for, or when it is a link left pointing at
            // nothing because the shared folder itself was moved.
            let dangling_ok = !slot.shared
                && (identity.as_ref() == Some(&Identity::Shared) || identity.is_none());
            let mut options = vec![Action::Keep];
            if read_by_off || (dangling_ok && !wanted.is_empty()) {
                options.push(Action::SetAside);
                if !slot.shared {
                    options.push(Action::SetAsideAndPlace(Placed::Link));
                    options.push(Action::SetAsideAndPlace(Placed::Copy));
                }
            }
            options
        }
    }
}

struct Outcome {
    cost: u32,
    duplicated: Vec<HarnessKind>,
    missing: Vec<HarnessKind>,
    unavoidable: Vec<HarnessKind>,
    copy_fallback: Vec<HarnessKind>,
}

/// What each slot resolves to after `action`, as an identity a harness reads.
fn result(slot: &RootSlot, action: Action) -> Result<Option<Identity>, ()> {
    let own = || Identity::Path(slot.root.clone());
    let placed = |kind: Placed| match kind {
        Placed::Copy if slot.shared => Identity::Shared,
        Placed::Copy => own(),
        Placed::Link => Identity::Shared,
    };
    Ok(match (&slot.slot, action) {
        (Slot::Empty, Action::Keep) => None,
        (Slot::Empty, Action::PlaceCopy) => Some(placed(Placed::Copy)),
        (Slot::Empty, Action::PlaceLink) => Some(placed(Placed::Link)),
        (Slot::ReinCopy, Action::Keep) => Some(placed(Placed::Copy)),
        (Slot::ReinLink, Action::Keep) => Some(Identity::Shared),
        (Slot::ReinCopy | Slot::ReinLink, Action::Remove) => None,
        (Slot::ReinCopy | Slot::ReinLink, Action::Replace(kind)) => Some(placed(kind)),
        (Slot::Foreign { identity, .. }, Action::Keep) => identity.clone(),
        (Slot::Foreign { .. }, Action::SetAside) => None,
        (Slot::Foreign { .. }, Action::SetAsideAndPlace(kind)) => Some(placed(kind)),
        _ => return Err(()),
    })
}

fn action_cost(slot: &RootSlot, action: Action, serves_wanted: bool) -> u32 {
    match action {
        Action::Keep => match slot.slot {
            // A rein copy or link nobody wanted here is worth removing.
            Slot::ReinCopy | Slot::ReinLink if !serves_wanted => 2,
            _ => 0,
        },
        Action::PlaceLink | Action::Remove | Action::Replace(Placed::Link) => 1,
        Action::PlaceCopy | Action::Replace(Placed::Copy) => 2,
        Action::SetAside => SET_ASIDE,
        Action::SetAsideAndPlace(Placed::Link) => SET_ASIDE + 1,
        Action::SetAsideAndPlace(Placed::Copy) => SET_ASIDE + 2,
    }
}

fn evaluate(context: &Context<'_>, actions: &[Action]) -> Outcome {
    let Context {
        slots,
        fixed,
        wanted,
        off,
        links,
    } = *context;
    let mut cost = 0u32;
    let mut identities = Vec::with_capacity(slots.len());
    let mut copy_fallback = Vec::new();
    // The shared folder exists after the plan when its slot resolves to it.
    let shared_present = slots.iter().zip(actions).any(|(slot, action)| {
        slot.shared && matches!(result(slot, *action), Ok(Some(Identity::Shared)))
    });
    for (slot, action) in slots.iter().zip(actions) {
        let Ok(identity) = result(slot, *action) else {
            return impossible();
        };
        // A link into a shared folder that will not be there shows nothing.
        let identity = match identity {
            Some(Identity::Shared) if !slot.shared && !shared_present => None,
            other => other,
        };
        let uses_link = matches!(
            action,
            Action::PlaceLink
                | Action::Replace(Placed::Link)
                | Action::SetAsideAndPlace(Placed::Link)
        );
        if uses_link && (!links || !shared_present) {
            return impossible();
        }
        let serves_wanted = slot.readers.iter().any(|reader| wanted.contains(reader));
        cost += action_cost(slot, *action, serves_wanted);
        // Placing anything where only harnesses it is off for read it.
        if matches!(action, Action::PlaceCopy | Action::PlaceLink) && !serves_wanted {
            cost += VISIBLE_WHEN_OFF;
        }
        identities.push(identity);
    }
    let seen = |harness: HarnessKind| -> BTreeSet<&Identity> {
        slots
            .iter()
            .zip(&identities)
            .filter(|(slot, _)| slot.readers.contains(&harness))
            .filter_map(|(_, identity)| identity.as_ref())
            .chain(
                fixed
                    .iter()
                    .filter(|sighting| sighting.readers.contains(&harness))
                    .map(|sighting| &sighting.identity),
            )
            .collect()
    };
    let mut duplicated = Vec::new();
    let mut missing = Vec::new();
    let mut unavoidable = Vec::new();
    for harness in wanted {
        let count = seen(*harness).len() as u32;
        if count == 0 {
            cost += MISSING;
            missing.push(*harness);
        } else if count > 1 {
            cost += TWICE * (count - 1);
            duplicated.push(*harness);
        }
    }
    for harness in off {
        if !seen(*harness).is_empty() {
            cost += VISIBLE_WHEN_OFF;
            unavoidable.push(*harness);
        }
    }
    if !links {
        for (slot, action) in slots.iter().zip(actions) {
            let copy_here = !slot.shared
                && matches!(
                    action,
                    Action::PlaceCopy
                        | Action::Replace(Placed::Copy)
                        | Action::SetAsideAndPlace(Placed::Copy)
                );
            let kept_copy =
                !slot.shared && matches!((&slot.slot, action), (Slot::ReinCopy, Action::Keep));
            if (copy_here || kept_copy) && shared_present {
                // Only harnesses that cannot reach the shared folder wanted
                // a link here.
                let shared_readers: Vec<HarnessKind> = slots
                    .iter()
                    .filter(|other| other.shared)
                    .flat_map(|other| other.readers.iter().copied())
                    .collect();
                copy_fallback.extend(
                    slot.readers
                        .iter()
                        .filter(|r| wanted.contains(r) && !shared_readers.contains(r)),
                );
            }
        }
    }
    for list in [
        &mut duplicated,
        &mut missing,
        &mut unavoidable,
        &mut copy_fallback,
    ] {
        list.sort_by_key(|harness| harness.slug());
        list.dedup();
    }
    Outcome {
        cost,
        duplicated,
        missing,
        unavoidable,
        copy_fallback,
    }
}

fn impossible() -> Outcome {
    Outcome {
        cost: u32::MAX,
        duplicated: Vec::new(),
        missing: Vec::new(),
        unavoidable: Vec::new(),
        copy_fallback: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HarnessKind::{Antigravity, ClaudeCode, Codex, Opencode};

    /// The four roots of a default home, in the order the service passes
    /// them: shared, Claude Code, Codex, OpenCode, Antigravity.
    fn slots(state: [Slot; 5]) -> Vec<RootSlot> {
        let [shared, claude, codex, opencode, gemini] = state;
        vec![
            RootSlot {
                root: "/h/.agents/skills".into(),
                shared: true,
                slot: shared,
                readers: vec![Codex, Opencode, Antigravity],
            },
            RootSlot {
                root: "/h/.claude/skills".into(),
                shared: false,
                slot: claude,
                readers: vec![ClaudeCode, Opencode],
            },
            RootSlot {
                root: "/h/.codex/skills".into(),
                shared: false,
                slot: codex,
                readers: vec![Codex],
            },
            RootSlot {
                root: "/h/.config/opencode/skills".into(),
                shared: false,
                slot: opencode,
                readers: vec![Opencode],
            },
            RootSlot {
                root: "/h/.gemini/config/skills".into(),
                shared: false,
                slot: gemini,
                readers: vec![Antigravity],
            },
        ]
    }

    fn all() -> HashSet<HarnessKind> {
        [ClaudeCode, Codex, Opencode, Antigravity].into()
    }

    fn foreign_shared_link() -> Slot {
        Slot::Foreign {
            identity: Some(Identity::Shared),
            link: true,
        }
    }

    fn npx_folder() -> Slot {
        Slot::Foreign {
            identity: Some(Identity::Shared),
            link: false,
        }
    }

    use Action::{Keep, PlaceCopy, PlaceLink, Remove, SetAside};
    use Slot::{Empty, ReinCopy};

    #[test]
    fn a_new_skill_goes_to_the_shared_folder_with_a_link_for_claude() {
        let plan = plan(
            &slots([Empty, Empty, Empty, Empty, Empty]),
            &[],
            &all(),
            &HashSet::new(),
            true,
        );
        assert_eq!(plan.actions, vec![PlaceCopy, PlaceLink, Keep, Keep, Keep]);
        assert!(plan.duplicated.is_empty() && plan.missing.is_empty());
    }

    #[test]
    fn without_links_each_harness_gets_one_copy_and_opencode_reads_claudes() {
        let plan = plan(
            &slots([Empty, Empty, Empty, Empty, Empty]),
            &[],
            &all(),
            &HashSet::new(),
            false,
        );
        // A shared copy plus a Claude copy would show OpenCode two folders.
        assert_eq!(
            plan.actions,
            vec![Keep, PlaceCopy, PlaceCopy, Keep, PlaceCopy]
        );
        assert!(plan.duplicated.is_empty() && plan.missing.is_empty());
    }

    #[test]
    fn an_npx_install_is_left_exactly_as_it_is() {
        let plan = plan(
            &slots([npx_folder(), foreign_shared_link(), Empty, Empty, Empty]),
            &[],
            &all(),
            &HashSet::new(),
            true,
        );
        assert_eq!(plan.actions, vec![Keep; 5]);
    }

    // The user's machine: npx installed the skill, then rein added copies
    // for Codex, OpenCode and Antigravity. Each of those saw it twice.
    #[test]
    fn reins_extra_copies_beside_an_npx_install_are_folded() {
        let plan = plan(
            &slots([
                npx_folder(),
                foreign_shared_link(),
                ReinCopy,
                ReinCopy,
                ReinCopy,
            ]),
            &[],
            &all(),
            &HashSet::new(),
            true,
        );
        assert_eq!(plan.actions, vec![Keep, Keep, Remove, Remove, Remove]);
        assert!(plan.duplicated.is_empty());
    }

    #[test]
    fn off_for_everyone_sets_the_npx_install_aside() {
        let plan = plan(
            &slots([npx_folder(), foreign_shared_link(), ReinCopy, Empty, Empty]),
            &[],
            &HashSet::new(),
            &all(),
            true,
        );
        // The npx link is left pointing at the set-aside folder: it shows
        // nothing, and turning the skill on again puts the folder back
        // under it.
        assert_eq!(plan.actions, vec![SetAside, Keep, Remove, Keep, Keep]);
        assert!(plan.unavoidable.is_empty());
    }

    #[test]
    fn off_for_claude_only_removes_the_link_and_keeps_the_shared_folder() {
        let wanted: HashSet<_> = [Codex, Opencode, Antigravity].into();
        let plan = plan(
            &slots([npx_folder(), foreign_shared_link(), Empty, Empty, Empty]),
            &[],
            &wanted,
            &[ClaudeCode].into(),
            true,
        );
        assert_eq!(plan.actions, vec![Keep, SetAside, Keep, Keep, Keep]);
        assert!(plan.unavoidable.is_empty() && plan.missing.is_empty());
    }

    #[test]
    fn claude_only_cannot_hide_it_from_opencode() {
        let wanted: HashSet<_> = [ClaudeCode].into();
        let off: HashSet<_> = [Codex, Opencode, Antigravity].into();
        let plan = plan(
            &slots([Empty, Empty, Empty, Empty, Empty]),
            &[],
            &wanted,
            &off,
            true,
        );
        assert_eq!(plan.actions, vec![Keep, PlaceCopy, Keep, Keep, Keep]);
        assert_eq!(plan.unavoidable, vec![Opencode]);
    }

    #[test]
    fn codex_off_moves_the_shared_folder_and_gives_claude_its_own_copy() {
        let wanted: HashSet<_> = [ClaudeCode].into();
        let off: HashSet<_> = [Codex, Antigravity].into();
        // OpenCode is not detected, so it is in neither set.
        let mut state = slots([npx_folder(), foreign_shared_link(), Empty, Empty, Empty]);
        for slot in &mut state {
            slot.readers.retain(|reader| *reader != Opencode);
        }
        let plan = plan(&state, &[], &wanted, &off, true);
        assert_eq!(
            plan.actions,
            vec![
                SetAside,
                Action::SetAsideAndPlace(Placed::Copy),
                Keep,
                Keep,
                Keep
            ]
        );
        assert!(plan.missing.is_empty() && plan.unavoidable.is_empty());
    }

    #[test]
    fn a_users_own_duplicate_is_reported_not_moved() {
        let user_folder = Slot::Foreign {
            identity: Some(Identity::Path("/h/.codex/skills/x".into())),
            link: false,
        };
        let plan = plan(
            &slots([
                npx_folder(),
                foreign_shared_link(),
                user_folder,
                Empty,
                Empty,
            ]),
            &[],
            &all(),
            &HashSet::new(),
            true,
        );
        assert_eq!(plan.actions, vec![Keep; 5]);
        assert_eq!(plan.duplicated, vec![Codex]);
    }

    #[test]
    fn a_rein_copy_for_claude_becomes_a_link_once_the_shared_folder_exists() {
        let plan = plan(
            &slots([npx_folder(), ReinCopy, Empty, Empty, Empty]),
            &[],
            &all(),
            &HashSet::new(),
            true,
        );
        assert_eq!(
            plan.actions,
            vec![Keep, Action::Replace(Placed::Link), Keep, Keep, Keep]
        );
    }

    #[test]
    fn without_links_a_claude_copy_beside_npx_is_reported_for_opencode() {
        let plan = plan(
            &slots([npx_folder(), Empty, Empty, Empty, Empty]),
            &[],
            &all(),
            &HashSet::new(),
            false,
        );
        assert_eq!(plan.actions, vec![Keep, PlaceCopy, Keep, Keep, Keep]);
        assert_eq!(plan.duplicated, vec![Opencode]);
        assert_eq!(plan.copy_fallback, vec![ClaudeCode]);
    }
}
