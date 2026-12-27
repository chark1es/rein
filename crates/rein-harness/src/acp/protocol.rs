//! ACP wire types and normalisation.
//!
//! Agent Client Protocol (ACP) is JSON-RPC 2.0 over newline-delimited JSON on
//! stdio. This module owns the shapes the client sends and the shapes it
//! accepts, and deliberately keeps every vendor name (`agent_message_chunk`,
//! `tool_call_update`, ...) so another ACP agent can reuse [`crate::acp`]
//! without a second parser.
//!
//! Capability fields are read from the raw JSON rather than a derived struct
//! because the installed Antigravity server answers both `loadSession` and
//! `load_session` in the same object; a serde alias would reject that as a
//! duplicate field. Unknown update kinds and unknown tool kinds are preserved
//! as `Unknown` instead of being dropped silently.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::permissions::AcpPermissions;
use crate::tool_summary::{input_summary, one_line};

/// The ACP protocol revision this client offers.
pub const ACP_PROTOCOL_VERSION: u32 = 1;
/// The JSON-RPC version string used on every frame.
pub const JSONRPC_VERSION: &str = "2.0";

/// The result of the ACP `initialize` handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpServerInfo {
    /// The protocol revision the agent chose, read from its reply.
    pub protocol_version: u32,
    /// The agent's display name.
    pub agent_name: String,
    /// The agent's version string.
    pub agent_version: String,
    /// Negotiated agent capabilities.
    pub capabilities: AgentCapabilities,
    /// Sign-in methods the agent offers.
    pub auth_methods: Vec<AcpAuthMethod>,
    /// The raw reply, for diagnostics.
    pub raw: Value,
}

/// Capabilities the agent advertised in `initialize`.
///
/// Every field is a plain boolean derived from the camelCase or snake_case
/// spelling, whichever the agent uses. `raw` keeps the original object so an
/// adapter can inspect vendor `_meta`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCapabilities {
    /// Whether `session/load` can resume a stored conversation.
    pub load_session: bool,
    /// Whether `session/resume` is advertised.
    pub resume_session: bool,
    /// Whether `session/close` is advertised.
    pub close_session: bool,
    /// Whether `session/list` is advertised.
    pub list_sessions: bool,
    /// Whether prompts accept image blocks.
    pub image: bool,
    /// Whether prompts accept audio blocks.
    pub audio: bool,
    /// Whether embedded resource blocks are accepted.
    pub embedded_context: bool,
    /// Whether `mcpServers` accepts HTTP servers.
    pub http_mcp: bool,
    /// Whether `mcpServers` accepts SSE servers.
    pub sse_mcp: bool,
    /// Whether the agent calls `terminal/*` client methods.
    pub terminal: bool,
    /// The raw capability object.
    pub raw: Value,
}

impl AgentCapabilities {
    /// Parses the `agentCapabilities` object of an initialize reply.
    pub fn from_value(capabilities: &Value) -> Self {
        let prompt = field(capabilities, &["promptCapabilities", "prompt_capabilities"]);
        let mcp = field(capabilities, &["mcpCapabilities", "mcp_capabilities"]);
        let session = field(
            capabilities,
            &["sessionCapabilities", "session_capabilities"],
        );
        let terminal = field(capabilities, &["terminal"]);
        Self {
            // `session/load` and `session/resume` are different methods. An
            // agent that advertises only `resume` cannot answer `load` with a
            // replay: the resume capability must not be read as load support.
            load_session: bool_field(capabilities, &["loadSession", "load_session"])
                || session.is_some_and(|value| field(value, &["load"]).is_some()),
            resume_session: session.is_some_and(|value| field(value, &["resume"]).is_some()),
            close_session: session.is_some_and(|value| field(value, &["close"]).is_some()),
            list_sessions: session.is_some_and(|value| field(value, &["list"]).is_some()),
            image: prompt.is_some_and(|value| bool_field(value, &["image"])),
            audio: prompt.is_some_and(|value| bool_field(value, &["audio"])),
            embedded_context: prompt
                .is_some_and(|value| bool_field(value, &["embeddedContext", "embedded_context"])),
            http_mcp: mcp.is_some_and(|value| capability_present(value, &["http"])),
            sse_mcp: mcp.is_some_and(|value| capability_present(value, &["sse"])),
            terminal: terminal.is_some_and(capability_present_value),
            raw: capabilities.clone(),
        }
    }

    /// Whether a stored conversation can be replayed with `session/load`.
    pub fn supports_load(&self) -> bool {
        self.load_session
    }

    /// Whether a stored conversation can be continued with `session/resume`.
    ///
    /// `session/resume` reattaches to a conversation without replaying its
    /// history, so it is the right call only when the agent advertises it and
    /// does not advertise `session/load`.
    pub fn supports_resume(&self) -> bool {
        self.resume_session
    }

    /// Whether MCP servers can be delivered over HTTP.
    pub fn supports_http_mcp(&self) -> bool {
        self.http_mcp
    }
}

/// One sign-in method from the initialize reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpAuthMethod {
    /// Stable method id (`oauth-personal`, `gemini-api-key`, ...).
    pub id: String,
    /// Human label.
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
}

impl AcpServerInfo {
    /// Parses an `initialize` result.
    pub fn from_value(result: &Value) -> Self {
        let agent_info = field(result, &["agentInfo", "agent_info"]).unwrap_or(&Value::Null);
        Self {
            protocol_version: u64_field(result, &["protocolVersion", "protocol_version"]) as u32,
            agent_name: string_field(agent_info, &["name"]).unwrap_or_default(),
            agent_version: string_field(agent_info, &["version"]).unwrap_or_default(),
            capabilities: AgentCapabilities::from_value(
                field(result, &["agentCapabilities", "agent_capabilities"]).unwrap_or(&Value::Null),
            ),
            auth_methods: field(result, &["authMethods", "auth_methods"])
                .and_then(Value::as_array)
                .map(|methods| methods.iter().map(parse_auth_method).collect())
                .unwrap_or_default(),
            raw: result.clone(),
        }
    }
}

fn parse_auth_method(value: &Value) -> AcpAuthMethod {
    AcpAuthMethod {
        id: string_field(value, &["id"]).unwrap_or_default(),
        name: string_field(value, &["name"]).unwrap_or_default(),
        description: string_field(value, &["description"]),
    }
}

/// A model the agent offers for a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpModel {
    /// Stable model id passed to `session/set_model`.
    pub model_id: String,
    /// Human label.
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
}

/// An execution mode the agent offers for a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpMode {
    /// Stable mode id passed to `session/set_mode`.
    pub id: String,
    /// Human label.
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
}

/// The state returned by `session/new`, `session/load` or `session/resume`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpSessionInfo {
    /// The harness-native session id, used for resume.
    pub session_id: String,
    /// Models the account can use.
    pub models: Vec<AcpModel>,
    /// The model selected when the session opened.
    pub current_model_id: Option<String>,
    /// The `configOptions` id a model selection must use, when the agent
    /// advertises models through the ACP v1 session config instead of
    /// `models.availableModels`.
    pub model_config_id: Option<String>,
    /// Modes the agent can run in.
    pub modes: Vec<AcpMode>,
    /// The mode selected when the session opened.
    pub current_mode_id: Option<String>,
    /// The `configOptions` id a mode selection must use, when the agent
    /// advertises modes through the ACP v1 session config.
    pub mode_config_id: Option<String>,
    /// The `configOptions` id that selects reasoning effort, when the agent
    /// exposes one.
    pub effort_config_id: Option<String>,
    /// Effort values the agent offers, trimmed; empty when it has no effort
    /// control.
    pub efforts: Vec<String>,
    /// The agent's own spelling of each of [`Self::efforts`], index for index,
    /// which is what `session/set_config_option` must send back.
    pub effort_wire_values: Vec<String>,
    /// The effort selected when the session opened.
    pub current_effort: Option<String>,
    /// Select options the agent exposes (model, thought level, mode, ...).
    pub config_options: Value,
    /// The raw reply, for diagnostics.
    pub raw: Value,
    /// The client's sequence number for the frame the option list came from
    /// (the opening reply, a `set_config_option` reply or an update). A list
    /// from an older frame is never applied over it. `0` when unknown.
    pub config_seq: u64,
    /// The client's sequence number for the opening reply. What the agent
    /// announced before it is history. `0` when unknown.
    pub opened_seq: u64,
    /// Whether a legacy `models`/`modes` object wins over `configOptions`,
    /// kept so a later config refresh is read under the same precedence.
    legacy_first: bool,
    /// Where the agent's permission level is, kept for the same reason.
    pub(crate) permissions: AcpPermissions,
}

