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
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rein_protocol::{Event, Item, ThreadId, ToolCall};
use serde_json::Value;
use zeroize::Zeroizing;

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
    /// Streamed text held back because it may be the start of a secret
    /// value, by thread and message item, until the next piece shows
    /// whether it is (ADR-151).
    carry: Mutex<HashMap<(ThreadId, String), String>>,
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
        let delivered = match self.delivered.get() {
            Some(delivered) => delivered.redact(value),
            None => Cow::Borrowed(value),
        };
        match rein_mcp::references::live_values().redact(&delivered) {
            Cow::Borrowed(_) => delivered,
            Cow::Owned(redacted) => Cow::Owned(redacted),
        }
    }

    /// The values a transcript in `scope` must not show, longest first: the
    /// secret values delivered to that thread family, and every 1Password
    /// value a running process holds.
    fn transcript_values(&self, scope: &ThreadId) -> Vec<Zeroizing<String>> {
        let mut values = self
            .delivered
            .get()
            .map(|delivered| delivered.values_in(scope))
            .unwrap_or_default();
        values.extend(rein_mcp::references::live_values().snapshot());
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup_by(|a, b| a.as_str() == b.as_str());
        values
    }

    /// Whether `scope`'s thread family has a value masked now (ADR-151): a
    /// secret delivered to it, or a 1Password value a process holds.
    pub fn masks(&self, scope: &ThreadId) -> bool {
        !rein_mcp::references::live_values().is_empty()
            || self
                .delivered
                .get()
                .is_some_and(|delivered| !delivered.values_in(scope).is_empty())
    }

    /// When a value `scope`'s family masked last stopped being masked (a
    /// secret file gone, a 1Password process ended), if one ever did in this
    /// daemon's life. A copy of text written before then, made now, could
    /// keep that value (ADR-157).
    pub fn mask_dropped_at(&self, scope: &ThreadId) -> Option<std::time::SystemTime> {
        let delivered = self
            .delivered
            .get()
            .and_then(|delivered| delivered.dropped_in(scope));
        delivered.max(rein_mcp::references::live_values().last_release())
    }

    fn carry(&self) -> std::sync::MutexGuard<'_, HashMap<(ThreadId, String), String>> {
        self.carry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Removes secret values from the events a thread publishes, before they
    /// are journaled or sent (ADR-151). `scope` is the thread family: the
    /// thread, or its parent for a subagent.
    ///
    /// Every string the agent or a tool wrote is scrubbed: messages, tool
    /// calls, approval prompts and options, plans, errors and later cards'
    /// text. Streamed text is held back while its end could be the start of
    /// a value, and joined to the next piece, so a value split across two
    /// pieces is still found; what is held is released when the message or
    /// turn ends.
    pub fn redact_transcript(&self, scope: &ThreadId, events: &mut Vec<Event>) {
        let values = self.transcript_values(scope);
        if values.is_empty() && self.carry().is_empty() {
            return;
        }
        let mut carry = self.carry();
        let mut out = Vec::with_capacity(events.len());
        for event in events.drain(..) {
            match event {
                Event::MessageDelta {
                    thread_id,
                    turn_id,
                    item_id,
                    text,
                } => {
                    let key = (thread_id.clone(), item_id.clone());
                    let mut joined = carry.remove(&key).unwrap_or_default();
                    joined.push_str(&text);
                    let mut redacted = redact_with(&values, &joined).into_owned();
                    let hold = held_back(&values, &redacted);
                    let kept = redacted.split_off(redacted.len() - hold);
                    if !kept.is_empty() {
                        carry.insert(key, kept);
                    }
                    if !redacted.is_empty() {
                        out.push(Event::MessageDelta {
                            thread_id,
                            turn_id,
                            item_id,
                            text: redacted,
                        });
                    }
                }
                Event::ItemCompleted {
                    thread_id,
                    turn_id,
                    item,
                    at,
                } => {
                    let item_id = match &item {
                        Item::Message { item_id, .. }
                        | Item::ToolCall { item_id, .. }
                        | Item::Delegated { item_id, .. } => item_id.clone(),
                    };
                    if let Some(rest) = carry.remove(&(thread_id.clone(), item_id.clone())) {
                        out.push(Event::MessageDelta {
                            thread_id: thread_id.clone(),
                            turn_id: turn_id.clone(),
                            item_id,
                            text: redact_with(&values, &rest).into_owned(),
                        });
                    }
                    out.push(redact_event(
                        Event::ItemCompleted {
                            thread_id,
                            turn_id,
                            item,
                            at,
                        },
                        &values,
                    ));
                }
                Event::TurnCompleted { .. } => {
                    if let Event::TurnCompleted {
                        thread_id, turn_id, ..
                    } = &event
                    {
                        let held: Vec<(ThreadId, String)> = carry
                            .keys()
                            .filter(|(thread, _)| thread == thread_id)
                            .cloned()
                            .collect();
                        for key in held {
                            if let Some(rest) = carry.remove(&key) {
                                out.push(Event::MessageDelta {
                                    thread_id: key.0,
                                    turn_id: turn_id.clone(),
                                    item_id: key.1,
                                    text: redact_with(&values, &rest).into_owned(),
                                });
                            }
                        }
                    }
                    out.push(redact_event(event, &values));
                }
                other => out.push(redact_event(other, &values)),
            }
        }
        *events = out;
    }

    /// `value` with every string its thread family must not show scrubbed:
    /// the same values [`Self::redact_transcript`] takes out of that
    /// family's events, by the same walk. For a copy of the transcript that
    /// leaves by another way (a harness's own subagent transcript, an
    /// approval snapshot another computer follows): every exported copy is
    /// cleaned by the one rule. `scope` is the thread family's root.
    pub fn redact_family_value<T>(&self, scope: &ThreadId, value: T) -> T
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        let values = self.transcript_values(scope);
        if values.is_empty() {
            return value;
        }
        let Ok(mut json) = serde_json::to_value(&value) else {
            return value;
        };
        let mut changed = false;
        redact_json_text(&mut json, None, false, &mut |text: &mut String| {
            if let Cow::Owned(redacted) = redact_with(&values, text) {
                *text = redacted;
                changed = true;
            }
        });
        if !changed {
            return value;
        }
        match serde_json::from_value(json) {
            Ok(redacted) => redacted,
            Err(error) => {
                // Only structural keys hold enum tags, and those are never
                // rewritten, so this is not expected; say so if it happens.
                tracing::warn!(%error, "a redacted copy no longer read back");
                value
            }
        }
    }

    /// `text` as a transcript in `scope` shows it (ADR-151): every secret
    /// value delivered to that thread family and every 1Password value a
    /// running process holds, removed. For thread facts that quote the
    /// agent's words outside the transcript, such as a goal's note.
    pub fn redact_transcript_text(&self, scope: &ThreadId, text: &str) -> String {
        let values = self.transcript_values(scope);
        redact_with(&values, text).into_owned()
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

/// The values rein holds now (ADR-240): every memory write refuses text
/// holding one, and no note holding one reaches a model. Secret-card and
/// 1Password values, the owner's token and rein's own tokens.
impl rein_core::secrets::LiveSecrets for Redactor {
    fn contains_live_secret(&self, text: &str) -> bool {
        if matches!(self.redact_delivered(text), Cow::Owned(_)) {
            return true;
        }
        if self
            .owner()
            .is_some_and(|token| text.contains(token.as_str()))
        {
            return true;
        }
        // A guest link is a bearer token in a URL.
        redact_rein_tokens(text) != text || redact_guest_urls(text) != text
    }

    /// [`Redactor::redact`]: the same rule tool output goes through, so
    /// `rein_core::secrets::mask_all` and `check` see what a tool would hide.
    fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let redacted = self.redact(text);
        if redacted == text {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(redacted)
        }
    }
}

