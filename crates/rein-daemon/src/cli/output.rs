//! What the commands print, and what they ask first.
//!
//! Titles, messages and device names come from agents and other computers, so
//! nothing reaches the terminal before the characters that could drive it are
//! gone.

use std::io::{IsTerminal as _, Write as _};

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Local, Utc};
use serde::Serialize;

/// Whether `c` could move the cursor, recolour the terminal or reorder text.
fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// `text` without the characters a terminal acts on. Lines and tabs stay.
pub(super) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !unsafe_char(*c))
        .collect()
}

/// `text` as one line of at most `max` characters.
pub(super) fn line(text: &str, max: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let joined = clean(&words.join(" "));
    if joined.chars().count() <= max {
        return joined;
    }
    let mut cut: String = joined.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// `text` with every line moved in by four spaces.
pub(super) fn indented(text: &str) -> String {
    clean(text)
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("    {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A closed choice of the protocol in plain words: `awaiting approval`.
pub(super) fn word<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(word)) => word.replace('_', " "),
        _ => "unknown".into(),
    }
}

/// A time on this computer's clock.
pub(super) fn when(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// A length of time, to the second or better.
pub(super) fn duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms}ms"),
        1_000..=59_999 => format!("{}.{}s", ms / 1_000, ms % 1_000 / 100),
        60_000..=3_599_999 => format!("{}m {:02}s", ms / 60_000, ms % 60_000 / 1_000),
        _ => format!("{}h {:02}m", ms / 3_600_000, ms % 3_600_000 / 60_000),
    }
}

/// A whole number with its thousands apart.
pub(super) fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `value` as JSON. JSON already escapes the ASCII control characters; the
/// others a terminal acts on are escaped here.
pub(super) fn json<T: Serialize>(value: &T) -> Result<String> {
    let text = serde_json::to_string_pretty(value).context("write the answer as JSON")?;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c != '\n' && unsafe_char(c) {
            out.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// `text` with each email address cut to its first letter and its domain.
pub(super) fn mask_emails(text: &str) -> String {
    fn flush(word: &mut String, out: &mut String) {
        match word.split_once('@') {
            Some((user, domain)) if !user.is_empty() && domain.contains('.') => {
                out.extend(user.chars().next());
                out.push_str("…@");
                out.push_str(domain);
            }
            _ => out.push_str(word),
        }
        word.clear();
    }
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() || "@._%+-".contains(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// Prints `text`. A reader that stopped early, such as `head`, is no error.
pub(super) fn print(text: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    match writeln!(out, "{text}").and_then(|()| out.flush()) {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            Err(error).context("write the answer")
        }
        _ => Ok(()),
    }
}

/// Makes sure the person agreed to `statement`: with `flag` on the command
/// line, or now, at a terminal. Anything else is no.
pub(super) fn agree(statement: &str, flag: &str, agreed: bool) -> Result<()> {
    if agreed {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("{statement} Add {flag} to agree to that.");
    }
    let mut out = std::io::stderr().lock();
    write!(out, "{statement} Continue? [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        bail!("Stopped. Nothing was sent or changed.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_text_cannot_drive_the_terminal() {
        assert_eq!(
            clean("a\u{1b}]0;x\u{7}\r\nb\u{9b}c\u{202e}\td"),
            "a]0;x\nbc\td"
        );
        assert_eq!(line("  one\n two\tthree ", 9), "one two …");
        let printed = json(&serde_json::json!({"t": "\u{1b}\u{9b}\u{202e}é"})).unwrap();
        assert!(printed.contains(r"\u001b\u009b\u202eé"), "{printed}");
        let back: serde_json::Value = serde_json::from_str(&printed).unwrap();
        assert_eq!(back["t"], "\u{1b}\u{9b}\u{202e}é");
    }

    #[test]
    fn an_account_shows_no_whole_address() {
        assert_eq!(
            mask_emails("Work (sam.lee+x@example.com), key-1"),
            "Work (s…@example.com), key-1"
        );
        assert_eq!(mask_emails("@handle user@host"), "@handle user@host");
    }

    #[test]
    fn numbers_and_times_read_easily() {
        assert_eq!(count(0), "0");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(123), "123");
        assert_eq!(duration(12), "12ms");
        assert_eq!(duration(1_250), "1.2s");
        assert_eq!(duration(61_000), "1m 01s");
        assert_eq!(duration(3_720_000), "1h 02m");
    }
}
