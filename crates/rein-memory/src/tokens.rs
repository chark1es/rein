//! Identifier-aware tokens (ADR-241), shared by notes and queries.
//!
//! FTS5's `unicode61` tokenizer splits on anything that is not a letter or a
//! digit and lowercases, so `snooze_test` becomes `snooze test` and
//! `MemoryStore` stays one word, `memorystore`. Neither finds the other
//! spelling: a query for `MemoryStore` misses a note that says "memory store",
//! and `snoozetest` misses `snooze_test`. This module adds the forms the
//! tokenizer leaves out: the parts of camel-case words and the joined form of
//! snake, kebab and dotted ones. Notes store them in `search_text`; queries
//! search for the joined form *or* all the parts.
//!
//! It knows nothing about the store, so the journal's full-text index (WP07)
//! reuses it as is.

use std::collections::HashSet;

/// Words too common to tell notes apart.
pub const STOP_WORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at",
    "be", "been", "before", "but", "by", "can", "could", "did", "do", "does", "doing", "done",
    "for", "from", "get", "got", "had", "has", "have", "here", "how", "i", "if", "in", "into",
    "is", "it", "its", "just", "let", "lets", "like", "make", "me", "more", "my", "need", "no",
    "not", "now", "of", "on", "one", "or", "our", "out", "please", "should", "so", "some", "that",
    "the", "their", "them", "then", "there", "these", "they", "this", "those", "to", "up", "us",
    "use", "using", "very", "want", "was", "we", "were", "what", "when", "where", "which", "while",
    "who", "why", "will", "with", "would", "you", "your",
];

/// Whether `word` (lowercase) is a stop word.
pub fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.binary_search(&word).is_ok()
}

/// Lowercase runs of letters and digits, the way `unicode61` splits text.
pub fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

/// A light suffix stemmer, close to what FTS5's porter stemmer does to
/// plurals and verb endings. Used only to count and match terms in Rust;
/// FTS5 applies its own stemmer to the index.
pub fn stem(word: &str) -> String {
    let chars = word.chars().count();
    if chars <= 3 || word.chars().any(|c| c.is_ascii_digit()) {
        return word.to_owned();
    }
    for (suffix, replacement) in [("ies", "y"), ("ing", ""), ("ed", ""), ("es", ""), ("s", "")] {
        if let Some(stem) = word.strip_suffix(suffix) {
            if suffix == "s" && stem.ends_with('s') {
                continue;
            }
            if stem.chars().count() >= 3 {
                return format!("{stem}{replacement}");
            }
        }
    }
    word.to_owned()
}

/// One searchable unit of text: a plain word, or an identifier with parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    /// The segment as written, lowercased (`snooze_test`, `memorystore`).
    pub raw: String,
    /// The parts run together (`snoozetest`, `memorystore`).
    pub joined: String,
    /// The lowercase parts; a plain word has one.
    pub parts: Vec<String>,
}

impl Term {
    /// Whether it has more than one part (camel, snake, kebab case).
    pub fn is_identifier(&self) -> bool {
        self.parts.len() > 1
    }
}

/// Splits one word on camel-case humps: `HTTPServer` → `HTTP`, `Server`;
/// `parseJSON2` → `parse`, `JSON2`. Digits stay with what precedes them.
pub fn camel_parts(word: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = word.char_indices().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    for index in 1..chars.len() {
        let (at, current) = chars[index];
        let previous = chars[index - 1].1;
        let next = chars.get(index + 1).map(|(_, c)| *c);
        let boundary = current.is_uppercase()
            && (previous.is_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_uppercase() && next.is_some_and(char::is_lowercase)));
        if boundary {
            parts.push(&word[start..at]);
            start = at;
        }
    }
    parts.push(&word[start..]);
    parts.retain(|part| !part.is_empty());
    parts
}

fn is_chunk_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\' | ':')
}

/// Runs of identifier and path characters, trimmed of the punctuation that
/// ends a sentence or wraps a word.
pub fn chunks(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !is_chunk_char(c))
        .map(|chunk| chunk.trim_matches(|c: char| matches!(c, '-' | '.' | '/' | '\\' | ':')))
        .filter(|chunk| !chunk.is_empty())
}

/// The segments of a chunk: split on path separators, `::`, `.` and `:`.
fn segments(chunk: &str) -> impl Iterator<Item = &str> {
    chunk
        .split(['/', '\\', '.', ':'])
        .filter(|segment| !segment.is_empty())
}

fn term_of(segment: &str) -> Option<Term> {
    let mut parts: Vec<String> = Vec::new();
    for piece in segment.split(['_', '-']) {
        for part in camel_parts(piece) {
            parts.push(part.to_lowercase());
        }
    }
    parts.retain(|part| !part.is_empty());
    if parts.is_empty() {
        return None;
    }
    let joined: String = parts.concat();
    Some(Term {
        raw: segment.to_lowercase(),
        joined,
        parts,
    })
}

/// Every term of `text`, in order, with duplicates (by joined form) removed.
pub fn split(text: &str) -> Vec<Term> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut terms = Vec::new();
    for chunk in chunks(text) {
        for segment in segments(chunk) {
            if let Some(term) = term_of(segment)
                && seen.insert(term.joined.clone())
            {
                terms.push(term);
            }
        }
    }
    terms
}

