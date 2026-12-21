//! The one mask for transcript text that leaves the journal for a model, an
//! index or a tool result (DESIGN §4.6 path 9, ADR-245/246).
//!
//! Every such text passes three checks, in this order, before it is cut:
//!
//! 1. the daemon's [`Redactor`] (secret-card and 1Password values, the
//!    owner's token, rein's tokens, guest links, the forge token shapes), or
//!    the forge patterns alone without one;
//! 2. [`rein_core::secrets::detect`], the shapes memory refuses (vendor keys,
//!    assignments, private keys, URLs with a password, JWTs, random tokens):
//!    a private key block goes whole, then each line that still holds one has
//!    its credential words replaced, and a line that still does goes whole;
//! 3. the live-secret check ([`rein_core::secrets::LiveSecrets`]) once more.
//!
//! Text that still fails after that is withheld whole. Masking runs on the
//! complete field (or a generous window of it cut at a line), never on a
//! piece a cut already made, so a cut can never leave half a credential that
//! no rule recognises any more.
//!
//! Callers: the checkpoint builder and renderer, the recall index (what is
//! indexed and every snippet), `rein__thread_read {entries}`, and
//! `rein__checkpoint_get`'s structured result. The integration pass may fold
//! this into the shared secret helper (`mask_all`) other areas call.

use std::borrow::Cow;

use rein_core::secrets::{LiveSecrets, detect};
use serde_json::Value;

use crate::mcp_server::Redactor;

/// What replaces a credential-shaped word, line or key block.
pub const REDACTED: &str = "[redacted]";

/// What replaces a whole text that still looks like a credential.
pub const WITHHELD: &str = "[withheld: looks like a credential]";

/// The most of a long field masked before it is cut to its kept part. Far
/// larger than any kept part (16 KB at most), so what is kept never comes
/// from the window's cut edge.
const WINDOW_BYTES: usize = 64 * 1024;

/// `text` with every credential-shaped value removed (see the module docs).
pub fn mask_all(text: &str, redactor: Option<&Redactor>) -> String {
    let cleaned = match redactor {
        Some(redactor) => redactor.redact(text),
        None => rein_forge::redact(text),
    };
    let live = |text: &str| redactor.is_some_and(|redactor| redactor.contains_live_secret(text));
    // A key block whose header a cut took is not a `detect` hit by itself.
    if detect(&cleaned).is_none() && !live(&cleaned) && !cleaned.contains("PRIVATE KEY") {
        return cleaned;
    }
    let keyless = strip_private_keys(&cleaned);
    let mut out = String::with_capacity(keyless.len());
    for line in keyless.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        if detect(body).is_none() {
            out.push_str(body);
        } else {
            let words = mask_words(body);
            if detect(&words).is_none() {
                out.push_str(&words);
            } else {
                out.push_str(REDACTED);
            }
        }
        out.push_str(ending);
    }
    if detect(&out).is_some() || live(&out) {
        return WITHHELD.to_owned();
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

/// Each whitespace-separated word `detect` flags, replaced.
fn mask_words(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for piece in line.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        if !word.is_empty() && detect(word).is_some() {
            out.push_str(REDACTED);
            out.push_str(&piece[word.len()..]);
        } else {
            out.push_str(piece);
        }
    }
    out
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
    fn an_assignment_across_words_takes_its_line_only() {
        let password = fake_password();
        let text = format!("connecting\npassword = \"{password}\"\nconnection refused\n");
        let masked = mask_all(&text, None);
        assert!(!masked.contains(&password), "{masked}");
        assert!(masked.contains("connecting\n"), "{masked}");
        assert!(
            masked.contains("[redacted]\nconnection refused"),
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
