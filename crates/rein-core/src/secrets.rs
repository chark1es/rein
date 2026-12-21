//! Refuses to store credential-shaped text (ADR-240: the one secret pipeline).
//!
//! Moved here from `rein-memory` so every store (memory, instruction layers,
//! the vault) shares one [`detect`]. `rein_memory::secrets` re-exports it.
//! [`LiveSecrets`] adds the values rein holds right now (secret-card values,
//! its own tokens), which no pattern can recognise.
//!
//! Memory is handed to model providers on later turns, so a token pasted into
//! a note would leave the machine again and again. Every write is checked here
//! and refused with the *kind* of secret it looked like, never the value: the
//! error travels to logs, the UI and back to agents.
//!
//! The rules consolidate the shapes rein already recognises elsewhere (the
//! harness probe redactor, forge token prefixes, rein's own token prefixes)
//! plus a few common ones. They err towards refusing: a person can always
//! rephrase a note, but a leaked key cannot be taken back.
//!
//! Two entry points, one rule: [`check`] for stores that refuse (memory,
//! instruction layers), [`mask_all`] for text that leaves anyway (a tool
//! result, an index line, a checkpoint, a synced record). Both run the
//! live values ([`LiveSecrets::contains_live_secret`], implemented by the
//! daemon's redactor) and [`detect`]; `mask_all` also masks whatever the
//! redactor would ([`LiveSecrets::mask`]).

use std::borrow::Cow;
use std::ops::Range;

/// The kind of credential a text looked like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretKind {
    /// A key or token with a known vendor prefix.
    ApiKey,
    /// An `Authorization:`/`Bearer` header value.
    AuthorizationHeader,
    /// A PEM private key block.
    PrivateKey,
    /// A JSON Web Token.
    Jwt,
    /// `PASSWORD=…`, `secret: …` and similar assignments.
    SecretAssignment,
    /// A URL with a password in it.
    UrlCredentials,
    /// A long random-looking string.
    RandomToken,
    /// A value rein holds right now: one an agent got from a secret card, a
    /// 1Password value, the owner's token or one of rein's own tokens
    /// ([`LiveSecrets`]).
    LiveValue,
}

impl SecretKind {
    /// How the kind reads in a sentence.
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "an API key or access token",
            Self::AuthorizationHeader => "an Authorization header",
            Self::PrivateKey => "a private key",
            Self::Jwt => "a JSON Web Token",
            Self::SecretAssignment => "a password or secret assignment",
            Self::UrlCredentials => "a URL with a password",
            Self::RandomToken => "a random-looking token",
            Self::LiveValue => "a secret value rein is holding",
        }
    }

    /// A stable snake_case name for machine-readable answers
    /// (`refused{secret:<code>}`).
    pub fn code(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::AuthorizationHeader => "authorization_header",
            Self::PrivateKey => "private_key",
            Self::Jwt => "jwt",
            Self::SecretAssignment => "secret_assignment",
            Self::UrlCredentials => "url_credentials",
            Self::RandomToken => "random_token",
            Self::LiveValue => "live_value",
        }
    }
}

/// The secret values rein holds right now, which a pattern cannot see: a
/// low-entropy value pasted into a secret card looks like any other word.
///
/// The daemon implements it over its redactor (secret-card values, 1Password
/// values, the owner token, rein tokens). Every memory write, and every note
/// about to reach a model, asks it alongside [`detect`]; a hit refuses the
/// write or skips the note. Text is never redacted and stored.
pub trait LiveSecrets: Send + Sync {
    /// Whether `text` contains one of the values.
    fn contains_live_secret(&self, text: &str) -> bool;

    /// `text` with everything this source removes replaced by
    /// `[redacted]`. The daemon's redactor also removes shapes [`detect`]
    /// does not know (guest links, forge token shapes). The default, for a
    /// source that can only answer yes or no, withholds the whole text when
    /// it holds a value.
    fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.contains_live_secret(text) {
            Cow::Owned(REDACTED.to_owned())
        } else {
            Cow::Borrowed(text)
        }
    }
}

/// No live values (tests, tools that run without a daemon).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoLiveSecrets;

impl LiveSecrets for NoLiveSecrets {
    fn contains_live_secret(&self, _text: &str) -> bool {
        false
    }
}

