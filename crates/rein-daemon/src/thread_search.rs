//! Thread search over what a client does not hold: message text and linked
//! pull requests (ADR-110).
//!
//! The query language matches the client's (`apps/ui/src/lib/threadSearch.ts`):
//! words must all appear, in any order; a `"quoted phrase"` must appear as
//! written. Case is ignored.
//!
//! A search walks completed messages newest first, in pages, and stops once it
//! has found `limit` threads or read [`MAX_SCANNED_MESSAGES`] messages. The
//! answer then carries the sequence to continue from, so a journal of any size
//! costs one bounded read per request.

use std::collections::{HashMap, HashSet};

use rein_protocol::{MessageRole, ThreadId, ThreadSearchHit, ThreadSearchHitKind};

use crate::journal::{Journal, JournalError, JournaledMessage};
use crate::pr_links::PrLinkRecord;

/// Threads one answer lists when the client names no limit.
pub const DEFAULT_LIMIT: u32 = 20;
/// The most threads one answer lists.
pub const MAX_LIMIT: u32 = 50;
/// Messages read per journal page.
const PAGE: u32 = 500;
/// The most messages one request reads before it answers with a cursor.
pub const MAX_SCANNED_MESSAGES: usize = 5_000;
/// Characters of context on each side of a match in a snippet.
const SNIPPET_CONTEXT: usize = 60;

/// A parsed query: lowercased words and phrases.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// Each must appear somewhere.
    pub words: Vec<String>,
    /// Each must appear as written, words together.
    pub phrases: Vec<String>,
}

impl SearchQuery {
    /// Splits `raw` into words and `"quoted phrases"`. An unclosed quote runs
    /// to the end; typographic double quotes count as quotes.
    pub fn parse(raw: &str) -> Self {
        let text = raw.to_lowercase().replace(['“', '”', '„'], "\"");
        let mut query = Self::default();
        for (index, part) in text.split('"').enumerate() {
            if index % 2 == 0 {
                query
                    .words
                    .extend(part.split_whitespace().map(str::to_owned));
            } else {
                let phrase = part.split_whitespace().collect::<Vec<_>>().join(" ");
                if !phrase.is_empty() {
                    query.phrases.push(phrase);
                }
            }
        }
        query
    }

    /// Whether there is nothing to search for.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.phrases.is_empty()
    }

    /// Whether `text` holds every word and phrase. Runs of whitespace count
    /// as one space, so a phrase matches across a line break.
    pub fn matches(&self, text: &str) -> bool {
        let folded = fold(text);
        self.words.iter().all(|word| folded.contains(word.as_str()))
            && self.phrases.iter().all(|phrase| folded.contains(phrase.as_str()))
    }

    /// The first term to show in a snippet: the first phrase, else the first word.
    fn lead(&self) -> Option<&str> {
        self.phrases
            .first()
            .or_else(|| self.words.first())
            .map(String::as_str)
    }
}

/// Lowercase with whitespace runs collapsed to one space.
fn fold(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A short excerpt of `text` around the query's first term, on one line,
/// with "…" where it was cut.
pub fn snippet(text: &str, query: &SearchQuery) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = line.chars().collect();
    // Lowercasing can change a character's length in other scripts, so the
    // match is located on characters, not bytes.
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let at = query
        .lead()
        .and_then(|lead| {
            let needle: Vec<char> = lead.chars().collect();
            if needle.is_empty() || needle.len() > lower.len() {
                return None;
            }
            (0..=lower.len() - needle.len()).find(|&i| lower[i..i + needle.len()] == needle[..])
        })
        .unwrap_or(0);
    let start = at.saturating_sub(SNIPPET_CONTEXT);
    let end = (at + SNIPPET_CONTEXT * 2).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// `owner/repo#number`, what a pull request hit shows and is found by.
fn pr_label(link: &PrLinkRecord) -> String {
    format!("{}/{}#{}", link.repo.owner, link.repo.repo, link.number)
}

/// Whether a linked PR matches: by `#123`, `123`, `owner/repo#123` or the
/// repository name. Every word must match the label; a phrase too.
fn pr_matches(link: &PrLinkRecord, query: &SearchQuery) -> bool {
    let label = pr_label(link).to_lowercase();
    let number = link.number.to_string();
    let term = |term: &str| {
        let bare = term.trim_start_matches('#');
        label.contains(term) || (!bare.is_empty() && bare == number)
    };
    query.words.iter().all(|word| term(word)) && query.phrases.iter().all(|phrase| term(phrase))
}

/// One answer: hits, newest first, and where to continue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchPage {
    /// One per thread.
    pub hits: Vec<ThreadSearchHit>,
    /// Ask again from here for older messages.
    pub next_before_seq: Option<u64>,
}

