//! Lists that link their next page with an opaque cursor.
//!
//! Bitbucket Data Center, GitCafe, Cursor Origin and TanStack Source each name
//! the next page inside the body, under their own field, and take it back as a
//! query parameter. The [`Forge`](crate::Forge) trait asks for a page by
//! number, so [`PageCursors`] remembers the cursors a list handed out and
//! walks from the nearest one it knows.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde_json::Value;

use crate::error::{ForgeError, Result};

/// Cursors kept per client.
const CURSOR_ENTRIES: usize = 64;
/// Pages one request may walk through to reach a page nobody asked for before.
const MAX_WALK: u32 = 10;

/// Something that reads one page of JSON.
#[async_trait]
pub(crate) trait PageSource: Send + Sync {
    /// Reads `url`, mapping a refusal to a [`ForgeError`].
    async fn read_page(&self, url: &str) -> Result<Value>;
}

/// How one forge writes a page.
pub(crate) struct PageStyle {
    /// Name used in an error.
    pub forge: &'static str,
    /// Query parameter that takes the cursor back.
    pub parameter: &'static str,
    /// The cursor of the following page, or `None` after the last one.
    pub next: fn(&Value) -> Option<String>,
}

/// One page of a list.
#[derive(Debug, Default)]
pub(crate) struct ListPage {
    /// The page's rows.
    pub items: Vec<Value>,
    /// Another page exists.
    pub has_more: bool,
}

fn rows(style: &PageStyle, key: &str, value: &Value) -> Result<Vec<Value>> {
    value[key]
        .as_array()
        .cloned()
        .ok_or_else(|| ForgeError::Parse(format!("{} returned no `{key}` list", style.forge)))
}

/// Adds query parameters to a URL that may already have some.
pub(crate) fn with_query(url: &str, query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return url.to_owned();
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in query {
        serializer.append_pair(key, value);
    }
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}{}", serializer.finish())
}

/// Reads up to `max_pages` pages of the list at `url`.
///
/// The flag is true when the list has more than was read.
pub(crate) async fn all_pages(
    source: &dyn PageSource,
    style: &PageStyle,
    key: &str,
    url: &str,
    max_pages: usize,
) -> Result<(Vec<Value>, bool)> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..max_pages {
        let current = match &cursor {
            Some(cursor) => with_query(url, &[(style.parameter, cursor.as_str())]),
            None => url.to_owned(),
        };
        let value = match source.read_page(&current).await {
            // Only the first page's 404 says the list itself is missing.
            Err(ForgeError::NotFound(_)) if page > 0 => {
                return Err(ForgeError::Parse(format!(
                    "a later {} page is missing",
                    style.forge
                )));
            }
            result => result?,
        };
        items.extend(rows(style, key, &value)?);
        match (style.next)(&value) {
            None => return Ok((items, false)),
            // A cursor that repeats would read the same page for ever.
            next if next == cursor => return Ok((items, true)),
            next => cursor = next,
        }
    }
    Ok((items, true))
}

/// The cursors lists handed out, most recently used last.
#[derive(Default)]
struct Learned {
    order: VecDeque<(String, u32)>,
    cursors: HashMap<(String, u32), String>,
}

/// Remembers cursors so a page can be asked for by number.
#[derive(Default)]
pub(crate) struct PageCursors(Mutex<Learned>);

impl PageCursors {
    fn learned(&self) -> MutexGuard<'_, Learned> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The furthest known page at or before `page`, and its cursor.
    fn nearest(&self, list: &str, page: u32) -> (u32, Option<String>) {
        let mut learned = self.learned();
        let found = learned
            .cursors
            .keys()
            .filter(|(known, at)| known == list && *at <= page)
            .map(|(_, at)| *at)
            .max();
        let Some(at) = found else {
            return (1, None);
        };
        let key = (list.to_owned(), at);
        learned.order.retain(|entry| *entry != key);
        learned.order.push_back(key.clone());
        (at, learned.cursors.get(&key).cloned())
    }

    fn learn(&self, list: &str, page: u32, cursor: Option<&str>) {
        let key = (list.to_owned(), page);
        let mut learned = self.learned();
        learned.order.retain(|entry| *entry != key);
        match cursor {
            Some(cursor) => {
                learned.cursors.insert(key.clone(), cursor.to_owned());
                learned.order.push_back(key);
            }
            None => {
                learned.cursors.remove(&key);
            }
        }
        while learned.order.len() > CURSOR_ENTRIES {
            if let Some(oldest) = learned.order.pop_front() {
                learned.cursors.remove(&oldest);
            }
        }
    }

    /// Drops every cursor of one list; `false` when it had none.
    fn forget(&self, list: &str) -> bool {
        let mut learned = self.learned();
        let before = learned.cursors.len();
        learned.cursors.retain(|(known, _), _| known != list);
        learned.order.retain(|(known, _)| known != list);
        learned.cursors.len() != before
    }

    /// Reads one page of the list at `url`.
    ///
    /// A forge refuses a cursor that expired, or that belongs to commits
    /// which moved since. The list is then walked again from its first page.
    pub(crate) async fn page(
        &self,
        source: &dyn PageSource,
        style: &PageStyle,
        key: &str,
        url: &str,
        page: u32,
    ) -> Result<ListPage> {
        let page = page.max(1);
        match self.walk(source, style, key, url, page).await {
            Err(ForgeError::InvalidRequest(_)) if page > 1 && self.forget(url) => {
                self.walk(source, style, key, url, page).await
            }
            result => result,
        }
    }