/// [`detect`], then `live`: the full check every write and injection runs.
///
/// Not [`LiveSecrets::mask`]: the redactor also masks a bare vendor prefix
/// (`ghp_` with nothing after it), which a note may name; `detect` already
/// knows those prefixes with a real tail.
pub fn check(text: &str, live: &dyn LiveSecrets) -> Option<SecretKind> {
    detect(text).or_else(|| {
        live.contains_live_secret(text)
            .then_some(SecretKind::LiveValue)
    })
}

/// What a masked value reads as.
pub const REDACTED: &str = "[redacted]";

/// The one masking rule (ADR-240) for text that reaches storage, sync, an
/// index, a tool result or a model without a store that could refuse it.
///
/// Three layers in order: the daemon's redactor ([`LiveSecrets::mask`]:
/// secret-card and 1Password values, the owner token, rein's own tokens,
/// guest links, forge token shapes), every [`detect`] shape, and a last
/// [`check`] (detect + live values): if anything is still recognised, the
/// whole text is withheld.
/// So `check(&mask_all(text, live), live)` is always `None`.
///
/// Borrowed when nothing matched.
pub fn mask_all<'a>(text: &'a str, live: &dyn LiveSecrets) -> Cow<'a, str> {
    let redacted = live.mask(text);
    let detected = match mask_detected(&redacted) {
        Cow::Owned(masked) => Some(masked),
        Cow::Borrowed(_) => None,
    };
    let masked = match detected {
        Some(masked) => Cow::Owned(masked),
        None => redacted,
    };
    if check(&masked, live).is_some() {
        return Cow::Owned(REDACTED.to_owned());
    }
    masked
}

/// `text` with every span [`detect`] recognises replaced by [`REDACTED`].
fn mask_detected(text: &str) -> Cow<'_, str> {
    if detect(text).is_none() {
        return Cow::Borrowed(text);
    }
    let mut spans = detected_spans(text);
    if spans.is_empty() {
        return Cow::Owned(REDACTED.to_owned());
    }
    spans.sort_by_key(|span| span.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for span in spans {
        if span.start < at {
            // Overlaps the span just masked: widen it.
            at = at.max(span.end);
            continue;
        }
        out.push_str(&text[at..span.start]);
        out.push_str(REDACTED);
        at = span.end;
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// Byte ranges of every credential [`detect`] would report.
fn detected_spans(text: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    // PEM blocks, from `-----BEGIN` to the end of the matching `-----END …-----`
    // line (or the end of the text when the block is cut).
    let mut from = 0;
    while let Some(offset) = text[from..].find("-----BEGIN") {
        let start = from + offset;
        let line_end = text[start..].find('\n').map_or(text.len(), |n| start + n);
        if !text[start..line_end].contains("PRIVATE KEY") {
            from = start + "-----BEGIN".len();
            continue;
        }
        let end = match text[start..].find("-----END") {
            Some(n) => {
                let end_at = start + n + "-----END".len();
                match text[end_at..].find("-----") {
                    Some(close) => end_at + close + "-----".len(),
                    None => text.len(),
                }
            }
            None => text.len(),
        };
        spans.push(start..end);
        from = end;
    }
    let lower = text.to_ascii_lowercase();
    for marker in ["bearer ", "basic ", "token "] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(marker) {
            let start = from + offset + marker.len();
            let len: usize = text[start..]
                .chars()
                .take_while(|c| is_token_char(*c))
                .map(char::len_utf8)
                .sum();
            let value = &text[start..start + len];
            let header_context = marker != "token " || lower[..from + offset].ends_with(": ");
            if header_context
                && value.len() >= 16
                && value.chars().any(|c| c.is_ascii_digit())
                && !is_placeholder(value)
            {
                spans.push(start..start + len);
            }
            from = start;
        }
    }
    for (start, word) in word_spans(text) {
        if word_kind(word).is_some() {
            spans.push(start..start + word.len());
        }
    }
    for name in SECRET_NAMES {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(name) {
            let mut index = from + offset + name.len();
            from = index;
            while let Some(c) = text[index..].chars().next() {
                if c.is_ascii_alphanumeric() || c == '_' || c == '"' || c == '\'' {
                    index += c.len_utf8();
                } else {
                    break;
                }
            }
            let rest = text[index..].trim_start_matches([' ', '\t']);
            let Some(after) = rest.strip_prefix(['=', ':']) else {
                continue;
            };
            let trimmed = after.trim_start_matches([' ', '\t', '"', '\'']);
            let start = text.len() - trimmed.len();
            let len: usize = trimmed
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | ',' | ';' | '`'))
                .map(char::len_utf8)
                .sum();
            if looks_like_secret_value(&trimmed[..len]) {
                spans.push(start..start + len);
            }
        }
    }
    spans
}

