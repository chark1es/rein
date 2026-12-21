//! The vault's 3-way merge (ADR-249, DESIGN §4.4).
//!
//! rein-connect orders writes per record: a push based on an older revision
//! is refused as stale, and the pusher pulls, merges its pending edit with
//! the record the relay holds (`theirs`) against the last record both saw
//! (`base`), and pushes the result on the new revision. Every function here
//! is pure, so every computer decides the same from the same three records.
//!
//! - Prose (title, body and kind, as one unit) is never merged: one side
//!   changed, take it; both changed to different text, theirs stays and
//!   ours becomes a sibling the person reviews (a person's edit beats an
//!   agent's). An agent sibling within 0.9 word Jaccard is a duplicate.
//! - Tags merge as sets; flags per field (both changed: person over agent,
//!   then theirs); `last_used_at` is the later; `valid_to` the earlier.
//! - A delete and an edit of one note share one record id, so the relay
//!   orders them: an agent's edit stays deleted; a person's edit restores
//!   the note (and says so when the person had deleted it).
//! - Instruction layers keep theirs and turn ours into a conflicted draft.
//! - Project records union their roots and remotes.

use std::collections::BTreeSet;

use crate::vault_codec::{DeletedBy, MemoryRecord, ProjectRecord, PromptRecord, RecordOrigin};

/// Agent-vs-agent prose siblings this similar are dropped as duplicates.
pub const SIBLING_DUPLICATE_JACCARD: f64 = 0.9;

/// Who an edit counts as, for per-field ties and delete-vs-edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Authority {
    /// rein's retention.
    Retention,
    /// An agent (or an outside agent).
    Agent,
    /// The person.
    Person,
}

/// Who stands behind a record's latest state: an agent fixes only its own
/// unaccepted, unpinned notes in place (ADR-240), so an accepted, pinned or
/// person-origin note was last changed with the person's authority.
pub fn authority(record: &MemoryRecord) -> Authority {
    if record.origin == RecordOrigin::Person || record.accepted || record.pinned {
        Authority::Person
    } else {
        Authority::Agent
    }
}

/// What a memory merge decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryMerge {
    /// The record that is live from now on.
    pub head: MemoryRecord,
    /// The losing prose (or scope), kept for the person's review.
    pub sibling: Option<MemoryRecord>,
}

fn prose(record: &MemoryRecord) -> (&str, &str, &str) {
    (&record.title, &record.body, &record.kind)
}

fn scope(record: &MemoryRecord) -> (&str, Option<&str>) {
    (&record.scope, record.project_id.as_deref())
}

/// Per field: one side changed, take it; both changed, the higher
/// authority, then theirs.
fn pick<T: Clone + PartialEq>(
    base: Option<&T>,
    ours: &T,
    theirs: &T,
    ours_auth: Authority,
    theirs_auth: Authority,
) -> T {
    if ours == theirs {
        return theirs.clone();
    }
    match base {
        Some(base) if base == ours => theirs.clone(),
        Some(base) if base == theirs => ours.clone(),
        _ if ours_auth > theirs_auth => ours.clone(),
        _ => theirs.clone(),
    }
}

/// The 3-way set merge: base minus what either side removed, plus what
/// either side added. Without a base, the union.
pub fn merge_set(base: Option<&[String]>, ours: &[String], theirs: &[String]) -> Vec<String> {
    let ours: BTreeSet<&String> = ours.iter().collect();
    let theirs: BTreeSet<&String> = theirs.iter().collect();
    let Some(base) = base else {
        return ours.union(&theirs).map(|tag| (*tag).clone()).collect();
    };
    let base: BTreeSet<&String> = base.iter().collect();
    let mut out: BTreeSet<&String> = base
        .iter()
        .filter(|tag| ours.contains(*tag) && theirs.contains(*tag))
        .copied()
        .collect();
    out.extend(ours.difference(&base));
    out.extend(theirs.difference(&base));
    out.into_iter().cloned().collect()
}

fn later(a: Option<&String>, b: Option<&String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a >= b { a } else { b }.clone()),
        (a, b) => a.or(b).cloned(),
    }
}

fn earlier(a: Option<&String>, b: Option<&String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a <= b { a } else { b }.clone()),
        (a, b) => a.or(b).cloned(),
    }
}