impl AcpSessionInfo {
    /// Parses a session result, using `fallback_id` when the reply omits it
    /// (`session/load` on some builds returns only models and modes).
    ///
    /// A legacy `models`/`modes` object takes precedence over `configOptions`.
    /// That is Antigravity's shape: it advertises both, and its `models` list
    /// is the complete account catalogue. An adapter that must prefer the v1
    /// `configOptions` calls [`Self::prefer_config_options`].
    pub fn from_value(result: &Value, fallback_id: &str) -> Self {
        Self::parse(result, fallback_id, true, AcpPermissions::Advertised)
    }

    /// Re-reads this reply with the v1 `configOptions` taking precedence.
    ///
    /// A generic agent can advertise both shapes; when it does, the choice it
    /// exposes through `configOptions` is the one `session/set_config_option`
    /// expects, so that is the catalogue and config id to use.
    pub fn prefer_config_options(self) -> Self {
        Self {
            config_seq: self.config_seq,
            opened_seq: self.opened_seq,
            ..Self::parse(&self.raw, &self.session_id, false, self.permissions)
        }
    }

    /// Re-reads this reply with `permissions` as the agent's permission
    /// control: [`Self::modes`] becomes the levels that control offers.
    pub(crate) fn with_permissions(self, permissions: AcpPermissions) -> Self {
        if self.permissions == permissions {
            return self;
        }
        Self {
            config_seq: self.config_seq,
            opened_seq: self.opened_seq,
            ..Self::parse(&self.raw, &self.session_id, self.legacy_first, permissions)
        }
    }

    fn parse(
        result: &Value,
        fallback_id: &str,
        legacy_first: bool,
        permissions: AcpPermissions,
    ) -> Self {
        let models = field(result, &["models"]);
        let modes = field(result, &["modes"]);
        let config_options = field(result, &["configOptions", "config_options"])
            .cloned()
            .unwrap_or(Value::Null);
        let config_array = config_options.as_array();

        // ACP v1 moved model and mode selection into `configOptions`. Many
        // agents still advertise the legacy `models`/`modes` objects too; which
        // one wins is adapter policy, so both are parsed here.
        // An agent can put more than one option in the model category (fx lists
        // its provider first); the one called `model` is the model.
        let model_option = config_array.and_then(|options| {
            let mut selects = options.iter().filter(|option| {
                string_field(option, &["category"]).as_deref() == Some("model")
                    && string_field(option, &["type"]).as_deref() == Some("select")
            });
            selects
                .clone()
                .find(|option| string_field(option, &["id"]).as_deref() == Some("model"))
                .or_else(|| selects.next())
        });
        let mode_option = mode_option(&config_options);
        // Effort moved into the ACP v1 session config under the
        // `thought_level` category. Some agents name the option rather than
        // categorising it, so the id and label are checked too.
        let effort_option = config_array.and_then(|options| {
            options.iter().find(|option| {
                if string_field(option, &["type"]).as_deref() != Some("select") {
                    return false;
                }
                let category = string_field(option, &["category"])
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let id = string_field(option, &["id"])
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let name = string_field(option, &["name"])
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                category == "thought_level"
                    || category == "effort"
                    || id.contains("effort")
                    || id.contains("thought")
                    || name.contains("effort")
                    || name.contains("thinking")
            })
        });

        let mut available_models: Vec<AcpModel> = models
            .and_then(|value| field(value, &["availableModels", "available_models"]))
            .and_then(Value::as_array)
            .map(|models| models.iter().map(parse_model).collect())
            .unwrap_or_default();
        let from_config_models = model_option.map(parse_config_models).unwrap_or_default();
        // The catalogue a selection RPC understands is the one paired with a
        // config id, so choosing `configOptions` means selecting with
        // `session/set_config_option`.
        let use_config_models =
            !from_config_models.is_empty() && (!legacy_first || available_models.is_empty());
        let model_config_id = if use_config_models {
            available_models = from_config_models;
            model_option.and_then(|option| string_field(option, &["id"]))
        } else {
            None
        };
        // The current value comes from the catalogue in use; the other shape is
        // only a fallback for a reply that names an id in one place only.
        let legacy_current_model =
            models.and_then(|value| string_field(value, &["currentModelId", "current_model_id"]));
        let config_current_model = model_option
            .and_then(|option| string_field(option, &["currentValue", "current_value"]));
        let current_model_id = if use_config_models {
            config_current_model.or(legacy_current_model)
        } else {
            legacy_current_model.or(config_current_model)
        };

        let mut available_modes: Vec<AcpMode> = modes
            .and_then(|value| field(value, &["availableModes", "available_modes"]))
            .and_then(Value::as_array)
            .map(|modes| modes.iter().map(parse_mode).collect())
            .unwrap_or_default();
        let from_config_modes = mode_option.map(parse_config_modes).unwrap_or_default();
        let use_config_modes =
            !from_config_modes.is_empty() && (!legacy_first || available_modes.is_empty());
        let mut mode_config_id = if use_config_modes {
            available_modes = from_config_modes;
            mode_option.and_then(|option| string_field(option, &["id"]))
        } else {
            None
        };
        let legacy_current_mode =
            modes.and_then(|value| string_field(value, &["currentModeId", "current_mode_id"]));
        let config_current_mode =
            mode_option.and_then(|option| string_field(option, &["currentValue", "current_value"]));
        let mut current_mode_id = if use_config_modes {
            config_current_mode.or(legacy_current_mode)
        } else {
            legacy_current_mode.or(config_current_mode)
        };
        permissions.normalize(
            &config_options,
            &mut available_modes,
            &mut current_mode_id,
            &mut mode_config_id,
        );

        // Trimmed for display and matching; the agent's exact value is kept to
        // send back.
        let (efforts, effort_wire_values): (Vec<String>, Vec<String>) = effort_option
            .map(|option| {
                config_choices(option)
                    .into_iter()
                    .filter_map(|choice| string_field(choice, &["value"]))
                    .map(|value| (value.trim().to_owned(), value))
                    .filter(|(trimmed, _)| !trimmed.is_empty())
                    .unzip()
            })
            .unwrap_or_default();
        let effort_config_id = effort_option.and_then(|option| string_field(option, &["id"]));
        let current_effort = effort_option
            .and_then(|option| string_field(option, &["currentValue", "current_value"]))
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .or_else(|| (!efforts.is_empty()).then(|| efforts[0].clone()));

        Self {
            session_id: string_field(result, &["sessionId", "session_id"])
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| fallback_id.to_string()),
            models: available_models,
            current_model_id,
            model_config_id,
            modes: available_modes,
            current_mode_id,
            mode_config_id,
            effort_config_id,
            efforts,
            effort_wire_values,
            current_effort,
            config_options,
            raw: result.clone(),
            config_seq: 0,
            opened_seq: 0,
            legacy_first,
            permissions,
        }
    }

    /// The offered level `requested` names (case-insensitively), as the
    /// trimmed level and the agent's exact value to send for it.
    pub fn resolve_effort(&self, requested: &str) -> Option<(String, String)> {
        let requested = requested.trim();
        let index = self
            .efforts
            .iter()
            .position(|level| level.eq_ignore_ascii_case(requested))?;
        let wire = self
            .effort_wire_values
            .get(index)
            .cloned()
            .unwrap_or_else(|| self.efforts[index].clone());
        Some((self.efforts[index].clone(), wire))
    }

    /// Folds the option list from the frame with sequence number `seq`, unless
    /// a list from the same or a newer frame is already applied. Returns
    /// whether it was applied.
    pub fn apply_config_at(&mut self, seq: u64, config: Value) -> bool {
        if seq <= self.config_seq || !config.is_array() {
            return false;
        }
        self.config_seq = seq;
        self.apply_config_options(config);
        true
    }

    /// Folds a fresh `configOptions` list into this session's catalogues.
    ///
    /// ACP v1 agents answer `session/set_config_option`, and announce changes
    /// with a `config_option_update`, with the full updated list: switching
    /// model often changes, adds or removes the thought-level option. The list
    /// is read under the precedence this session was parsed with. A model or
    /// mode catalogue that comes from the legacy objects keeps the selection
    /// rein tracked rather than reverting to the stale opening reply. A value
    /// that is not an array is ignored.
    fn apply_config_options(&mut self, config: Value) {
        if !config.is_array() {
            return;
        }
        let mut raw = match self.raw.clone() {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        raw.remove("config_options");
        raw.insert("configOptions".into(), config);
        // The legacy current ids in the opening reply are stale once rein has
        // switched; the tracked ones are what the session runs now.
        if let Some(current) = &self.current_model_id
            && let Some(Value::Object(models)) = raw.get_mut("models")
        {
            models.remove("current_model_id");
            models.insert("currentModelId".into(), Value::String(current.clone()));
        }
        if let Some(current) = &self.current_mode_id
            && let Some(Value::Object(modes)) = raw.get_mut("modes")
        {
            modes.remove("current_mode_id");
            modes.insert("currentModeId".into(), Value::String(current.clone()));
        }
        let raw = Value::Object(raw);
        let parsed = Self::parse(&raw, &self.session_id, self.legacy_first, self.permissions);
        self.models = parsed.models;
        self.current_model_id = parsed.current_model_id.or(self.current_model_id.take());
        self.model_config_id = parsed.model_config_id;
        self.modes = parsed.modes;
        self.current_mode_id = parsed.current_mode_id.or(self.current_mode_id.take());
        self.mode_config_id = parsed.mode_config_id;
        self.effort_config_id = parsed.effort_config_id;
        self.efforts = parsed.efforts;
        self.effort_wire_values = parsed.effort_wire_values;
        self.current_effort = parsed.current_effort;
        self.config_options = parsed.config_options;
        self.raw = raw;
    }

    /// Finds the model id a requested slug refers to.
    ///
    /// Matches, in order: exact id, case-insensitive id, exact display name,
    /// case-insensitive display name, then a prefix match (`gemini-4-argon`
    /// selecting the same effort suffix as the current model). Returns `None`
    /// when the account does not offer the requested model.
    pub fn resolve_model(&self, requested: &str) -> Option<String> {
        let requested = requested.trim();
        if requested.is_empty() || requested.eq_ignore_ascii_case("default") {
            return self.current_model_id.clone();
        }
        if let Some(model) = self.models.iter().find(|model| model.model_id == requested) {
            return Some(model.model_id.clone());
        }
        if let Some(model) = self
            .models
            .iter()
            .find(|model| model.model_id.eq_ignore_ascii_case(requested))
        {
            return Some(model.model_id.clone());
        }
        if let Some(model) = self.models.iter().find(|model| model.name == requested) {
            return Some(model.model_id.clone());
        }
        if let Some(model) = self
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case(requested))
        {
            return Some(model.model_id.clone());
        }

        let current_suffix = self
            .current_model_id
            .as_deref()
            .and_then(|current| current.strip_prefix(requested))
            .map(str::to_string);
        if let Some(suffix) = current_suffix
            && let Some(model) = self
                .models
                .iter()
                .find(|model| model.model_id.strip_prefix(requested) == Some(suffix.as_str()))
        {
            return Some(model.model_id.clone());
        }
        self.models
            .iter()
            .find(|model| {
                model
                    .model_id
                    .strip_prefix(requested)
                    .is_some_and(|rest| rest.starts_with('-'))
            })
            .map(|model| model.model_id.clone())
    }
}

