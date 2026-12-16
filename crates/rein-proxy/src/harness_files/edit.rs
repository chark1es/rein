//! A route owns only the leaves listed here. Absence is a value too, e.g.
//! the ChatGPT tokens set aside while Codex is using an API key.
use std::collections::BTreeMap;

use super::{Recovery, Route};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, value};

pub(super) type Prints = BTreeMap<String, String>;
const BASE: &str = "/providers/rein-cliproxy/settings/baseURL";
const API_KEY: &str = "/providers/rein-cliproxy/settings/apiKey";
const MODELS: &str = "/providers/rein-cliproxy/models";

pub(super) enum File {
    Claude,
    CodexAuth,
    CodexConfig,
    OpenAuth,
    OpenConfig,
}

pub(super) enum EditError {
    Invalid,
    Changed,
    Jsonc,
}

fn fingerprint(field: Option<&Value>) -> String {
    let Some(field) = field else {
        return "absent".into();
    };
    let mut field = field.clone();
    field.sort_all_objects();
    hex::encode(Sha256::digest(field.to_string()))
}

impl File {
    pub(super) fn error(&self) -> &'static str {
        match self {
            Self::Claude => "cannot read settings.json",
            Self::CodexAuth | Self::OpenAuth => "cannot read auth.json",
            Self::CodexConfig => "cannot read config.toml",
            Self::OpenConfig => "cannot read opencode.json",
        }
    }

    fn json(&self, text: Option<&str>) -> Result<Value, EditError> {
        let text = text.unwrap_or("{}");
        match serde_json::from_str(text) {
            Ok(doc @ Value::Object(_)) => Ok(doc),
            Err(_) if matches!(self, Self::OpenConfig) => Err(EditError::Jsonc),
            _ => Err(EditError::Invalid),
        }
    }

    // Decide once for the whole harness, including both Codex files. Never
    // pair one side of a saved login with an outside edit to the other.
    pub(super) fn conflict(
        &self,
        current: Option<&str>,
        last: &Prints,
    ) -> Result<Option<Recovery>, EditError> {
        use Recovery::{EndpointChanged, SignInChanged};
        if matches!(self, Self::CodexConfig) {
            let doc = parse_config(current)?;
            return Ok(
                if ["model_provider", "openai_base_url"]
                    .iter()
                    .any(|key| !config_matches(&doc, key, last))
                {
                    Some(EndpointChanged)
                } else if !config_matches(&doc, "cli_auth_credentials_store", last) {
                    Some(SignInChanged)
                } else {
                    None
                },
            );
        }
        let doc = self.json(current)?;
        let changed = |key: &str| last.get(key) != Some(&fingerprint(doc.pointer(key)));
        let keys: &[&str] = match self {
            Self::Claude if changed("/env/ANTHROPIC_BASE_URL") => return Ok(Some(EndpointChanged)),
            Self::Claude => &["/env/ANTHROPIC_API_KEY", "/env/ANTHROPIC_AUTH_TOKEN"],
            Self::CodexAuth => &["/tokens", "/OPENAI_API_KEY", "/auth_mode", "/last_refresh"],
            // OpenCode's dedicated provider cannot have a previous sign-in.
            _ => &[],
        };
        Ok(keys.iter().any(|key| changed(key)).then_some(SignInChanged))
    }

    // Other managed settings (e.g. OpenCode models) can block applying a
    // fallback without affecting the safety of the original login.
    pub(super) fn settings_changed(
        &self,
        current: Option<&str>,
        last: &Prints,
    ) -> Result<bool, EditError> {
        if matches!(self, Self::CodexConfig | Self::CodexAuth) {
            return Ok(false); // already checked by conflict
        }
        let doc = self.json(current)?;
        Ok(last
            .iter()
            .any(|(key, saved)| *saved != fingerprint(doc.pointer(key))))
    }

    pub(super) fn render(
        &self,
        current: Option<&str>,
        original: Option<&str>,
        route: Option<&Route>,
        clear_login: bool,
        last: &mut Prints,
    ) -> Result<Option<String>, EditError> {
        let first = last.is_empty();
        if !first && current.is_none() {
            return if route.is_some() {
                Err(EditError::Changed)
            } else {
                Ok(None)
            };
        }
        if matches!(self, Self::CodexConfig) {
            return codex_config(current, original, route, clear_login, last);
        }
        let mut doc = self.json(current)?;
        let old = self.json(original)?;
        let base = route.map(|r| crate::root_base(r.base)).unwrap_or_default();
        let secret = route.map(|r| json!(r.secret));
        // OpenCode 2 reads providers.*.settings even for standalone servers.
        let fields = match self {
            Self::Claude => vec![
                ("/env/ANTHROPIC_API_KEY", None),
                ("/env/ANTHROPIC_AUTH_TOKEN", secret),
                ("/env/ANTHROPIC_BASE_URL", Some(json!(base))),
                (
                    "/env/CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
                    Some(json!("1")),
                ),
            ],
            Self::CodexAuth => vec![
                ("/tokens", None),
                ("/last_refresh", None),
                ("/OPENAI_API_KEY", secret),
                ("/auth_mode", Some(json!("apikey"))),
            ],
            Self::OpenAuth => vec![
                ("/rein-cliproxy/type", Some(json!("api"))),
                ("/rein-cliproxy/key", secret),
            ],
            Self::OpenConfig => {
                let endpoint = json!(crate::openai_base(&base));
                // Unknown is not an empty catalogue. Retain known models only
                // for the same effective endpoint and key.
                let same =
                    doc.pointer(BASE) == Some(&endpoint) && doc.pointer(API_KEY) == secret.as_ref();
                let models = route
                    .and_then(|r| r.models.clone())
                    .map(Value::Object)
                    .or_else(|| {
                        if same {
                            doc.pointer(MODELS).cloned()
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| json!({}));
                vec![
                    ("/providers/rein-cliproxy/name", Some(json!("CLIProxyAPI"))),
                    (
                        "/providers/rein-cliproxy/package",
                        Some(json!("@ai-sdk/openai-compatible")),
                    ),
                    (BASE, Some(endpoint)),
                    (API_KEY, secret),
                    (MODELS, Some(models)),
                ]
            }
            Self::CodexConfig => unreachable!(),
        };
        for (path, routed) in fields {
            let field = doc.pointer(path);
            if !first && last.get(path) != Some(&fingerprint(field)) {
                if route.is_some() {
                    return Err(EditError::Changed);
                }
                continue;
            }
            // Do not take over an existing provider. A shell left by an
            // earlier disable can contain unrelated settings, e.g. timeout.
            if first && matches!(self, Self::OpenAuth | Self::OpenConfig) && field.is_some() {
                return Err(EditError::Changed);
            }
            let next = if route.is_some() {
                routed
            } else if clear_login && path != "/env/CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY" {
                // Changed leaves were skipped above. Clear any remaining
                // proxy fields except the mode of a replacement API key.
                if path == "/auth_mode" && doc["OPENAI_API_KEY"].is_string() {
                    continue;
                }
                None
            } else {
                old.pointer(path).cloned()
            };
            if field != next.as_ref() {
                set_field(&mut doc, Some(&old), &path[1..], next)?;
            }
            last.insert(path.into(), fingerprint(doc.pointer(path)));
        }
        if route.is_none() && doc == old {
            return Ok(original.map(str::to_owned));
        }
        Ok(Some(pretty(current, doc)?))
    }
}

/// Only the model map may change during a view-only catalogue refresh.
pub(super) fn refresh(
    current: &str,
    models: Value,
    last: &mut Prints,
) -> Result<String, EditError> {
    let mut doc = File::OpenConfig.json(Some(current))?;
    for path in [BASE, API_KEY, MODELS] {
        if last.get(path) != Some(&fingerprint(doc.pointer(path))) {
            return Err(EditError::Changed);
        }
    }
    let field = doc.pointer_mut(MODELS).ok_or(EditError::Changed)?;
    *field = models;
    last.insert(MODELS.into(), fingerprint(Some(field)));
    pretty(Some(current), doc)
}

// serde_json's preserve_order feature changes Value throughout the daemon.
// Keep insertion order local to these files, including objects inside arrays.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum Ordered {
    Object(indexmap::IndexMap<String, Self>),
    Array(Vec<Self>),
    Leaf(Value),
}

