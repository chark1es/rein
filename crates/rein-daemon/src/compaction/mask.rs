//! Transcript text that leaves the journal for a model, an index or a tool
//! result (DESIGN §4.6 path 9, ADR-245/246), masked by the one secret rule
//! every area uses: [`rein_core::secrets::mask_all`] (the daemon's
//! [`Redactor`], every [`rein_core::secrets::detect`] shape and the
//! live-secret check, with the whole text withheld when anything is still
//! recognised).
//!
//! This module only adds what transcripts need around that rule:
//!
//! - a key block a window cut left headless (an `-----END … PRIVATE KEY`
//!   line before any `BEGIN`) goes whole first, since no rule recognises a
//!   key body on its own;
//! - when the whole text would be withheld, each line is masked by the same
//!   rule instead and the joined result is checked once more, so one line
//!   nobody can mask costs that line, not a whole tool tail;
//! - long fields are masked over a generous window cut at a line, never on a
//!   piece a cut already made ([`mask_tail`], [`mask_head`]), and the kept
//!   part is cut after masking.
//!
//! Without a redactor (no daemon MCP server yet) the forge token rules stand
//! in for it.
//!
//! Callers: the checkpoint builder and renderer, the recall index (what is
//! indexed and every snippet), `rein__thread_read {entries}`, and
//! `rein__checkpoint_get`'s structured result.

use std::borrow::Cow;

use rein_core::secrets::{LiveSecrets, check};
use serde_json::Value;

use crate::mcp_server::Redactor;

/// What replaces a credential-shaped word, line or key block.
pub const REDACTED: &str = rein_core::secrets::REDACTED;

/// The most of a long field masked before it is cut to its kept part. Far
/// larger than any kept part (16 KB at most), so what is kept never comes
/// from the window's cut edge.
const WINDOW_BYTES: usize = 64 * 1024;

/// The forge token rules alone, for a daemon without its redactor.
struct ForgeOnly;

impl LiveSecrets for ForgeOnly {
    fn contains_live_secret(&self, _text: &str) -> bool {
        false
    }

    fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let redacted = rein_forge::redact(text);
        if redacted == text {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(redacted)
        }
    }
}

/// `text` with every credential-shaped value removed (see the module docs).
pub fn mask_all(text: &str, redactor: Option<&Redactor>) -> String {
    let live: &dyn LiveSecrets = match redactor {
        Some(redactor) => redactor,
        None => &ForgeOnly,
    };
    let keyless = strip_private_keys(text);
    let whole = rein_core::secrets::mask_all(&keyless, live);
    if whole != REDACTED || !keyless.contains('\n') {
        return whole.into_owned();
    }
    let mut out = String::with_capacity(keyless.len());
    for line in keyless.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        out.push_str(&rein_core::secrets::mask_all(body, live));
        out.push_str(&line[body.len()..]);
    }
    if check(&out, live).is_some() {
        return REDACTED.to_owned();
    }
    out
}

/// The last `max` bytes of `text` once masked: the mask runs over the whole
/// text, or its last [`WINDOW_BYTES`] starting at a line, and the cut comes
/// after it.
pub fn mask_tail(text: &str, redactor: Option<&Redactor>, max: usize) -> String {
    let masked = mask_all(window_end(text), redactor);
    tail(masked.trim_end(), max).to_owned()
}

/// The first `max` bytes of `text` once masked: the mask runs over the whole
/// text, or its first [`WINDOW_BYTES`] ending at a line, and the cut comes
/// after it.
pub fn mask_head(text: &str, redactor: Option<&Redactor>, max: usize) -> String {
    let masked = mask_all(window_start(text), redactor);
    head(&masked, max).to_owned()
}

/// Every string inside `value`, masked: for structured results whose
/// records may predate the builder's own masking.
pub fn mask_value(value: &mut Value, redactor: Option<&Redactor>) {
    match value {
        Value::String(text) => *text = mask_all(text, redactor),
        Value::Array(items) => items.iter_mut().for_each(|item| mask_value(item, redactor)),
        Value::Object(map) => map.values_mut().for_each(|item| mask_value(item, redactor)),
        _ => {}
    }
}