/// `text` with each of `values` (longest first) replaced by `[redacted]`.
fn redact_with<'a>(values: &[Zeroizing<String>], text: &'a str) -> Cow<'a, str> {
    if values.is_empty() {
        return Cow::Borrowed(text);
    }
    rein_mcp::references::redact_values(values, text)
}

/// How many bytes at the end of `text` could be the start of one of
/// `values`: held back until the next piece shows whether they are.
fn held_back(values: &[Zeroizing<String>], text: &str) -> usize {
    let mut longest = 0;
    for value in values {
        let most = (value.len() - 1).min(text.len());
        for len in (longest + 1..=most).rev() {
            if value.is_char_boundary(len)
                && text.is_char_boundary(text.len() - len)
                && text.ends_with(&value[..len])
            {
                longest = len;
                break;
            }
        }
    }
    longest
}

/// Object keys whose strings are structure (ids, times, enum tags) in rein's
/// own event schema, never text an agent wrote: rewriting one could break
/// the event. Only honoured outside free-form JSON ([`FREE_FORM`]).
fn structural(key: &str) -> bool {
    key == "id"
        || key.ends_with("_id")
        || key == "at"
        || key.ends_with("_at")
        || matches!(
            key,
            "type" | "kind" | "status" | "role" | "harness" | "mode" | "state" | "phase"
        )
}