impl Ordered {
    fn update(&mut self, next: Value) {
        match (self, next) {
            (Self::Object(fields), Value::Object(mut values)) => {
                fields.retain(|key, field| {
                    if let Some(value) = values.remove(key) {
                        field.update(value);
                        true
                    } else {
                        false
                    }
                });
                fields.extend(
                    values
                        .into_iter()
                        .map(|(key, value)| (key, Self::Leaf(value))),
                );
            }
            // Arrays are never routing fields. Keep their complete original
            // contents, including the order of keys within each element.
            (Self::Array(_), Value::Array(_)) => {}
            (field, next) => *field = Self::Leaf(next),
        }
    }
}

fn pretty(current: Option<&str>, doc: Value) -> Result<String, EditError> {
    let mut ordered: Ordered =
        serde_json::from_str(current.unwrap_or("{}")).map_err(|_| EditError::Invalid)?;
    ordered.update(doc);
    Ok(serde_json::to_string_pretty(&ordered).map_err(|_| EditError::Invalid)? + "\n")
}

/// Paths are fixed JSON pointers made of plain object keys. Prune only
/// containers rein created and only when the last setting is gone.
fn set_field(
    doc: &mut Value,
    original: Option<&Value>,
    path: &str,
    next: Option<Value>,
) -> Result<(), EditError> {
    let map = doc.as_object_mut().ok_or(EditError::Invalid)?;
    if let Some((key, rest)) = path.split_once('/') {
        let child = map.entry(key).or_insert_with(|| json!({}));
        let old = original.and_then(|v| v.get(key));
        set_field(child, old, rest, next)?;
        if old.is_none() && child.as_object().is_some_and(|obj| obj.is_empty()) {
            map.remove(key);
        }
    } else if let Some(value) = next {
        map.insert(path.into(), value);
    } else {
        map.remove(path);
    }
    Ok(())
}

