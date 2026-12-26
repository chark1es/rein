//! The `rein__device_*` tools for the agents rein runs (ADR-153).
//!
//! An agent lists this computer's devices, starts one, looks at it and drives
//! it with taps, swipes, text and keys. The tools are listed only while Settings → Labs →
//! **Devices** and **Agents can use devices** are both on, the harness's
//! rein-tools switch is on, and the session belongs to a thread on this
//! computer: the devices an agent reaches are the ones beside its own thread,
//! never another computer's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use rein_mcp::provider::{ToolCallContext, ToolError, ToolProvider};
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDefinition};
use rein_protocol::{DeviceInput, DeviceKey, DeviceState, HostId, ProtoError, ThreadId};
use serde_json::{Value, json};

use super::{DeviceService, InputOrigin};
use crate::mcp_server::AgentToolSettingsStore;

/// Every device tool.
pub const TOOL_NAMES: &[&str] = &[
    "device_list",
    "device_start",
    "device_screenshot",
    "device_tap",
    "device_swipe",
    "device_type",
    "device_press",
];

/// The keys `device_press` sends, by the names it takes.
const KEYS: &[(&str, DeviceKey)] = &[
    ("back", DeviceKey::Back),
    ("home", DeviceKey::Home),
    ("recents", DeviceKey::Recents),
    ("enter", DeviceKey::Enter),
    ("backspace", DeviceKey::Delete),
];

fn definition(name: &str, description: &str, schema: Value, read_only: bool) -> ToolDefinition {
    let mut tool = ToolDefinition::new(name, Some(description.into()), schema);
    tool.annotations = Some(ToolAnnotations {
        read_only_hint: Some(read_only),
        destructive_hint: Some(false),
        ..ToolAnnotations::default()
    });
    tool
}

fn device_id_schema() -> Value {
    json!({"type": "string", "minLength": 1, "description": "The id device_list gives."})
}

fn definitions() -> Vec<ToolDefinition> {
    vec![
        definition(
            "device_list",
            "List the Android emulators, Android phones and iOS Simulators on this computer, with their ids and whether they are running. The person may be watching them in the Device panel.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            true,
        ),
        definition(
            "device_start",
            "Start an Android emulator or iOS Simulator that is off, and wait until it has booted (up to three minutes). Returns the id to use from then on: an emulator listed as avd:<name> gets a new one, like emulator-5554. One that already runs is left as it is.",
            json!({
                "type": "object",
                "properties": {"device_id": device_id_schema()},
                "required": ["device_id"],
                "additionalProperties": false
            }),
            false,
        ),
        definition(
            "device_screenshot",
            "Look at a running device's screen. Returns the screen as an image and its size in pixels; device_tap and device_swipe take positions in that image's pixels.",
            json!({
                "type": "object",
                "properties": {"device_id": device_id_schema()},
                "required": ["device_id"],
                "additionalProperties": false
            }),
            true,
        ),
        definition(
            "device_tap",
            "Tap a running Android device at a position in the pixels of your latest device_screenshot of it.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "x": {"type": "number", "minimum": 0},
                    "y": {"type": "number", "minimum": 0}
                },
                "required": ["device_id", "x", "y"],
                "additionalProperties": false
            }),
            false,
        ),
        definition(
            "device_swipe",
            "Drag on a running Android device from one position to another, in the pixels of your latest device_screenshot of it. Swipe up to scroll down.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "from_x": {"type": "number", "minimum": 0},
                    "from_y": {"type": "number", "minimum": 0},
                    "to_x": {"type": "number", "minimum": 0},
                    "to_y": {"type": "number", "minimum": 0},
                    "duration_ms": {"type": "integer", "minimum": 50, "maximum": 5000, "default": 300}
                },
                "required": ["device_id", "from_x", "from_y", "to_x", "to_y"],
                "additionalProperties": false
            }),
            false,
        ),
        definition(
            "device_type",
            "Type text into the focused field of a running Android device: plain ASCII, new lines press Enter. Set submit to press Enter after it.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "text": {"type": "string", "maxLength": rein_protocol::DEVICE_TEXT_MAX},
                    "submit": {"type": "boolean", "default": false}
                },
                "required": ["device_id", "text"],
                "additionalProperties": false
            }),
            false,
        ),
        definition(
            "device_press",
            "Press a key on a running Android device: back, home, recents (the recent apps), enter or backspace.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "key": {"type": "string", "enum": KEYS.iter().map(|(name, _)| *name).collect::<Vec<_>>()}
                },
                "required": ["device_id", "key"],
                "additionalProperties": false
            }),
            false,
        ),
    ]
}