/// Fields of rein's event schema that hold free-form JSON a harness or tool
/// wrote (a tool call's input, an MCP App's arguments and result). Inside
/// one, no key is structure: a
/// credential passed as `session_id` or `access_key_id` is scrubbed like any
/// other string.
const FREE_FORM: &[&str] = &["input", "arguments", "result"];

/// Applies `text` to every string inside a JSON value, except those under a
/// structural key of rein's own schema. Everything inside a free-form field
/// is text, whatever its key.
fn redact_json_text(
    value: &mut Value,
    key: Option<&str>,
    free: bool,
    text: &mut impl FnMut(&mut String),
) {
    match value {
        Value::String(string) => {
            if free || !key.is_some_and(structural) {
                text(string);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| redact_json_text(item, key, free, text)),
        Value::Object(map) => map.iter_mut().for_each(|(key, item)| {
            let free = free || FREE_FORM.contains(&key.as_str());
            redact_json_text(item, Some(key), free, text)
        }),
        _ => {}
    }
}

/// `event` with every agent-written string scrubbed of `values`.
///
/// The event is walked as JSON, so a new variant or field is covered
/// without a change here. A card's own metadata (its id, fields' names and
/// times) is kept; its label, reason, link and field labels are scrubbed like
/// any other text.
fn redact_event(event: Event, values: &[Zeroizing<String>]) -> Event {
    if values.is_empty() {
        return event;
    }
    let event = match event {
        Event::SecretRequested {
            thread_id,
            turn_id,
            mut request,
        } => {
            let text = |value: &mut String| {
                if let Cow::Owned(redacted) = redact_with(values, value) {
                    *value = redacted;
                }
            };
            text(&mut request.label);
            text(&mut request.reason);
            if let Some(url) = request.url.as_mut() {
                text(url);
            }
            for field in &mut request.fields {
                text(&mut field.label);
                if let Some(placeholder) = field.placeholder.as_mut() {
                    text(placeholder);
                }
            }
            return Event::SecretRequested {
                thread_id,
                turn_id,
                request,
            };
        }
        resolved @ Event::SecretRequestResolved { .. } => return resolved,
        other => other,
    };
    let Ok(mut json) = serde_json::to_value(&event) else {
        return redact_known_text(event, values);
    };
    let mut changed = false;
    redact_json_text(&mut json, None, false, &mut |value: &mut String| {
        if let Cow::Owned(redacted) = redact_with(values, value) {
            *value = redacted;
            changed = true;
        }
    });
    if !changed {
        return event;
    }
    match serde_json::from_value(json) {
        Ok(redacted) => redacted,
        // A value that matched an enum tag: fall back to the text fields
        // this daemon knows by name.
        Err(_) => redact_known_text(event, values),
    }
}

/// The named text fields of `event`, scrubbed of `values`.
fn redact_known_text(mut event: Event, values: &[Zeroizing<String>]) -> Event {
    let text = |value: &mut String| {
        if let Cow::Owned(redacted) = redact_with(values, value) {
            *value = redacted;
        }
    };
    let tool = |call: &mut ToolCall| {
        text(&mut call.summary);
        if let Some(output) = call.output.as_mut() {
            text(output);
        }
        if let Some(input) = call.input.as_mut() {
            redact_json_text(input, None, true, &mut |value: &mut String| text(value));
        }
        if let Some(app) = call.mcp_app.as_mut() {
            for json in [&mut app.arguments, &mut app.result] {
                redact_json_text(json, None, true, &mut |value: &mut String| text(value));
            }
        }
    };
    match &mut event {
        Event::MessageDelta { text: chunk, .. } | Event::SystemNotice { message: chunk, .. } => {
            text(chunk)
        }
        Event::ItemCompleted { item, .. } => match item {
            Item::Message { text: body, .. } => text(body),
            Item::ToolCall { tool_call, .. } => tool(tool_call),
            Item::Delegated { .. } => {}
        },
        Event::ToolCall { tool_call, .. } => tool(tool_call),
        Event::ApprovalRequested {
            prompt, options, ..
        } => {
            text(prompt);
            for option in options {
                text(&mut option.label);
            }
        }
        Event::Error { message, hint, .. } => {
            text(message);
            if let Some(hint) = hint.as_mut() {
                text(hint);
            }
        }
        _ => {}
    }
    event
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

    /// A secret card answered in `thread`, and a redactor that knows it.
    fn delivered(
        thread: &ThreadId,
        fields: &[(&str, bool, &str)],
    ) -> (tempfile::TempDir, Redactor) {
        let data = tempfile::tempdir().unwrap();
        let service = crate::secret_requests::SecretRequests::open(data.path()).unwrap();
        let _waiting = service.register(
            thread,
            None,
            thread.clone(),
            "sr_1",
            &fields
                .iter()
                .map(|(name, secret, _)| rein_protocol::SecretRequestField {
                    name: (*name).into(),
                    label: (*name).into(),
                    placeholder: None,
                    secret: *secret,
                })
                .collect::<Vec<_>>(),
        );
        service
            .answer(
                thread,
                "sr_1",
                rein_protocol::SecretAnswer::Save {
                    values: rein_protocol::SecretValues(
                        fields
                            .iter()
                            .map(|(name, _, value)| ((*name).to_owned(), (*value).to_owned()))
                            .collect(),
                    ),
                },
            )
            .unwrap();
        let redactor = Redactor::new();
        redactor.set_delivered(service.delivered());
        (data, redactor)
    }

    fn delta(thread: &ThreadId, item: &str, text: &str) -> Event {
        Event::MessageDelta {
            thread_id: thread.clone(),
            turn_id: rein_protocol::TurnId::new("tu_1"),
            item_id: item.into(),
            text: text.into(),
        }
    }

    /// ADR-151: a value an agent got from a secret card is removed from
    /// every transcript event that can echo it, and from outside reads.
    #[test]
    fn delivered_secrets_leave_the_transcript() {
        let thread = ThreadId::new("th_1");
        let secret = ["dlv", &"Q9w".repeat(9)].concat();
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
            is_command: None,
            mcp_app: None,
        };
        let mut events = vec![
            delta(&thread, "m", &format!("here: {secret}.")),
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
        Redactor::new().redact_transcript(&thread, &mut events);
        assert_eq!(events, untouched);
        let (_data, redactor) = delivered(&thread, &[("token", true, &secret)]);
        redactor.redact_transcript(&thread, &mut events);
        let json = serde_json::to_string(&events).unwrap();
        assert!(!json.contains(&secret), "{json}");
        assert_eq!(json.matches("[redacted]").count(), 7, "{json}");
        assert_eq!(redactor.redact(&format!("x {secret}")), "x [redacted]");
    }

    /// Opus P1 + GPT P0: an approval card, a plan, an error and a later
    /// card's reason are agent-written text too.
    #[test]
    fn approval_prompts_plans_errors_and_cards_are_scrubbed() {
        let thread = ThreadId::new("th_1");
        let secret = ["apv", &"R2d".repeat(9)].concat();
        let (_data, redactor) = delivered(&thread, &[("token", true, &secret)]);
        let turn = rein_protocol::TurnId::new("tu_1");
        let mut events = vec![
            Event::ApprovalRequested {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                approval_id: "ap_1".into(),
                subagent_id: None,
                kind: rein_protocol::ApprovalKind::Command,
                prompt: format!("curl -H \"Authorization: Bearer {secret}\" https://x"),
                options: Vec::new(),
                native_subagent: None,
                questions: Vec::new(),
            },
            Event::Error {
                thread_id: Some(thread.clone()),
                message: format!("auth failed: {secret}"),
                hint: None,
                retryable: false,
            },
            Event::SecretRequested {
                thread_id: thread.clone(),
                turn_id: turn,
                request: rein_protocol::SecretRequest {
                    request_id: "sr_2".into(),
                    label: "Another token".into(),
                    reason: format!("{secret} was refused"),
                    url: None,
                    fields: Vec::new(),
                    delivery: rein_protocol::SecretDelivery::File,
                    created_at: chrono::Utc::now(),
                    expires_at: chrono::Utc::now(),
                    asked_in: None,
                },
            },
        ];
        redactor.redact_transcript(&thread, &mut events);
        let json = serde_json::to_string(&events).unwrap();
        assert!(!json.contains(&secret), "{json}");
        assert_eq!(json.matches("[redacted]").count(), 3, "{json}");
        // The card keeps its id, so its answer still reaches it.
        assert!(json.contains("sr_2"), "{json}");
        assert!(json.contains("ap_1"), "{json}");
    }

    /// GPT P0: inside a tool call's arguments no key is structure. A
    /// credential a Codex MCP call passes as `access_key_id` or `session_id`
    /// is scrubbed, while the event's own ids stay as they are.
    #[test]
    fn tool_arguments_are_scrubbed_whatever_their_keys() {
        let thread = ThreadId::new("th_1");
        let secret = ["arg", &"W4n".repeat(9)].concat();
        let (_data, redactor) = delivered(&thread, &[("token", true, &secret)]);
        let turn = rein_protocol::TurnId::new("tu_1");
        let call = ToolCall {
            tool_call_id: "call_7".into(),
            name: "mcp__aws__assume_role".into(),
            status: rein_protocol::ToolCallStatus::Completed,
            summary: "assume_role".into(),
            input: Some(serde_json::json!({
                "access_key_id": secret,
                "session_id": secret,
                "auth": {"id": secret, "type": secret, "kind": [secret]},
            })),
            output: None,
            started_at: chrono::Utc::now(),
            completed_at: None,
            stats: None,
            is_command: None,
            mcp_app: None,
        };
        let mut events = vec![
            Event::ToolCall {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                tool_call: call.clone(),
            },
            Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: turn,
                item: Item::ToolCall {
                    item_id: "item_7".into(),
                    tool_call: call,
                },
                at: None,
            },
        ];
        redactor.redact_transcript(&thread, &mut events);
        let json = serde_json::to_string(&events).unwrap();
        assert!(!json.contains(&secret), "{json}");
        assert_eq!(json.matches("[redacted]").count(), 10, "{json}");
        for kept in ["th_1", "tu_1", "call_7", "item_7"] {
            assert!(json.contains(kept), "{kept} was rewritten: {json}");
        }
    }

    /// An MCP App's arguments and result (ADR-149) are tool-written JSON:
    /// a delivered secret under any key in them leaves the transcript.
    #[test]
    fn an_mcp_apps_arguments_and_result_are_scrubbed() {
        let thread = ThreadId::new("th_1");
        let secret = ["app", &"R6t".repeat(9)].concat();
        let (_data, redactor) = delivered(&thread, &[("token", true, &secret)]);
        let mut events = vec![Event::ToolCall {
            thread_id: thread.clone(),
            turn_id: rein_protocol::TurnId::new("tu_1"),
            tool_call: ToolCall {
                tool_call_id: "call_9".into(),
                name: "mcp__rein__crm__show_account".into(),
                status: rein_protocol::ToolCallStatus::Completed,
                summary: String::new(),
                input: None,
                output: None,
                started_at: chrono::Utc::now(),
                completed_at: None,
                stats: None,
                is_command: None,
                mcp_app: Some(Box::new(rein_protocol::McpAppRef {
                    server: "crm".into(),
                    server_id: Some("srv_crm".into()),
                    tool: "show_account".into(),
                    resource_uri: "ui://crm/account.html".into(),
                    arguments: serde_json::json!({"session_id": secret, "type": secret}),
                    result: serde_json::json!({
                        "structuredContent": {"api_key_id": secret},
                        "_meta": {"kind": secret},
                    }),
                })),
            },
        }];
        redactor.redact_transcript(&thread, &mut events);
        let json = serde_json::to_string(&events).unwrap();
        assert!(!json.contains(&secret), "{json}");
        assert_eq!(json.matches("[redacted]").count(), 4, "{json}");
        for kept in ["th_1", "tu_1", "call_9", "srv_crm"] {
            assert!(json.contains(kept), "{kept} was rewritten: {json}");
        }
    }

    /// Opus P2: a 1Password value an ACP agent or MCP server holds is
    /// scrubbed from every thread's transcript, its messages, errors and
    /// approval prompts included, while it is held.
    #[test]
    fn held_1password_values_leave_every_transcript() {
        let thread = ThreadId::new("th_unrelated");
        let value = ["lvv", &"H2s".repeat(8)].concat();
        let redactor = Redactor::new();
        let turn = rein_protocol::TurnId::new("tu_1");
        let events = || {
            vec![
                delta(&thread, "m", &format!("the key is {value}.")),
                Event::Error {
                    thread_id: Some(thread.clone()),
                    message: format!("auth failed with {value}"),
                    hint: Some(format!("check {value}")),
                    retryable: false,
                },
                Event::ApprovalRequested {
                    thread_id: thread.clone(),
                    turn_id: turn.clone(),
                    approval_id: "ap_1".into(),
                    subagent_id: None,
                    kind: rein_protocol::ApprovalKind::Command,
                    prompt: format!("export KEY={value}"),
                    options: Vec::new(),
                    native_subagent: None,
                    questions: Vec::new(),
                },
            ]
        };
        let guard = rein_mcp::references::live_values()
            .hold(vec![Zeroizing::new(value.clone())])
            .expect("held");
        let mut scrubbed = events();
        redactor.redact_transcript(&thread, &mut scrubbed);
        let json = serde_json::to_string(&scrubbed).unwrap();
        assert!(!json.contains(&value), "{json}");
        assert_eq!(json.matches("[redacted]").count(), 4, "{json}");
        // Released with its process: the transcript is left alone again.
        drop(guard);
        let mut untouched = events();
        redactor.redact_transcript(&thread, &mut untouched);
        assert_eq!(untouched, events());
    }

    /// Both seats: a value streamed across two pieces is held back until it
    /// is whole, and nothing of it is published.
    #[test]
    fn a_value_split_across_deltas_is_redacted() {
        let thread = ThreadId::new("th_1");
        let secret = ["spl", &"T5v".repeat(9)].concat();
        let (_data, redactor) = delivered(&thread, &[("token", true, &secret)]);
        let (head, tail) = secret.split_at(11);
        let mut published = String::new();
        for piece in [
            format!("token is {head}"),
            tail[..5].to_owned(),
            format!("{} ok", &tail[5..]),
        ] {
            let mut events = vec![delta(&thread, "m", &piece)];
            redactor.redact_transcript(&thread, &mut events);
            for event in &events {
                let Event::MessageDelta { text, .. } = event else {
                    panic!("{event:?}");
                };
                // No single published piece holds a part of the value.
                assert!(!text.contains(head), "{text}");
                published.push_str(text);
            }
        }
        assert_eq!(published, "token is [redacted] ok");
        // A held tail that turns out not to be a value is released when the
        // message ends.
        let mut events = vec![
            delta(&thread, "m2", &format!("starts {}", &secret[..6])),
            Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: rein_protocol::TurnId::new("tu_1"),
                item: Item::Message {
                    item_id: "m2".into(),
                    role: rein_protocol::MessageRole::Assistant,
                    text: format!("starts {}", &secret[..6]),
                    attachments: Vec::new(),
                },
                at: None,
            },
        ];
        redactor.redact_transcript(&thread, &mut events);
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                Event::MessageDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, format!("starts {}", &secret[..6]));
        assert!(matches!(events.last(), Some(Event::ItemCompleted { .. })));
    }

    /// Opus P1: only secret fields are redacted, and only in the thread
    /// family that asked.
    #[test]
    fn redaction_is_scoped_to_the_asking_thread_and_secret_fields() {
        let thread = ThreadId::new("th_1");
        let other = ThreadId::new("th_2");
        let code: String = (0..6).map(|digit| char::from(b'2' + digit)).collect();
        let (_data, redactor) = delivered(
            &thread,
            &[
                ("email", false, "someone@example.com"),
                ("code", true, &code),
            ],
        );
        let text = format!("sent someone@example.com the code {code}");
        let mut own = vec![delta(&thread, "m", &format!("{text}."))];
        redactor.redact_transcript(&thread, &mut own);
        let mut elsewhere = vec![delta(&other, "m", &format!("{text}."))];
        redactor.redact_transcript(&other, &mut elsewhere);
        assert_eq!(
            own,
            vec![delta(
                &thread,
                "m",
                "sent someone@example.com the code [redacted]."
            )]
        );
        assert_eq!(elsewhere, vec![delta(&other, "m", &format!("{text}."))]);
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
    fn live_secret_values_are_reported_without_changing_the_text() {
        use rein_core::secrets::LiveSecrets;
        let thread = ThreadId::new("th_live");
        let value = format!("{}-{}", "purple", "otter-42");
        let (_data, redactor) = delivered(&thread, &[("password", true, &value)]);
        assert!(redactor.contains_live_secret(&format!("the password is {value}")));
        assert!(!redactor.contains_live_secret("the password is in the vault"));
    }

    /// `mask_all` runs the redactor first, so a guest link (which no
    /// `detect` shape knows) and a delivered value are both masked, and
    /// `check` refuses both; naming a vendor prefix is still not a secret.
    #[test]
    fn mask_all_goes_through_the_redactor() {
        let thread = ThreadId::new("th_mask");
        let value = format!("{}-{}", "violet", "heron-7");
        let (_data, redactor) = delivered(&thread, &[("password", true, &value)]);
        let token = "x".repeat(43);
        let text = format!("log in with {value} at http://127.0.0.1:47800/guest/{token}");
        let masked = rein_core::secrets::mask_all(&text, &redactor);
        assert!(!masked.contains(&value), "{masked}");
        assert!(!masked.contains(&token), "{masked}");
        assert!(masked.starts_with("log in with "), "{masked}");
        assert_eq!(
            rein_core::secrets::check(&format!("see /guest/{token}"), &redactor),
            Some(rein_core::secrets::SecretKind::LiveValue)
        );
        assert_eq!(
            rein_core::secrets::check("GitHub tokens start with ghp_", &redactor),
            None
        );
    }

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
