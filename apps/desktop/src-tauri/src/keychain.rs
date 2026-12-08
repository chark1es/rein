//! Secrets larger than one OS keychain entry can hold (ADR-100).
//!
//! Windows Credential Manager caps a generic credential at 2560 bytes, and
//! the `keyring` store writes a password there as UTF-16, so anything past
//! 1280 UTF-16 units is refused. rein-connect's saved session (account,
//! device record and both tokens) is larger than that, so on Windows every
//! write of it failed, quietly, and each start found no session: the app was
//! signed out whenever it reopened. macOS and Linux keychains hold it in one
//! entry today, but the Linux kernel keyring (one of `keyring`'s stores)
//! caps a key near 32 KiB and other stores vary, so every platform has a
//! conservative per-entry limit and the same split path (`Limits`).
//!
//! A value that fits in one entry is stored there as before, so nothing
//! already saved moves. A larger one is split into chunk entries and the
//! caller's own entry becomes a small head that names them:
//! `rein-chunked:v1:<set>:<count>`. Chunks are written first and the head
//! last, so the head is the commit point: a write cut short (the app quit,
//! the keychain refused a chunk) leaves the previous value whole, and a
//! reader never sees half of a new one. Two chunk sets (`a` and `b`)
//! alternate, so a new value never overwrites the chunks the current head
//! still names, and the set a failed write left behind is the one the next
//! write overwrites.
//!
//! This module is pure logic over [`Slots`], so it is tested here without a
//! keychain; `commands.rs` binds it to the `keyring` crate.

/// Marks a head entry. A plain value that happens to start with it is
/// stored as chunks too, so reading is never ambiguous.
const HEAD_PREFIX: &str = "rein-chunked:v1:";

/// More chunks than a 64 KiB secret could need is a corrupt head.
const MAX_CHUNKS: usize = 128;

/// UTF-16 units one Windows credential holds (2560 bytes / 2).
pub const WINDOWS_ENTRY_UNITS: usize = 1280;

/// UTF-16 units each chunk holds on Windows, below the cap for margin.
pub const WINDOWS_CHUNK_UNITS: usize = 1200;

/// UTF-16 units one entry may hold on macOS and Linux: far below any of
/// their stores' caps, and above what rein saves today, so a session stays
/// one entry there while anything larger still has a way in.
pub const OTHER_ENTRY_UNITS: usize = 8 * 1024;

/// UTF-16 units each chunk holds on macOS and Linux.
pub const OTHER_CHUNK_UNITS: usize = 4 * 1024;

/// How large one entry may be on this platform, in UTF-16 units, and how
/// large each chunk is when a value is split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The largest value kept in a single entry.
    pub entry_units: usize,
    /// The size of each chunk of a split value.
    pub chunk_units: usize,
}

impl Limits {
    /// This platform's limits: Windows Credential Manager's, or no limit.
    pub fn for_this_platform() -> Self {
        if cfg!(windows) {
            Self {
                entry_units: WINDOWS_ENTRY_UNITS,
                chunk_units: WINDOWS_CHUNK_UNITS,
            }
        } else {
            Self {
                entry_units: OTHER_ENTRY_UNITS,
                chunk_units: OTHER_CHUNK_UNITS,
            }
        }
    }
}

/// One keychain service's entries, by account name.
pub trait Slots {
    /// Reads an entry; `Ok(None)` when there is none.
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    /// Writes or replaces an entry.
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    /// Removes an entry; a missing one is not an error.
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// A parsed head entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head<'a> {
    set: &'a str,
    count: usize,
}

fn parse_head(value: &str) -> Option<Result<Head<'_>, String>> {
    let rest = value.strip_prefix(HEAD_PREFIX)?;
    let parsed = rest
        .split_once(':')
        .and_then(|(set, count)| {
            let count = count.parse::<usize>().ok()?;
            (matches!(set, "a" | "b") && (1..=MAX_CHUNKS).contains(&count))
                .then_some(Head { set, count })
        })
        .ok_or_else(|| "the stored secret's chunk list is damaged".to_owned());
    Some(parsed)
}

