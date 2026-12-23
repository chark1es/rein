//! Model listing and alias merging.
//!
//! `/v1/models` is three endpoints wearing one path: the response shape is
//! selected by request headers, not by path. rein asks twice — once with no
//! identifying header for the OpenAI shape and once with `Anthropic-Version`
//! for the Claude shape — and separately asks `/v1beta/models` for Gemini.
//! Aliases are merged from the management config when a management key is
//! available; the config's secret values are never copied into the catalogue.
//!
//! A catalogue belongs to one access key: a CLIProxyAPI fork can restrict a
//! key to some models (`client-keys[].models`) and filters `/v1/models` per
//! calling key. Aliases from the management config are merged only when that
//! key may use them, matched with the fork's own allowlist rules.

use std::collections::BTreeMap;

use chrono::Utc;
use rein_protocol::{ProxyModel, ProxyModelCatalog, ProxyModelShape, ProxyModelSource};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, StatusCode};
use serde_json::Value;

use crate::error::{ProxyError, ProxyErrorKind};
use crate::profiles::{ResolvedKey, ResolvedProfile};

const MODEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Reads the merged catalogue one access key sees on one profile.
///
/// `access_key` names the key by id; `None` (or an id the profile does not
/// have) reads with the profile's first key.
pub async fn list_models(
    http: &Client,
    profile: &ResolvedProfile,
    access_key: Option<&str>,
) -> Result<ProxyModelCatalog, ProxyError> {
    let key = profile.access_key(access_key);
    let secret = key.and_then(|key| key.secret.as_deref());
    let mut models: Vec<ProxyModel> = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors = Vec::new();
    let base = crate::overrides::root_base(&profile.base_url);

    // The three shapes are independent requests; read them together and
    // merge in a fixed order so the catalogue is deterministic.
    let (openai, claude, gemini) = tokio::join!(
        fetch_openai(http, secret, &base),
        fetch_claude(http, secret, &base),
        fetch_gemini(http, secret, &base),
    );
    for result in [openai, claude, gemini] {
        match result {
            Ok(entries) => merge(&mut models, &mut seen, entries),
            Err(error) => errors.push(error),
        }
    }

    if models.is_empty() {
        let detail = errors
            .first()
            .map(|error| error.to_string())
            .unwrap_or_else(|| "the proxy returned no models".into());
        // A rejected key is the actionable case; do not bury it under a
        // generic upstream error just because a second shape also returned 401.
        let unauthorized = !errors.is_empty()
            && errors
                .iter()
                .all(|error| error.kind == ProxyErrorKind::Unauthorized);
        let error = if unauthorized {
            ProxyError::new(ProxyErrorKind::Unauthorized, named(detail, key))
                .with_hint("Replace the API key on this profile with a key from `access.api-keys`")
        } else {
            ProxyError::new(
                ProxyErrorKind::Upstream,
                format!("could not read any model from the proxy: {detail}"),
            )
            .with_hint(
                "Check the base URL and API key; CLIProxyAPI serves /v1/models, \
                 /v1/models with Anthropic-Version, and /v1beta/models",
            )
        };
        return Err(error);
    }

    let mut aliases_merged = false;
    if let Some(config) = fetch_management_config(http, profile, &base).await {
        let allowlist = secret.and_then(|secret| key_allowlist(&config, secret));
        aliases_merged = merge_aliases(&config, &mut models, &mut seen, allowlist.as_deref());
    }

    models.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(ProxyModelCatalog {
        profile_id: profile.id.clone(),
        access_key: key.map(|key| key.id.clone()),
        models,
        aliases_merged,
        fetched_at: Utc::now(),
    })
}

/// Names the access key in a rejection, by label, when the profile has one.
fn named(detail: String, key: Option<&ResolvedKey>) -> String {
    match key {
        Some(key) => format!("{detail} (access key “{}”)", key.label),
        None => detail,
    }
}