fn parse_model(value: &Value) -> AcpModel {
    AcpModel {
        model_id: string_field(value, &["modelId", "model_id", "id"]).unwrap_or_default(),
        name: string_field(value, &["name"]).unwrap_or_default(),
        description: string_field(value, &["description"]),
    }
}

fn parse_mode(value: &Value) -> AcpMode {
    AcpMode {
        id: string_field(value, &["id", "modeId", "mode_id"]).unwrap_or_default(),
        name: string_field(value, &["name"]).unwrap_or_default(),
        description: string_field(value, &["description"]),
    }
}

/// Flattens one ACP v1 select option's choices, including grouped choices.
pub(super) fn config_choices(option: &Value) -> Vec<&Value> {
    let mut choices = Vec::new();
    let Some(options) = field(option, &["options"]).and_then(Value::as_array) else {
        return choices;
    };
    for entry in options {
        if field(entry, &["value"]).is_some() {
            choices.push(entry);
        } else if let Some(group) = field(entry, &["options"]).and_then(Value::as_array) {
            choices.extend(
                group
                    .iter()
                    .filter(|item| field(item, &["value"]).is_some()),
            );
        }
    }
    choices
}

fn parse_config_models(option: &Value) -> Vec<AcpModel> {
    config_choices(option)
        .into_iter()
        .map(|choice| AcpModel {
            model_id: string_field(choice, &["value"]).unwrap_or_default(),
            name: string_field(choice, &["name"])
                .or_else(|| string_field(choice, &["value"]))
                .unwrap_or_default(),
            description: string_field(choice, &["description"]),
        })
        .filter(|model| !model.model_id.is_empty())
        .collect()
}

/// The select in a `configOptions` list that holds the session mode.
pub(super) fn mode_option(config: &Value) -> Option<&Value> {
    config.as_array()?.iter().find(|option| {
        string_field(option, &["category"]).as_deref() == Some("mode")
            && string_field(option, &["type"]).as_deref() == Some("select")
    })
}

pub(super) fn parse_config_modes(option: &Value) -> Vec<AcpMode> {
    config_choices(option)
        .into_iter()
        .map(|choice| AcpMode {
            id: string_field(choice, &["value"]).unwrap_or_default(),
            name: string_field(choice, &["name"])
                .or_else(|| string_field(choice, &["value"]))
                .unwrap_or_default(),
            description: string_field(choice, &["description"]),
        })
        .filter(|mode| !mode.id.is_empty())
        .collect()
}

/// A content block in a `session/prompt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptContent {
    /// Plain text.
    Text(String),
    /// A base64 image.
    Image {
        /// Base64-encoded bytes.
        data: String,
        /// Media type (`image/png`).
        mime_type: String,
    },
    /// An embedded resource, usually a small text file.
    Resource {
        /// Resource URI (`file:///...`).
        uri: String,
        /// Optional media type.
        mime_type: Option<String>,
        /// Inline text content.
        text: Option<String>,
        /// Base64 blob content.
        blob: Option<String>,
    },
    /// A reference to a resource the agent reads itself.
    ResourceLink {
        /// Resource URI.
        uri: String,
        /// Human name.
        name: String,
        /// Optional media type.
        mime_type: Option<String>,
        /// Size in bytes, when known.
        size: Option<u64>,
    },
}

impl PromptContent {
    /// A text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }

    /// An image block from already-encoded base64 data.
    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self::Image {
            data: data.into(),
            mime_type: mime_type.into(),
        }
    }

    /// An embedded text resource.
    pub fn resource_text(
        uri: impl Into<String>,
        mime_type: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self::Resource {
            uri: uri.into(),
            mime_type: Some(mime_type.into()),
            text: Some(text.into()),
            blob: None,
        }
    }

    /// A link to a resource that stays on disk.
    pub fn resource_link(
        uri: impl Into<String>,
        name: impl Into<String>,
        mime_type: Option<String>,
        size: Option<u64>,
    ) -> Self {
        Self::ResourceLink {
            uri: uri.into(),
            name: name.into(),
            mime_type,
            size,
        }
    }

    /// Converts the block to its ACP JSON shape.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => json!({"type": "text", "text": text}),
            Self::Image { data, mime_type } => {
                json!({"type": "image", "data": data, "mimeType": mime_type})
            }
            Self::Resource {
                uri,
                mime_type,
                text,
                blob,
            } => {
                let mut resource = json!({"uri": uri});
                if let Some(mime_type) = mime_type {
                    resource["mimeType"] = json!(mime_type);
                }
                if let Some(text) = text {
                    resource["text"] = json!(text);
                }
                if let Some(blob) = blob {
                    resource["blob"] = json!(blob);
                }
                json!({"type": "resource", "resource": resource})
            }
            Self::ResourceLink {
                uri,
                name,
                mime_type,
                size,
            } => {
                let mut link = json!({"type": "resource_link", "uri": uri, "name": name});
                if let Some(mime_type) = mime_type {
                    link["mimeType"] = json!(mime_type);
                }
                if let Some(size) = size {
                    link["size"] = json!(size);
                }
                link
            }
        }
    }
}