fn words(record: &MemoryRecord) -> BTreeSet<String> {
    format!("{} {}", record.title, record.body)
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Word Jaccard of two records' title and body.
pub fn jaccard(a: &MemoryRecord, b: &MemoryRecord) -> f64 {
    let (a, b) = (words(a), words(b));
    let union = a.union(&b).count();
    if union == 0 {
        return 1.0;
    }
    a.intersection(&b).count() as f64 / union as f64
}

/// Merges our pending edit of a note with theirs (DESIGN §4.4).
pub fn merge_memory(
    base: Option<&MemoryRecord>,
    ours: &MemoryRecord,
    theirs: &MemoryRecord,
) -> MemoryMerge {
    let (oa, ta) = (authority(ours), authority(theirs));
    let ours_prose_changed = base.is_none_or(|base| prose(base) != prose(ours));
    let theirs_prose_changed = base.is_none_or(|base| prose(base) != prose(theirs));
    // Prose: one unit, never merged.
    let mut sibling = None;
    let prose_from_ours = if prose(ours) == prose(theirs) || !ours_prose_changed {
        false
    } else if !theirs_prose_changed {
        true
    } else {
        // Both changed to different text: theirs stays, unless ours is the
        // person's and theirs an agent's.
        let ours_wins = oa == Authority::Person && ta < Authority::Person;
        let loser = if ours_wins { theirs } else { ours };
        let duplicate = oa < Authority::Person
            && ta < Authority::Person
            && jaccard(ours, theirs) >= SIBLING_DUPLICATE_JACCARD;
        if !duplicate {
            sibling = Some(loser.clone());
        }
        ours_wins
    };
    let prose_side = if prose_from_ours { ours } else { theirs };
    // Scope: theirs wins; a move of ours becomes the suggestion.
    let ours_moved = base.is_some_and(|base| scope(base) != scope(ours));
    if scope(ours) != scope(theirs) && ours_moved && sibling.is_none() {
        sibling = Some(ours.clone());
    }
    let tags = merge_set(
        base.map(|base| base.tags.as_slice()),
        &ours.tags,
        &theirs.tags,
    );
    let head = MemoryRecord {
        v: theirs.v,
        id: theirs.id.clone(),
        scope: theirs.scope.clone(),
        project_id: theirs.project_id.clone(),
        kind: prose_side.kind.clone(),
        title: prose_side.title.clone(),
        body: prose_side.body.clone(),
        tags,
        status: pick(
            base.map(|b| &b.status),
            &ours.status,
            &theirs.status,
            oa,
            ta,
        ),
        pinned: pick(
            base.map(|b| &b.pinned),
            &ours.pinned,
            &theirs.pinned,
            oa,
            ta,
        ),
        origin: if ours.origin == RecordOrigin::Person {
            RecordOrigin::Person
        } else {
            theirs.origin
        },
        accepted: pick(
            base.map(|b| &b.accepted),
            &ours.accepted,
            &theirs.accepted,
            oa,
            ta,
        ),
        superseded_by: pick(
            base.map(|b| &b.superseded_by),
            &ours.superseded_by,
            &theirs.superseded_by,
            oa,
            ta,
        ),
        conflicts_with: pick(
            base.map(|b| &b.conflicts_with),
            &ours.conflicts_with,
            &theirs.conflicts_with,
            oa,
            ta,
        ),
        valid_to: earlier(ours.valid_to.as_ref(), theirs.valid_to.as_ref()),
        source: theirs.source.clone(),
        created_at: earlier(Some(&ours.created_at), Some(&theirs.created_at))
            .unwrap_or_else(|| theirs.created_at.clone()),
        // Theirs, unless ours adds something (below).
        updated_at: theirs.updated_at.clone(),
        last_used_at: later(ours.last_used_at.as_ref(), theirs.last_used_at.as_ref()),
        content_hash: prose_side.content_hash.clone(),
    };
    // A head that only repeats theirs keeps their time, so a lost race
    // never makes a note look recently edited (DL-58) or pushes again.
    let mut head = head;
    if head != *theirs {
        head.updated_at = later(Some(&ours.updated_at), Some(&theirs.updated_at))
            .unwrap_or_else(|| theirs.updated_at.clone());
    }
    // The suggestion keeps its own prose against the head it lost to.
    let sibling = sibling.map(|mut sibling| {
        sibling.status = "suggested".into();
        sibling.conflicts_with = Some(head.id.clone());
        sibling
    });
    MemoryMerge { head, sibling }
}

/// What a delete and an edit of one note come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteMerge {
    /// The note stays deleted.
    Deleted,
    /// The edit wins and the note is live again; `notice` when the person
    /// had deleted it ("restored because it was edited on <computer>").
    Restored {
        /// Tell the person.
        notice: bool,
    },
}