/// The model allowlist the fork's `client-keys` gives `secret`, when it
/// restricts it. `None` means unrestricted: no entry for this key (an
/// upstream `access.api-keys` key, or no `client-keys` at all) or an empty
/// list. Patterns are lower-cased, as the fork stores them.
pub(crate) fn key_allowlist(config: &Value, secret: &str) -> Option<Vec<String>> {
    let secret = secret.trim();
    let entry = config
        .get("client-keys")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| {
            entry.get("key").and_then(Value::as_str).map(str::trim) == Some(secret)
                && !entry
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
        })?;
    let patterns: Vec<String> = entry
        .get("models")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .map(|pattern| pattern.trim().to_lowercase())
        .filter(|pattern| !pattern.is_empty())
        .collect();
    (!patterns.is_empty()).then_some(patterns)
}

/// Whether an allowlist admits `model`, with the fork's matching rules
/// (`internal/clientkeys/policy.go`): case-insensitive globs where `*` is
/// any run and `?` one character, tried against the id as sent, without a
/// trailing `(level)` thinking suffix, without a `models/` prefix, and
/// without a provider prefix.
pub(crate) fn allowlist_admits(patterns: &[String], model: &str) -> bool {
    model_candidates(model).iter().any(|candidate| {
        patterns
            .iter()
            .any(|pattern| pattern_matches(pattern, candidate))
    })
}

fn model_candidates(model: &str) -> Vec<String> {
    let raw = model.trim();
    let mut out: Vec<String> = Vec::new();
    let mut add = |value: &str| {
        let value = value.trim().to_lowercase();
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    };
    if raw.is_empty() {
        return Vec::new();
    }
    add(raw);
    add(strip_thinking_suffix(raw));
    let trimmed = raw.strip_prefix("models/").unwrap_or(raw);
    add(trimmed);
    add(strip_thinking_suffix(trimmed));
    if let Some(index) = trimmed.rfind('/')
        && index + 1 < trimmed.len()
    {
        add(&trimmed[index + 1..]);
        add(strip_thinking_suffix(&trimmed[index + 1..]));
    }
    out
}

fn strip_thinking_suffix(model: &str) -> &str {
    let model = model.trim();
    if model.ends_with(')')
        && let Some(index) = model.rfind('(')
        && index > 0
    {
        return model[..index].trim();
    }
    model
}

fn pattern_matches(pattern: &str, value: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    if pattern == "*" {
        return true;
    }
    if !pattern.contains(['*', '?']) {
        return pattern == value;
    }
    glob(pattern.as_bytes(), value.as_bytes())
}

