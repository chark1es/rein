//! Bounds on a window's accessibility text, and the labels a capture carries
//! (ADR-154).
//!
//! Pure: std and serde only. The platform walkers (macOS AX, Windows UI
//! Automation) feed strings in and stop when [`TextCollector::visit`] says
//! so: a node budget, a character budget and a deadline. Some apps expose
//! huge or cyclic trees, and a slow app must never hold the capture up, so
//! whatever was read by then is kept and marked.

// Linux has no app-text reader; only `clean_label` is used there.
#![cfg_attr(target_os = "linux", allow(dead_code))]

use std::collections::HashSet;
use std::time::Instant;

use serde::Serialize;

/// Most characters of app text a capture carries (about 15 pages).
pub const MAX_TEXT_CHARS: usize = 40_000;
/// Most accessibility nodes one capture visits.
pub const MAX_NODES: usize = 6_000;
/// How deep a walk goes: some trees are cyclic.
pub const MAX_DEPTH: usize = 64;
/// How long reading app text may take before the capture goes ahead.
pub const TEXT_BUDGET: std::time::Duration = std::time::Duration::from_millis(1_500);
/// Longest app name or window title kept.
pub const MAX_LABEL_CHARS: usize = 200;

/// What the walk produced, as the view reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AppText {
    pub text: String,
    /// Stopped at the character or node budget.
    pub truncated: bool,
    /// Stopped at the deadline.
    pub timed_out: bool,
}

/// Collects distinct strings from a tree walk within the budgets.
pub struct TextCollector {
    max_chars: usize,
    max_nodes: usize,
    deadline: Instant,
    chars: usize,
    nodes: usize,
    seen: HashSet<String>,
    out: AppText,
}

impl TextCollector {
    pub fn new(max_chars: usize, max_nodes: usize, deadline: Instant) -> Self {
        Self {
            max_chars,
            max_nodes,
            deadline,
            chars: 0,
            nodes: 0,
            seen: HashSet::new(),
            out: AppText::default(),
        }
    }

    /// The default budgets, starting now.
    pub fn standard() -> Self {
        Self::new(MAX_TEXT_CHARS, MAX_NODES, Instant::now() + TEXT_BUDGET)
    }

    /// Whether the walk is over: a budget or the deadline ran out.
    pub fn done(&self) -> bool {
        self.out.truncated || self.out.timed_out
    }

    /// How many more characters fit, for readers that can ask for a prefix.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn room(&self) -> usize {
        self.max_chars.saturating_sub(self.chars)
    }

    /// Counts one node; false when the walk must stop before reading it.
    pub fn visit(&mut self) -> bool {
        if self.done() {
            return false;
        }
        if Instant::now() >= self.deadline {
            self.out.timed_out = true;
            return false;
        }
        if self.nodes >= self.max_nodes {
            self.out.truncated = true;
            return false;
        }
        self.nodes += 1;
        true
    }

    /// Adds one string, once. Whitespace-only and repeated strings are
    /// skipped; one that does not fit is cut on a character boundary and
    /// ends the walk.
    pub fn push(&mut self, raw: &str) {
        if self.done() {
            return;
        }
        let cleaned: String = raw.chars().filter(|c| !is_hidden_in_text(*c)).collect();
        let candidate = cleaned.trim();
        if candidate.is_empty() || self.seen.contains(candidate) {
            return;
        }
        let separator = usize::from(self.chars > 0);
        let room = self.max_chars.saturating_sub(self.chars + separator);
        if room == 0 {
            self.out.truncated = true;
            return;
        }
        if separator == 1 {
            self.out.text.push('\n');
            self.chars += 1;
        }
        let length = candidate.chars().count();
        if length <= room {
            self.out.text.push_str(candidate);
            self.chars += length;
            self.seen.insert(candidate.to_owned());
            return;
        }
        self.out.text.extend(candidate.chars().take(room));
        self.chars += room;
        self.out.truncated = true;
    }

    pub fn finish(self) -> AppText {
        self.out
    }
}