fn chunk_account(account: &str, set: &str, index: usize) -> String {
    format!("{account}.chunk.{set}.{index}")
}

fn utf16_units(value: &str) -> usize {
    value.chars().map(char::len_utf16).sum()
}

/// Splits `value` into pieces of at most `units` UTF-16 units, never inside
/// a character.
fn split(value: &str, units: usize) -> Vec<&str> {
    let units = units.max(2);
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut used = 0;
    for (index, ch) in value.char_indices() {
        let width = ch.len_utf16();
        if used + width > units {
            pieces.push(&value[start..index]);
            start = index;
            used = 0;
        }
        used += width;
    }
    pieces.push(&value[start..]);
    pieces
}

/// Reads a secret, joining its chunks when it was split.
///
/// A head whose chunks are missing or unreadable is an error, not "no
/// secret": the caller must not mistake a damaged value for a signed-out
/// app and replace it.
pub fn read(slots: &dyn Slots, account: &str) -> Result<Option<String>, String> {
    let Some(stored) = slots.get(account)? else {
        return Ok(None);
    };
    let Some(head) = parse_head(&stored) else {
        return Ok(Some(stored));
    };
    let head = head?;
    let mut value = String::new();
    for index in 0..head.count {
        match slots.get(&chunk_account(account, head.set, index))? {
            Some(piece) => value.push_str(&piece),
            None => return Err("part of the stored secret is missing".to_owned()),
        }
    }
    Ok(Some(value))
}

/// Writes a secret, splitting it when one entry cannot hold it. On error the
/// previous value is still the one stored.
pub fn write(slots: &dyn Slots, account: &str, value: &str, limits: Limits) -> Result<(), String> {
    // The chunks the current head names, if any; a head that can't be read
    // names nothing to clean up.
    let previous = slots.get(account).ok().flatten();
    let previous = previous
        .as_deref()
        .and_then(parse_head)
        .and_then(Result::ok)
        .map(|head| (head.set.to_owned(), head.count));

    if utf16_units(value) <= limits.entry_units && !value.starts_with(HEAD_PREFIX) {
        slots.set(account, value)?;
        if let Some((set, count)) = previous {
            delete_chunks(slots, account, &set, count);
        }
        return Ok(());
    }

    let set = match previous.as_ref() {
        Some((set, _)) if set == "a" => "b",
        _ => "a",
    };
    let pieces = split(value, limits.chunk_units);
    if pieces.len() > MAX_CHUNKS {
        return Err("the secret is too large for the OS keychain".to_owned());
    }
    for (index, piece) in pieces.iter().enumerate() {
        if let Err(error) = slots.set(&chunk_account(account, set, index), piece) {
            delete_chunks(slots, account, set, index);
            return Err(error);
        }
    }
    let head = format!("{HEAD_PREFIX}{set}:{}", pieces.len());
    if let Err(error) = slots.set(account, &head) {
        delete_chunks(slots, account, set, pieces.len());
        return Err(error);
    }
    if let Some((old_set, count)) = previous.filter(|(old_set, _)| old_set != set) {
        delete_chunks(slots, account, &old_set, count);
    }
    Ok(())
}

/// Removes a secret and every chunk it names.
pub fn delete(slots: &dyn Slots, account: &str) -> Result<(), String> {
    let stored = slots.get(account).ok().flatten();
    slots.delete(account)?;
    if let Some(Ok(head)) = stored.as_deref().and_then(parse_head) {
        delete_chunks(slots, account, head.set, head.count);
    }
    Ok(())
}

