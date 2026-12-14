//! One redactor for everything an outside agent may read.
//!
//! Two shapes leave the daemon as text: tool output (thread titles, messages)
//! and the listing forms of the same records. Both go through [`Redactor`], so
//! a credential is removed once, by one rule, and both the text and the
//! structured form carry the same redacted value.
//!
//! Redaction happens before truncation. A title of the first prompt is already
//! cut to 80 characters when the thread is created, so a token that straddles
//! that boundary left a fragment of its own prefix (`ghp`, `github_pa`) that no
//! whole-prefix rule matches. [`Redactor::title`] removes that tail as well, and
//! [`Redactor::text_to`] redacts the whole value before it cuts anything.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock, RwLock};

use rein_protocol::{Event, Item, ToolCall};
use serde_json::Value;

use crate::auth::TokenStore;
use crate::secret_requests::DeliveredValues;

/// Prefixes of every credential rein itself mints. They keep their
/// pre-rename values: outside clients and agents store these tokens (ADR-066).
const REIN_TOKEN_PREFIXES: [&str; 5] = [
    rein_protocol::legacy::LEGACY_OAUTH_ACCESS_TOKEN_PREFIX,
    rein_protocol::legacy::LEGACY_OAUTH_REFRESH_TOKEN_PREFIX,
    rein_protocol::legacy::LEGACY_OAUTH_CODE_PREFIX,
    rein_protocol::legacy::LEGACY_OAUTH_AUTH_PREFIX,
    rein_protocol::legacy::LEGACY_MCP_SESSION_TOKEN_PREFIX,
];

/// Removes credential-shaped values from text an outside agent may read.
///
/// Two layers: the daemon's own secret value (its access token), and the shapes
/// rein and forge clients use, so a token pasted into a thread never comes back
/// out of a tool.
#[derive(Default)]
pub struct Redactor {
    owner_token: RwLock<Option<TokenStore>>,
    /// Values agents got from secret cards in the last day (ADR-151).
    delivered: OnceLock<Arc<DeliveredValues>>,
}

impl Redactor {
    /// A redactor with no owner token yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Names the store that holds the owner's access token.
    ///
    /// The token is read from the file on every use, so `reind token --rotate`
    /// never leaves a new value unredacted.
    pub fn set_owner_token(&self, tokens: &TokenStore) {
        *self
            .owner_token
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tokens.clone());
    }

    /// Adds the values agents got from secret cards (ADR-151).
    pub fn set_delivered(&self, delivered: Arc<DeliveredValues>) {
        let _ = self.delivered.set(delivered);
    }

    /// `value` with every value an agent got from a secret card removed.
    ///
    /// Only those exact values: a transcript keeps everything else as the
    /// agent wrote it.
    pub fn redact_delivered<'a>(&self, value: &'a str) -> Cow<'a, str> {
        match self.delivered.get() {
            Some(delivered) => delivered.redact(value),
            None => Cow::Borrowed(value),
        }
    }

    /// Removes delivered secret values from the transcript events a turn
    /// publishes: streamed text, finished messages and tool calls (their
    /// summary, input and output), before they are journaled or sent.
    ///
    /// A value the agent streams back across two text chunks is not found in
    /// either chunk; the finished message it ends in is redacted whole.
    pub fn redact_transcript(&self, events: &mut [Event]) {
        let Some(delivered) = self.delivered.get() else {
            return;
        };
        if delivered.is_empty() {
            return;
        }
        let text = |value: &mut String| {
            if let Cow::Owned(redacted) = delivered.redact(value) {
                *value = redacted;
            }
        };
        let tool = |call: &mut ToolCall| {
            text(&mut call.summary);
            if let Some(output) = call.output.as_mut() {
                text(output);
            }
            if let Some(input) = call.input.as_mut() {
                redact_json(input, &text);
            }
        };
        for event in events {
            match event {
                Event::MessageDelta { text: chunk, .. } => text(chunk),
                Event::ItemCompleted { item, .. } => match item {
                    Item::Message { text: body, .. } => text(body),
                    Item::ToolCall { tool_call, .. } => tool(tool_call),
                    Item::Delegated { .. } => {}
                },
                Event::ToolCall { tool_call, .. } => tool(tool_call),
                _ => {}
            }
        }
    }

    /// Removes every credential-shaped value from `value`.
    pub fn redact(&self, value: &str) -> String {
        let mut output = self.redact_delivered(value).into_owned();
        let owner = self.owner();
        if let Some(token) = owner.as_deref()
            && output.contains(token)
        {
            output = output.replace(token, "[redacted]");
        }
        let output = redact_rein_tokens(&output);
        let output = redact_guest_urls(&output);
        rein_forge::redact(&output)
    }

    /// A title, redacted and with a fragment the 80-character cut left behind.
    pub fn title(&self, title: &str) -> String {
        let redacted = trim_partial_token_tail(&self.redact(title));
        self.trim_partial_owner_tail(&redacted)
    }

    /// `value` redacted before it is cut to `max_chars` characters.
    pub fn text_to(&self, value: &str, max_chars: usize) -> String {
        let redacted = self.redact(value);
        redacted.chars().take(max_chars).collect()
    }

    /// The owner's access token, read fresh so a rotation is never missed.
    fn owner(&self) -> Option<String> {
        self.owner_token
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(|store| store.load().ok().flatten())
            .filter(|token| !token.is_empty())
    }

    /// Removes a prefix of the owner's token that a truncation left at the end.
    ///
    /// The owner's token does not start with a known pattern, so a title cut in
    /// the middle of it leaves a fragment no whole-token rule matches. The
    /// longest suffix that is a proper prefix of the token (at least eight
    /// characters) is replaced.
    fn trim_partial_owner_tail(&self, value: &str) -> String {
        let Some(owner) = self.owner() else {
            return value.to_owned();
        };
        let longest = value
            .char_indices()
            .map(|(index, _)| value.len() - index)
            .filter(|len| *len >= 8 && *len < owner.len() && owner.is_char_boundary(*len))
            .filter(|len| value.ends_with(&owner[..*len]))
            .max();
        match longest {
            Some(len) => format!("{}[redacted]", &value[..value.len() - len]),
            None => value.to_owned(),
        }
    }
}