/// Whether two records differ in nothing but bookkeeping: when the note was
/// last used (a read touches it daily) and the edit time that follows a
/// change. Such a difference is never an edit (final council C P0-4).
pub fn same_but_usage(a: &MemoryRecord, b: &MemoryRecord) -> bool {
    let strip = |record: &MemoryRecord| MemoryRecord {
        last_used_at: None,
        updated_at: String::new(),
        ..record.clone()
    };
    strip(a) == strip(b)
}

/// A delete against an edit of the same note (one record id, so the relay
/// ordered them). An edit that changed nothing since `base` is no edit, and
/// neither is one that only moved `last_used_at` (an ordinary read): a read
/// on one computer never undoes a person's delete on another.
pub fn delete_vs_edit(
    base: Option<&MemoryRecord>,
    edit: &MemoryRecord,
    deleted_by: DeletedBy,
) -> DeleteMerge {
    let edited = base.is_none_or(|base| !same_but_usage(base, edit));
    if edited && authority(edit) == Authority::Person {
        DeleteMerge::Restored {
            notice: deleted_by == DeletedBy::Person,
        }
    } else {
        DeleteMerge::Deleted
    }
}

/// Of two notes created apart with the same content in the same scope, the
/// one that survives: the lower id. The other is superseded by it.
pub fn identical_create_survivor<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a <= b { a } else { b }
}

/// What a layer merge decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptMerge {
    /// The layer that is live from now on.
    pub head: PromptRecord,
    /// Our text, kept as the conflicted draft ("Use mine").
    pub draft: Option<PromptRecord>,
}

/// Merges our pending layer edit with theirs: prose is never merged.
pub fn merge_prompt(
    base: Option<&PromptRecord>,
    ours: &PromptRecord,
    theirs: &PromptRecord,
) -> PromptMerge {
    let ours_changed = base.is_none_or(|base| base.body != ours.body);
    let theirs_changed = base.is_none_or(|base| base.body != theirs.body);
    let (body, draft) = if ours.body == theirs.body || !ours_changed {
        (theirs.body.clone(), None)
    } else if !theirs_changed {
        (ours.body.clone(), None)
    } else {
        (theirs.body.clone(), Some(ours.clone()))
    };
    let inherit_global = pick(
        base.map(|b| &b.inherit_global),
        &ours.inherit_global,
        &theirs.inherit_global,
        Authority::Person,
        Authority::Person,
    );
    let mut head = PromptRecord {
        v: theirs.v,
        layer: theirs.layer.clone(),
        body,
        inherit_global,
        updated_at: theirs.updated_at.clone(),
    };
    if head != *theirs {
        head.updated_at = later(Some(&ours.updated_at), Some(&theirs.updated_at))
            .unwrap_or_else(|| theirs.updated_at.clone());
    }
    PromptMerge { head, draft }
}