/// The device tool set.
pub struct DeviceToolsProvider {
    service: Arc<DeviceService>,
    settings: Arc<AgentToolSettingsStore>,
    host: HostId,
    /// The size of each thread's newest screenshot of each device, which
    /// that thread's taps are measured against: another agent's screenshot
    /// says nothing about what this one saw.
    shots: Mutex<HashMap<(ThreadId, String), (u32, u32)>>,
}

impl DeviceToolsProvider {
    /// Builds the provider.
    pub fn new(
        service: Arc<DeviceService>,
        settings: Arc<AgentToolSettingsStore>,
        host: HostId,
    ) -> Self {
        Self {
            service,
            settings,
            host,
            shots: Mutex::new(HashMap::new()),
        }
    }

    /// Why this session may not use the tools, if it may not.
    fn refusal(&self, scope: &McpScope) -> Option<&'static str> {
        if scope.machine != self.host {
            Some("device tools act on the computer the thread runs on, and this is another one")
        } else if scope.thread_id.is_none() {
            Some("device tools act for a thread, and this session has none")
        } else if !self.service.agent_tools_enabled() {
            Some(
                "agents can't use devices on this computer; the person can turn it on in Settings → Labs",
            )
        } else if !self.settings.is_enabled(scope.harness) {
            Some("rein's tools are turned off for this agent")
        } else {
            None
        }
    }

    fn fraction(
        &self,
        thread: &ThreadId,
        device: &str,
        x: f64,
        y: f64,
    ) -> Result<(f64, f64), ToolError> {
        let shots = self.shots.lock().unwrap_or_else(|p| p.into_inner());
        let key = (thread.clone(), device.to_owned());
        let (width, height) = shots.get(&key).copied().ok_or_else(|| {
            ToolError::tool("take a device_screenshot of this device first; positions are measured in its pixels")
        })?;
        let fx = x / f64::from(width.saturating_sub(1).max(1));
        let fy = y / f64::from(height.saturating_sub(1).max(1));
        if !(0.0..=1.0).contains(&fx) || !(0.0..=1.0).contains(&fy) {
            return Err(ToolError::invalid(format!(
                "({x}, {y}) is outside the {width}×{height} screenshot"
            )));
        }
        Ok((fx, fy))
    }
}

fn proto_error(error: ProtoError) -> ToolError {
    ToolError::tool(match error.hint.as_deref() {
        Some(hint) if !hint.is_empty() => format!("{}. {hint}.", error.message),
        _ => error.message,
    })
}

fn string<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::invalid(format!("`{key}` is required")))
}

fn number(arguments: &Value, key: &str) -> Result<f64, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .ok_or_else(|| ToolError::invalid(format!("`{key}` must be a number")))
}

#[async_trait]
impl ToolProvider for DeviceToolsProvider {
    fn namespace(&self) -> &str {
        rein_mcp::HUB_SERVER_NAME
    }

    async fn list_tools(&self, scope: &McpScope) -> Vec<ToolDefinition> {
        if self.refusal(scope).is_some() {
            return Vec::new();
        }
        definitions()
    }

