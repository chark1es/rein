//! Validation and normalisation of memory content, and the near-duplicate
//! similarity of the write path (ADR-240).

use rein_protocol::memory::{
    MEMORY_BODY_MAX_BYTES, MEMORY_MAX_TAGS, MEMORY_TAG_MAX_CHARS, MEMORY_TITLE_MAX_CHARS,
};
use rein_protocol::{MemoryCategory, MemoryScopeKind};

use crate::MemoryError;

/// Cleaned content ready to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanContent {
    /// Trimmed, single-line title.
    pub title: String,
    /// Trimmed body.
    pub body: String,
    /// Lowercased, deduplicated tags.
    pub tags: Vec<String>,
}

/// Checks and cleans a title, body and tags.
///
/// Refuses credential-shaped text (naming the kind, never the value), empty
/// titles, and anything over the length caps.
pub fn clean_content(
    title: &str,
    body: &str,
    tags: &[String],
) -> Result<CleanContent, MemoryError> {
    let title = clean_title(title)?;
    let body = clean_body(body)?;
    if tags.len() > MEMORY_MAX_TAGS {
        return Err(MemoryError::Invalid(format!(
            "a memory has at most {MEMORY_MAX_TAGS} tags"
        )));
    }
    let mut clean_tags: Vec<String> = Vec::new();
    for tag in tags {
        let tag = tag.trim().to_lowercase();
        if tag.is_empty() {
            continue;
        }
        if tag.chars().count() > MEMORY_TAG_MAX_CHARS {
            return Err(MemoryError::Invalid(format!(
                "a tag is at most {MEMORY_TAG_MAX_CHARS} characters"
            )));
        }
        if !clean_tags.contains(&tag) {
            clean_tags.push(tag);
        }
    }
    for tag in &clean_tags {
        if let Some(kind) = crate::secrets::detect(tag) {
            return Err(MemoryError::Secret(kind));
        }
    }
    Ok(CleanContent {
        title,
        body,
        tags: clean_tags,
    })
}

/// Checks and cleans a title on its own (an edit that keeps the body).
pub fn clean_title(title: &str) -> Result<String, MemoryError> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(MemoryError::Invalid("a memory needs a title".into()));
    }
    if title.chars().count() > MEMORY_TITLE_MAX_CHARS {
        return Err(MemoryError::Invalid(format!(
            "a memory title is at most {MEMORY_TITLE_MAX_CHARS} characters"
        )));
    }
    if let Some(kind) = crate::secrets::detect(&title) {
        return Err(MemoryError::Secret(kind));
    }
    Ok(title)
}

/// Checks and cleans a body on its own (an edit that keeps the title).
pub fn clean_body(body: &str) -> Result<String, MemoryError> {
    let body = body.trim().to_owned();
    if body.len() > MEMORY_BODY_MAX_BYTES {
        return Err(MemoryError::Invalid(format!(
            "a memory body is at most {} KiB",
            MEMORY_BODY_MAX_BYTES / 1024
        )));
    }
    if let Some(kind) = crate::secrets::detect(&body) {
        return Err(MemoryError::Secret(kind));
    }
    Ok(body)
}

/// Checks that `category` may live in `scope`.
pub fn check_category(category: MemoryCategory, scope: MemoryScopeKind) -> Result<(), MemoryError> {
    if category.allows(scope) {
        Ok(())
    } else {
        Err(MemoryError::Invalid(format!(
            "a {} memory cannot live in {} scope",
            category.as_str(),
            match scope {
                MemoryScopeKind::Global => "personal",
                other => other.as_str(),
            }
        )))
    }
}

/// Checks importance (1 to 5).
pub fn check_importance(importance: u8) -> Result<u8, MemoryError> {
    if (1..=5).contains(&importance) {
        Ok(importance)
    } else {
        Err(MemoryError::Invalid("importance is 1 to 5".into()))
    }
}

/// Checks priority (0 to 10).
pub fn check_priority(priority: u8) -> Result<u8, MemoryError> {
    if priority <= 10 {
        Ok(priority)
    } else {
        Err(MemoryError::Invalid("priority is 0 to 10".into()))
    }
}

/// At or above this similarity a new agent note is refused as `similar`:
/// the agent updates or supersedes one of the candidates instead.
pub const SIMILAR_REFUSE: f64 = 0.8;
/// At or above this (and below [`SIMILAR_REFUSE`]) the note is saved and the
/// answer lists the candidates as advice.
pub const SIMILAR_ADVISE: f64 = 0.55;

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn jaccard<T: Eq + std::hash::Hash>(
    a: &std::collections::HashSet<T>,
    b: &std::collections::HashSet<T>,
) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    shared / union
}