/// Searches messages and linked PRs of the threads in `visible`.
///
/// Pull requests are matched only on the first page (`before_seq` absent),
/// so a continued search never lists one twice.
pub async fn search(
    journal: &dyn Journal,
    visible: &HashSet<ThreadId>,
    raw_query: &str,
    before_seq: Option<u64>,
    limit: Option<u32>,
) -> Result<SearchPage, JournalError> {
    let query = SearchQuery::parse(raw_query);
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let mut page = SearchPage::default();
    if query.is_empty() {
        return Ok(page);
    }
    let mut seen: HashSet<ThreadId> = HashSet::new();

    if before_seq.is_none() {
        let mut by_thread: HashMap<ThreadId, PrLinkRecord> = HashMap::new();
        for link in journal.all_pr_links().await? {
            if visible.contains(&link.thread_id) && pr_matches(&link, &query) {
                by_thread.entry(link.thread_id.clone()).or_insert(link);
            }
        }
        let mut links: Vec<PrLinkRecord> = by_thread.into_values().collect();
        links.sort_by(|a, b| b.linked_at.cmp(&a.linked_at));
        for link in links.into_iter().take(limit) {
            seen.insert(link.thread_id.clone());
            page.hits.push(ThreadSearchHit {
                thread_id: link.thread_id.clone(),
                kind: ThreadSearchHitKind::PullRequest,
                role: None,
                snippet: pr_label(&link),
                seq: None,
            });
        }
    }

    // Pull requests come on top of `limit`: they never use up the room a
    // message search needs, so a continued search can always go on.
    let mut found = 0usize;
    let mut cursor = before_seq;
    let mut scanned = 0usize;
    loop {
        if found >= limit || scanned >= MAX_SCANNED_MESSAGES {
            // Older messages may still match.
            page.next_before_seq = cursor;
            break;
        }
        let batch: Vec<JournaledMessage> = journal.messages_before(cursor, PAGE).await?;
        let Some(oldest) = batch.last().map(|message| message.seq) else {
            break;
        };
        let exhausted = batch.len() < PAGE as usize;
        scanned += batch.len();
        for message in batch {
            cursor = Some(message.seq);
            if message.role == MessageRole::System
                || !visible.contains(&message.thread_id)
                || seen.contains(&message.thread_id)
                || !query.matches(&message.text)
            {
                continue;
            }
            seen.insert(message.thread_id.clone());
            page.hits.push(ThreadSearchHit {
                thread_id: message.thread_id,
                kind: ThreadSearchHitKind::Message,
                role: Some(message.role),
                snippet: snippet(&message.text, &query),
                seq: Some(message.seq),
            });
            found += 1;
            if found >= limit {
                break;
            }
        }
        // The journal's oldest message was read: nothing older remains.
        if exhausted && cursor == Some(oldest) {
            break;
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_words_and_phrases() {
        let query = SearchQuery::parse(r#"Fix "Login  Page" now"#);
        assert_eq!(query.words, vec!["fix", "now"]);
        assert_eq!(query.phrases, vec!["login page"]);
        assert_eq!(SearchQuery::parse("\"open").phrases, vec!["open"]);
        assert_eq!(SearchQuery::parse("“a b”").phrases, vec!["a b"]);
        assert!(SearchQuery::parse("  \"\" ").is_empty());
    }

    #[test]
    fn words_in_any_order_phrases_together() {
        let query = SearchQuery::parse("page login");
        assert!(query.matches("The Login\npage is broken"));
        let phrase = SearchQuery::parse(r#""login page""#);
        assert!(phrase.matches("the login\n  page"));
        assert!(!phrase.matches("page login"));
    }

    #[test]
    fn snippet_centres_on_the_match_and_marks_cuts() {
        let text = format!("{} needle {}", "a ".repeat(100), "b ".repeat(100));
        let cut = snippet(&text, &SearchQuery::parse("NEEDLE"));
        assert!(cut.starts_with('…') && cut.ends_with('…'), "{cut}");
        assert!(cut.contains("needle"));
        assert!(cut.chars().count() <= SNIPPET_CONTEXT * 3 + 2);
        assert_eq!(snippet("short text", &SearchQuery::parse("text")), "short text");
        // Multi-byte text is cut on characters, never inside one.
        let wide = format!("{}検索{}", "語".repeat(90), "語".repeat(90));
        assert!(snippet(&wide, &SearchQuery::parse("検索")).contains("検索"));
    }
}