/// One content chunk in a `session/update` notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpContentChunk {
    /// The ACP content type (`text`, `image`, `audio`, `resource_link`, ...).
    pub kind: String,
    /// Text extracted from the chunk, when it has any.
    pub text: Option<String>,
    /// Optional media type.
    pub mime_type: Option<String>,
    /// The raw chunk.
    pub raw: Value,
}

/// A tool kind reported by ACP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpToolKind {
    /// Reading a file or listing a directory.
    Read,
    /// Writing or editing a file.
    Edit,
    /// Running a command or build.
    Execute,
    /// Searching the workspace or the web.
    Search,
    /// Fetching a URL.
    Fetch,
    /// Thinking or planning.
    Think,
    /// A vendor kind this client does not know.
    Other(String),
}

impl AcpToolKind {
    /// Parses the ACP `kind` string.
    pub fn parse(value: &str) -> Self {
        match value {
            "read" => Self::Read,
            "edit" => Self::Edit,
            "execute" => Self::Execute,
            "search" => Self::Search,
            "fetch" => Self::Fetch,
            "think" => Self::Think,
            other => Self::Other(other.to_string()),
        }
    }

    /// A short human label for the tool row.
    pub fn label(&self) -> &str {
        match self {
            Self::Read => "Read",
            Self::Edit => "Edit",
            Self::Execute => "Run command",
            Self::Search => "Search",
            Self::Fetch => "Fetch",
            Self::Think => "Think",
            Self::Other(other) => other,
        }
    }
}

/// A tool call status reported by ACP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpToolStatus {
    /// Queued but not started.
    Pending,
    /// Running.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
    /// Cancelled by the user or agent.
    Cancelled,
    /// A vendor status this client does not know.
    Other(String),
}

impl AcpToolStatus {
    /// Parses the ACP `status` string.
    pub fn parse(value: &str) -> Self {
        match value {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" | "canceled" => Self::Cancelled,
            other => Self::Other(other.to_string()),
        }
    }

    /// Whether the status is terminal.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Other(_)
        )
    }
}

/// A file location touched by a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpLocation {
    /// Absolute path.
    pub path: String,
    /// Optional 1-based line.
    pub line: Option<u64>,
}

/// A diff reported by a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpDiff {
    /// File path.
    pub path: Option<String>,
    /// Old text, when supplied.
    pub old_text: Option<String>,
    /// New text.
    pub new_text: String,
}

/// One content item attached to a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolCallContent {
    /// A text result or the command being run.
    Text(String),
    /// A file diff.
    Diff(AcpDiff),
    /// An image (only its media type is retained).
    Image {
        /// Optional media type.
        mime_type: Option<String>,
    },
    /// A resource link.
    ResourceLink {
        /// Resource URI.
        uri: String,
    },
    /// A content item this client does not understand.
    Other,
}

/// A `tool_call` or `tool_call_update` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpToolCall {
    /// Stable tool-call id.
    pub tool_call_id: String,
    /// Human title supplied by the agent.
    pub title: Option<String>,
    /// Tool kind.
    pub kind: AcpToolKind,
    /// Current status.
    pub status: AcpToolStatus,
    /// Content items produced so far.
    pub content: Vec<ToolCallContent>,
    /// Locations the tool touched.
    pub locations: Vec<AcpLocation>,
    /// Raw tool input.
    pub raw_input: Option<Value>,
    /// Raw tool output.
    pub raw_output: Option<Value>,
    /// The raw update.
    pub raw: Value,
}

impl AcpToolCall {
    /// Parses a `tool_call` or `tool_call_update` object.
    pub fn from_value(value: &Value) -> Self {
        Self {
            tool_call_id: string_field(value, &["toolCallId", "tool_call_id"]).unwrap_or_default(),
            title: string_field(value, &["title"]),
            kind: AcpToolKind::parse(
                &string_field(value, &["kind"]).unwrap_or_else(|| "other".into()),
            ),
            status: AcpToolStatus::parse(
                &string_field(value, &["status"]).unwrap_or_else(|| "pending".into()),
            ),
            content: field(value, &["content"])
                .and_then(Value::as_array)
                .map(|items| items.iter().map(parse_tool_content).collect())
                .unwrap_or_default(),
            locations: field(value, &["locations"])
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(parse_location).collect())
                .unwrap_or_default(),
            raw_input: field(value, &["rawInput", "raw_input"]).cloned(),
            raw_output: field(value, &["rawOutput", "raw_output"]).cloned(),
            raw: value.clone(),
        }
    }

    /// A one-line summary suitable for the collapsed tool row.
    pub fn summary(&self) -> String {
        Self::summary_of(
            self.title.as_deref(),
            self.raw_input.as_ref(),
            &self.locations,
        )
    }

    /// The collapsed-row summary for fields that updates have been merged into.
    pub fn summary_of(
        title: Option<&str>,
        raw_input: Option<&Value>,
        locations: &[AcpLocation],
    ) -> String {
        if let Some(title) = title.map(one_line).filter(|title| !title.is_empty()) {
            return title;
        }
        if let Some(input) = raw_input {
            for key in ["command", "path", "file_path", "query", "url", "pattern"] {
                if let Some(text) = input
                    .get(key)
                    .and_then(Value::as_str)
                    .map(one_line)
                    .filter(|text| !text.is_empty())
                {
                    return text;
                }
            }
        }
        if let Some(path) = locations.first() {
            return one_line(&path.path);
        }
        // Words from any other field, never the input's raw JSON.
        raw_input.map(input_summary).unwrap_or_default()
    }

    /// A text preview of the tool output: the `content` items, and the raw
    /// output only when they show nothing. An agent that sends both sends the
    /// same result twice.
    pub fn output_preview(&self) -> Option<String> {
        self.content_preview().or_else(|| self.raw_preview())
    }

    /// A text preview of this frame's `content` items.
    pub fn content_preview(&self) -> Option<String> {
        let mut parts = Vec::new();
        for item in &self.content {
            match item {
                ToolCallContent::Text(text) => parts.push(text.clone()),
                ToolCallContent::Diff(diff) => {
                    let path = diff.path.as_deref().unwrap_or("diff");
                    parts.push(format!("--- {path}\n+++ {path}\n{}", diff.new_text));
                }
                ToolCallContent::Image { .. } => parts.push("[image]".into()),
                ToolCallContent::ResourceLink { uri } => parts.push(uri.clone()),
                ToolCallContent::Other => {}
            }
        }
        preview(&parts.join("\n"))
    }

    /// A text preview of this frame's raw output: what a command printed,
    /// else the output's own text, else its JSON.
    pub fn raw_preview(&self) -> Option<String> {
        let raw = self.raw_output.as_ref()?;
        if let Value::String(text) = raw {
            return preview(text);
        }
        let named = |key: &str| raw.get(key).and_then(Value::as_str);
        let printed: Vec<&str> = [named("stdout"), named("stderr")]
            .into_iter()
            .flatten()
            .collect();
        if !printed.is_empty() {
            let printed: Vec<&str> = printed
                .into_iter()
                .map(str::trim_end)
                .filter(|text| !text.is_empty())
                .collect();
            return preview(&printed.join("\n"));
        }
        if let Some(text) = named("output").or_else(|| named("text")) {
            return preview(text);
        }
        (!raw.is_null())
            .then(|| preview(&raw.to_string()))
            .flatten()
    }

    /// The diffstat of the call's `diff` content, or the match count of a
    /// finished search.
    ///
    /// ACP hands over old and new text for an edit, so the diffstat is exact;
    /// a file that has no old text is a new file and counts as all added.
    pub fn stats(&self) -> Option<rein_protocol::ToolStats> {
        self.diff_stats().or_else(|| {
            (self.kind == AcpToolKind::Search && self.status == AcpToolStatus::Completed)
                .then(|| self.match_stats().unwrap_or(Self::NO_MATCHES))
        })
    }

    /// The diffstat of this frame's `diff` content.
    pub fn diff_stats(&self) -> Option<rein_protocol::ToolStats> {
        let (mut added, mut removed) = (0u32, 0u32);
        let mut diffs = 0usize;
        for item in &self.content {
            if let ToolCallContent::Diff(diff) = item {
                let (a, r) =
                    crate::stats::line_diff(diff.old_text.as_deref().unwrap_or(""), &diff.new_text);
                added = added.saturating_add(a);
                removed = removed.saturating_add(r);
                diffs += 1;
            }
        }
        (diffs > 0).then_some(rein_protocol::ToolStats::Diff { added, removed })
    }

    /// What a finished search that printed nothing found.
    pub(crate) const NO_MATCHES: rein_protocol::ToolStats = rein_protocol::ToolStats::Matches {
        count: 0,
        unit: rein_protocol::MatchUnit::Matches,
    };

    /// The match count this frame's output reads as, for a search; `None`
    /// when the frame carries no text.
    pub fn match_stats(&self) -> Option<rein_protocol::ToolStats> {
        let mut text = self
            .content
            .iter()
            .filter_map(|item| match item {
                ToolCallContent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        // The raw output repeats the content when an agent sends both.
        if text.trim().is_empty()
            && let Some(Value::String(raw)) = self.raw_output.as_ref()
        {
            text.clone_from(raw);
        }
        if text.trim().is_empty() {
            return None;
        }
        crate::stats::derive("search", None, Some(&text), None)
    }

    /// Paths the call touched, including diff targets.
    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .locations
            .iter()
            .map(|location| location.path.clone())
            .collect();
        for item in &self.content {
            if let ToolCallContent::Diff(diff) = item
                && let Some(path) = &diff.path
                && !paths.contains(path)
            {
                paths.push(path.clone());
            }
        }
        paths
    }
}

