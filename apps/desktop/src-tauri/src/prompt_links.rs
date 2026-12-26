//! `rein://new-thread?…` links, held until the main view asks for them.
//!
//! A prompt link can start the app, long before its page can listen, and an
//! event sent then is lost. So the shell keeps the link and only tells the
//! page that one is waiting; the page takes it when it can show it. Nothing
//! here reads what the link says: the page checks it and shows it to the
//! person, who decides (`apps/ui/src/features/promptLinks`).

use std::sync::Mutex;

use tauri::{AppHandle, Emitter, EventTarget, Manager, State, Url};

use crate::{diagnostics, main_view};

/// Says a link is waiting. Carries nothing.
const EVENT: &str = "rein://prompt-link";

/// The link's host (`promptLink.ts` names the same one).
const HOST: &str = "new-thread";

/// Most links kept for a page that has not asked yet.
const MAX_WAITING: usize = 5;

/// Longest link kept, in bytes: the longest prompt a link may carry, fully
/// percent-encoded, with room for the rest.
const MAX_LINK: usize = 80 * 1024;

/// The links waiting for the main view.
#[derive(Default)]
pub struct WaitingLinks(Mutex<Vec<String>>);

impl WaitingLinks {
    /// Keeps the prompt links among `urls`; whether there was a new one.
    fn keep(&self, urls: &[Url]) -> bool {
        let mut waiting = self.lock();
        let before = waiting.len();
        for url in urls {
            let raw = url.as_str();
            if waiting.len() < MAX_WAITING
                && is_prompt_link(url)
                && raw.len() <= MAX_LINK
                && !waiting.iter().any(|kept| kept == raw)
            {
                waiting.push(raw.to_owned());
            }
        }
        waiting.len() > before
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lock())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn is_prompt_link(url: &Url) -> bool {
    matches!(url.scheme(), "rein" | "h4rn")
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(HOST))
}

/// Keeps the prompt links the system opened and tells the main view.
pub fn receive(app: &AppHandle, urls: &[Url]) {
    if !app.state::<WaitingLinks>().keep(urls) {
        return;
    }
    // Never the link itself: it holds the person's words.
    diagnostics::info("a prompt link is waiting for review");
    let _ = app.emit_to(EventTarget::webview(main_view::MAIN), EVENT, ());
}

/// Hands the waiting links to the main view, once.
#[tauri::command]
pub fn prompt_links_take(waiting: State<'_, WaitingLinks>) -> Vec<String> {
    waiting.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("url")
    }

    #[test]
    fn only_prompt_links_wait_and_are_handed_out_once() {
        let waiting = WaitingLinks::default();
        assert!(!waiting.keep(&[
            url("rein://callback?code=secret&state=s"),
            url("rein://pair?e=1&d=2&p=3"),
            url("rein://thread/th_1"),
            url("https://new-thread/?prompt=x"),
        ]));
        assert!(waiting.keep(&[url("rein://new-thread?prompt=Hello")]));
        // The same link, delivered at launch and again as an event.
        assert!(!waiting.keep(&[url("rein://new-thread?prompt=Hello")]));
        assert_eq!(waiting.take(), ["rein://new-thread?prompt=Hello"]);
        assert!(waiting.take().is_empty());
    }

    #[test]
    fn what_waits_is_bounded() {
        let waiting = WaitingLinks::default();
        let huge = format!("rein://new-thread?prompt={}", "a".repeat(MAX_LINK));
        assert!(!waiting.keep(&[url(&huge)]));
        for n in 0..MAX_WAITING + 3 {
            waiting.keep(&[url(&format!("rein://new-thread?prompt={n}"))]);
        }
        assert_eq!(waiting.take().len(), MAX_WAITING);
    }
}