    async fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, ToolError> {
        if !TOOL_NAMES.contains(&tool) {
            return Err(ToolError::protocol(
                rein_mcp::jsonrpc::METHOD_NOT_FOUND,
                format!("rein has no tool named `{tool}`"),
            ));
        }
        if let Some(reason) = self.refusal(&context.scope) {
            return Err(ToolError::tool(reason));
        }
        let Some(thread) = context.scope.thread_id.as_ref() else {
            return Err(ToolError::tool(
                "device tools act for a thread, and this session has none",
            ));
        };
        match tool {
            "device_list" => {
                let listing = self.service.list().await;
                // The listing can take seconds: agent access may have gone.
                if let Some(reason) = self.refusal(&context.scope) {
                    return Err(ToolError::tool(reason));
                }
                let mut lines: Vec<String> = listing
                    .devices
                    .iter()
                    .map(|device| {
                        let state = match device.state {
                            DeviceState::Running => "running",
                            DeviceState::Booting => "starting",
                            DeviceState::Off => "off",
                            DeviceState::Unauthorized => "waiting for USB debugging approval",
                            DeviceState::Offline => "offline",
                        };
                        let input = if device.accepts_input {
                            ""
                        } else {
                            ", view only"
                        };
                        format!("{} — {} ({state}{input})", device.id, device.name)
                    })
                    .collect();
                if lines.is_empty() {
                    lines.push("No devices are running or available on this computer.".into());
                }
                lines.extend(listing.problems.iter().map(|p| format!("Problem: {p}")));
                Ok(CallToolResult {
                    content: vec![Content::text(lines.join("\n"))],
                    structured_content: Some(json!({ "devices": listing.devices })),
                    is_error: false,
                    meta: None,
                })
            }
            "device_start" => {
                let device = string(&arguments, "device_id")?;
                let running = tokio::select! {
                    running = self.service.start_and_wait(device, InputOrigin::Agent) => {
                        running.map_err(proto_error)?
                    }
                    () = context.cancel.cancelled() => return Err(ToolError::cancelled()),
                };
                Ok(CallToolResult::text(format!(
                    "{} ({}) is running.",
                    running.id, running.name
                )))
            }
            "device_screenshot" => {
                let device = string(&arguments, "device_id")?;
                let still = self.service.screenshot(device).await.map_err(proto_error)?;
                self.shots.lock().unwrap_or_else(|p| p.into_inner()).insert(
                    (thread.clone(), device.to_owned()),
                    (still.width, still.height),
                );
                Ok(CallToolResult {
                    content: vec![
                        Content::Image {
                            data: base64::engine::general_purpose::STANDARD.encode(&still.jpeg),
                            mime_type: "image/jpeg".into(),
                        },
                        Content::text(format!(
                            "{}×{} pixels. Positions for device_tap and device_swipe are in these pixels.",
                            still.width, still.height
                        )),
                    ],
                    structured_content: None,
                    is_error: false,
                    meta: None,
                })
            }
            "device_tap" => {
                let device = string(&arguments, "device_id")?;
                let (x, y) = self.fraction(
                    thread,
                    device,
                    number(&arguments, "x")?,
                    number(&arguments, "y")?,
                )?;
                self.service
                    .input(device, DeviceInput::Tap { x, y }, InputOrigin::Agent)
                    .await
                    .map_err(proto_error)?;
                Ok(CallToolResult::text("Tapped."))
            }
            "device_swipe" => {
                let device = string(&arguments, "device_id")?;
                let (from_x, from_y) = self.fraction(
                    thread,
                    device,
                    number(&arguments, "from_x")?,
                    number(&arguments, "from_y")?,
                )?;
                let (to_x, to_y) = self.fraction(
                    thread,
                    device,
                    number(&arguments, "to_x")?,
                    number(&arguments, "to_y")?,
                )?;
                let duration_ms = arguments
                    .get("duration_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(300)
                    .min(u64::from(u32::MAX)) as u32;
                self.service
                    .input(
                        device,
                        DeviceInput::Swipe {
                            from_x,
                            from_y,
                            to_x,
                            to_y,
                            duration_ms,
                        },
                        InputOrigin::Agent,
                    )
                    .await
                    .map_err(proto_error)?;
                Ok(CallToolResult::text("Swiped."))
            }
            "device_type" => {
                let device = string(&arguments, "device_id")?;
                let text = arguments
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::invalid("`text` is required"))?;
                if !text.is_empty() {
                    self.service
                        .input(
                            device,
                            DeviceInput::Text { text: text.into() },
                            InputOrigin::Agent,
                        )
                        .await
                        .map_err(proto_error)?;
                }
                if arguments.get("submit").and_then(Value::as_bool) == Some(true) {
                    self.service
                        .input(
                            device,
                            DeviceInput::Key {
                                key: DeviceKey::Enter,
                            },
                            InputOrigin::Agent,
                        )
                        .await
                        .map_err(proto_error)?;
                }
                Ok(CallToolResult::text("Typed."))
            }
            "device_press" => {
                let device = string(&arguments, "device_id")?;
                let name = string(&arguments, "key")?;
                let key = KEYS
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, key)| *key)
                    .ok_or_else(|| {
                        ToolError::invalid("`key` must be back, home, recents, enter or backspace")
                    })?;
                self.service
                    .input(device, DeviceInput::Key { key }, InputOrigin::Agent)
                    .await
                    .map_err(proto_error)?;
                Ok(CallToolResult::text("Pressed."))
            }
            _ => unreachable!("checked against TOOL_NAMES"),
        }
    }
}