    async fn walk(
        &self,
        source: &dyn PageSource,
        style: &PageStyle,
        key: &str,
        url: &str,
        page: u32,
    ) -> Result<ListPage> {
        let (mut at, mut cursor) = self.nearest(url, page);
        for _ in 0..MAX_WALK {
            let current = match &cursor {
                Some(cursor) => with_query(url, &[(style.parameter, cursor.as_str())]),
                None => url.to_owned(),
            };
            let value = source.read_page(&current).await?;
            let next = (style.next)(&value).filter(|next| Some(next) != cursor.as_ref());
            self.learn(url, at.saturating_add(1), next.as_deref());
            if at == page {
                return Ok(ListPage {
                    items: rows(style, key, &value)?,
                    has_more: next.is_some(),
                });
            }
            if next.is_none() {
                return Ok(ListPage::default());
            }
            cursor = next;
            at += 1;
        }
        Err(ForgeError::Unsupported(format!(
            "{} lists can only be read in order; load the pages before page {page} first",
            style.forge
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list of three pages that records what was asked for, and refuses
    /// the cursor named in `stale` once.
    struct Pages {
        asked: Mutex<Vec<String>>,
        stale: Mutex<Option<&'static str>>,
    }

    impl Pages {
        fn new(stale: Option<&'static str>) -> Self {
            Self {
                asked: Mutex::new(Vec::new()),
                stale: Mutex::new(stale),
            }
        }

        fn asked(&self) -> Vec<String> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }
    }

    #[async_trait]
    impl PageSource for Pages {
        async fn read_page(&self, url: &str) -> Result<Value> {
            self.asked.lock().unwrap().push(url.to_owned());
            let cursor = url.split_once("after=").map_or("", |(_, cursor)| cursor);
            let mut stale = self.stale.lock().unwrap();
            if stale.is_some_and(|stale| stale == cursor) {
                *stale = None;
                return Err(ForgeError::InvalidRequest("stale cursor".into()));
            }
            Ok(match cursor {
                "" => serde_json::json!({"items": [1], "next": "two"}),
                "two" => serde_json::json!({"items": [2], "next": "three"}),
                _ => serde_json::json!({"items": [3], "next": null}),
            })
        }
    }

    const STYLE: PageStyle = PageStyle {
        forge: "Test",
        parameter: "after",
        next: |value| crate::common::optional_text(value, "next"),
    };

    #[tokio::test]
    async fn a_page_continues_from_the_cursor_the_list_gave() {
        let source = Pages::new(None);
        let cursors = PageCursors::default();
        let first = cursors
            .page(&source, &STYLE, "items", "/list?a=1", 1)
            .await
            .unwrap();
        assert_eq!(first.items, [1]);
        assert!(first.has_more);
        source.asked();
        let second = cursors
            .page(&source, &STYLE, "items", "/list?a=1", 2)
            .await
            .unwrap();
        assert_eq!(second.items, [2]);
        assert_eq!(source.asked(), ["/list?a=1&after=two"]);
        // Another filter is another list: its pages are walked to in order.
        let third = cursors
            .page(&source, &STYLE, "items", "/list?a=2", 3)
            .await
            .unwrap();
        assert_eq!(third.items, [3]);
        assert!(!third.has_more);
        assert_eq!(source.asked().len(), 3);
        // A page past the end is empty rather than a repeat of the last one.
        let past = cursors
            .page(&source, &STYLE, "items", "/list?a=2", 9)
            .await
            .unwrap();
        assert!(past.items.is_empty() && !past.has_more);
    }

    #[tokio::test]
    async fn a_refused_cursor_walks_the_list_again() {
        let source = Pages::new(Some("two"));
        let cursors = PageCursors::default();
        cursors
            .page(&source, &STYLE, "items", "/list", 1)
            .await
            .unwrap();
        let second = cursors
            .page(&source, &STYLE, "items", "/list", 2)
            .await
            .unwrap();
        assert_eq!(second.items, [2]);
        assert_eq!(
            source.asked(),
            ["/list", "/list?after=two", "/list", "/list?after=two"]
        );
    }

    #[tokio::test]
    async fn reading_everything_says_when_it_stopped_early() {
        let source = Pages::new(None);
        let (items, truncated) = all_pages(&source, &STYLE, "items", "/list", 5)
            .await
            .unwrap();
        assert_eq!(items, [1, 2, 3]);
        assert!(!truncated);
        let (items, truncated) = all_pages(&source, &STYLE, "items", "/list", 2)
            .await
            .unwrap();
        assert_eq!(items, [1, 2]);
        assert!(truncated);
    }

    #[test]
    fn remembered_cursors_are_bounded() {
        let cursors = PageCursors::default();
        for page in 0..500 {
            cursors.learn("/list", page, Some("cursor"));
        }
        assert_eq!(cursors.learned().cursors.len(), CURSOR_ENTRIES);
        assert_eq!(cursors.learned().order.len(), CURSOR_ENTRIES);
    }
}