/// An app name or window title fit to show and to name a file: control and
/// bidirectional-override characters gone (they could disguise a file name),
/// runs of whitespace collapsed, at most [`MAX_LABEL_CHARS`]. None when
/// nothing is left.
pub fn clean_label(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut pending_space = false;
    let mut count = 0;
    for c in raw.chars() {
        if is_hidden(c) {
            continue;
        }
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if count >= MAX_LABEL_CHARS {
            break;
        }
        if pending_space {
            out.push(' ');
            count += 1;
            pending_space = false;
            if count >= MAX_LABEL_CHARS {
                break;
            }
        }
        out.push(c);
        count += 1;
    }
    let trimmed = out.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_hidden(c: char) -> bool {
    (c.is_control() && !c.is_whitespace()) || is_invisible_format(c)
}

/// Zero-width and bidirectional-override characters: they can make text
/// read differently from what it is.
fn is_invisible_format(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// What app text drops: the label filter's characters, but tabs and line
/// breaks stay, since they carry the text's layout.
fn is_hidden_in_text(c: char) -> bool {
    c != '\n' && c != '\t' && (c.is_control() || is_invisible_format(c))
}

/// How a walker reads one element's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueRead {
    /// A password or secure field: its value is never read.
    Skip,
    /// A document (a text area, a terminal, an editor): only the part the
    /// window shows, never the whole buffer with its scrollback.
    VisibleOnly,
    /// A short control (a label, a button, a one-line field): its value.
    Whole,
}

/// Decides how to read an element's value before anything is read.
pub fn value_read(secure: bool, document: bool) -> ValueRead {
    if secure {
        ValueRead::Skip
    } else if document {
        ValueRead::VisibleOnly
    } else {
        ValueRead::Whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    #[test]
    fn keeps_distinct_strings_in_order() {
        let mut collector = TextCollector::new(100, 100, far());
        for value in ["Inbox", "  ", "Inbox", "Draft\u{0} 1", "Send"] {
            assert!(collector.visit());
            collector.push(value);
        }
        let text = collector.finish();
        assert_eq!(text.text, "Inbox\nDraft 1\nSend");
        assert!(!text.truncated && !text.timed_out);
    }

    #[test]
    fn cuts_on_a_character_boundary_at_the_budget() {
        let mut collector = TextCollector::new(8, 100, far());
        collector.push("abc");
        collector.push("日本語のテキスト");
        assert!(collector.done());
        assert!(!collector.visit());
        let text = collector.finish();
        assert_eq!(text.text, "abc\n日本語の");
        assert_eq!(text.text.chars().count(), 8);
        assert!(text.truncated);
    }

    #[test]
    fn stops_at_the_node_budget() {
        let mut collector = TextCollector::new(1_000, 2, far());
        assert!(collector.visit());
        assert!(collector.visit());
        assert!(!collector.visit());
        assert!(collector.finish().truncated);
    }

    #[test]
    fn stops_at_the_deadline() {
        let mut collector = TextCollector::new(1_000, 1_000, Instant::now());
        assert!(!collector.visit());
        collector.push("late");
        let text = collector.finish();
        assert!(text.timed_out);
        assert_eq!(text.text, "");
    }

    #[test]
    fn app_text_loses_zero_width_and_bidi_characters_but_keeps_layout() {
        let mut collector = TextCollector::new(1_000, 100, far());
        assert!(collector.visit());
        collector.push("pay\u{202E}fdp.exe\u{200B}\tnow\r\nline\u{2066}two\u{FEFF}");
        assert_eq!(collector.finish().text, "payfdp.exe\tnow\nlinetwo");
    }

    #[test]
    fn secure_fields_are_skipped_and_documents_read_only_what_shows() {
        assert_eq!(value_read(true, true), ValueRead::Skip);
        assert_eq!(value_read(true, false), ValueRead::Skip);
        assert_eq!(value_read(false, true), ValueRead::VisibleOnly);
        assert_eq!(value_read(false, false), ValueRead::Whole);
    }

    #[test]
    fn labels_lose_hidden_characters_and_extra_space() {
        assert_eq!(
            clean_label("  Safari \u{202E}fdp.exe\n\t— Docs  ").as_deref(),
            Some("Safari fdp.exe — Docs")
        );
        assert_eq!(clean_label("\u{0}\u{200B} "), None);
        let long = "x".repeat(500);
        assert_eq!(clean_label(&long).unwrap().chars().count(), MAX_LABEL_CHARS);
        let spaced = format!("{} y", "x".repeat(MAX_LABEL_CHARS - 1));
        assert_eq!(
            clean_label(&spaced).unwrap().chars().count(),
            MAX_LABEL_CHARS - 1
        );
    }
}