fn parse_tool_content(value: &Value) -> ToolCallContent {
    let kind = string_field(value, &["type"]).unwrap_or_default();
    match kind.as_str() {
        "diff" => ToolCallContent::Diff(AcpDiff {
            path: string_field(value, &["path", "filePath", "file_path"]),
            old_text: string_field(value, &["oldText", "old_text"]),
            new_text: string_field(value, &["newText", "new_text"]).unwrap_or_default(),
        }),
        "content" => field(value, &["content"])
            .map(parse_tool_content)
            .unwrap_or(ToolCallContent::Other),
        "text" => ToolCallContent::Text(string_field(value, &["text"]).unwrap_or_default()),
        "image" => ToolCallContent::Image {
            mime_type: string_field(value, &["mimeType", "mime_type"]),
        },
        "resource_link" => ToolCallContent::ResourceLink {
            uri: string_field(value, &["uri"]).unwrap_or_default(),
        },
        _ => ToolCallContent::Other,
    }
}

fn parse_location(value: &Value) -> Option<AcpLocation> {
    let path = string_field(value, &["path"])?;
    Some(AcpLocation {
        path,
        line: u64_field(value, &["line"])
            .checked_sub(0)
            .filter(|_| false)
            .or_else(|| {
                field(value, &["line"])
                    .and_then(|line| line.as_u64().or_else(|| line.as_i64().map(|v| v as u64)))
            }),
    })
}

/// One step in an ACP plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanEntry {
    /// Step text.
    pub content: String,
    /// Priority (`high`, `medium`, `low`).
    pub priority: String,
    /// Status (`pending`, `in_progress`, `completed`).
    pub status: String,
}

/// One slash command the agent advertises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpCommand {
    /// Command name.
    pub name: String,
    /// Human description.
    pub description: Option<String>,
    /// What the command takes after its name (`input.hint`).
    pub hint: Option<String>,
}

/// A `session/update` notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpUpdate {
    /// The user's message echoed by the agent.
    UserMessageChunk {
        /// Content chunks.
        content: Vec<AcpContentChunk>,
    },
    /// Streamed assistant text.
    AgentMessageChunk {
        /// Content chunks.
        content: Vec<AcpContentChunk>,
    },
    /// Streamed reasoning text.
    AgentThoughtChunk {
        /// Content chunks.
        content: Vec<AcpContentChunk>,
    },
    /// A tool call started.
    ToolCall {
        /// The tool call.
        tool_call: AcpToolCall,
    },
    /// A tool call changed state.
    ToolCallUpdate {
        /// The tool call delta.
        tool_call: AcpToolCall,
    },
    /// The agent published a plan.
    Plan {
        /// Plan steps.
        entries: Vec<PlanEntry>,
    },
    /// The agent published its slash-command surface.
    AvailableCommands {
        /// Commands.
        commands: Vec<AcpCommand>,
    },
    /// The session title or timestamp changed.
    SessionInfo {
        /// Auto-generated conversation title.
        title: Option<String>,
    },
    /// The execution mode changed.
    CurrentMode {
        /// New mode id.
        mode_id: String,
    },
    /// The agent's select options changed.
    ConfigOptions {
        /// Raw `configOptions` array.
        config: Value,
    },
    /// The agent reported usage for the session.
    Usage {
        /// Usage counters.
        usage: AcpUsage,
        /// How full the context is: `used` tokens of a `size` window, as the
        /// ACP `usage_update` reports them.
        context: Option<AcpContext>,
    },
    /// An update kind this client does not understand.
    Unknown {
        /// The `sessionUpdate` discriminator.
        session_update: String,
        /// The raw update object.
        raw: Value,
    },
}

impl AcpUpdate {
    /// Parses the `update` object from a `session/update` notification.
    pub fn from_value(update: &Value) -> Self {
        let kind = string_field(update, &["sessionUpdate", "session_update"])
            .unwrap_or_else(|| "unknown".into());
        match kind.as_str() {
            "user_message_chunk" => Self::UserMessageChunk {
                content: parse_content_chunks(update),
            },
            "agent_message_chunk" => Self::AgentMessageChunk {
                content: parse_content_chunks(update),
            },
            "agent_thought_chunk" => Self::AgentThoughtChunk {
                content: parse_content_chunks(update),
            },
            "tool_call" => Self::ToolCall {
                tool_call: AcpToolCall::from_value(update),
            },
            "tool_call_update" => Self::ToolCallUpdate {
                tool_call: AcpToolCall::from_value(update),
            },
            "plan" => Self::Plan {
                entries: field(update, &["entries"])
                    .and_then(Value::as_array)
                    .map(|entries| entries.iter().map(parse_plan_entry).collect())
                    .unwrap_or_default(),
            },
            "available_commands_update" => Self::AvailableCommands {
                commands: field(update, &["availableCommands", "available_commands"])
                    .and_then(Value::as_array)
                    .map(|commands| commands.iter().map(parse_command).collect())
                    .unwrap_or_default(),
            },
            "session_info_update" => Self::SessionInfo {
                title: string_field(update, &["title"]),
            },
            "current_mode_update" => Self::CurrentMode {
                mode_id: string_field(update, &["currentModeId", "current_mode_id"])
                    .unwrap_or_default(),
            },
            "config_option_update" => Self::ConfigOptions {
                config: field(update, &["configOptions", "config_options"])
                    .cloned()
                    .unwrap_or(Value::Null),
            },
            "usage_update" => Self::Usage {
                usage: AcpUsage::from_value(update),
                context: AcpContext::from_value(update),
            },
            other => Self::Unknown {
                session_update: other.to_string(),
                raw: update.clone(),
            },
        }
    }

    /// Concatenated text of the chunk variants, if any.
    pub fn text(&self) -> Option<String> {
        let chunks = match self {
            Self::UserMessageChunk { content }
            | Self::AgentMessageChunk { content }
            | Self::AgentThoughtChunk { content } => content,
            _ => return None,
        };
        let text = chunks
            .iter()
            .filter_map(|chunk| chunk.text.as_deref())
            .collect::<Vec<_>>()
            .join("");
        (!text.is_empty()).then_some(text)
    }
}

