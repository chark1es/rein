//! FTS5 query building.
//!
//! The person's (or an agent's, or a prompt's) words never reach FTS5 as
//! syntax. Each word becomes a double-quoted string term, so `NEAR`, `OR`,
//! `*`, `:` column filters, `^` and parentheses are searched for as text or
//! dropped, and an unbalanced quote cannot break the statement.

/// Most terms one query uses.
pub const MAX_TERMS: usize = 24;

/// Words too common to tell memories apart.
const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "for", "from", "has",
    "have", "how", "i", "if", "in", "into", "is", "it", "its", "me", "my", "no", "not", "of", "on",
    "or", "our", "please", "so", "that", "the", "their", "then", "there", "these", "this", "to",
    "us", "was", "we", "what", "when", "where", "which", "who", "why", "will", "with", "you",
    "your",
];

/// A query ready for `MATCH`, and the words it searches for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FtsQuery {
    /// The `MATCH` expression.
    pub expression: String,
    /// The distinct words, lowercased, in the order they appeared.
    pub terms: Vec<String>,
}

/// Builds an any-term query from free text.
///
/// Returns `None` when nothing searchable is left (empty text, only stop words
/// or punctuation).
pub fn build_query(text: &str) -> Option<FtsQuery> {
    let mut terms: Vec<String> = Vec::new();
    for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        let word = word.to_lowercase();
        if word.chars().count() < 2 || STOP_WORDS.contains(&word.as_str()) {
            continue;
        }
        // Long runs (hashes, pasted blobs) only cost time.
        if word.len() > 64 {
            continue;
        }
        if !terms.contains(&word) {
            terms.push(word);
        }
        if terms.len() == MAX_TERMS {
            break;
        }
    }
    if terms.is_empty() {
        return None;
    }
    let expression = terms
        .iter()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    Some(FtsQuery { expression, terms })
}

/// The query's terms that `text` contains, for a "why relevant" reason.
pub fn matched_terms(query: &FtsQuery, text: &str) -> Vec<String> {
    let lowered = text.to_lowercase();
    let words: std::collections::HashSet<&str> = lowered
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .collect();
    query
        .terms
        .iter()
        .filter(|term| {
            words.contains(term.as_str())
                || words
                    .iter()
                    .any(|word| word.len() > 3 && term.len() > 3 && stem_eq(word, term))
        })
        .cloned()
        .collect()
}

/// A rough stand-in for the porter stemmer FTS5 uses, for reasons only.
fn stem_eq(a: &str, b: &str) -> bool {
    let strip = |value: &str| {
        for suffix in ["ing", "ed", "es", "s"] {
            if let Some(stem) = value.strip_suffix(suffix)
                && stem.len() >= 3
            {
                return stem.to_owned();
            }
        }
        value.to_owned()
    };
    strip(a) == strip(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_become_quoted_or_terms() {
        let query = build_query("Fix the flaky auth test").unwrap();
        assert_eq!(query.terms, vec!["fix", "flaky", "auth", "test"]);
        assert_eq!(
            query.expression,
            "\"fix\" OR \"flaky\" OR \"auth\" OR \"test\""
        );
    }

    #[test]
    fn fts_syntax_is_never_passed_through() {
        let query = build_query("title:secret* NEAR(\"a\" b) OR ^x \"unbalanced").unwrap();
        for forbidden in [":", "*", "(", ")", "^", "NEAR"] {
            assert!(
                !query.expression.replace("\"near\"", "").contains(forbidden),
                "{forbidden} leaked into {}",
                query.expression
            );
        }
        assert!(query.terms.contains(&"near".to_owned()));
        // Every term is quoted: the expression is only quoted terms and ORs.
        for part in query.expression.split(" OR ") {
            assert!(part.starts_with('"') && part.ends_with('"'), "{part}");
        }
    }

    #[test]
    fn nothing_searchable_is_none() {
        assert_eq!(build_query(""), None);
        assert_eq!(build_query("the and of"), None);
        assert_eq!(build_query("!!! ??? ..."), None);
    }

    #[test]
    fn terms_are_capped_and_deduplicated() {
        let text = (0..100)
            .map(|i| format!("word{i} word{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(build_query(&text).unwrap().terms.len(), MAX_TERMS);
    }

    #[test]
    fn unicode_words_are_searchable() {
        let query = build_query("配置 café").unwrap();
        assert_eq!(query.terms, vec!["配置", "café"]);
    }

    #[test]
    fn matched_terms_name_what_hit() {
        let query = build_query("retry the flaky tests").unwrap();
        let matched = matched_terms(&query, "Tests are flaky because of retrying");
        assert!(matched.contains(&"flaky".to_owned()));
        assert!(matched.contains(&"tests".to_owned()));
        assert!(matched.contains(&"retry".to_owned()), "{matched:?}");
    }
}
