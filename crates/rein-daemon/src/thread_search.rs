//! Thread search over what a client does not hold: message text and linked
//! pull requests (ADR-110).
//!
//! The query language matches the client's (`apps/ui/src/lib/threadSearch.ts`):
//! words must all appear, in any order; a `"quoted phrase"` must appear as
//! written. Case is ignored, and so are accents on Latin letters
//! ("configuracion" finds "Configuración"), as the client's `fold` does.
//!
//! A search walks completed messages newest first, in pages, and stops once it
//! has found `limit` threads or read [`MAX_SCANNED_MESSAGES`] messages. The
//! answer then carries the sequence to continue from, so a journal of any size
//! costs one bounded read per request.
//!
//! A message a rewind removed is never a hit (ADR-263): it is gone from the
//! thread, and the text edited away may be a secret someone took back.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use rein_protocol::{MessageRole, ThreadId, ThreadSearchHit, ThreadSearchHitKind, TurnId};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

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
        let text = fold_marks(&raw.to_lowercase()).replace(['“', '”', '„'], "\"");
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
            && self
                .phrases
                .iter()
                .all(|phrase| folded.contains(phrase.as_str()))
    }

    /// The first term to show in a snippet: the first phrase, else the first word.
    fn lead(&self) -> Option<&str> {
        self.phrases
            .first()
            .or_else(|| self.words.first())
            .map(String::as_str)
    }
}

/// Lowercase, accents dropped from Latin letters, whitespace runs collapsed
/// to one space.
fn fold(text: &str) -> String {
    fold_marks(&text.to_lowercase())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `c` is a letter of the Latin script (the blocks that hold them).
/// Only these lose their accents: other scripts keep their marks, so a
/// Japanese voiced kana (が) never matches its plain form (か).
fn is_latin(c: char) -> bool {
    matches!(
        c,
        'A'..='Z'
            | 'a'..='z'
            | '\u{00AA}'
            | '\u{00BA}'
            | '\u{00C0}'..='\u{00D6}'
            | '\u{00D8}'..='\u{00F6}'
            | '\u{00F8}'..='\u{024F}'
            | '\u{0250}'..='\u{02AF}'
            | '\u{1D00}'..='\u{1D7F}'
            | '\u{1E00}'..='\u{1EFF}'
            | '\u{2C60}'..='\u{2C7F}'
            | '\u{A720}'..='\u{A7FF}'
            | '\u{AB30}'..='\u{AB6F}'
            | '\u{FF21}'..='\u{FF3A}'
            | '\u{FF41}'..='\u{FF5A}'
    )
}

/// `text` with the combining marks that follow a Latin letter removed, the
/// way the client folds (`NFD`, drop marks after Latin letters, `NFC`).
fn fold_marks(text: &str) -> String {
    if text.is_ascii() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut after_latin = false;
    for c in text.nfd() {
        if is_combining_mark(c) {
            if !after_latin {
                out.push(c);
            }
            continue;
        }
        after_latin = is_latin(c);
        out.push(match c {
            'ς' => 'σ',
            '‘' | '’' => '\'',
            _ => c,
        });
    }
    out.nfc().collect()
}

/// Only emitted snippets need source offsets. Keep marks, skin tones,
/// joined emoji and flag pairs together at either cut. Group runs of jamo
/// too, since normalization can compose them into a single syllable.
fn boundaries(line: &str) -> Vec<usize> {
    let flag = |c| matches!(c, '\u{1f1e6}'..='\u{1f1ff}');
    let jamo = |c| matches!(c, '\u{1100}'..='\u{11ff}' | '\u{a960}'..='\u{a97f}' | '\u{d7b0}'..='\u{d7ff}');
    let mut offsets = vec![0];
    let mut previous = ' ';
    let mut paired = false;
    for (i, c) in line.char_indices() {
        paired = flag(c) && flag(previous) && !paired;
        if i != 0
            && !paired
            && !is_combining_mark(c)
            && !matches!(c, '\u{200d}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{e0020}'..='\u{e007f}')
            && previous != '\u{200d}'
            && !(jamo(c) && (jamo(previous) || matches!(previous, '\u{ac00}'..='\u{d7a3}')))
        {
            offsets.push(i);
        }
        previous = c;
    }
    offsets.push(line.len());
    offsets
}

/// Clip around the same normalized lead used to match, preserving spelling.
pub fn snippet(text: &str, query: &SearchQuery) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.len() <= SNIPPET_CONTEXT * 2 {
        return line;
    }
    let at = query
        .lead()
        .and_then(|lead| fold_marks(&line.to_lowercase()).find(lead))
        .unwrap_or(0);
    let cuts = boundaries(&line);
    let mut consumed = 0;
    let hit = cuts
        .windows(2)
        .position(|pair| {
            let part = &line[pair[0]..pair[1]];
            consumed += if part.is_ascii() {
                part.len()
            } else {
                fold_marks(&part.to_lowercase()).len()
            };
            consumed > at
        })
        .unwrap_or(0);
    let start = cuts[hit.saturating_sub(SNIPPET_CONTEXT)];
    let end = cuts[(hit + 2 * SNIPPET_CONTEXT).min(cuts.len() - 1)];
    // Bound adversarial sequences of combining marks as well as ordinary text.
    if end - start > 8192 {
        return "…".into();
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&line[start..end]);
    if end < line.len() {
        out.push('…');
    }
    out
}