/// Parses `params` from a `session/update` notification.
pub fn parse_session_update(params: &Value) -> Option<(String, AcpUpdate)> {
    let session_id = string_field(params, &["sessionId", "session_id"])?;
    let update = field(params, &["update"])?;
    Some((session_id, AcpUpdate::from_value(update)))
}

fn parse_content_chunks(update: &Value) -> Vec<AcpContentChunk> {
    let mut chunks = Vec::new();
    if let Some(content) = field(update, &["content"]) {
        chunks.push(parse_content_chunk(content));
    }
    if let Some(array) = field(update, &["content"]).and_then(Value::as_array) {
        chunks = array.iter().map(parse_content_chunk).collect();
    }
    chunks
}

fn parse_content_chunk(content: &Value) -> AcpContentChunk {
    let kind = string_field(content, &["type"]).unwrap_or_default();
    AcpContentChunk {
        kind,
        text: string_field(content, &["text"]),
        mime_type: string_field(content, &["mimeType", "mime_type"]),
        raw: content.clone(),
    }
}

fn parse_plan_entry(value: &Value) -> PlanEntry {
    PlanEntry {
        content: string_field(value, &["content"]).unwrap_or_default(),
        priority: string_field(value, &["priority"]).unwrap_or_default(),
        status: string_field(value, &["status"]).unwrap_or_default(),
    }
}

fn parse_command(value: &Value) -> AcpCommand {
    AcpCommand {
        name: string_field(value, &["name"]).unwrap_or_default(),
        description: string_field(value, &["description"]),
        hint: field(value, &["input"]).and_then(|input| string_field(input, &["hint"])),
    }
}

/// Token counters reported by ACP.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpUsage {
    /// Prompt tokens, excluding cached input.
    pub input_tokens: u64,
    /// Completion tokens.
    pub output_tokens: u64,
    /// Input tokens served from cache.
    pub cached_read_tokens: u64,
    /// Input tokens written to cache.
    pub cached_write_tokens: u64,
    /// Reasoning tokens included in the output.
    pub thought_tokens: u64,
    /// Total tokens, when the agent reports one.
    pub total_tokens: u64,
}

/// The context fill an ACP `usage_update` reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AcpContext {
    /// Tokens the conversation occupies.
    pub used: u64,
    /// The context window, when reported.
    pub size: Option<u64>,
}

impl AcpContext {
    /// Reads `used` and `size`; `None` when the update names no `used` count.
    pub fn from_value(value: &Value) -> Option<Self> {
        let used = value.get("used").and_then(Value::as_u64)?;
        let size = value
            .get("size")
            .and_then(Value::as_u64)
            .filter(|size| *size > 0);
        Some(Self { used, size })
    }
}

impl AcpUsage {
    /// Parses a usage object from a prompt result or usage update.
    pub fn from_value(value: &Value) -> Self {
        let mut usage = Self {
            input_tokens: u64_field(value, &["inputTokens", "input_tokens"]),
            output_tokens: u64_field(value, &["outputTokens", "output_tokens"]),
            cached_read_tokens: u64_field(value, &["cachedReadTokens", "cached_read_tokens"]),
            cached_write_tokens: u64_field(value, &["cachedWriteTokens", "cached_write_tokens"]),
            thought_tokens: u64_field(value, &["thoughtTokens", "thought_tokens"]),
            total_tokens: u64_field(value, &["totalTokens", "total_tokens"]),
        };
        if usage.total_tokens == 0 {
            usage.total_tokens =
                usage.input_tokens + usage.output_tokens + usage.cached_read_tokens;
        }
        usage
    }

    /// Whether the agent reported no counters at all.
    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cached_read_tokens == 0
            && self.cached_write_tokens == 0
            && self.total_tokens == 0
    }
}

/// The result of one `session/prompt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpPromptResult {
    /// The agent's stop reason (`end_turn`, `max_tokens`, `cancelled`, ...).
    pub stop_reason: String,
    /// Usage for the turn.
    pub usage: AcpUsage,
    /// The raw reply.
    pub raw: Value,
}

impl AcpPromptResult {
    /// Parses a `session/prompt` result.
    ///
    /// A missing or non-string `stopReason` becomes an empty string, which is
    /// not a normal completion: the adapter reports it as a failure instead of
    /// guessing that the turn ended.
    pub fn from_value(value: &Value) -> Self {
        Self {
            stop_reason: field(value, &["stopReason", "stop_reason"])
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            usage: field(value, &["usage"])
                .map(AcpUsage::from_value)
                .unwrap_or_default(),
            raw: value.clone(),
        }
    }

    /// Whether the turn ended normally.
    ///
    /// Only `end_turn` is a normal completion. `max_tokens` and
    /// `max_turn_requests` ended the turn early and are reported separately so
    /// the UI never shows a truncated reply as a completed one.
    pub fn completed(&self) -> bool {
        self.stop_reason == "end_turn"
    }

    /// Whether the user cancelled the turn.
    pub fn cancelled(&self) -> bool {
        self.stop_reason == "cancelled"
    }

    /// Whether the reply hit the output token limit.
    pub fn token_limited(&self) -> bool {
        self.stop_reason == "max_tokens"
    }

    /// Whether the turn hit its request limit.
    pub fn turn_limited(&self) -> bool {
        self.stop_reason == "max_turn_requests"
    }
}

/// One selectable answer in a permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpPermissionOption {
    /// Stable option id echoed back in the response.
    pub option_id: String,
    /// Human label.
    pub name: String,
    /// `allow_once`, `allow_always`, `reject_once`, `reject_always`, ...
    pub kind: String,
}

/// A `session/request_permission` request from the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpPermissionRequest {
    /// Session the request belongs to.
    pub session_id: String,
    /// The tool call being approved.
    pub tool_call: Option<AcpToolCall>,
    /// Selectable answers.
    pub options: Vec<AcpPermissionOption>,
    /// The raw params.
    pub raw: Value,
}

impl AcpPermissionRequest {
    /// Parses `session/request_permission` params.
    pub fn from_value(params: &Value) -> Self {
        Self {
            session_id: string_field(params, &["sessionId", "session_id"]).unwrap_or_default(),
            tool_call: field(params, &["toolCall", "tool_call"]).map(AcpToolCall::from_value),
            options: field(params, &["options"])
                .and_then(Value::as_array)
                .map(|options| options.iter().map(parse_permission_option).collect())
                .unwrap_or_default(),
            raw: params.clone(),
        }
    }
}

fn parse_permission_option(value: &Value) -> AcpPermissionOption {
    AcpPermissionOption {
        option_id: string_field(value, &["optionId", "option_id"]).unwrap_or_default(),
        name: string_field(value, &["name"]).unwrap_or_default(),
        kind: string_field(value, &["kind"]).unwrap_or_default(),
    }
}

/// One MCP server passed to `session/new` or `session/load`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpMcpServer {
    /// Streamable HTTP server (the rein hub's normal shape).
    Http {
        /// Entry name.
        name: String,
        /// Endpoint URL.
        url: String,
        /// Extra request headers, usually `Authorization`.
        headers: BTreeMap<String, String>,
    },
    /// A stdio server, used when the agent does not advertise HTTP MCP.
    Stdio {
        /// Entry name.
        name: String,
        /// Executable.
        command: String,
        /// Arguments.
        args: Vec<String>,
        /// Environment variables.
        env: BTreeMap<String, String>,
    },
}