/// [`words`] with each word's byte offset.
fn word_spans(text: &str) -> impl Iterator<Item = (usize, &str)> {
    words(text).map(move |word| (word.as_ptr() as usize - text.as_ptr() as usize, word))
}

/// Known credential prefixes. Each needs at least [`PREFIX_MIN_TAIL`] token
/// characters after it to count, so a sentence naming the prefix is fine.
const PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxs-",
    "xapp-",
    "AKIA",
    "ASIA",
    "AIza",
    "lin_api_",
    "ATBB",
    "ATATT",
    "npm_",
    "pypi-",
    "hf_",
    "rein_mcp_",
    "rein_at_",
    "rein_rt_",
    "rein_tok_",
    "rk_live_",
    "sk_live_",
    "pk_live_",
    "whsec_",
];

const PREFIX_MIN_TAIL: usize = 12;

/// Names whose assigned value is a secret.
const SECRET_NAMES: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "private_key",
    "client_secret",
    "auth_key",
    "credential",
];

/// Finds the first credential-shaped value in `text`.
pub fn detect(text: &str) -> Option<SecretKind> {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        return Some(SecretKind::PrivateKey);
    }
    let lower = text.to_ascii_lowercase();
    if let Some(kind) = authorization_header(text, &lower) {
        return Some(kind);
    }
    for word in words(text) {
        if let Some(kind) = word_kind(word) {
            return Some(kind);
        }
    }
    assignment(text)
}

/// Splits on whitespace and the quoting characters prose and code use.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';'))
        .filter(|word| !word.is_empty())
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '+' | '=')
}

fn word_kind(word: &str) -> Option<SecretKind> {
    if url_credentials(word) {
        return Some(SecretKind::UrlCredentials);
    }
    // A token can sit inside a longer word (`token=ghp_…`, `{"key":"sk-…"}`).
    for prefix in PREFIXES {
        let mut from = 0;
        while let Some(offset) = word[from..].find(prefix) {
            let start = from + offset;
            // A prefix in the middle of an identifier (`task-`, `risk-`) is not
            // a token start.
            let boundary = start == 0
                || !word[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            let tail: usize = word[start + prefix.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .count();
            if boundary && tail >= PREFIX_MIN_TAIL {
                return Some(SecretKind::ApiKey);
            }
            from = start + prefix.len();
        }
    }
    if is_jwt(word) {
        return Some(SecretKind::Jwt);
    }
    if is_random(word) {
        return Some(SecretKind::RandomToken);
    }
    None
}

fn url_credentials(word: &str) -> bool {
    let Some(scheme_end) = word.find("://") else {
        return false;
    };
    let rest = &word[scheme_end + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    match authority.rsplit_once('@') {
        Some((userinfo, _)) => userinfo
            .split_once(':')
            .is_some_and(|(_, password)| !password.is_empty() && !is_placeholder(password)),
        None => false,
    }
}

fn is_jwt(word: &str) -> bool {
    let core = word.trim_matches(|c: char| !is_token_char(c));
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts[1].starts_with("eyJ")
        && parts.iter().all(|part| {
            part.len() >= 8
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '='))
        })
}

/// A long run of mixed-case letters and digits with high entropy.
///
/// Hex-only runs (commit hashes, content hashes) and dotted or slashed paths
/// are left alone: memory legitimately quotes those.
fn is_random(word: &str) -> bool {
    let core = word.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    if core.len() < 32
        || !core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return false;
    }
    let upper = core.chars().any(|c| c.is_ascii_uppercase());
    let lower = core.chars().any(|c| c.is_ascii_lowercase());
    let digit = core.chars().any(|c| c.is_ascii_digit());
    if !(upper && lower && digit) {
        return false;
    }
    entropy(core) >= 4.0
}

fn entropy(value: &str) -> f64 {
    let mut counts = [0u32; 128];
    let mut total = 0u32;
    for byte in value.bytes() {
        if (byte as usize) < counts.len() {
            counts[byte as usize] += 1;
            total += 1;
        }
    }
    if total == 0 {
        return 0.0;
    }
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let p = f64::from(*count) / f64::from(total);
            -p * p.log2()
        })
        .sum()
}