/// Applies `text` to every string inside a JSON value.
fn redact_json(value: &mut Value, text: &impl Fn(&mut String)) {
    match value {
        Value::String(string) => text(string),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_json(item, text)),
        Value::Object(map) => map.values_mut().for_each(|item| redact_json(item, text)),
        _ => {}
    }
}

/// Replaces every rein-shaped credential in `value`.
fn redact_rein_tokens(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let next = REIN_TOKEN_PREFIXES
            .iter()
            .filter_map(|prefix| rest.find(prefix).map(|index| (index, *prefix)))
            .min_by_key(|(index, _)| *index);
        let Some((index, prefix)) = next else {
            output.push_str(rest);
            return output;
        };
        output.push_str(&rest[..index]);
        output.push_str("[redacted]");
        let after = &rest[index + prefix.len()..];
        rest = &after[token_run(after)..];
    }
}

/// Length of the credential characters at the start of `value`.
fn token_run(value: &str) -> usize {
    value
        .char_indices()
        .find(|(_, ch)| {
            !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '~' | '+' | '/' | '='))
        })
        .map(|(index, _)| index)
        .unwrap_or(value.len())
}

/// Replaces the token inside every daemon-issued guest link.
///
/// A guest link is `.../guest/<token>` (and a relay prefix may add a machine
/// segment before the token). The token is the credential: a thread that quotes
/// a link must never hand it back out of a tool. Only token-shaped path
/// segments after `/guest/` are touched, so the surrounding URL stays readable.
fn redact_guest_urls(value: &str) -> String {
    if !value.contains("/guest/") {
        return value.to_owned();
    }
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((index, _)) = rest.match_indices("/guest/").next() {
        output.push_str(&rest[..index]);
        output.push_str("/guest/");
        rest = &rest[index + "/guest/".len()..];
        // Walk the path segments that follow, redacting each token-like one.
        loop {
            let end = rest
                .char_indices()
                .find(|(_, ch)| {
                    !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '%'))
                })
                .map(|(index, _)| index)
                .unwrap_or(rest.len());
            let segment = &rest[..end];
            if segment.len() >= 6 {
                output.push_str("[redacted]");
            } else {
                output.push_str(segment);
            }
            rest = &rest[end..];
            if let Some(after) = rest.strip_prefix('/') {
                output.push('/');
                rest = after;
            } else {
                break;
            }
        }
    }
    output.push_str(rest);
    output
}