impl AcpMcpServer {
    /// An HTTP entry for the rein hub.
    pub fn hub_http(url: impl Into<String>, token: Option<&str>) -> Self {
        let mut headers = BTreeMap::new();
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            headers.insert("Authorization".to_string(), format!("Bearer {token}"));
        }
        Self::Http {
            name: "rein".into(),
            url: url.into(),
            headers,
        }
    }

    /// A stdio bridge entry for an HTTP hub endpoint.
    ///
    /// ACP's stdio entry cannot point at an HTTP URL, so the documented
    /// fallback is the `mcp-remote` shim:
    /// `npx -y mcp-remote <endpoint>`. Deployments that ship their own bridge
    /// override the command through [`ENV_MCP_STDIO_BRIDGE`].
    pub fn hub_stdio(url: impl Into<String>, command: Option<&str>) -> Self {
        let url = url.into();
        let (command, mut args) = match command.filter(|command| !command.trim().is_empty()) {
            Some(command) => {
                let mut parts = command.split_whitespace();
                let command = parts.next().unwrap_or("npx").to_string();
                (command, parts.map(str::to_string).collect::<Vec<_>>())
            }
            None => ("npx".to_string(), vec!["-y".to_string()]),
        };
        if args.last().map(String::as_str) != Some("mcp-remote") && command == "npx" {
            args.push("mcp-remote".into());
        }
        args.push(url);
        Self::Stdio {
            name: "rein".into(),
            command,
            args,
            env: BTreeMap::new(),
        }
    }

    /// Converts the entry to the ACP `mcpServers` shape.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Http { name, url, headers } => {
                let headers: Vec<Value> = headers
                    .iter()
                    .map(|(name, value)| json!({"name": name, "value": value}))
                    .collect();
                json!({"type": "http", "name": name, "url": url, "headers": headers})
            }
            Self::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let env: Vec<Value> = env
                    .iter()
                    .map(|(name, value)| json!({"name": name, "value": value}))
                    .collect();
                json!({"type": "stdio", "name": name, "command": command, "args": args, "env": env})
            }
        }
    }
}

/// Environment override naming an executable used to bridge an HTTP hub over
/// stdio when an ACP agent does not advertise HTTP MCP support.
pub const ENV_MCP_STDIO_BRIDGE: &str = "REIN_ACP_MCP_STDIO_BRIDGE";

/// Returns the first present field from `value`.
pub(crate) fn field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names
        .iter()
        .find_map(|name| value.get(*name).filter(|field| !field.is_null()))
}

/// Reads a boolean, treating an object/array marker as `true`.
pub(crate) fn bool_field(value: &Value, names: &[&str]) -> bool {
    field(value, names).is_some_and(capability_present_value)
}

fn capability_present(value: &Value, names: &[&str]) -> bool {
    field(value, names).is_some_and(capability_present_value)
}

fn capability_present_value(value: &Value) -> bool {
    match value {
        Value::Bool(present) => *present,
        Value::Null => false,
        Value::Object(map) => !map.is_empty() || true,
        _ => true,
    }
}

/// Reads a string field.
pub(crate) fn string_field(value: &Value, names: &[&str]) -> Option<String> {
    field(value, names).and_then(|field| match field {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    })
}

/// Reads an unsigned integer field.
pub(crate) fn u64_field(value: &Value, names: &[&str]) -> u64 {
    field(value, names)
        .and_then(|field| {
            field
                .as_u64()
                .or_else(|| field.as_i64().map(|number| number.max(0) as u64))
                .or_else(|| {
                    field
                        .as_f64()
                        .filter(|number| *number >= 0.0)
                        .map(|number| number as u64)
                })
                .or_else(|| field.as_str().and_then(|text| text.trim().parse().ok()))
        })
        .unwrap_or(0)
}

