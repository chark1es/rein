//! Short handles derived from memory ids (ADR-240, DL-09).
//!
//! A handle is `m` plus the first 6 characters of the base32 (RFC 4648,
//! lowercase) of `blake3(id)`. It is computed, never stored and never synced,
//! so two computers holding the same ids show the same handles with no
//! migration and no coordination.
//!
//! Within one visible set (the notes one caller can see) two ids can share
//! a 6-character prefix. Ids are then taken in sorted order and each later
//! one is lengthened one character at a time until it is unique, so the
//! earliest keeps its short handle and the result is the same everywhere.
//!
//! A reference an agent passes back may be a handle, a full id, or a unique
//! id prefix of at least 8 characters. One that matches two notes is
//! [`Resolved::Ambiguous`], never a guess.

use std::collections::{HashMap, HashSet};

use rein_protocol::MemoryId;

/// Characters of base32 after the `m` in an uncontested handle.
pub const HANDLE_CHARS: usize = 6;
/// The shortest id prefix a reference may use.
pub const MIN_ID_PREFIX: usize = 8;

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// The base32 digest of an id, long enough for any lengthening.
fn digest(id: &str) -> String {
    let hash = blake3::hash(id.as_bytes());
    let bytes = hash.as_bytes();
    let mut out = String::with_capacity(52);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    out
}

/// The uncontested handle of `id`.
pub fn handle(id: &MemoryId) -> String {
    handle_of_len(id.as_str(), HANDLE_CHARS)
}

fn handle_of_len(id: &str, len: usize) -> String {
    let digest = digest(id);
    format!("m{}", &digest[..len.min(digest.len())])
}

/// Handles for a visible set, lengthened deterministically on collision.
pub fn handles_for<'a>(ids: impl IntoIterator<Item = &'a MemoryId>) -> HashMap<MemoryId, String> {
    assign(ids, HANDLE_CHARS)
}

fn assign<'a>(
    ids: impl IntoIterator<Item = &'a MemoryId>,
    base: usize,
) -> HashMap<MemoryId, String> {
    let mut sorted: Vec<&MemoryId> = ids.into_iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut taken: HashSet<String> = HashSet::with_capacity(sorted.len());
    let mut out = HashMap::with_capacity(sorted.len());
    for id in sorted {
        let mut len = base;
        let mut candidate = handle_of_len(id.as_str(), len);
        while taken.contains(&candidate) && len < 52 {
            len += 1;
            candidate = handle_of_len(id.as_str(), len);
        }
        taken.insert(candidate.clone());
        out.insert(id.clone(), candidate);
    }
    out
}

/// What a reference names inside a visible set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// Exactly one note.
    One(MemoryId),
    /// Several notes; the caller must say which.
    Ambiguous(Vec<MemoryId>),
    /// No note.
    None,
}

/// Resolves `reference` against the handles of a visible set.
///
/// An exact id wins. An uncontested handle that two or more visible ids
/// share is ambiguous: an injected block shows each note's uncontested
/// handle, which may name the later id, so it is never guessed. Otherwise an
/// exact handle, or an id prefix of at least [`MIN_ID_PREFIX`] characters
/// that matches exactly one id.
pub fn resolve(reference: &str, handles: &HashMap<MemoryId, String>) -> Resolved {
    resolve_with(reference, handles, HANDLE_CHARS)
}

fn resolve_with(reference: &str, handles: &HashMap<MemoryId, String>, base: usize) -> Resolved {
    let reference = reference.trim();
    if reference.is_empty() {
        return Resolved::None;
    }
    if let Some((id, _)) = handles.iter().find(|(id, _)| id.as_str() == reference) {
        return Resolved::One(id.clone());
    }
    let lowered = reference.to_ascii_lowercase();
    if lowered.len() == base + 1 {
        let mut sharing: Vec<MemoryId> = handles
            .keys()
            .filter(|id| handle_of_len(id.as_str(), base) == lowered)
            .cloned()
            .collect();
        if sharing.len() > 1 {
            sharing.sort();
            return Resolved::Ambiguous(sharing);
        }
    }
    let mut by_handle: Vec<&MemoryId> = handles
        .iter()
        .filter(|(_, handle)| **handle == lowered)
        .map(|(id, _)| id)
        .collect();
    if by_handle.len() == 1 {
        return Resolved::One(by_handle.remove(0).clone());
    }
    if reference.chars().count() < MIN_ID_PREFIX {
        return Resolved::None;
    }
    let mut matches: Vec<MemoryId> = handles
        .keys()
        .filter(|id| id.as_str().starts_with(reference))
        .cloned()
        .collect();
    matches.sort();
    match matches.len() {
        0 => Resolved::None,
        1 => Resolved::One(matches.remove(0)),
        _ => Resolved::Ambiguous(matches),
    }
}

