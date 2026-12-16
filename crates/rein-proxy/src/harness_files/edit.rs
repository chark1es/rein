//! Apply or remove only routing fields. If nothing else changed, restore the
//! exact original bytes (including whitespace and TOML comments).
use super::Route;
use serde_json::{Map, Value, json};
use toml_edit::{DocumentMut, value};

const PROVIDER: &str = "rein-cliproxy";

pub(super) enum File {
    Claude,
    CodexAuth,
    CodexConfig,
    OpenAuth,
    OpenConfig,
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

    pub(super) fn render(
        &self,
        current: Option<&str>,
        original: Option<&str>,
        route: Option<&Route>,
    ) -> Result<Option<String>, ()> {
        if matches!(self, Self::CodexConfig) {
            return codex_config(current, original, route);
        }
        let parse = |text: Option<&str>| {
            serde_json::from_str::<Map<String, Value>>(text.unwrap_or("{}")).map_err(|_| ())
        };
        let mut doc = parse(current.or(original))?;
        let old = parse(original)?;
        let (section, fields): (&[&str], &[&str]) = match self {
            Self::Claude => (
                &["env"],
                &[
                    "ANTHROPIC_AUTH_TOKEN",
                    "ANTHROPIC_API_KEY",
                    "ANTHROPIC_BASE_URL",
                    "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
                ],
            ),
            Self::CodexAuth => (
                &[],
                &["auth_mode", "OPENAI_API_KEY", "tokens", "last_refresh"],
            ),
            Self::OpenAuth => (&[], &[PROVIDER]),
            Self::OpenConfig => (&["providers"], &[PROVIDER]),
            Self::CodexConfig => unreachable!(),
        };
        let mut dest = &mut doc;
        let mut source = Some(&old);
        for key in section {
            dest = dest
                .entry(*key)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or(())?;
            source = source
                .and_then(|object| object.get(*key))
                .and_then(Value::as_object);
        }
        if let Some(route) = route {
            let base = crate::root_base(route.base);
            match self {
                Self::Claude => {
                    dest.remove("ANTHROPIC_API_KEY");
                    dest.insert("ANTHROPIC_AUTH_TOKEN".into(), json!(route.secret));
                    dest.insert("ANTHROPIC_BASE_URL".into(), json!(base));
                    dest.insert(
                        "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY".into(),
                        json!("1"),
                    );
                }
                Self::CodexAuth => {
                    dest.remove("tokens");
                    dest.remove("last_refresh");
                    dest.insert("OPENAI_API_KEY".into(), json!(route.secret));
                    dest.insert("auth_mode".into(), json!("apikey"));
                }
                Self::OpenAuth | Self::OpenConfig => {
                    // Never take over a provider the person already named.
                    if source.is_some_and(|map| map.contains_key(PROVIDER)) {
                        return Err(());
                    }
                    let entry = if matches!(self, Self::OpenAuth) {
                        json!({"type":"api","key":route.secret})
                    } else {
                        // OpenCode 2's standalone server may ignore auth.json.
                        // It reads settings.apiKey on the custom provider.
                        let models: Map<_, _> = route
                            .models
                            .iter()
                            .map(|model| (model.clone(), json!({})))
                            .collect();
                        json!({"name":"CLIProxyAPI","package":"@ai-sdk/openai-compatible",
                            "settings":{"baseURL":crate::openai_base(&base),"apiKey":route.secret},
                            "models":models})
                    };
                    dest.insert(PROVIDER.into(), entry);
                }
                Self::CodexConfig => unreachable!(),
            }
        } else {
            for field in fields {
                if let Some(value) = source.and_then(|obj| obj.get(*field)) {
                    dest.insert((*field).to_owned(), value.clone());
                } else {
                    dest.remove(*field);
                }
            }
            if dest.is_empty()
                && source.is_none()
                && let Some(key) = section.first()
            {
                doc.remove(*key);
            }
            if doc == old {
                return Ok(original.map(str::to_owned));
            }
        }
        Ok(Some(
            serde_json::to_string_pretty(&doc).map_err(|_| ())? + "\n",
        ))
    }
}

fn codex_config(
    current: Option<&str>,
    original: Option<&str>,
    route: Option<&Route>,
) -> Result<Option<String>, ()> {
    let parse = |text: Option<&str>| {
        text.unwrap_or_default()
            .parse::<DocumentMut>()
            .map_err(|_| ())
    };
    let mut doc = parse(current.or(original))?;
    if let Some(route) = route {
        // Built-in OpenAI uses auth.json. A custom env_key would make an
        // unrelated app-server depend on rein's child environment again.
        doc["model_provider"] = value("openai");
        doc["openai_base_url"] = value(crate::openai_base(&crate::root_base(route.base)));
        doc["cli_auth_credentials_store"] = value("file");
    } else {
        let old = parse(original)?;
        for key in [
            "model_provider",
            "openai_base_url",
            "cli_auth_credentials_store",
        ] {
            if let Some(item) = old.get(key) {
                doc[key] = item.clone();
            } else {
                doc.remove(key);
            }
        }
        if doc.to_string() == old.to_string() {
            return Ok(original.map(str::to_owned));
        }
    }
    Ok(Some(doc.to_string()))
}