/// The length a thread title is cut to when it is created.
const TITLE_MAX_CHARS: usize = 80;

/// The shortest fragment that can be the start of a token prefix.
///
/// Two characters are too common in ordinary words: `"enough"` ends in `gh`,
/// the start of `ghp_`, and a longer title was being saved as `"enou[redacted]"`.
const MIN_TOKEN_FRAGMENT: usize = 3;

/// Removes a fragment of a token prefix that a truncation left at the end.
///
/// A title cut at 80 characters can end in `ghp` or `github_pa`: the whole
/// prefix is gone, so [`rein_forge::redact`] has nothing to match, but the
/// fragment is still part of a credential. The longest proper prefix of any
/// known token prefix is replaced, but only when the title really hit the cut,
/// the fragment is long enough to be a credential (`MIN_TOKEN_FRAGMENT`), and it
/// starts a word instead of continuing one.
fn trim_partial_token_tail(value: &str) -> String {
    if value.chars().count() < TITLE_MAX_CHARS {
        return value.to_owned();
    }
    let mut best = 0;
    for prefix in REIN_TOKEN_PREFIXES
        .iter()
        .chain(rein_forge::token_prefixes().iter())
    {
        for cut in (MIN_TOKEN_FRAGMENT..prefix.len()).rev() {
            if cut <= best || !value.ends_with(&prefix[..cut]) {
                continue;
            }
            let start = value.len() - cut;
            let starts_a_word = value[..start]
                .chars()
                .next_back()
                .is_none_or(|previous| !previous.is_alphanumeric() && previous != '_');
            if starts_a_word {
                best = cut;
                break;
            }
        }
    }
    if best == 0 {
        return value.to_owned();
    }
    let keep = value.len() - best;
    format!("{}[redacted]", &value[..keep])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-151: a value an agent got from a secret card is removed from
    /// every transcript event that can echo it, and from outside reads.
    #[test]
    fn delivered_secrets_leave_the_transcript() {
        let data = tempfile::tempdir().unwrap();
        let service = crate::secret_requests::SecretRequests::open(data.path()).unwrap();
        let thread = rein_protocol::ThreadId::new("th_1");
        let secret = ["dlv", &"Q9w".repeat(9)].concat();
        let _waiting = service.register(
            &thread,
            "sr_1",
            &[rein_protocol::SecretRequestField {
                name: "token".into(),
                label: "Token".into(),
                placeholder: None,
                secret: true,
            }],
        );
        service
            .answer(
                &thread,
                "sr_1",
                rein_protocol::SecretAnswer::Save {
                    values: rein_protocol::SecretValues(
                        [("token".to_owned(), secret.clone())].into(),
                    ),
                },
            )
            .unwrap();
        let redactor = Redactor::new();
        let turn = rein_protocol::TurnId::new("tu_1");
        let call = ToolCall {
            tool_call_id: "call_1".into(),
            name: "Bash".into(),
            status: rein_protocol::ToolCallStatus::Completed,
            summary: format!("echo {secret}"),
            input: Some(serde_json::json!({"command": format!("echo {secret}"), "n": 1})),
            output: Some(format!("{secret}\n")),
            started_at: chrono::Utc::now(),
            completed_at: None,
            stats: None,
        };
        let mut events = vec![
            Event::MessageDelta {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                item_id: "m".into(),
                text: format!("here: {secret}"),
            },
            Event::ToolCall {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                tool_call: call.clone(),
            },
            Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: turn,
                item: Item::ToolCall {
                    item_id: "i".into(),
                    tool_call: call,
                },
                at: None,
            },
        ];
        // Before the redactor knows the values, nothing changes.
        let untouched = events.clone();
        redactor.redact_transcript(&mut events);
        assert_eq!(events, untouched);
        redactor.set_delivered(service.delivered());
        redactor.redact_transcript(&mut events);
        let json = serde_json::to_string(&events).unwrap();
        assert!(!json.contains(&secret), "{json}");
        assert_eq!(json.matches("[redacted]").count(), 7, "{json}");
        assert_eq!(redactor.redact(&format!("x {secret}")), "x [redacted]");
    }

    #[test]
    fn a_token_at_the_cut_is_removed_with_its_fragment() {
        let redactor = Redactor::new();
        let token = format!("{}{}", "ghp", "_").to_owned() + &"x".repeat(36);
        // The title is the first 80 characters of the prompt, exactly like a
        // thread's stored title.
        let prompt = format!("{} within {}", "a".repeat(69), token);
        let title: String = prompt.chars().take(80).collect();
        assert!(title.ends_with("ghp"), "{title}");
        let redacted = redactor.title(&title);
        assert!(!redacted.contains("ghp"), "{redacted}");
        assert!(redacted.ends_with("[redacted]"), "{redacted}");
    }

    /// An ordinary word that ends in the start of a token prefix is still a word.
    #[test]
    fn plain_titles_that_end_in_a_prefix_fragment_are_left_alone() {
        let redactor = Redactor::new();
        // Each title is exactly the 80-character cut, so only the word boundary
        // keeps the fragment; each ends in `gh`, `gl`, `li`, `h4` or `AT`
        // inside a word rather than at the start of one.
        for fragment in ["gh", "gl", "li", "h4", "AT"] {
            let title = format!("{}x{fragment}", "a".repeat(79 - fragment.len()));
            assert_eq!(title.chars().count(), 80, "{title}");
            assert_eq!(redactor.title(&title), title);
        }
        assert_eq!(
            redactor.title("Fix the flaky build enough"),
            "Fix the flaky build enough"
        );
    }

    /// A title shorter than the cut has no fragment to remove.
    #[test]
    fn a_title_below_the_cut_keeps_a_token_shaped_word() {
        let redactor = Redactor::new();
        let title = format!("{} ghp", "a".repeat(75));
        assert_eq!(title.chars().count(), 79);
        assert_eq!(redactor.title(&title), title);
    }

    #[test]
    fn a_whole_token_is_removed() {
        let redactor = Redactor::new();
        let token = format!("{}{}", "ghp", "_").to_owned() + &"x".repeat(36);
        let redacted = redactor.redact(&format!("for {token} here"));
        assert_eq!(redacted, "for [redacted] here");
    }

    #[test]
    fn a_short_text_is_untouched_by_the_cut() {
        let redactor = Redactor::new();
        assert_eq!(redactor.text_to("hello", 80), "hello");
    }

    /// A title that ends inside the owner's token loses the prefix too.
    ///
    /// The owner token has no recognisable prefix, so only the redactor knows
    /// these bytes belong to it. The cut leaves a fragment, and that fragment is
    /// still part of a credential.
    #[test]
    fn a_partial_owner_token_at_the_cut_is_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tokens = TokenStore::new(dir.path());
        let token = tokens.load_or_create().expect("owner token");
        let redactor = Redactor::new();
        redactor.set_owner_token(&tokens);

        let prefix: String = token.chars().take(12).collect();
        let title = format!("{}{}", "a".repeat(68), prefix);
        assert!(title.chars().count() <= 80);
        let redacted = redactor.title(&title);
        assert!(
            !redacted.contains(&prefix),
            "the owner token's fragment survived: {redacted}"
        );
        assert!(redacted.ends_with("[redacted]"), "{redacted}");
    }

    /// A guest link is a bearer token in a URL, so it never leaves a tool.
    #[test]
    fn a_guest_link_loses_its_token() {
        let redactor = Redactor::new();
        let token = "x".repeat(43);
        let direct = format!("http://127.0.0.1:47800/guest/{token}");
        let redacted = redactor.redact(&direct);
        assert!(!redacted.contains(&token), "{redacted}");
        assert!(redacted.contains("/guest/[redacted]"), "{redacted}");

        // A relay may put a machine name before the token, and a guest page may
        // quote a deeper path; every token-shaped segment is removed.
        let relayed = format!("https://relay.example/guest/macbook-pro/{token}/state");
        let redacted = redactor.redact(&relayed);
        assert!(!redacted.contains(&token), "{redacted}");
        assert!(redacted.contains("/guest/"), "{redacted}");
        assert!(redacted.contains("[redacted]"), "{redacted}");
        assert!(redacted.ends_with("/state"), "{redacted}");
    }
}