/// Best effort: a chunk nobody names any more is unreachable, so a failed
/// delete only leaves a little garbage the next write of that set replaces.
fn delete_chunks(slots: &dyn Slots, account: &str, set: &str, count: usize) {
    for index in 0..count {
        let _ = slots.delete(&chunk_account(account, set, index));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    /// A keychain in memory with Windows' size cap, that can be told to
    /// refuse the next writes.
    #[derive(Default)]
    struct FakeSlots {
        entries: RefCell<BTreeMap<String, String>>,
        /// Writes left before every later write fails (`None`: never).
        writes_left: Cell<Option<usize>>,
        cap_units: Cell<Option<usize>>,
    }

    impl FakeSlots {
        fn windows() -> Self {
            let slots = Self::default();
            slots.cap_units.set(Some(WINDOWS_ENTRY_UNITS));
            slots
        }
    }

    impl Slots for FakeSlots {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            Ok(self.entries.borrow().get(account).cloned())
        }
        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            if let Some(left) = self.writes_left.get() {
                if left == 0 {
                    return Err("the keychain refused the write".to_owned());
                }
                self.writes_left.set(Some(left - 1));
            }
            if self
                .cap_units
                .get()
                .is_some_and(|cap| utf16_units(value) > cap)
            {
                return Err("password encoded as UTF-16 is longer than 2560".to_owned());
            }
            self.entries
                .borrow_mut()
                .insert(account.to_owned(), value.to_owned());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.entries.borrow_mut().remove(account);
            Ok(())
        }
    }

    fn windows() -> Limits {
        Limits {
            entry_units: WINDOWS_ENTRY_UNITS,
            chunk_units: WINDOWS_CHUNK_UNITS,
        }
    }

    /// A rein-connect session the size the app saves: an account, a device
    /// record and both tokens, about 2,000 characters.
    fn session(refresh: &str) -> String {
        let jwt = format!(
            "eyJhbGciOiJFZERTQSJ9.{}.{}",
            "x".repeat(900),
            "s".repeat(86)
        );
        format!(
            r#"{{"connectUrl":"https://rein.spwnd.dev","user":{{"id":"0193","email":"person@example.test","avatar_url":"https://avatars.example.test/{}"}},"device":{{"id":"0194","name":"STUDIO-PC","proof_public_key":"{}","scopes":["view","approve","terminal","files","admin"]}},"tokens":{{"access_token":"{jwt}","refresh_token":"{refresh}","expires_in":600,"token_type":"Bearer"}},"expires_at":1}}"#,
            "a".repeat(120),
            "k".repeat(43),
        )
    }

    #[test]
    fn a_saved_session_does_not_fit_one_windows_entry() {
        // The bug: the session is past the cap, so a plain write is refused
        // and the next start finds nothing.
        let value = session("r1");
        assert!(utf16_units(&value) > WINDOWS_ENTRY_UNITS);
        let slots = FakeSlots::windows();
        assert!(slots.set("rein.remote.credentials", &value).is_err());
    }

    #[test]
    fn a_large_secret_survives_a_restart_on_windows() {
        let slots = FakeSlots::windows();
        let value = session("r1");
        write(&slots, "rein.remote.credentials", &value, windows()).unwrap();
        // A restart reads it back whole from the same keychain.
        assert_eq!(
            read(&slots, "rein.remote.credentials").unwrap().as_deref(),
            Some(value.as_str())
        );
        // Each entry fits the cap.
        for stored in slots.entries.borrow().values() {
            assert!(utf16_units(stored) <= WINDOWS_ENTRY_UNITS);
        }
    }

    #[test]
    fn a_rotation_replaces_the_value_and_drops_the_old_chunks() {
        let slots = FakeSlots::windows();
        write(&slots, "k", &session("first"), windows()).unwrap();
        write(&slots, "k", &session("second"), windows()).unwrap();
        assert_eq!(read(&slots, "k").unwrap(), Some(session("second")));
        write(&slots, "k", &session("third"), windows()).unwrap();
        assert_eq!(read(&slots, "k").unwrap(), Some(session("third")));
        let chunks = slots
            .entries
            .borrow()
            .keys()
            .filter(|key| key.starts_with("k.chunk."))
            .count();
        assert_eq!(chunks, split(&session("third"), WINDOWS_CHUNK_UNITS).len());
    }

    #[test]
    fn a_write_cut_short_leaves_the_previous_value_whole() {
        let slots = FakeSlots::windows();
        write(&slots, "k", &session("old"), windows()).unwrap();
        // The app quits (or the keychain refuses) after one chunk of the
        // new value: the head still names the old set.
        slots.writes_left.set(Some(1));
        assert!(write(&slots, "k", &session("new"), windows()).is_err());
        slots.writes_left.set(None);
        assert_eq!(read(&slots, "k").unwrap(), Some(session("old")));
        // The next write succeeds and is read back.
        write(&slots, "k", &session("new"), windows()).unwrap();
        assert_eq!(read(&slots, "k").unwrap(), Some(session("new")));
    }

    #[test]
    fn a_small_value_stays_one_entry_and_replaces_a_split_one() {
        let slots = FakeSlots::windows();
        write(&slots, "k", "small", windows()).unwrap();
        assert_eq!(
            slots.entries.borrow().get("k").map(String::as_str),
            Some("small")
        );
        write(&slots, "k", &session("big"), windows()).unwrap();
        write(&slots, "k", "small again", windows()).unwrap();
        assert_eq!(read(&slots, "k").unwrap().as_deref(), Some("small again"));
        assert_eq!(slots.entries.borrow().len(), 1, "no chunk is left behind");
    }

    #[test]
    fn a_value_that_looks_like_a_head_is_stored_as_chunks() {
        let slots = FakeSlots::windows();
        let tricky = format!("{HEAD_PREFIX}a:1");
        write(&slots, "k", &tricky, windows()).unwrap();
        assert_eq!(read(&slots, "k").unwrap(), Some(tricky));
    }

    #[test]
    fn a_missing_chunk_is_an_error_not_a_missing_secret() {
        let slots = FakeSlots::windows();
        write(&slots, "k", &session("x"), windows()).unwrap();
        slots.entries.borrow_mut().remove("k.chunk.a.1");
        assert!(read(&slots, "k").is_err());
        slots
            .entries
            .borrow_mut()
            .insert("k".to_owned(), format!("{HEAD_PREFIX}z:9999"));
        assert!(read(&slots, "k").is_err());
    }

    #[test]
    fn delete_removes_the_head_and_its_chunks() {
        let slots = FakeSlots::windows();
        write(&slots, "k", &session("x"), windows()).unwrap();
        write(&slots, "other", "keep", windows()).unwrap();
        delete(&slots, "k").unwrap();
        assert_eq!(read(&slots, "k").unwrap(), None);
        assert_eq!(slots.entries.borrow().len(), 1);
        // Deleting what is not there is fine.
        delete(&slots, "k").unwrap();
    }

    #[test]
    fn splitting_never_cuts_a_character() {
        let value = "é😀".repeat(1000);
        let pieces = split(&value, 7);
        assert_eq!(pieces.concat(), value);
        assert!(pieces.iter().all(|piece| utf16_units(piece) <= 7));
    }

    #[test]
    fn other_platforms_keep_a_session_whole_and_split_what_is_larger() {
        let slots = FakeSlots::default();
        let limits = Limits {
            entry_units: OTHER_ENTRY_UNITS,
            chunk_units: OTHER_CHUNK_UNITS,
        };
        write(&slots, "k", &session("x"), limits).unwrap();
        assert_eq!(slots.entries.borrow().len(), 1);
        assert_eq!(read(&slots, "k").unwrap(), Some(session("x")));

        // A value past the limit takes the same split path as on Windows.
        let large = "z".repeat(OTHER_ENTRY_UNITS + 1);
        write(&slots, "k", &large, limits).unwrap();
        assert_eq!(read(&slots, "k").unwrap(), Some(large));
        assert!(
            slots
                .entries
                .borrow()
                .values()
                .all(|stored| utf16_units(stored) <= OTHER_ENTRY_UNITS)
        );
        assert_eq!(
            slots.entries.borrow().len(),
            1 + 3,
            "a head and three chunks"
        );
    }

    #[test]
    fn every_platform_has_a_limit() {
        let limits = Limits::for_this_platform();
        assert!(limits.entry_units <= OTHER_ENTRY_UNITS);
        assert!(limits.chunk_units <= limits.entry_units);
    }
}