/// Iterative glob with single-star backtracking, as the fork implements it.
fn glob(pattern: &[u8], value: &[u8]) -> bool {
    let (mut p, mut v) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while v < value.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = v;
            p += 1;
        } else if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == value[v]) {
            p += 1;
            v += 1;
        } else if let Some(position) = star {
            p = position + 1;
            mark += 1;
            v = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

fn merge(
    models: &mut Vec<ProxyModel>,
    seen: &mut BTreeMap<String, usize>,
    entries: Vec<ProxyModel>,
) {
    for entry in entries {
        if let Some(index) = seen.get(&entry.id).copied() {
            let existing = &mut models[index];
            if existing.display_name.is_none() {
                existing.display_name = entry.display_name;
            }
            if existing.context_length.is_none() {
                existing.context_length = entry.context_length;
            }
            if existing.max_output_tokens.is_none() {
                existing.max_output_tokens = entry.max_output_tokens;
            }
            existing.fork_enriched |= entry.fork_enriched;
            continue;
        }
        seen.insert(entry.id.clone(), models.len());
        models.push(entry);
    }
}

async fn fetch_openai(
    http: &Client,
    secret: Option<&str>,
    base: &str,
) -> Result<Vec<ProxyModel>, ProxyError> {
    let response = request(http, &format!("{base}/v1/models"), secret, None).await?;
    ensure_success(response.status(), "the OpenAI model list")?;
    let value: Value = response.json().await.map_err(|error| {
        ProxyError::new(
            ProxyErrorKind::Upstream,
            format!("the OpenAI model list returned invalid JSON: {error}"),
        )
    })?;
    Ok(value
        .get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter_map(|entry| {
                    let id = entry.get("id").and_then(Value::as_str)?;
                    Some(ProxyModel {
                        id: id.to_owned(),
                        display_name: string(entry, &["display_name", "name"]),
                        shape: ProxyModelShape::OpenAi,
                        source: ProxyModelSource::OpenAi,
                        alias_of: None,
                        owned_by: string(entry, &["owned_by"]),
                        context_length: number(entry, &["context_length", "max_context_length"]),
                        max_output_tokens: number(
                            entry,
                            &["max_output_length", "max_completion_tokens"],
                        ),
                        fork_enriched: entry.get("max_output_length").is_some()
                            || entry.get("reasoning_parameters").is_some(),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

async fn fetch_claude(
    http: &Client,
    secret: Option<&str>,
    base: &str,
) -> Result<Vec<ProxyModel>, ProxyError> {
    let response = request(
        http,
        &format!("{base}/v1/models"),
        secret,
        Some(("anthropic-version", "2023-06-01")),
    )
    .await?;
    ensure_success(response.status(), "the Claude model list")?;
    let value: Value = response.json().await.map_err(|error| {
        ProxyError::new(
            ProxyErrorKind::Upstream,
            format!("the Claude model list returned invalid JSON: {error}"),
        )
    })?;
    Ok(value
        .get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter_map(|entry| {
                    let id = entry.get("id").and_then(Value::as_str)?;
                    Some(ProxyModel {
                        id: uncloak_claude_id(id),
                        display_name: string(entry, &["display_name", "name"]),
                        shape: ProxyModelShape::Claude,
                        source: ProxyModelSource::Claude,
                        alias_of: None,
                        owned_by: string(entry, &["owned_by"]),
                        context_length: number(entry, &["max_input_tokens"]),
                        max_output_tokens: number(entry, &["max_tokens"]),
                        fork_enriched: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The prefix a CLIProxyAPI fork puts on every non-Claude id in its Claude
/// model list, so Claude Code accepts them: `claude-fable-5-dd-` and then
/// the real id with its characters reversed (`gpt-4o` is listed as
/// `claude-fable-5-dd-o4-tpg`).
const CLOAKED_CLAUDE_PREFIX: &str = "claude-fable-5-dd-";

/// The real id behind a cloaked Claude-list id, keeping a trailing
/// `(level)` thinking suffix, as the fork's own `ResolveClaudeModelIDPrefix`
/// decodes it. Any other id comes back unchanged.
///
/// The fork routes both spellings to the same model, and the real id is the
/// one the OpenAI list already shows, so decoding folds each cloaked entry
/// into that one instead of listing a reversed duplicate.
fn uncloak_claude_id(id: &str) -> String {
    let (base, suffix) = match id.rfind('(') {
        Some(open) if id.ends_with(')') => id.split_at(open),
        _ => (id, ""),
    };
    match base.strip_prefix(CLOAKED_CLAUDE_PREFIX) {
        Some(encoded) if !encoded.is_empty() => {
            let mut real: String = encoded.chars().rev().collect();
            real.push_str(suffix);
            real
        }
        _ => id.to_owned(),
    }
}

async fn fetch_gemini(
    http: &Client,
    secret: Option<&str>,
    base: &str,
) -> Result<Vec<ProxyModel>, ProxyError> {
    let response = request(http, &format!("{base}/v1beta/models"), secret, None).await?;
    ensure_success(response.status(), "the Gemini model list")?;
    let value: Value = response.json().await.map_err(|error| {
        ProxyError::new(
            ProxyErrorKind::Upstream,
            format!("the Gemini model list returned invalid JSON: {error}"),
        )
    })?;
    Ok(value
        .get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|entry| {
                    let name = entry.get("name").and_then(Value::as_str)?;
                    let id = name.strip_prefix("models/").unwrap_or(name);
                    Some(ProxyModel {
                        id: id.to_owned(),
                        display_name: string(entry, &["displayName"]),
                        shape: ProxyModelShape::Gemini,
                        source: ProxyModelSource::Gemini,
                        alias_of: None,
                        owned_by: None,
                        context_length: number(entry, &["inputTokenLimit"]),
                        max_output_tokens: number(entry, &["outputTokenLimit"]),
                        fork_enriched: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

async fn request(
    http: &Client,
    url: &str,
    secret: Option<&str>,
    header: Option<(&str, &str)>,
) -> Result<reqwest::Response, ProxyError> {
    let mut builder = http.get(url).timeout(MODEL_TIMEOUT);
    if let Some((name, value)) = header {
        builder = builder.header(name, value);
    }
    if let Some(key) = secret {
        builder = builder.header(AUTHORIZATION, bearer(key));
    }
    builder.send().await.map_err(|_| {
        ProxyError::new(
            ProxyErrorKind::Upstream,
            "the proxy model endpoint could not be reached",
        )
        .with_hint("Check that CLIProxyAPI is running and the base URL points at its root")
    })
}

fn ensure_success(status: StatusCode, what: &str) -> Result<(), ProxyError> {
    if status.is_success() {
        return Ok(());
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(ProxyError::new(
            ProxyErrorKind::Unauthorized,
            format!("the proxy rejected the API key for {what}"),
        )
        .with_hint("Replace the API key on this profile with a key from `access.api-keys`"));
    }
    Err(ProxyError::new(
        ProxyErrorKind::Upstream,
        format!("{what} returned HTTP {status}"),
    ))
}

async fn fetch_management_config(
    http: &Client,
    profile: &ResolvedProfile,
    base: &str,
) -> Option<Value> {
    read_management_config(http, profile.management_key.as_deref()?, base).await
}

/// The proxy's management config, from `/v0` or `/v8`, when `key` opens it.
pub(crate) async fn read_management_config(http: &Client, key: &str, base: &str) -> Option<Value> {
    // The older path first; the newer one only when the key was not refused.
    // The proxy locks an address out after five refused tries, so a wrong key
    // is never sent twice for one read.
    match management_config(http, key, &format!("{base}/v0/management/config")).await {
        ConfigRead::Found(value) => Some(value),
        ConfigRead::Refused => None,
        ConfigRead::Missing => {
            match management_config(http, key, &format!("{base}/v8/management/config")).await {
                ConfigRead::Found(value) => Some(value),
                ConfigRead::Refused | ConfigRead::Missing => None,
            }
        }
    }
}

enum ConfigRead {
    Found(Value),
    /// The proxy refused the key.
    Refused,
    Missing,
}

async fn management_config(http: &Client, key: &str, url: &str) -> ConfigRead {
    let Ok(response) = http
        .get(url)
        .timeout(MODEL_TIMEOUT)
        .header(AUTHORIZATION, bearer(key))
        .send()
        .await
    else {
        return ConfigRead::Missing;
    };
    if matches!(
        response.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        return ConfigRead::Refused;
    }
    if !response.status().is_success() {
        return ConfigRead::Missing;
    }
    match response.json::<Value>().await {
        Ok(value) if value.is_object() => ConfigRead::Found(value),
        _ => ConfigRead::Missing,
    }
}

fn merge_aliases(
    config: &Value,
    models: &mut Vec<ProxyModel>,
    seen: &mut BTreeMap<String, usize>,
    allowlist: Option<&[String]>,
) -> bool {
    let mut merged = false;
    // A key restricted to some models must not be offered an alias it
    // would be refused (403 `model_not_allowed`).
    let admits = |id: &str| allowlist.is_none_or(|patterns| allowlist_admits(patterns, id));

    if let Some(channels) = config
        .get("oauth")
        .and_then(|oauth| oauth.get("model-alias"))
        .and_then(Value::as_object)
    {
        for (channel, entries) in channels {
            let Some(entries) = entries.as_array() else {
                continue;
            };
            for entry in entries {
                let Some(name) = entry.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let alias = entry.get("alias").and_then(Value::as_str).unwrap_or(name);
                if !admits(alias) {
                    continue;
                }
                let display = string(entry, &["display-name", "display_name"]);
                let shape = shape_for_channel(channel);
                if upsert_alias(
                    models,
                    seen,
                    alias,
                    name,
                    display,
                    ProxyModelSource::Alias,
                    shape,
                ) {
                    merged = true;
                }
            }
        }
    }

    if let Some(providers) = config.get("openai-compatibility").and_then(Value::as_array) {
        for provider in providers {
            let Some(entries) = provider.get("models").and_then(Value::as_array) else {
                continue;
            };
            for entry in entries {
                let Some(name) = entry.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let alias = entry.get("alias").and_then(Value::as_str).unwrap_or(name);
                if !admits(alias) {
                    continue;
                }
                let display = string(entry, &["display-name", "display_name"]);
                if upsert_alias(
                    models,
                    seen,
                    alias,
                    name,
                    display,
                    ProxyModelSource::Compatibility,
                    ProxyModelShape::OpenAi,
                ) {
                    merged = true;
                }
            }
        }
    }

    if let Some(providers) = config.get("api-keys").and_then(Value::as_object) {
        for (channel, credentials) in providers {
            let Some(credentials) = credentials.as_array() else {
                continue;
            };
            for credential in credentials {
                let Some(entries) = credential.get("models").and_then(Value::as_array) else {
                    continue;
                };
                for entry in entries {
                    let Some(name) = entry.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let alias = entry.get("alias").and_then(Value::as_str).unwrap_or(name);
                    if !admits(alias) {
                        continue;
                    }
                    let display = string(entry, &["display-name", "display_name"]);
                    if upsert_alias(
                        models,
                        seen,
                        alias,
                        name,
                        display,
                        ProxyModelSource::Credential,
                        shape_for_channel(channel),
                    ) {
                        merged = true;
                    }
                }
            }
        }
    }

    merged
}

#[allow(clippy::too_many_arguments)]
fn upsert_alias(
    models: &mut Vec<ProxyModel>,
    seen: &mut BTreeMap<String, usize>,
    id: &str,
    upstream: &str,
    display_name: Option<String>,
    source: ProxyModelSource,
    shape: ProxyModelShape,
) -> bool {
    if let Some(index) = seen.get(id).copied() {
        let existing = &mut models[index];
        if existing.alias_of.is_none() && existing.id != upstream {
            existing.alias_of = Some(upstream.to_owned());
            return true;
        }
        return false;
    }
    seen.insert(id.to_owned(), models.len());
    models.push(ProxyModel {
        id: id.to_owned(),
        display_name,
        shape,
        source,
        alias_of: (id != upstream).then(|| upstream.to_owned()),
        owned_by: None,
        context_length: None,
        max_output_tokens: None,
        fork_enriched: false,
    });
    true
}

fn shape_for_channel(channel: &str) -> ProxyModelShape {
    match channel.to_ascii_lowercase().as_str() {
        "claude" | "vertex" | "aistudio" | "antigravity" => ProxyModelShape::Claude,
        "gemini" | "gemini-interactions" => ProxyModelShape::Gemini,
        _ => ProxyModelShape::OpenAi,
    }
}

fn string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

fn number(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
}

fn bearer(key: &str) -> HeaderValue {
    let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
        .unwrap_or_else(|_| HeaderValue::from_static("Bearer"));
    value.set_sensitive(true);
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_lowercase()).collect()
    }

    #[test]
    fn allowlists_match_like_the_fork() {
        let list = patterns(&["claude-*", "gpt-5.?", "Gemini-2.5-Pro"]);
        assert!(allowlist_admits(&list, "claude-sonnet-4"));
        assert!(allowlist_admits(&list, "CLAUDE-opus"));
        assert!(allowlist_admits(&list, "gpt-5.1"));
        assert!(!allowlist_admits(&list, "gpt-5.10"));
        assert!(allowlist_admits(&list, "gemini-2.5-pro"));
        // Thinking suffix, Gemini prefix and provider prefix are ignored.
        assert!(allowlist_admits(&list, "gpt-5.1(high)"));
        assert!(allowlist_admits(&list, "models/gemini-2.5-pro"));
        assert!(allowlist_admits(&list, "anthropic/claude-haiku"));
        assert!(!allowlist_admits(&list, "deepseek-chat"));
        assert!(!allowlist_admits(&list, ""));
        assert!(allowlist_admits(&patterns(&["*"]), "anything"));
        assert!(allowlist_admits(&patterns(&["*-mini"]), "o4-mini"));
        assert!(!allowlist_admits(&patterns(&["*-mini"]), "o4-mini-high"));
    }

    #[test]
    fn cloaked_claude_ids_decode_to_the_real_model() {
        let cases = [
            ("claude-fable-5-dd-o4-tpg", "gpt-4o"),
            (
                "claude-fable-5-dd-hsalF-3.5-MLG/gro-iaz:fh",
                "hf:zai-org/GLM-5.3-Flash",
            ),
            (
                "claude-fable-5-dd-hsalf-3.5-mlg/og-edocnepo",
                "opencode-go/glm-5.3-flash",
            ),
            ("claude-fable-5-dd-o4-tpg(high)", "gpt-4o(high)"),
            // Real Claude ids, and the bare prefix, are left alone.
            ("claude-sonnet-5", "claude-sonnet-5"),
            ("claude-fable-5", "claude-fable-5"),
            ("claude-fable-5-dd-", "claude-fable-5-dd-"),
        ];
        for (listed, real) in cases {
            assert_eq!(uncloak_claude_id(listed), real, "{listed}");
        }
    }

    #[test]
    fn only_a_restricted_matching_key_has_an_allowlist() {
        let restricted = ["key", "-restricted"].concat();
        let open = ["key", "-open"].concat();
        let off = ["key", "-off"].concat();
        let config = serde_json::json!({
            "client-keys": [
                {"name": "cheap", "key": restricted, "models": ["gpt-*"]},
                {"name": "main", "key": open},
                {"name": "off", "key": off, "models": ["x"], "disabled": true},
            ]
        });
        assert_eq!(
            key_allowlist(&config, &restricted),
            Some(vec!["gpt-*".to_owned()])
        );
        assert_eq!(key_allowlist(&config, &open), None);
        assert_eq!(key_allowlist(&config, &off), None);
        assert_eq!(key_allowlist(&config, "unknown"), None);
        assert_eq!(key_allowlist(&serde_json::json!({}), &open), None);
    }

    #[test]
    fn a_restricted_key_is_not_offered_aliases_it_cannot_use() {
        let config = serde_json::json!({
            "oauth": {"model-alias": {"claude": [
                {"name": "claude-sonnet-4", "alias": "sonnet-fast"},
                {"name": "gpt-5.1", "alias": "gpt-fast"}
            ]}},
            "openai-compatibility": [{"models": [{"name": "deepseek-chat"}]}]
        });
        let allow = patterns(&["gpt-*"]);
        let mut models = Vec::new();
        let mut seen = BTreeMap::new();
        merge_aliases(&config, &mut models, &mut seen, Some(&allow));
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["gpt-fast"]
        );
        let mut models = Vec::new();
        let mut seen = BTreeMap::new();
        merge_aliases(&config, &mut models, &mut seen, None);
        assert_eq!(models.len(), 3);
    }
}