/// Every handle of `handles` that `text` names as a whole word.
pub fn cited<'a>(text: &str, handles: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let words: HashSet<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() > HANDLE_CHARS && word.starts_with(['m', 'M']))
        .map(str::to_ascii_lowercase)
        .collect();
    let mut found: Vec<String> = handles
        .into_iter()
        .filter(|handle| words.contains(*handle))
        .map(str::to_owned)
        .collect();
    found.sort();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> MemoryId {
        MemoryId::new(value)
    }

    #[test]
    fn a_handle_is_m_and_six_base32_characters_and_deterministic() {
        let first = handle(&id("mem_0193ab4f-0000-7000-8000-000000000001"));
        assert_eq!(first.len(), 7);
        assert!(first.starts_with('m'));
        assert!(first[1..].chars().all(|c| ALPHABET.contains(&(c as u8))));
        assert_eq!(
            first,
            handle(&id("mem_0193ab4f-0000-7000-8000-000000000001"))
        );
        assert_ne!(
            first,
            handle(&id("mem_0193ab4f-0000-7000-8000-000000000002"))
        );
    }

    /// Two ids whose 6-character handles collide, found by search so the
    /// test does not depend on a hard-coded digest.
    fn colliding_pair() -> (MemoryId, MemoryId) {
        let mut seen: HashMap<String, MemoryId> = HashMap::new();
        for n in 0..200_000u32 {
            let candidate = id(&format!("mem_{n:08}"));
            let short = handle_of_len(candidate.as_str(), 3);
            if let Some(other) = seen.get(&short) {
                return (other.clone(), candidate);
            }
            seen.insert(short, candidate);
        }
        unreachable!("a 3-character collision exists among 200,000 ids")
    }

    #[test]
    fn collisions_lengthen_the_later_id_the_same_way_everywhere() {
        // A collision in a 3-character space is quick to find; the rule is
        // the same at any base length.
        let (a, b) = colliding_pair();
        let mut sorted = [a.clone(), b.clone()];
        sorted.sort();
        let one = assign([&a, &b], 3);
        let two = assign([&b, &a], 3);
        assert_eq!(one, two, "order-independent");
        assert_eq!(one[&sorted[0]].len(), 4, "the earlier id keeps its length");
        assert!(one[&sorted[1]].len() > 4, "the later id is lengthened");
        assert!(one[&sorted[1]].starts_with(&one[&sorted[0]]));
        // The shared short handle is what a block shows for either note:
        // it names both, so it is ambiguous, never the earlier one.
        assert_eq!(
            resolve_with(&one[&sorted[0]], &one, 3),
            Resolved::Ambiguous(sorted.to_vec())
        );
        assert_eq!(
            resolve_with(&one[&sorted[1]], &one, 3),
            Resolved::One(sorted[1].clone())
        );
        assert_eq!(
            resolve_with(sorted[0].as_str(), &one, 3),
            Resolved::One(sorted[0].clone())
        );
    }

    #[test]
    fn every_reference_form_resolves() {
        let a = id("mem_0193ab4f-1111-7000-8000-000000000001");
        let b = id("mem_0193ab4f-2222-7000-8000-000000000002");
        let handles = handles_for([&a, &b]);
        assert_eq!(resolve(&handles[&a], &handles), Resolved::One(a.clone()));
        assert_eq!(
            resolve(&handles[&b].to_ascii_uppercase(), &handles),
            Resolved::One(b.clone())
        );
        assert_eq!(resolve(a.as_str(), &handles), Resolved::One(a.clone()));
        assert_eq!(
            resolve("mem_0193ab4f-1111", &handles),
            Resolved::One(a.clone())
        );
        match resolve("mem_0193ab4f", &handles) {
            Resolved::Ambiguous(candidates) => assert_eq!(candidates, vec![a.clone(), b.clone()]),
            other => panic!("{other:?}"),
        }
        assert_eq!(resolve("mem_01", &handles), Resolved::None);
        assert_eq!(resolve("mzzzzzz", &handles), Resolved::None);
    }

    #[test]
    fn citations_match_whole_handles_only() {
        let a = handle(&id("mem_a"));
        let text = format!("Per {a}, run make check. Not m{}x.", &a[1..]);
        assert_eq!(cited(&text, [a.as_str()]), vec![a.clone()]);
        assert!(cited("nothing here", [a.as_str()]).is_empty());
    }
}