fn parse_config(text: Option<&str>) -> Result<DocumentMut, EditError> {
    text.unwrap_or_default()
        .parse()
        .map_err(|_| EditError::Invalid)
}

fn config_matches(doc: &DocumentMut, key: &str, last: &Prints) -> bool {
    doc.get(key)
        .and_then(|item| item.as_str())
        .is_some_and(|text| last.get(key) == Some(&fingerprint(Some(&json!(text)))))
}

fn codex_config(
    current: Option<&str>,
    original: Option<&str>,
    route: Option<&Route>,
    clear_login: bool,
    last: &mut Prints,
) -> Result<Option<String>, EditError> {
    let mut doc = parse_config(current)?;
    let old = parse_config(original)?;
    let first = last.is_empty();
    let base = route
        .map(|r| crate::openai_base(&crate::root_base(r.base)))
        .unwrap_or_default();
    for (key, routed) in [
        ("model_provider", "openai"),
        ("openai_base_url", &base),
        ("cli_auth_credentials_store", "file"),
    ] {
        let current = doc.get(key);
        let matches = config_matches(&doc, key, last);
        if route.is_some() {
            if !first && !matches {
                return Err(EditError::Changed);
            }
            if current.is_some_and(|item| !item.is_str()) {
                return Err(EditError::Invalid);
            }
            if current.and_then(|item| item.as_str()) != Some(routed) {
                let mut replacement = value(routed);
                if let Some(previous) = current.and_then(|item| item.as_value()) {
                    *replacement.as_value_mut().unwrap().decor_mut() = previous.decor().clone();
                }
                doc[key] = replacement;
            }
            last.insert(key.into(), fingerprint(Some(&json!(routed))));
        } else if matches {
            if let Some(item) = old.get(key).filter(|_| !clear_login) {
                doc[key] = item.clone();
            } else {
                doc.remove(key);
            }
        }
    }
    if route.is_none() && doc.to_string() == old.to_string() {
        return Ok(original.map(str::to_owned));
    }
    Ok(Some(doc.to_string()))
}