fn union_in_order(ours: &[String], theirs: &[String]) -> Vec<String> {
    let mut out = ours.to_vec();
    for item in theirs {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

/// Merges our project record edit with theirs: roots and remotes are set
/// unions, the rest per field. Two different alias targets keep the lower
/// id, so every computer picks the same.
pub fn merge_project(
    base: Option<&ProjectRecord>,
    ours: &ProjectRecord,
    theirs: &ProjectRecord,
) -> ProjectRecord {
    let person = Authority::Person;
    let mut roots = union_in_order(&ours.roots, &theirs.roots);
    roots.sort();
    let merged_into = match (&ours.merged_into, &theirs.merged_into) {
        (Some(a), Some(b)) if a != b => {
            let changed_ours = base.is_none_or(|base| base.merged_into.as_ref() != Some(a));
            let changed_theirs = base.is_none_or(|base| base.merged_into.as_ref() != Some(b));
            match (changed_ours, changed_theirs) {
                (true, false) => Some(a.clone()),
                (false, true) => Some(b.clone()),
                _ => Some(a.min(b).clone()),
            }
        }
        // Without a base nobody provably cleared the alias: a record that
        // arrives without it never clears it (the alias converges by
        // construction, DL-12).
        (Some(a), None) | (None, Some(a)) if base.is_none() => Some(a.clone()),
        _ => pick(
            base.map(|b| &b.merged_into),
            &ours.merged_into,
            &theirs.merged_into,
            person,
            person,
        ),
    };
    let mut head = ProjectRecord {
        v: theirs.v,
        project_id: theirs.project_id.clone(),
        display_name: pick(
            base.map(|b| &b.display_name),
            &ours.display_name,
            &theirs.display_name,
            person,
            person,
        ),
        remotes: union_in_order(&theirs.remotes, &ours.remotes),
        roots,
        merged_into,
        split_by_remote: ours.split_by_remote || theirs.split_by_remote,
        created_at: earlier(Some(&ours.created_at), Some(&theirs.created_at))
            .unwrap_or_else(|| theirs.created_at.clone()),
        updated_at: theirs.updated_at.clone(),
    };
    if head != *theirs {
        head.updated_at = later(Some(&ours.updated_at), Some(&theirs.updated_at))
            .unwrap_or_else(|| theirs.updated_at.clone());
    }
    head
}

/// Records for tests elsewhere in the crate.
#[cfg(test)]
pub(crate) mod tests_support {
    use crate::vault_codec::{MemoryRecord, RecordOrigin, RecordSource};

    pub(crate) fn record(id: &str, title: &str, body: &str) -> MemoryRecord {
        MemoryRecord {
            v: 1,
            id: id.into(),
            scope: "global".into(),
            project_id: None,
            kind: "fact".into(),
            title: title.into(),
            body: body.into(),
            tags: Vec::new(),
            status: "active".into(),
            pinned: false,
            origin: RecordOrigin::Agent,
            accepted: false,
            superseded_by: None,
            conflicts_with: None,
            valid_to: None,
            source: RecordSource::default(),
            created_at: "2026-12-01T00:00:00.000000Z".into(),
            updated_at: "2026-12-01T00:00:00.000000Z".into(),
            last_used_at: None,
            content_hash: crate::model::content_hash(title, body),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::record;
    use super::*;
    use crate::vault_codec::memory_record;

    /// E1: an offline tag edit and a body edit of one note both survive.
    #[test]
    fn a_tag_edit_and_a_body_edit_both_survive() {
        let base = record("m1", "Build", "Use make.");
        let mut ours = base.clone();
        ours.tags = vec!["build".into()];
        let mut theirs = base.clone();
        theirs.body = "Use just.".into();
        let merged = merge_memory(Some(&base), &ours, &theirs);
        assert_eq!(merged.head.body, "Use just.");
        assert_eq!(merged.head.tags, vec!["build".to_owned()]);
        assert_eq!(merged.sibling, None);
    }

    /// E2: two prose edits: theirs stays live, ours becomes a suggested
    /// sibling against it.
    #[test]
    fn two_prose_edits_keep_theirs_and_suggest_ours() {
        let base = record("m1", "Deploy", "Run the deploy script from the repo root.");
        let mut ours = base.clone();
        ours.body = "Deploys go through the release workflow only, never by hand.".into();
        let mut theirs = base.clone();
        theirs.body = "Run scripts/deploy.sh with the prod profile selected first.".into();
        let merged = merge_memory(Some(&base), &ours, &theirs);
        assert_eq!(merged.head.body, theirs.body);
        let sibling = merged.sibling.expect("a sibling");
        assert_eq!(sibling.body, ours.body);
        assert_eq!(sibling.status, "suggested");
        assert_eq!(sibling.conflicts_with.as_deref(), Some("m1"));
    }

    #[test]
    fn a_person_edit_beats_an_agent_edit() {
        let base = record("m1", "Deploy", "a b c");
        let mut ours = base.clone();
        ours.body = "the person's own words here".into();
        ours.accepted = true;
        let mut theirs = base.clone();
        theirs.body = "an agent's rewrite of it".into();
        let merged = merge_memory(Some(&base), &ours, &theirs);
        assert_eq!(merged.head.body, ours.body);
        assert_eq!(merged.sibling.unwrap().body, theirs.body);
    }

    #[test]
    fn near_identical_agent_siblings_are_dropped() {
        let base = record("m1", "Tests", "run the tests");
        let mut ours = base.clone();
        ours.body = "run all the unit tests with cargo nextest in the workspace root".into();
        let mut theirs = base.clone();
        theirs.body = "run all the unit tests with cargo nextest in the workspace root.".into();
        theirs.body.push(' ');
        assert!(jaccard(&ours, &theirs) >= SIBLING_DUPLICATE_JACCARD);
        let merged = merge_memory(Some(&base), &ours, &theirs);
        assert_eq!(merged.sibling, None);
    }

    /// E4: two computers archive the same note: nothing to merge.
    #[test]
    fn a_concurrent_archive_is_a_no_op() {
        let base = record("m1", "x", "y");
        let mut ours = base.clone();
        ours.status = "archived".into();
        let theirs = ours.clone();
        let merged = merge_memory(Some(&base), &ours, &theirs);
        assert_eq!(merged.head, theirs);
        assert_eq!(merged.sibling, None);
    }

    #[test]
    fn flags_merge_per_field_and_times_by_rule() {
        let base = record("m1", "x", "y");
        let mut ours = base.clone();
        ours.pinned = true;
        ours.last_used_at = Some("2026-12-05T00:00:00.000000Z".into());
        ours.valid_to = Some("2026-12-09T00:00:00.000000Z".into());
        let mut theirs = base.clone();
        theirs.status = "archived".into();
        theirs.last_used_at = Some("2026-12-04T00:00:00.000000Z".into());
        theirs.valid_to = Some("2026-12-08T00:00:00.000000Z".into());
        let merged = merge_memory(Some(&base), &ours, &theirs).head;
        assert!(merged.pinned);
        assert_eq!(merged.status, "archived");
        assert_eq!(
            merged.last_used_at.as_deref(),
            Some("2026-12-05T00:00:00.000000Z")
        );
        assert_eq!(
            merged.valid_to.as_deref(),
            Some("2026-12-08T00:00:00.000000Z")
        );
    }

    /// E3: an agent's edit never brings back a deleted note; a person's
    /// does, and says so when the person had deleted it.
    #[test]
    fn delete_against_edit_follows_who_edited() {
        let base = record("m1", "x", "y");
        let mut agent_edit = base.clone();
        agent_edit.body = "z".into();
        assert_eq!(
            delete_vs_edit(Some(&base), &agent_edit, DeletedBy::Person),
            DeleteMerge::Deleted
        );
        let mut person_edit = agent_edit.clone();
        person_edit.accepted = true;
        assert_eq!(
            delete_vs_edit(Some(&base), &person_edit, DeletedBy::Retention),
            DeleteMerge::Restored { notice: false }
        );
        assert_eq!(
            delete_vs_edit(Some(&base), &person_edit, DeletedBy::Person),
            DeleteMerge::Restored { notice: true }
        );
        // No change since the base is no edit.
        let mut untouched = base.clone();
        untouched.accepted = true;
        assert_eq!(
            delete_vs_edit(Some(&untouched), &untouched, DeletedBy::Person),
            DeleteMerge::Deleted
        );
    }

    /// Final council C P0-4: a read (only `last_used_at` moved) of an
    /// accepted note is no edit, so it never restores a person's delete; a
    /// real edit of the same note still does.
    #[test]
    fn a_read_never_undoes_a_delete() {
        let mut base = record("m1", "x", "y");
        base.accepted = true;
        let mut read = base.clone();
        read.last_used_at = Some("2026-12-21T00:00:00.000000Z".into());
        assert!(same_but_usage(&base, &read));
        assert_eq!(
            delete_vs_edit(Some(&base), &read, DeletedBy::Person),
            DeleteMerge::Deleted
        );
        let mut edit = read.clone();
        edit.body = "a real change".into();
        edit.updated_at = "2026-12-21T00:00:00.000000Z".into();
        assert!(!same_but_usage(&base, &edit));
        assert_eq!(
            delete_vs_edit(Some(&base), &edit, DeletedBy::Person),
            DeleteMerge::Restored { notice: true }
        );
    }

    /// E5: the lower id survives an identical create.
    #[test]
    fn the_lower_id_survives() {
        assert_eq!(identical_create_survivor("mem_b", "mem_a"), "mem_a");
        assert_eq!(identical_create_survivor("mem_a", "mem_b"), "mem_a");
    }

    /// E6: a layer edited on two computers keeps theirs and a draft of ours.
    #[test]
    fn a_layer_race_keeps_a_draft() {
        let base = PromptRecord {
            v: 1,
            layer: "global".into(),
            body: "Use pnpm.".into(),
            inherit_global: true,
            updated_at: "a".into(),
        };
        let mut ours = base.clone();
        ours.body = "Use pnpm. Prefer small commits.".into();
        let mut theirs = base.clone();
        theirs.body = "Use bun.".into();
        let merged = merge_prompt(Some(&base), &ours, &theirs);
        assert_eq!(merged.head.body, "Use bun.");
        assert_eq!(merged.draft.unwrap().body, ours.body);
        // Only ours changed: ours goes up, no draft.
        let merged = merge_prompt(Some(&base), &ours, &base);
        assert_eq!(merged.head.body, ours.body);
        assert_eq!(merged.draft, None);
    }

    #[test]
    fn project_records_union_roots_and_remotes() {
        let base = ProjectRecord {
            v: 1,
            project_id: "git:a".into(),
            display_name: "rein".into(),
            remotes: vec!["github.com/x/rein".into()],
            roots: vec!["a".into()],
            merged_into: None,
            split_by_remote: false,
            created_at: "2026-12-01".into(),
            updated_at: "2026-12-01".into(),
        };
        let mut ours = base.clone();
        ours.roots.push("b".into());
        ours.merged_into = Some("git:z".into());
        let mut theirs = base.clone();
        theirs.roots.push("c".into());
        theirs.remotes.push("gitlab.com/x/rein".into());
        let merged = merge_project(Some(&base), &ours, &theirs);
        assert_eq!(merged.roots, vec!["a", "b", "c"]);
        assert_eq!(merged.remotes.len(), 2);
        assert_eq!(merged.merged_into.as_deref(), Some("git:z"));
        // A record arriving without the alias never clears it.
        let merged = merge_project(None, &ours, &theirs);
        assert_eq!(merged.merged_into.as_deref(), Some("git:z"));
    }

    // ----- property: three computers converge ------------------------------

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    #[allow(clippy::large_enum_variant)]
    enum Slot {
        Live(MemoryRecord),
        Deleted(DeletedBy),
    }

    #[derive(Clone, Debug)]
    struct Local {
        base: Option<(u64, Slot)>,
        current: Slot,
        pending: bool,
    }

    #[derive(Default)]
    struct Machine {
        notes: std::collections::BTreeMap<String, Local>,
    }

    type Relay = std::collections::BTreeMap<String, (u64, Slot)>;

    fn base_record(local: &Local) -> Option<&MemoryRecord> {
        match &local.base {
            Some((_, Slot::Live(record))) => Some(record),
            _ => None,
        }
    }

    impl Machine {
        fn edit(&mut self, rng: &mut Rng, id: &str, person: bool) {
            let Some(local) = self.notes.get_mut(id) else {
                return;
            };
            let Slot::Live(record) = &mut local.current else {
                return;
            };
            match rng.below(5) {
                0 => record.title = format!("title {}", rng.below(4)),
                1 => record.body = format!("body {} {}", rng.below(4), rng.below(1000)),
                2 => record.tags.push(format!("t{}", rng.below(3))),
                3 => record.status = ["active", "archived"][rng.below(2) as usize].into(),
                _ => record.last_used_at = Some(format!("2026-12-{:02}", 1 + rng.below(9))),
            }
            record.tags.sort();
            record.tags.dedup();
            record.accepted |= person;
            local.pending = true;
        }

        fn delete(&mut self, id: &str) {
            if let Some(local) = self.notes.get_mut(id) {
                local.current = Slot::Deleted(DeletedBy::Person);
                local.pending = true;
            }
        }

        fn push(&mut self, relay: &mut Relay) {
            for (id, local) in &mut self.notes {
                if !local.pending {
                    continue;
                }
                let base_rev = local.base.as_ref().map_or(0, |(rev, _)| *rev);
                let stored = relay.get(id).map_or(0, |(rev, _)| *rev);
                if stored != base_rev {
                    continue; // Stale: pull first.
                }
                relay.insert(id.clone(), (base_rev + 1, local.current.clone()));
                local.base = Some((base_rev + 1, local.current.clone()));
                local.pending = false;
            }
        }

        fn pull(&mut self, relay: &Relay) {
            for (id, (rev, theirs)) in relay {
                let local = self.notes.entry(id.clone()).or_insert_with(|| Local {
                    base: None,
                    current: theirs.clone(),
                    pending: false,
                });
                if local.base.as_ref().is_some_and(|(held, _)| held >= rev) {
                    continue;
                }
                if !local.pending {
                    local.current = theirs.clone();
                    local.base = Some((*rev, theirs.clone()));
                    continue;
                }
                let base = base_record(local).cloned();
                let (head, pending) = match (&local.current, theirs) {
                    (Slot::Live(ours), Slot::Live(theirs)) => {
                        let head = merge_memory(base.as_ref(), ours, theirs).head;
                        let pending = &head != theirs;
                        (Slot::Live(head), pending)
                    }
                    (Slot::Deleted(by), Slot::Live(theirs)) => {
                        match delete_vs_edit(base.as_ref(), theirs, *by) {
                            DeleteMerge::Deleted => (Slot::Deleted(*by), true),
                            DeleteMerge::Restored { .. } => (Slot::Live(theirs.clone()), false),
                        }
                    }
                    (Slot::Live(ours), Slot::Deleted(by)) => {
                        match delete_vs_edit(base.as_ref(), ours, *by) {
                            DeleteMerge::Deleted => (Slot::Deleted(*by), false),
                            DeleteMerge::Restored { .. } => (Slot::Live(ours.clone()), true),
                        }
                    }
                    (Slot::Deleted(_), Slot::Deleted(by)) => (Slot::Deleted(*by), false),
                };
                local.current = head;
                local.base = Some((*rev, theirs.clone()));
                local.pending = pending;
            }
        }
    }

    /// Random interleavings of edits, deletes, pushes and pulls on three
    /// computers end with every computer holding the relay's records, and
    /// no computer pushing again (DESIGN §4.4's property).
    #[test]
    fn three_computers_converge_to_the_same_live_set() {
        for seed in 1..=300u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut relay = Relay::new();
            let mut machines: Vec<Machine> = (0..3).map(|_| Machine::default()).collect();
            // Two notes everyone starts with.
            for id in ["m1", "m2"] {
                relay.insert(id.into(), (1, Slot::Live(record(id, "t", "b"))));
            }
            for machine in &mut machines {
                machine.pull(&relay);
            }
            for _ in 0..60 {
                let at = rng.below(3) as usize;
                let id = ["m1", "m2"][rng.below(2) as usize];
                let person = rng.below(3) == 0;
                match rng.below(10) {
                    0..=4 => machines[at].edit(&mut rng, id, person),
                    5 => machines[at].delete(id),
                    6 | 7 => machines[at].push(&mut relay),
                    _ => machines[at].pull(&relay),
                }
            }
            // Everyone comes online until nothing is left to send.
            let mut rounds = 0;
            while machines
                .iter()
                .any(|machine| machine.notes.values().any(|local| local.pending))
            {
                rounds += 1;
                assert!(rounds < 20, "seed {seed}: no convergence");
                for machine in &mut machines {
                    machine.pull(&relay);
                    machine.push(&mut relay);
                }
            }
            for machine in &mut machines {
                machine.pull(&relay);
            }
            for (index, machine) in machines.iter().enumerate() {
                for (id, (_, slot)) in &relay {
                    assert_eq!(
                        &machine.notes[id].current, slot,
                        "seed {seed}: computer {index} differs on {id}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_record_round_trips_the_merge_unchanged() {
        let note = crate::vault_codec::tests::note();
        let record = memory_record(&note).unwrap();
        let merged = merge_memory(Some(&record), &record, &record);
        assert_eq!(merged.head, record);
        assert_eq!(merged.sibling, None);
    }
}