/// `text` without its private key blocks: each from its `-----BEGIN … PRIVATE
/// KEY` line through its `-----END` line (or the end of the text), and a
/// block a cut left headless (an `-----END … PRIVATE KEY` line before any
/// `BEGIN`) from the start of the text.
fn strip_private_keys(text: &str) -> Cow<'_, str> {
    if !text.contains("PRIVATE KEY") {
        return Cow::Borrowed(text);
    }
    let line_end = |from: usize| text[from..].find('\n').map_or(text.len(), |at| from + at);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    if let Some(end) = text.find("-----END")
        && text.find("-----BEGIN").is_none_or(|begin| begin > end)
        && text[end..line_end(end)].contains("PRIVATE KEY")
    {
        out.push_str(REDACTED);
        at = line_end(end);
    }
    while let Some(offset) = text[at..].find("-----BEGIN") {
        let begin = at + offset;
        let header_end = line_end(begin);
        if !text[begin..header_end].contains("PRIVATE KEY") {
            out.push_str(&text[at..header_end]);
            at = header_end;
            continue;
        }
        out.push_str(&text[at..begin]);
        out.push_str(REDACTED);
        at = match text[header_end..].find("-----END") {
            Some(end) => line_end(header_end + end),
            None => text.len(),
        };
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// The last [`WINDOW_BYTES`] of `text`, starting after a line break (or a
/// space) so no word is cut; the whole text when it is shorter.
fn window_end(text: &str) -> &str {
    if text.len() <= WINDOW_BYTES {
        return text;
    }
    let mut start = text.len() - WINDOW_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let rest = &text[start..];
    // Just past the first line break, else the first space (whose width
    // may be more than one byte).
    let skip = rest
        .char_indices()
        .find(|(_, c)| *c == '\n')
        .or_else(|| rest.char_indices().find(|(_, c)| c.is_whitespace()))
        .map_or(0, |(at, c)| at + c.len_utf8());
    &rest[skip..]
}

/// The first [`WINDOW_BYTES`] of `text`, ending at a line break (or a space)
/// so no word is cut; the whole text when it is shorter.
fn window_start(text: &str) -> &str {
    if text.len() <= WINDOW_BYTES {
        return text;
    }
    let mut end = WINDOW_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let first = &text[..end];
    let keep = first
        .rfind('\n')
        .or_else(|| first.rfind(char::is_whitespace))
        .unwrap_or(0);
    &first[..keep]
}

/// The first `bytes` of `text`, cut at a character boundary.
fn head(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The last `bytes` of `text`, starting at a character boundary.
fn tail(text: &str, bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Credential-shaped values, built at runtime so the source never holds
    /// one literally.
    pub(crate) fn fake_key(prefix: &str) -> String {
        let alphabet = "aB3dE5fG7hJ9kL2mN4pQ6rS8tU0vW1xYz";
        let tail: String = alphabet.chars().cycle().take(28).collect();
        format!("{prefix}{tail}")
    }

    pub(crate) fn fake_password() -> String {
        format!("{}{}", "Hunter", "2-sEcret!9")
    }

    #[test]
    fn a_key_the_forge_rules_miss_is_masked_and_the_rest_kept() {
        let key = fake_key(&format!("{}{}", "sk-", "ant-"));
        let text = format!("export ANTHROPIC={key}\nerror: unauthorized\n");
        let masked = mask_all(&text, None);
        assert!(!masked.contains(&key), "{masked}");
        assert!(masked.contains("error: unauthorized"), "{masked}");
        let aws = fake_key("AKIA");
        let masked = mask_all(&format!("key {aws} rejected"), None);
        assert!(!masked.contains(&aws), "{masked}");
        assert!(masked.contains("rejected"), "{masked}");
    }

    #[test]
    fn an_assignment_across_words_keeps_the_other_lines() {
        let password = fake_password();
        let text = format!("connecting\npassword = \"{password}\"\nconnection refused\n");
        let masked = mask_all(&text, None);
        assert!(!masked.contains(&password), "{masked}");
        assert!(masked.contains("connecting\n"), "{masked}");
        assert!(masked.contains("connection refused"), "{masked}");
        assert!(
            check(&masked, &rein_core::secrets::NoLiveSecrets).is_none(),
            "{masked}"
        );
    }

    #[test]
    fn a_private_key_block_goes_whole_even_when_a_cut_took_its_header() {
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC+/ab";
        let header = format!("-----BEGIN {} KEY-----", "PRIVATE");
        let footer = format!("-----END {} KEY-----", "PRIVATE");
        let text = format!("before\n{header}\n{body}\n{footer}\nafter\n");
        let masked = mask_all(&text, None);
        assert!(!masked.contains(body), "{masked}");
        assert!(
            masked.contains("before") && masked.contains("after"),
            "{masked}"
        );
        let headless = format!("{body}\n{footer}\nafter\n");
        let masked = mask_all(&headless, None);
        assert!(!masked.contains(body), "{masked}");
        assert!(masked.contains("after"), "{masked}");
    }

    #[test]
    fn a_tail_is_cut_after_masking() {
        let key = fake_key("AKIA");
        let text = format!("{}\nkey={key} failed\n", "x ".repeat(40_000));
        let kept = mask_tail(&text, None, 400);
        assert!(!kept.contains(&key), "{kept}");
        assert!(kept.ends_with("failed"), "{kept}");
        assert!(kept.len() <= 400);
    }

    #[test]
    fn every_string_of_a_structured_value_is_masked() {
        let password = fake_password();
        let mut value = serde_json::json!({
            "errors": [{"tail": format!("PASSWORD={password}"), "first_src": 3}],
        });
        mask_value(&mut value, None);
        let shown = value.to_string();
        assert!(!shown.contains(&password), "{shown}");
        assert!(shown.contains("\"first_src\":3"), "{shown}");
    }

    #[test]
    fn clean_text_comes_back_unchanged() {
        let text = "cargo test -p parser\nerror[E0425]: cannot find value `x`\n";
        assert_eq!(mask_all(text, None), text);
    }
}