/// Trims and bounds a tool output for its row; `None` when it is blank. An
/// update need not say what kind of tool it is for, so each is cut as a
/// command's output.
fn preview(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| crate::command_output::preview(text, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_titleless_call_reads_as_words_not_json() {
        let input = json!({ "delaySeconds": 1200, "prompt": "Check CI\nagain" });
        assert_eq!(
            AcpToolCall::summary_of(None, Some(&input), &[]),
            "Check CI again"
        );
        assert_eq!(
            AcpToolCall::summary_of(None, Some(&json!({ "seconds": 5 })), &[]),
            ""
        );
        assert_eq!(
            AcpToolCall::summary_of(Some("Read  a.rs"), Some(&input), &[]),
            "Read a.rs"
        );
    }

    #[test]
    fn a_usage_update_reports_how_full_the_context_is() {
        let update = json!({"sessionUpdate": "usage_update", "used": 53_000, "size": 200_000});
        match AcpUpdate::from_value(&update) {
            AcpUpdate::Usage { usage, context } => {
                assert!(usage.is_empty());
                assert_eq!(
                    context,
                    Some(AcpContext {
                        used: 53_000,
                        size: Some(200_000)
                    })
                );
            }
            other => panic!("expected usage, got {other:?}"),
        }
        let counters = json!({"sessionUpdate": "usage_update", "inputTokens": 10});
        assert!(matches!(
            AcpUpdate::from_value(&counters),
            AcpUpdate::Usage { context: None, .. }
        ));
    }

    #[test]
    fn capabilities_read_both_spellings_without_duplicate_fields() {
        let capabilities = json!({
            "loadSession": true,
            "load_session": true,
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "sessionCapabilities": {"resume": {}, "close": {}, "load": {}, "list": {}},
            "session_capabilities": {"resume": {}, "close": {}, "load": {}, "list": {}}
        });
        let parsed = AgentCapabilities::from_value(&capabilities);
        assert!(parsed.load_session);
        assert!(parsed.image);
        assert!(!parsed.audio);
        assert!(parsed.embedded_context);
        assert!(parsed.close_session);
        assert!(!parsed.http_mcp);
    }

    #[test]
    fn http_mcp_is_detected_from_the_capability_marker() {
        let capabilities = json!({"mcpCapabilities": {"http": true, "sse": {}}});
        let parsed = AgentCapabilities::from_value(&capabilities);
        assert!(parsed.supports_http_mcp());
        assert!(parsed.sse_mcp);
    }

    #[test]
    fn session_config_options_supply_models_and_modes() {
        let reply = json!({
            "sessionId": "s-1",
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "m2",
                    "options": [
                        {"value": "m1", "name": "One"},
                        {
                            "group": "More",
                            "name": "More",
                            "options": [{"value": "m2", "name": "Two"}]
                        }
                    ]
                },
                {
                    "id": "mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "auto",
                    "options": [{"value": "default", "name": "Default"}, {"value": "auto"}]
                }
            ]
        });
        let info = AcpSessionInfo::from_value(&reply, "fallback");
        assert_eq!(info.session_id, "s-1");
        assert_eq!(info.model_config_id.as_deref(), Some("model"));
        assert_eq!(info.current_model_id.as_deref(), Some("m2"));
        assert_eq!(
            info.models
                .iter()
                .map(|model| (model.model_id.as_str(), model.name.as_str()))
                .collect::<Vec<_>>(),
            vec![("m1", "One"), ("m2", "Two")]
        );
        assert_eq!(info.mode_config_id.as_deref(), Some("mode"));
        assert_eq!(info.current_mode_id.as_deref(), Some("auto"));
        assert_eq!(
            info.modes
                .iter()
                .map(|mode| (mode.id.as_str(), mode.name.as_str()))
                .collect::<Vec<_>>(),
            vec![("default", "Default"), ("auto", "auto")]
        );
    }

    #[test]
    fn a_resume_only_agent_is_not_read_as_load_support() {
        let capabilities = json!({"sessionCapabilities": {"resume": {}}});
        let parsed = AgentCapabilities::from_value(&capabilities);
        assert!(!parsed.load_session, "resume is not load");
        assert!(!parsed.supports_load());
        assert!(parsed.supports_resume());

        let load_only = json!({"sessionCapabilities": {"load": {}}});
        let parsed = AgentCapabilities::from_value(&load_only);
        assert!(parsed.supports_load());
        assert!(!parsed.supports_resume());
    }

    #[test]
    fn the_config_catalogue_can_win_over_the_legacy_one() {
        let reply = json!({
            "sessionId": "s-1",
            "models": {
                "availableModels": [{"modelId": "legacy", "name": "Legacy"}],
                "currentModelId": "legacy"
            },
            "modes": {"availableModes": [{"id": "old-mode", "name": "Old"}]},
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "m1",
                    "options": [{"value": "m1", "name": "One"}]
                },
                {
                    "id": "mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "new-mode",
                    "options": [{"value": "new-mode", "name": "New"}]
                }
            ]
        });

        // Antigravity's shape: the legacy catalogue wins and no config id is
        // used, so a selection goes through `session/set_model`.
        let legacy = AcpSessionInfo::from_value(&reply, "fallback");
        assert_eq!(legacy.models[0].model_id, "legacy");
        assert!(legacy.model_config_id.is_none());
        assert_eq!(legacy.modes[0].id, "old-mode");
        assert!(legacy.mode_config_id.is_none());

        // A generic agent's shape: `configOptions` wins and the config ids
        // make the selection go through `session/set_config_option`.
        let v1 = AcpSessionInfo::from_value(&reply, "fallback").prefer_config_options();
        assert_eq!(v1.models[0].model_id, "m1");
        assert_eq!(v1.model_config_id.as_deref(), Some("model"));
        assert_eq!(v1.current_model_id.as_deref(), Some("m1"));
        assert_eq!(v1.modes[0].id, "new-mode");
        assert_eq!(v1.mode_config_id.as_deref(), Some("mode"));
        assert_eq!(v1.current_mode_id.as_deref(), Some("new-mode"));
    }

    #[test]
    fn model_resolution_handles_base_names_and_effort_suffixes() {
        let info = AcpSessionInfo {
            models: vec![
                AcpModel {
                    model_id: "gemini-4-argon-medium".into(),
                    name: "Gemini 4 Argon (Medium)".into(),
                    description: None,
                },
                AcpModel {
                    model_id: "gemini-4-argon-high".into(),
                    name: "Gemini 4 Argon (High)".into(),
                    description: None,
                },
            ],
            current_model_id: Some("gemini-4-argon-medium".into()),
            ..AcpSessionInfo::default()
        };
        assert_eq!(
            info.resolve_model("gemini-4-argon-high").as_deref(),
            Some("gemini-4-argon-high")
        );
        assert_eq!(
            info.resolve_model("Gemini 4 Argon (High)").as_deref(),
            Some("gemini-4-argon-high")
        );
        assert_eq!(
            info.resolve_model("gemini-4-argon").as_deref(),
            Some("gemini-4-argon-medium")
        );
        assert_eq!(info.resolve_model("nope"), None);
    }

    #[test]
    fn prompt_blocks_serialize_to_acp_shapes() {
        let text = PromptContent::text("hello").to_json();
        assert_eq!(text["type"], "text");
        assert_eq!(text["text"], "hello");
        let image = PromptContent::image("aGVsbG8=", "image/png").to_json();
        assert_eq!(image["type"], "image");
        assert_eq!(image["mimeType"], "image/png");
        let resource = PromptContent::resource_text("file:///a.txt", "text/plain", "hi").to_json();
        assert_eq!(resource["type"], "resource");
        assert_eq!(resource["resource"]["text"], "hi");
        let link = PromptContent::resource_link("file:///a.bin", "a.bin", None, Some(3)).to_json();
        assert_eq!(link["type"], "resource_link");
        assert_eq!(link["size"], 3);
    }

    #[test]
    fn only_end_turn_is_a_normal_completion() {
        let end = AcpPromptResult::from_value(&json!({"stopReason": "end_turn"}));
        assert!(end.completed());
        assert!(!end.token_limited());
        assert!(!end.turn_limited());

        let tokens = AcpPromptResult::from_value(&json!({"stopReason": "max_tokens"}));
        assert!(!tokens.completed());
        assert!(tokens.token_limited());

        let requests = AcpPromptResult::from_value(&json!({"stopReason": "max_turn_requests"}));
        assert!(!requests.completed());
        assert!(requests.turn_limited());

        let refused = AcpPromptResult::from_value(&json!({"stopReason": "refusal"}));
        assert!(!refused.completed());
        assert!(!refused.cancelled());
        assert!(!refused.token_limited());
    }

    #[test]
    fn a_missing_or_non_string_stop_reason_is_not_a_completion() {
        for result in [
            json!({}),
            json!({"stopReason": 3}),
            json!({"stopReason": null}),
        ] {
            let parsed = AcpPromptResult::from_value(&result);
            assert_eq!(parsed.stop_reason, "", "{result}");
            assert!(
                !parsed.completed(),
                "a turn without a stop reason must not count as completed: {result}"
            );
            assert!(!parsed.cancelled());
            assert!(!parsed.token_limited());
            assert!(!parsed.turn_limited());
        }
    }

    #[test]
    fn tool_updates_keep_locations_and_diffs() {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "title": "Edit src/lib.rs",
            "kind": "edit",
            "status": "completed",
            "locations": [{"path": "/w/src/lib.rs", "line": 4}],
            "content": [
                {"type": "content", "content": {"type": "text", "text": "done"}},
                {"type": "diff", "path": "/w/src/lib.rs", "oldText": "a", "newText": "b"}
            ]
        });
        let parsed = AcpToolCall::from_value(&update);
        assert_eq!(parsed.tool_call_id, "tc-1");
        assert_eq!(parsed.kind, AcpToolKind::Edit);
        assert_eq!(parsed.status, AcpToolStatus::Completed);
        assert_eq!(parsed.paths(), vec!["/w/src/lib.rs".to_string()]);
        let preview = parsed.output_preview().expect("output");
        assert!(preview.contains("done"));
        assert!(preview.contains("+++ /w/src/lib.rs"));
    }

    #[test]
    fn raw_output_is_a_fallback_and_reads_as_text() {
        let output = |update: Value| AcpToolCall::from_value(&update).output_preview();
        let content = json!([{"type": "content", "content": {"type": "text", "text": "ok"}}]);
        assert_eq!(
            output(json!({"content": content, "rawOutput": {"exitCode": 0, "stdout": "ok"}}))
                .as_deref(),
            Some("ok"),
            "the same result is shown once"
        );
        assert_eq!(
            output(json!({"rawOutput": {"exitCode": 1, "stdout": "one\n", "stderr": "two\n"}}))
                .as_deref(),
            Some("one\ntwo")
        );
        assert_eq!(
            output(json!({"rawOutput": {"exitCode": 0, "stdout": "", "stderr": ""}})),
            None
        );
        assert_eq!(
            output(json!({"rawOutput": {"output": "text", "exit_code": 0}})).as_deref(),
            Some("text")
        );
        assert_eq!(
            output(json!({"rawOutput": {"rows": 3}})).as_deref(),
            Some(r#"{"rows":3}"#)
        );
        assert_eq!(output(json!({"rawOutput": null})), None);
    }

    #[test]
    fn unknown_updates_are_preserved() {
        let update = json!({"sessionUpdate": "future_kind", "x": 1});
        match AcpUpdate::from_value(&update) {
            AcpUpdate::Unknown {
                session_update,
                raw,
            } => {
                assert_eq!(session_update, "future_kind");
                assert_eq!(raw["x"], 1);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_thought_level_config_option_is_the_effort_control() {
        let result = json!({
            "sessionId": "s-1",
            "configOptions": [
                {
                    "id": "reasoning_effort",
                    "name": "Reasoning effort",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "high",
                    "options": [
                        {"value": " low ", "name": "Low"},
                        {"value": "high", "name": "High"},
                        {"value": "  ", "name": "Blank"}
                    ]
                }
            ]
        });
        let info = AcpSessionInfo::from_value(&result, "");
        assert_eq!(info.effort_config_id.as_deref(), Some("reasoning_effort"));
        // Values are trimmed and a blank one is dropped.
        assert_eq!(info.efforts, vec!["low", "high"]);
        assert_eq!(info.current_effort.as_deref(), Some("high"));
    }

    #[test]
    fn a_config_refresh_replaces_the_levels_and_ignores_a_non_array() {
        let opening = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "thought",
                "category": "thought_level",
                "type": "select",
                "currentValue": "low",
                "options": [{"value": "low"}, {"value": "high"}]
            }]
        });
        let mut info = AcpSessionInfo::from_value(&opening, "");
        info.apply_config_options(json!({"not": "a list"}));
        assert_eq!(info.efforts, vec!["low", "high"], "a non-array is ignored");

        // The agent dropped its thought-level option entirely.
        info.apply_config_options(json!([]));
        assert!(info.efforts.is_empty());
        assert_eq!(info.effort_config_id, None);
        assert_eq!(info.session_id, "s-1");
    }

    #[test]
    fn an_agent_without_a_thought_level_option_has_no_effort_control() {
        let result = json!({"sessionId": "s-1", "configOptions": []});
        let info = AcpSessionInfo::from_value(&result, "");
        assert_eq!(info.effort_config_id, None);
        assert!(info.efforts.is_empty());
    }
}