/// `owner/repo#number`, what a pull request hit shows and is found by.
fn pr_label(link: &PrLinkRecord) -> String {
    format!("{}/{}#{}", link.repo.owner, link.repo.repo, link.number)
}

/// Whether a linked PR matches: `#123` or `123` by its exact number,
/// `owner/repo#123` (or `repo#123`) as written, and any other word by the
/// repository's `owner/repo`. Every word and phrase must match.
fn pr_matches(link: &PrLinkRecord, query: &SearchQuery) -> bool {
    let repo = format!("{}/{}", link.repo.owner, link.repo.repo).to_lowercase();
    let number = link.number.to_string();
    let term = |term: &str| match term.rsplit_once('#') {
        // `#123`: the number alone, never a prefix of a longer one.
        Some(("", digits)) => digits == number,
        Some((name, digits)) => {
            digits == number && (repo == name || repo.ends_with(&format!("/{name}")))
        }
        None if term.chars().all(|c| c.is_ascii_digit()) => term == number,
        None => repo.contains(term),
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
    search_matching(
        journal,
        Some(visible),
        |id| std::future::ready(visible.contains(&id)),
        raw_query,
        before_seq,
        limit,
    )
    .await
}

/// Filter the journal page by scope, then recheck access on each hit.
pub(crate) async fn search_matching<F: Future<Output = bool>>(
    journal: &dyn Journal,
    scope: Option<&HashSet<ThreadId>>,
    visible: impl Fn(ThreadId) -> F,
    raw_query: &str,
    before_seq: Option<u64>,
    limit: Option<u32>,
) -> Result<SearchPage, JournalError> {
    let query = SearchQuery::parse(raw_query);
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let mut page = SearchPage::default();
    if query.is_empty() || scope.is_some_and(HashSet::is_empty) {
        return Ok(page);
    }
    let mut seen: HashSet<ThreadId> = HashSet::new();

    if before_seq.is_none() {
        let mut by_thread: HashMap<ThreadId, PrLinkRecord> = HashMap::new();
        for link in journal.all_pr_links().await? {
            if scope.is_none_or(|ids| ids.contains(&link.thread_id))
                && pr_matches(&link, &query)
                && !by_thread.contains_key(&link.thread_id)
                && visible(link.thread_id.clone()).await
            {
                by_thread.entry(link.thread_id.clone()).or_insert(link);
            }
        }
        let mut links: Vec<PrLinkRecord> = by_thread.into_values().collect();
        links.sort_by_key(|link| std::cmp::Reverse(link.linked_at));
        for link in links {
            seen.insert(link.thread_id.clone());
            page.hits.push(ThreadSearchHit {
                thread_id: link.thread_id.clone(),
                kind: ThreadSearchHitKind::PullRequest,
                role: None,
                snippet: pr_label(&link),
                seq: None,
                turn_id: None,
                item_id: None,
            });
        }
    }

    // Pull requests come on top of `limit`: they never use up the room a
    // message search needs, so a continued search can always go on.
    let mut found = 0usize;
    let mut cursor = before_seq;
    let mut scanned = 0usize;
    // The turns rewinds removed from each thread a message matched in, read
    // once per thread.
    let mut removed: HashMap<ThreadId, HashSet<TurnId>> = HashMap::new();
    loop {
        if found >= limit || scanned >= MAX_SCANNED_MESSAGES {
            // Older messages may still match.
            page.next_before_seq = cursor;
            break;
        }
        let batch: Vec<JournaledMessage> = journal.messages_before(cursor, PAGE, scope).await?;
        let Some(oldest) = batch.last().map(|message| message.seq) else {
            break;
        };
        let exhausted = batch.len() < PAGE as usize;
        scanned += batch.len();
        for message in batch {
            cursor = Some(message.seq);
            if message.role == MessageRole::System
                || seen.contains(&message.thread_id)
                || !query.matches(&message.text)
                || !visible(message.thread_id.clone()).await
            {
                continue;
            }
            let rewound = match removed.entry(message.thread_id.clone()) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(unknown) => {
                    unknown.insert(journal.removed_turns(&message.thread_id).await?)
                }
            };
            // Before the thread counts as seen: an older message still in the
            // thread can be its hit instead.
            if rewound.contains(&message.turn_id) {
                continue;
            }
            seen.insert(message.thread_id.clone());
            page.hits.push(ThreadSearchHit {
                thread_id: message.thread_id,
                kind: ThreadSearchHitKind::Message,
                role: Some(message.role),
                snippet: snippet(&message.text, &query),
                seq: Some(message.seq),
                turn_id: (!message.turn_id.as_str().is_empty()).then_some(message.turn_id),
                item_id: message.item_id.filter(|id| !id.is_empty()),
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
    fn ignores_accents_on_latin_letters_only() {
        // ADR-110: the daemon folds like the client's `fold`.
        let query = SearchQuery::parse("configuracion");
        assert!(query.matches("Abre la Configuración del proyecto"));
        assert!(SearchQuery::parse("Configuración").matches("la configuracion"));
        assert!(SearchQuery::parse(r#""creme brulee""#).matches("Crème  Brûlée"));
        // Other scripts keep their marks: が is not か.
        assert!(!SearchQuery::parse("か").matches("が"));
        assert!(SearchQuery::parse("が").matches("が"));
        // The snippet finds the folded match, not the start of the text.
        let text = format!("{} Configuración {}", "a ".repeat(100), "b ".repeat(100));
        let cut = snippet(&text, &SearchQuery::parse("configuracion"));
        assert!(cut.contains("Configuración"), "{cut}");
    }

    #[test]
    fn snippets_follow_the_same_normalization_as_matching() {
        for (needle, original) in [
            ("resume", "re\u{301}sume\u{301}"),
            ("résumé", "résumé"),
            ("deploy ωσ", "deploy ως"),
            ("ως", "ΩΣ"),
            ("John’s", "John's"),
            ("\"日 John's\"", "日 John‘s"),
            ("が", "か\u{3099}"),
        ] {
            let text = format!("{} {original} {}", "x".repeat(201), "y".repeat(200));
            let query = SearchQuery::parse(needle);
            assert!(query.matches(&text));
            assert!(snippet(&text, &query).contains(original));
        }
        for group in ["👩‍👩‍👧‍👦", "🇬🇷", "👍🏿", "e\u{301}"] {
            let text = format!("{}x{}", group.repeat(100), group.repeat(200));
            let cut = snippet(&text, &SearchQuery::parse("x"));
            assert_eq!(
                cut,
                format!(
                    "…{}x{}…",
                    group.repeat(SNIPPET_CONTEXT),
                    group.repeat(2 * SNIPPET_CONTEXT - 1)
                )
            );
        }
    }

    #[test]
    fn snippet_centres_on_the_match_and_marks_cuts() {
        let text = format!("{} needle {}", "a ".repeat(100), "b ".repeat(100));
        let cut = snippet(&text, &SearchQuery::parse("NEEDLE"));
        assert!(cut.starts_with('…') && cut.ends_with('…'), "{cut}");
        assert!(cut.contains("needle"));
        assert!(cut.chars().count() <= SNIPPET_CONTEXT * 3 + 2);
        assert_eq!(
            snippet("short text", &SearchQuery::parse("text")),
            "short text"
        );
        // Multi-byte text is cut on characters, never inside one.
        let wide = format!("{}検索{}", "語".repeat(90), "語".repeat(90));
        assert!(snippet(&wide, &SearchQuery::parse("検索")).contains("検索"));
    }

    mod journal {
        use std::collections::HashSet;

        use chrono::Utc;
        use rein_protocol::{
            Event, ForgeKind, ForgeRepoRef, Item, MessageRole, ThreadId, ThreadSearchHitKind,
            TurnId,
        };

        use super::super::{MAX_SCANNED_MESSAGES, search};
        use crate::journal::{Journal, SqliteJournal};
        use crate::pr_links::PrLinkRecord;

        fn message(thread: &str, role: MessageRole, text: &str) -> Event {
            Event::ItemCompleted {
                thread_id: ThreadId::new(thread),
                turn_id: TurnId::new("turn"),
                item: Item::Message {
                    item_id: uuid::Uuid::now_v7().to_string(),
                    role,
                    text: text.to_owned(),
                    attachments: Vec::new(),
                },
                at: None,
            }
        }

        /// A message of thread `th` in a turn of its own.
        fn said(turn: &str, item_id: &str, role: MessageRole, text: &str) -> Event {
            Event::ItemCompleted {
                thread_id: ThreadId::new("th"),
                turn_id: TurnId::new(turn),
                item: Item::Message {
                    item_id: item_id.to_owned(),
                    role,
                    text: text.to_owned(),
                    attachments: Vec::new(),
                },
                at: None,
            }
        }

        fn asked(turn: &str, item_id: &str, text: &str) -> Event {
            said(turn, item_id, MessageRole::User, text)
        }

        fn replied(turn: &str, text: &str) -> Event {
            said(turn, &format!("reply_{turn}"), MessageRole::Assistant, text)
        }

        fn started(turn: &str) -> Event {
            Event::TurnStarted {
                thread_id: ThreadId::new("th"),
                turn_id: TurnId::new(turn),
                started_at: Utc::now(),
                harness: None,
            }
        }

        /// The snippet a search of thread `th` answers, if it finds one.
        async fn hit(journal: &SqliteJournal, query: &str, before: Option<u64>) -> Option<String> {
            let page = search(journal, &visible(&["th"]), query, before, None)
                .await
                .unwrap();
            assert!(page.hits.len() <= 1, "{page:?}");
            page.hits.into_iter().next().map(|hit| hit.snippet)
        }

        /// The turns of `th` rewinds removed, sorted. The SQL reader and the
        /// one a journal without SQL uses must agree.
        async fn removed(journal: &SqliteJournal) -> Vec<String> {
            let thread = ThreadId::new("th");
            let turns = journal.removed_turns(&thread).await.unwrap();
            let mut cuts = crate::rewind::TurnCuts::default();
            for wire in journal.read_wire_since(&thread, 0).await.unwrap() {
                cuts.apply(&wire.event);
            }
            assert_eq!(turns, cuts.into_removed());
            let mut turns: Vec<String> = turns.iter().map(ToString::to_string).collect();
            turns.sort();
            turns
        }

        fn delta(thread: &str, text: &str) -> Event {
            Event::MessageDelta {
                thread_id: ThreadId::new(thread),
                turn_id: TurnId::new("turn"),
                item_id: "streaming".into(),
                text: text.to_owned(),
            }
        }

        async fn append(journal: &SqliteJournal, thread: &str, events: Vec<Event>) {
            journal
                .append_wire(&ThreadId::new(thread), &events)
                .await
                .expect("append");
        }

        fn visible(ids: &[&str]) -> HashSet<ThreadId> {
            ids.iter().map(|id| ThreadId::new(*id)).collect()
        }

        #[tokio::test]
        async fn a_duplicate_phrase_identifies_the_quoted_reply() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th",
                vec![
                    asked("first", "question", "deploy here"),
                    replied("latest", "deploy here too"),
                ],
            )
            .await;
            let page = search(&journal, &visible(&["th"]), "deploy here", None, None)
                .await
                .unwrap();
            let hit = &page.hits[0];
            assert_eq!(hit.turn_id, Some(TurnId::new("latest")));
            assert_eq!(hit.item_id.as_deref(), Some("reply_latest"));
        }

        #[tokio::test]
        async fn finds_each_threads_newest_matching_message() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th_a",
                vec![
                    message("th_a", MessageRole::User, "Fix the login page"),
                    delta("th_a", "login page streaming"),
                    message("th_a", MessageRole::Assistant, "The login page is fixed"),
                ],
            )
            .await;
            append(
                &journal,
                "th_b",
                vec![message("th_b", MessageRole::User, "unrelated")],
            )
            .await;
            append(
                &journal,
                "th_c",
                vec![message("th_c", MessageRole::System, "login page notice")],
            )
            .await;
            append(
                &journal,
                "th_hidden",
                vec![message("th_hidden", MessageRole::User, "login page")],
            )
            .await;

            let page = search(
                &journal,
                &visible(&["th_a", "th_b", "th_c"]),
                r#""login page""#,
                None,
                None,
            )
            .await
            .unwrap();
            // One hit per thread, its newest message; no system notes, no
            // streamed deltas, no thread the daemon does not list.
            assert_eq!(page.hits.len(), 1, "{page:?}");
            let hit = &page.hits[0];
            assert_eq!(hit.thread_id, ThreadId::new("th_a"));
            assert_eq!(hit.kind, ThreadSearchHitKind::Message);
            assert_eq!(hit.role, Some(MessageRole::Assistant));
            assert_eq!(hit.snippet, "The login page is fixed");
            assert_eq!(page.next_before_seq, None);

            // Words in any order; a phrase must be together.
            let words = search(&journal, &visible(&["th_a"]), "page fix", None, None)
                .await
                .unwrap();
            assert_eq!(words.hits.len(), 1);
            let phrase = search(&journal, &visible(&["th_a"]), r#""page login""#, None, None)
                .await
                .unwrap();
            assert!(phrase.hits.is_empty());
        }

        /// A turn of its own: the person's prompt, its start, and a reply.
        fn turn(thread: &str, id: &str, prompt: &str, reply: &str) -> Vec<Event> {
            let turn_id = TurnId::new(id);
            let item = |item_id: String, role: MessageRole, text: &str| Event::ItemCompleted {
                thread_id: ThreadId::new(thread),
                turn_id: turn_id.clone(),
                item: Item::Message {
                    item_id,
                    role,
                    text: text.to_owned(),
                    attachments: Vec::new(),
                },
                at: None,
            };
            vec![
                item(format!("{id}_prompt"), MessageRole::User, prompt),
                Event::TurnStarted {
                    thread_id: ThreadId::new(thread),
                    turn_id: turn_id.clone(),
                    started_at: Utc::now(),
                    harness: None,
                },
                item(format!("{id}_reply"), MessageRole::Assistant, reply),
            ]
        }

        fn rewound(thread: &str, before: &str) -> Event {
            Event::ThreadRewound {
                thread_id: ThreadId::new(thread),
                before_item_id: before.into(),
                files_restored: false,
                restore_id: None,
                at: Utc::now(),
            }
        }

        /// ADR-263: text an edit removed is not found or shown, with the
        /// rewind index and before the background pass has built it.
        #[tokio::test]
        async fn a_rewound_message_is_never_a_hit() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th_r",
                turn("th_r", "t1", "alpha question", "alpha answer"),
            )
            .await;
            // Queued while t1 still ran: its prompt comes before t1's last
            // words, which stay when it is rewound away.
            let mut second = turn("th_r", "t2", "hunter2 token", "saw hunter2");
            let start = second.split_off(1);
            append(&journal, "th_r", second).await;
            let mut late = message("th_r", MessageRole::Assistant, "alpha postscript");
            if let Event::ItemCompleted { turn_id, .. } = &mut late {
                *turn_id = TurnId::new("t1");
            }
            append(&journal, "th_r", vec![late]).await;
            append(&journal, "th_r", start).await;
            append(&journal, "th_r", vec![rewound("th_r", "t2_prompt")]).await;
            let all = visible(&["th_r"]);
            let found = |query: &'static str| {
                let (journal, all) = (&journal, &all);
                async move {
                    search(journal, all, query, None, None)
                        .await
                        .unwrap()
                        .hits
                        .into_iter()
                        .map(|hit| hit.snippet)
                        .collect::<Vec<_>>()
                }
            };
            for indexed in [false, true] {
                if indexed {
                    journal.ensure_rewind_index().await.unwrap();
                }
                assert!(found("hunter2").await.is_empty(), "indexed: {indexed}");
                assert_eq!(found("alpha").await, ["alpha postscript"]);
            }

            // Sent again it is found, until an earlier prompt is rewound: the
            // second cut takes this turn and the first one with it.
            append(
                &journal,
                "th_r",
                turn("th_r", "t3", "hunter2 again", "beta answer"),
            )
            .await;
            assert_eq!(found("hunter2").await, ["hunter2 again"]);
            append(&journal, "th_r", vec![rewound("th_r", "t1_prompt")]).await;
            assert!(found("hunter2").await.is_empty());
            assert!(found("alpha").await.is_empty());
        }

        #[tokio::test]
        async fn never_finds_a_message_that_was_edited_away() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th",
                vec![
                    asked("t1", "u1", "deploy the kept plan"),
                    started("t1"),
                    replied("t1", "kept answer"),
                    asked("t2", "u2", "deploy with hunter2"),
                    started("t2"),
                    replied("t2", "used hunter2 to deploy"),
                ],
            )
            .await;
            assert!(hit(&journal, "hunter2", None).await.is_some());
            assert!(removed(&journal).await.is_empty());

            append(
                &journal,
                "th",
                vec![
                    rewound("th", "u2"),
                    // A row that arrives late does not bring its turn back.
                    said("t2", "late", MessageRole::Assistant, "hunter2 again"),
                ],
            )
            .await;
            assert_eq!(removed(&journal).await, ["t2"]);
            assert_eq!(hit(&journal, "hunter2", None).await, None);
            // Nor does a cursor an app or an agent took before the edit.
            for before in 1..10 {
                assert_eq!(hit(&journal, "hunter2", Some(before)).await, None);
            }
            // The thread is still found by the older message it kept.
            assert_eq!(
                hit(&journal, "deploy", None).await.as_deref(),
                Some("deploy the kept plan")
            );

            // What was sent after the edit is found, until it is edited too.
            append(
                &journal,
                "th",
                vec![asked("t3", "u3", "deploy with a vault")],
            )
            .await;
            assert_eq!(
                hit(&journal, "deploy", None).await.as_deref(),
                Some("deploy with a vault")
            );
            append(&journal, "th", vec![rewound("th", "u3")]).await;
            assert_eq!(removed(&journal).await, ["t2", "t3"]);
            assert_eq!(hit(&journal, "vault", None).await, None);
        }

        #[tokio::test]
        async fn keeps_the_reply_an_edited_prompt_was_queued_behind() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th",
                vec![
                    asked("t1", "u1", "first"),
                    started("t1"),
                    // Queued while t1 ran, so it is journaled before t1's reply.
                    asked("t2", "u2", "queued zebra"),
                    replied("t1", "kept walrus"),
                    started("t2"),
                    replied("t2", "zebra done"),
                    rewound("th", "u2"),
                ],
            )
            .await;
            assert_eq!(removed(&journal).await, ["t2"]);
            assert_eq!(hit(&journal, "zebra", None).await, None);
            assert_eq!(
                hit(&journal, "walrus", None).await.as_deref(),
                Some("kept walrus")
            );
        }

        #[tokio::test]
        async fn removes_later_turns_that_no_prompt_started() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th",
                vec![
                    asked("t1", "u1", "first"),
                    started("t1"),
                    started("t2"),
                    replied("t2", "kept walrus"),
                    asked("t3", "u3", "second"),
                    started("t3"),
                    // The agent went on by itself.
                    started("t4"),
                    replied("t4", "zebra done"),
                    rewound("th", "u3"),
                ],
            )
            .await;
            assert_eq!(removed(&journal).await, ["t3", "t4"]);
            assert_eq!(hit(&journal, "zebra", None).await, None);
            assert_eq!(
                hit(&journal, "walrus", None).await.as_deref(),
                Some("kept walrus")
            );
        }

        #[tokio::test]
        async fn a_hidden_hit_cannot_exhaust_a_page_or_supply_its_cursor() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            for id in ["hidden", "visible"] {
                append(&journal, id, vec![message(id, MessageRole::User, "needle")]).await;
            }
            let page = search(&journal, &visible(&["visible"]), "needle", None, Some(1))
                .await
                .unwrap();
            assert_eq!(page.hits.len(), 1);
            assert_eq!(page.next_before_seq, None);
        }

        #[tokio::test]
        async fn pages_older_matches_with_a_cursor() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            for thread in ["th_1", "th_2", "th_3"] {
                append(
                    &journal,
                    thread,
                    vec![message(thread, MessageRole::User, "deploy it")],
                )
                .await;
            }
            let all = visible(&["th_1", "th_2", "th_3"]);
            let first = search(&journal, &all, "deploy", None, Some(2))
                .await
                .unwrap();
            let ids: Vec<_> = first
                .hits
                .iter()
                .map(|hit| hit.thread_id.as_str())
                .collect();
            assert_eq!(ids, ["th_3", "th_2"]);
            let cursor = first.next_before_seq.expect("older messages remain");
            let rest = search(&journal, &all, "deploy", Some(cursor), Some(2))
                .await
                .unwrap();
            let ids: Vec<_> = rest.hits.iter().map(|hit| hit.thread_id.as_str()).collect();
            assert_eq!(ids, ["th_1"]);
            assert_eq!(rest.next_before_seq, None);
        }

        #[tokio::test]
        async fn stops_after_a_bounded_read_and_hands_back_a_cursor() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            append(
                &journal,
                "th_old",
                vec![message("th_old", MessageRole::User, "rare word")],
            )
            .await;
            let noise: Vec<Event> = (0..MAX_SCANNED_MESSAGES + 10)
                .map(|_| message("th_new", MessageRole::Assistant, "noise"))
                .collect();
            append(&journal, "th_new", noise).await;
            let all = visible(&["th_old", "th_new"]);
            let first = search(&journal, &all, "rare", None, None).await.unwrap();
            assert!(first.hits.is_empty());
            let cursor = first.next_before_seq.expect("the read stopped early");
            let next = search(&journal, &all, "rare", Some(cursor), None)
                .await
                .unwrap();
            assert_eq!(next.hits.len(), 1);
            assert_eq!(next.hits[0].thread_id, ThreadId::new("th_old"));
        }

        #[tokio::test]
        async fn linked_threads_past_the_message_limit_are_still_visible() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            let mut ids = HashSet::new();
            for n in 0..51 {
                let id = ThreadId::new(format!("th_pr_{n}"));
                ids.insert(id.clone());
                journal
                    .upsert_pr_link(&PrLinkRecord {
                        thread_id: id,
                        account_id: "acct".into(),
                        repo: ForgeRepoRef {
                            forge: ForgeKind::GitHub,
                            base_url: "https://github.com".into(),
                            owner: "acme".into(),
                            repo: "widgets".into(),
                        },
                        number: 412,
                        linked_at: Utc::now(),
                        outcome: None,
                    })
                    .await
                    .unwrap();
            }
            let page = search(&journal, &ids, "#412", None, Some(50))
                .await
                .unwrap();
            assert_eq!(page.hits.len(), 51);
        }

        #[tokio::test]
        async fn finds_a_thread_by_its_linked_pull_request() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            journal
                .upsert_pr_link(&PrLinkRecord {
                    thread_id: ThreadId::new("th_pr"),
                    account_id: "acct".into(),
                    repo: ForgeRepoRef {
                        forge: ForgeKind::GitHub,
                        base_url: "https://github.com".into(),
                        owner: "acme".into(),
                        repo: "widgets".into(),
                    },
                    number: 412,
                    linked_at: Utc::now(),
                    outcome: None,
                })
                .await
                .unwrap();
            let all = visible(&["th_pr"]);
            for query in ["#412", "412", "acme/widgets#412", "widgets#412", "widgets"] {
                let page = search(&journal, &all, query, None, None).await.unwrap();
                assert_eq!(page.hits.len(), 1, "{query}");
                assert_eq!(page.hits[0].kind, ThreadSearchHitKind::PullRequest);
                assert_eq!(page.hits[0].snippet, "acme/widgets#412");
            }
            assert!(
                search(&journal, &all, "#41", None, None)
                    .await
                    .unwrap()
                    .hits
                    .is_empty()
            );
            // A continued search never lists the pull request twice.
            assert!(
                search(&journal, &all, "#412", Some(10), None)
                    .await
                    .unwrap()
                    .hits
                    .is_empty()
            );
        }

        #[tokio::test]
        async fn walks_the_partial_message_index() {
            let journal = SqliteJournal::in_memory().await.unwrap();
            let pool = journal.sql_pool().expect("sql journal");
            let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
                "EXPLAIN QUERY PLAN
                 SELECT seq FROM daemon_wire_events
                 WHERE json_extract(event_json, '$.type') = 'item_completed'
                   AND json_extract(event_json, '$.item.kind') = 'message'
                   AND seq < ?
                 ORDER BY seq DESC LIMIT 500",
            )
            .bind(i64::MAX)
            .fetch_all(pool)
            .await
            .unwrap();
            let detail = plan
                .iter()
                .map(|row| row.3.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            assert!(
                detail.contains("idx_daemon_wire_events_messages"),
                "{detail}"
            );
        }
    }
}