fn authorization_header(text: &str, lower: &str) -> Option<SecretKind> {
    for marker in ["bearer ", "basic ", "token "] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(marker) {
            let start = from + offset + marker.len();
            let value: String = text[start..]
                .chars()
                .take_while(|c| is_token_char(*c))
                .collect();
            let header_context = marker != "token " || lower[..from + offset].ends_with(": ");
            if header_context
                && value.len() >= 16
                && value.chars().any(|c| c.is_ascii_digit())
                && !is_placeholder(&value)
            {
                return Some(SecretKind::AuthorizationHeader);
            }
            from = start;
        }
    }
    None
}

/// `NAME=value`, `name: value` or `"name": "value"` where the name is a
/// secret name and the value looks real.
fn assignment(text: &str) -> Option<SecretKind> {
    let lower = text.to_ascii_lowercase();
    for name in SECRET_NAMES {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(name) {
            let mut index = from + offset + name.len();
            from = index;
            // Allow the rest of an identifier (`DB_PASSWORD_PROD`) and closing
            // quotes before the separator.
            while let Some(c) = text[index..].chars().next() {
                if c.is_ascii_alphanumeric() || c == '_' || c == '"' || c == '\'' {
                    index += c.len_utf8();
                } else {
                    break;
                }
            }
            let rest = text[index..].trim_start_matches([' ', '\t']);
            let Some(after) = rest.strip_prefix(['=', ':']) else {
                continue;
            };
            let value: String = after
                .trim_start_matches([' ', '\t', '"', '\''])
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | ',' | ';' | '`'))
                .collect();
            if looks_like_secret_value(&value) {
                return Some(SecretKind::SecretAssignment);
            }
        }
    }
    None
}

fn looks_like_secret_value(value: &str) -> bool {
    if value.len() < 8 || is_placeholder(value) {
        return false;
    }
    // A plain word (`token: string`, `password: required`) is prose.
    let has_digit = value.chars().any(|c| c.is_ascii_digit());
    let has_upper = value.chars().any(|c| c.is_ascii_uppercase());
    let has_symbol = value
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'));
    let mixed_case = has_upper && value.chars().any(|c| c.is_ascii_lowercase());
    has_digit || has_symbol || mixed_case
}