/// The forms `unicode61` does not produce on its own: the parts of a
/// camel-case word and the joined form of a snake, kebab or mixed one.
/// Stored in `search_text`, so FTS5 finds a note by any spelling.
pub fn search_text<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for text in texts {
        for term in split(text) {
            if !term.is_identifier() {
                continue;
            }
            let native: HashSet<String> = words(&term.raw).collect();
            for form in std::iter::once(&term.joined).chain(term.parts.iter()) {
                if form.chars().count() >= 2 && !native.contains(form) && seen.insert(form.clone())
                {
                    out.push(form.clone());
                }
            }
        }
    }
    out.join(" ")
}

/// The stemmed terms a note can be matched on: its words plus the forms
/// [`search_text`] adds. What the document-frequency cache counts.
pub fn term_set<'a>(texts: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    let mut set = HashSet::new();
    for text in texts {
        for word in words(text) {
            set.insert(stem(&word));
        }
        for term in split(text) {
            if term.is_identifier() {
                set.insert(stem(&term.joined));
                for part in &term.parts {
                    set.insert(stem(part));
                }
            }
        }
    }
    set
}

/// Whether a chunk reads as an identifier or a path rather than a word:
/// camel or snake case, a separator, or letters and digits mixed.
pub fn is_identifier_like(chunk: &str) -> bool {
    let has_upper_inside =
        chunk.chars().skip(1).any(char::is_uppercase) && chunk.chars().any(char::is_lowercase);
    let has_separator = chunk
        .trim_matches(|c: char| !c.is_alphanumeric())
        .contains(['_', '.', '/', '\\', ':', '-']);
    let mixed = chunk.chars().any(|c| c.is_ascii_digit()) && chunk.chars().any(char::is_alphabetic);
    has_upper_inside || has_separator || mixed
}

/// The identifier-like chunks and segments of `text`, lowercased, of at
/// least 3 characters: what the trigram list searches for.
pub fn identifier_terms(text: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for chunk in chunks(text) {
        if !is_identifier_like(chunk) {
            continue;
        }
        let mut candidates = vec![chunk.to_lowercase()];
        for segment in segments(chunk) {
            if is_identifier_like(segment) {
                candidates.push(segment.to_lowercase());
            }
        }
        for candidate in candidates {
            let length = candidate.chars().count();
            if (3..=64).contains(&length) && seen.insert(candidate.clone()) {
                out.push(candidate);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_are_sorted_for_binary_search() {
        let mut sorted = STOP_WORDS.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, STOP_WORDS);
        assert!(is_stop_word("the") && !is_stop_word("store"));
    }

    #[test]
    fn camel_case_splits_on_humps_and_acronyms() {
        assert_eq!(camel_parts("MemoryStore"), vec!["Memory", "Store"]);
        assert_eq!(camel_parts("HTTPServer"), vec!["HTTP", "Server"]);
        assert_eq!(camel_parts("parseJSON2"), vec!["parse", "JSON2"]);
        assert_eq!(camel_parts("v2Api"), vec!["v2", "Api"]);
        assert_eq!(camel_parts("plain"), vec!["plain"]);
    }

    #[test]
    fn identifiers_split_into_parts_and_a_joined_form() {
        let terms = split("MemoryStore snooze_test rein-memory crates/rein-memory/src/store.rs");
        let joined: Vec<&str> = terms.iter().map(|term| term.joined.as_str()).collect();
        assert_eq!(
            joined,
            vec![
                "memorystore",
                "snoozetest",
                "reinmemory",
                "crates",
                "src",
                "store",
                "rs"
            ]
        );
        assert_eq!(terms[0].parts, vec!["memory", "store"]);
        assert_eq!(terms[1].raw, "snooze_test");
        assert!(terms[0].is_identifier() && !terms[3].is_identifier());
    }

    #[test]
    fn search_text_holds_only_what_the_tokenizer_misses() {
        let text = search_text(["MemoryStore and snooze_test", "the FTS5 index"]);
        assert_eq!(text, "memory store snoozetest");
    }

    #[test]
    fn term_sets_hold_every_spelling_stemmed() {
        let set = term_set(["MemoryStore keeps tests in snooze_test"]);
        for term in [
            "memorystore",
            "memory",
            "store",
            "test",
            "snoozetest",
            "snooze",
        ] {
            assert!(set.contains(term), "{term} missing from {set:?}");
        }
    }

    #[test]
    fn stems_fold_plurals_and_endings_only() {
        assert_eq!(stem("tests"), "test");
        assert_eq!(stem("locked"), "lock");
        assert_eq!(stem("retrying"), "retry");
        assert_eq!(stem("libraries"), "library");
        assert_eq!(stem("class"), "class");
        assert_eq!(stem("bus"), "bus");
        assert_eq!(stem("e0502s"), "e0502s");
    }

    #[test]
    fn identifier_terms_skip_plain_words() {
        assert_eq!(
            identifier_terms("Why does MemoryStore fail in store.rs, and the snooze_test too?"),
            vec!["memorystore", "store.rs", "snooze_test"]
        );
        assert!(identifier_terms("plain words only").is_empty());
    }
}