fn shingles(words: &[String]) -> std::collections::HashSet<String> {
    if words.len() < 3 {
        return std::iter::once(words.join(" "))
            .filter(|shingle| !shingle.is_empty())
            .collect();
    }
    words.windows(3).map(|window| window.join(" ")).collect()
}

/// How alike two notes are, 0 to 1: `max(J, 0.6·T + 0.4·A)`, where J is the
/// Jaccard of word 3-shingles over the normalised title and body, T the
/// Jaccard of title words, and A the Jaccard of their anchors (`anchors`,
/// 0 until WP02 extracts anchors).
pub fn similarity(a: (&str, &str), b: (&str, &str), anchors: f64) -> f64 {
    let a_all = words(&format!("{} {}", a.0, a.1));
    let b_all = words(&format!("{} {}", b.0, b.1));
    let j = jaccard(&shingles(&a_all), &shingles(&b_all));
    let a_title: std::collections::HashSet<String> = words(a.0).into_iter().collect();
    let b_title: std::collections::HashSet<String> = words(b.0).into_iter().collect();
    let t = jaccard(&a_title, &b_title);
    j.max(0.6 * t + 0.4 * anchors.clamp(0.0, 1.0))
}

/// The hash two memories share when they say the same thing.
///
/// Case, punctuation spacing and runs of whitespace do not count, so an agent
/// cannot slip a deleted memory back in by changing its spacing.
pub fn content_hash(title: &str, body: &str) -> String {
    let normalize = |value: &str| {
        value
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(normalize(title).as_bytes());
    hasher.update(b"\n");
    hasher.update(normalize(body).as_bytes());
    hasher.finalize().to_hex()[..32].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_single_line_and_capped() {
        let clean = clean_content("  Use   pnpm\n here ", " body ", &[]).unwrap();
        assert_eq!(clean.title, "Use pnpm here");
        assert_eq!(clean.body, "body");
        let long = "x".repeat(MEMORY_TITLE_MAX_CHARS + 1);
        assert!(matches!(
            clean_content(&long, "", &[]),
            Err(MemoryError::Invalid(_))
        ));
        assert!(matches!(
            clean_content("   ", "", &[]),
            Err(MemoryError::Invalid(_))
        ));
    }

    #[test]
    fn bodies_are_capped_at_four_kib() {
        let body = "a".repeat(MEMORY_BODY_MAX_BYTES + 1);
        assert!(clean_content("t", &body, &[]).is_err());
        assert!(clean_content("t", &"a".repeat(MEMORY_BODY_MAX_BYTES), &[]).is_ok());
    }

    #[test]
    fn tags_are_lowercased_and_deduplicated() {
        let clean = clean_content("t", "", &["Rust".into(), "rust".into(), " ".into()]).unwrap();
        assert_eq!(clean.tags, vec!["rust".to_owned()]);
    }

    #[test]
    fn secrets_are_refused_by_kind_without_the_value() {
        let secret = format!("ghp_{}", "aB3dE5fG7hJ9kL2mN4pQ6r");
        let error = clean_content("deploy", &format!("token {secret}"), &[]).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("API key"), "{message}");
        assert!(!message.contains(&secret), "the error echoed the secret");
    }

    #[test]
    fn similarity_separates_restatements_from_related_notes() {
        let base = (
            "Run the integration suite with make check",
            "make check runs the database migrations first and then the tests",
        );
        let restated = (
            "Run the integration suite with make check",
            "Make check runs the database migrations first and then the tests, too.",
        );
        let related = (
            "Run the integration suite with make check",
            "it needs docker running",
        );
        let other = (
            "Commit titles use Conventional Commits",
            "feat: fix: chore:",
        );
        assert!(similarity(base, restated, 0.0) >= SIMILAR_REFUSE);
        let middle = similarity(base, related, 0.0);
        assert!(
            (SIMILAR_ADVISE..SIMILAR_REFUSE).contains(&middle),
            "{middle}"
        );
        assert!(similarity(base, other, 0.0) < SIMILAR_ADVISE);
    }

    #[test]
    fn content_hash_ignores_case_and_spacing() {
        assert_eq!(
            content_hash("Use PNPM", "Always  run\n tests"),
            content_hash("use pnpm", "always run tests")
        );
        assert_ne!(content_hash("a", "b"), content_hash("a", "c"));
    }

    #[test]
    fn categories_are_checked_against_scopes() {
        assert!(check_category(MemoryCategory::Working, MemoryScopeKind::Thread).is_ok());
        let error = check_category(MemoryCategory::Personal, MemoryScopeKind::Project).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("personal memory cannot live in project")
        );
    }
}