/// Values that stand for a secret instead of being one.
fn is_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.starts_with('$')
        || value.starts_with('<')
        || value.starts_with('{')
        || value.starts_with('%')
        || value
            .chars()
            .all(|c| matches!(c, '*' | 'x' | 'X' | '.' | '•'))
        || lower.contains("your")
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("redacted")
        || lower.contains("changeme")
        || lower.starts_with("env:")
        || lower.starts_with("secret://")
        || lower.starts_with("op://")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Credential-shaped fixtures are assembled at runtime so the source never
    /// holds one literally.
    fn fake(prefix: &str, tail: usize) -> String {
        let alphabet = "aB3dE5fG7hJ9kL2mN4pQ6rS8tU0vW1xYz";
        let tail: String = alphabet.chars().cycle().take(tail).collect();
        format!("{prefix}{tail}")
    }

    #[test]
    fn vendor_keys_are_refused() {
        for prefix in [
            "sk-ant-",
            "ghp_",
            "github_pat_",
            "glpat-",
            "xoxb-",
            "AKIA",
            "rein_mcp_",
        ] {
            let text = format!("Use {} for deploys", fake(prefix, 24));
            assert_eq!(detect(&text), Some(SecretKind::ApiKey), "{prefix}");
        }
        let embedded = format!("{{\"key\":\"{}\"}}", fake("sk-", 30));
        assert_eq!(detect(&embedded), Some(SecretKind::ApiKey));
    }

    #[test]
    fn naming_a_prefix_is_not_a_secret() {
        assert_eq!(
            detect("GitHub tokens start with ghp_ and are rotated monthly"),
            None
        );
        assert_eq!(
            detect("The risk-taking task-runner has a sk- prefix check"),
            None
        );
    }

    #[test]
    fn authorization_headers_are_refused() {
        let text = format!("curl -H 'Authorization: Bearer {}'", fake("", 32));
        let kind = detect(&text);
        assert!(
            matches!(
                kind,
                Some(SecretKind::AuthorizationHeader | SecretKind::RandomToken)
            ),
            "{kind:?}"
        );
        assert_eq!(
            detect(&format!("send Bearer {}", fake("t0k", 20))),
            Some(SecretKind::AuthorizationHeader)
        );
        assert_eq!(detect("The API expects a Bearer token in the header"), None);
    }

    #[test]
    fn private_keys_and_jwts_are_refused() {
        let pem = format!("-----BEGIN {} PRIVATE KEY-----\nMIIE\n-----END", "RSA");
        assert_eq!(detect(&pem), Some(SecretKind::PrivateKey));
        let jwt = format!("{}.{}.{}", fake("eyJ", 20), fake("eyJ", 30), fake("", 20));
        assert_eq!(detect(&format!("token is {jwt}")), Some(SecretKind::Jwt));
    }

    #[test]
    fn secret_assignments_are_refused_but_placeholders_are_not() {
        assert_eq!(
            detect(&format!("export DB_PASSWORD={}", fake("Pw", 10))),
            Some(SecretKind::SecretAssignment)
        );
        assert_eq!(
            detect(&format!("client_secret: \"{}\"", fake("x9", 12))),
            Some(SecretKind::SecretAssignment)
        );
        assert_eq!(detect("Run tests with TOKEN=$GITHUB_TOKEN set"), None);
        assert_eq!(detect("password: <your password here>"), None);
        assert_eq!(detect("The token: string field is optional"), None);
        assert_eq!(detect("api_key=${API_KEY}"), None);
    }

    #[test]
    fn url_passwords_are_refused() {
        let url = format!("postgres://app:{}@db.internal/app", fake("p4", 10));
        assert_eq!(detect(&url), Some(SecretKind::UrlCredentials));
        assert_eq!(detect("https://github.com/acme/widgets"), None);
        assert_eq!(detect("postgres://app@db.internal/app"), None);
    }

    #[test]
    fn hashes_and_ordinary_prose_pass() {
        assert_eq!(
            detect("Root commit 3f9a1c0e7d2b4a6f8e1c3b5d7f9a1c0e7d2b4a6f"),
            None
        );
        assert_eq!(
            detect("Use `cargo test -p rein-memory` before pushing; prefer small PRs."),
            None
        );
        assert_eq!(
            detect("crates/rein-daemon/src/memory/service.rs holds it"),
            None
        );
    }

    #[test]
    fn mask_all_removes_every_shape_and_keeps_the_prose() {
        let key = fake("ghp_", 30);
        let url = format!("postgres://app:{}@db.internal/app", fake("p4", 10));
        let pw = fake("Pw", 10);
        let pem = format!(
            "-----BEGIN {} PRIVATE KEY-----\nMIIE\n-----END {} PRIVATE KEY-----",
            "RSA", "RSA"
        );
        let text = format!(
            "Deploy with {key} against {url}; export DB_PASSWORD={pw}\n{pem}\nthen run tests"
        );
        let masked = mask_all(&text, &NoLiveSecrets);
        assert!(!masked.contains(&key), "{masked}");
        assert!(!masked.contains(&pw), "{masked}");
        assert!(!masked.contains("MIIE"), "{masked}");
        assert!(!masked.contains("@db.internal"), "{masked}");
        assert!(masked.starts_with("Deploy with "), "{masked}");
        assert!(masked.ends_with("then run tests"), "{masked}");
        assert_eq!(detect(&masked), None, "{masked}");
    }

    #[test]
    fn mask_all_leaves_clean_text_borrowed() {
        let text = "Use `cargo test -p rein-memory` before pushing";
        assert!(matches!(mask_all(text, &NoLiveSecrets), Cow::Borrowed(_)));
    }

    #[test]
    fn mask_all_and_check_use_the_live_values() {
        struct Card(String);
        impl LiveSecrets for Card {
            fn contains_live_secret(&self, text: &str) -> bool {
                text.contains(&self.0)
            }
        }
        // A low-entropy value no pattern sees; the default mask withholds
        // the whole text.
        let value = format!("{}-{}", "purple", "otter");
        let live = Card(value.clone());
        let text = format!("the staging login is {value}");
        assert_eq!(check(&text, &live), Some(SecretKind::LiveValue));
        assert_eq!(mask_all(&text, &live), REDACTED);

        // A source that masks in place keeps the rest of the sentence.
        struct Masker(String);
        impl LiveSecrets for Masker {
            fn contains_live_secret(&self, text: &str) -> bool {
                text.contains(&self.0)
            }
            fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
                if text.contains(&self.0) {
                    Cow::Owned(text.replace(&self.0, REDACTED))
                } else {
                    Cow::Borrowed(text)
                }
            }
        }
        let live = Masker(value.clone());
        assert_eq!(check(&text, &live), Some(SecretKind::LiveValue));
        assert_eq!(mask_all(&text, &live), "the staging login is [redacted]");
    }

    #[test]
    fn long_random_strings_are_refused() {
        let text = format!("value {}", fake("Q", 40));
        assert_eq!(detect(&text), Some(SecretKind::RandomToken));
    }
}
