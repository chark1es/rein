//! The `rein__device_*` tools for the agents rein runs (ADR-153).
//!
//! An agent lists the devices of this computer and of the device hosts a
//! person added to it, opens one in its thread's Device tab, looks at it and
//! drives it: with taps, swipes and text, or with the command `device_open`
//! gives it. The tools are listed only while Settings → Labs → **Devices** and
//! **Agents can use devices** are both on, the harness's rein-tools switch is
//! on, and the session belongs to a thread on this computer. An agent cannot
//! add a device host, and closes only what its own thread opened.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use rein_mcp::provider::{ToolCallContext, ToolError, ToolProvider};
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDefinition};
use rein_protocol::{
    DeviceHostState, DeviceInput, DeviceKey, DevicePlatform, DeviceState, HostId, ProtoError,
    ThreadId,
};
use serde_json::{Value, json};

use super::{
    DeviceService, InputOrigin, LOCAL_HOST, OpenOutcome, agent_cli, full_id, providers, split_id,
};
use crate::mcp_server::AgentToolSettingsStore;

/// How long `device_list` waits for the device hosts.
const LIST_WAIT: Duration = Duration::from_secs(12);
/// How long `device_open` waits for a device to start before it says to call
/// again: a call that takes a minute is given up by some harnesses.
const OPEN_WAIT: Duration = Duration::from_secs(45);

/// Every device tool.
pub const TOOL_NAMES: &[&str] = &[
    "device_list",
    "device_open",
    "device_start",
    "device_close",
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

/// Marks a tool that may turn a device off.
fn closing(mut tool: ToolDefinition) -> ToolDefinition {
    if let Some(annotations) = &mut tool.annotations {
        annotations.destructive_hint = Some(true);
    }
    tool
}

fn device_id_schema() -> Value {
    json!({"type": "string", "minLength": 1, "description": "The id device_list gives."})
}

fn host_id_schema() -> Value {
    json!({"type": "string", "minLength": 1, "description": "The device's host from device_list, or \"local\" for this computer. Only needed when device_id does not name its host."})
}

fn definitions() -> Vec<ToolDefinition> {
    vec![
        definition(
            "device_list",
            "List the Android emulators, Android phones and iOS Simulators of this computer and of the device hosts, Expo cloud simulators and Simlock pools the person added to it, with their ids and whether they are running. The person may be watching them in the Device panel.",
            json!({
                "type": "object",
                "properties": {
                    "host_id": {"type": "string", "minLength": 1, "description": "Only this host's devices; \"local\" is this computer."}
                },
                "additionalProperties": false
            }),
            true,
        ),
        definition(
            "device_open",
            "Open a device for this thread: starts it if it is off (a cloud device that is billed usually has to be started by the person), shows it in the person's Device panel and returns a command that launches apps, opens deep links, reads the screen's elements and drives them on that device.",
            json!({
                "type": "object",
                "properties": {"device_id": device_id_schema(), "host_id": host_id_schema()},
                "required": ["device_id"],
                "additionalProperties": false
            }),
            false,
        ),
        definition(
            "device_start",
            "Start an Android emulator or iOS Simulator that is off, and wait until it has booted (up to three minutes). Returns the id to use from then on: an emulator listed as avd:<name> gets a new one, like emulator-5554. One that already runs is left as it is.",
            json!({
                "type": "object",
                "properties": {"device_id": device_id_schema(), "host_id": host_id_schema()},
                "required": ["device_id"],
                "additionalProperties": false
            }),
            false,
        ),
        closing(definition(
            "device_close",
            "Take a device this thread opened off its Device panel and end its command. Set shutdown to turn the emulator or Simulator off too; it stays on by default. For a cloud or pool device, shutdown ends its session or gives it back.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": {"type": "string", "minLength": 1, "description": "The id device_open gave. Left out, the device opened last."},
                    "host_id": host_id_schema(),
                    "shutdown": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }),
            false,
        )),
        definition(
            "device_screenshot",
            "Look at a running device's screen. Returns the screen as an image and its size in pixels; device_tap and device_swipe take positions in that image's pixels.",
            json!({
                "type": "object",
                "properties": {"device_id": device_id_schema(), "host_id": host_id_schema()},
                "required": ["device_id"],
                "additionalProperties": false
            }),
            true,
        ),
        definition(
            "device_tap",
            "Tap a running device at a position in the pixels of your latest device_screenshot of it.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "host_id": host_id_schema(),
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
            "Drag on a running device from one position to another, in the pixels of your latest device_screenshot of it. Swipe up to scroll down.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "host_id": host_id_schema(),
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
            "Type text into the focused field of a running device: plain ASCII, new lines press Enter. On an iOS Simulator this needs serve-sim on its Mac, as taps and swipes do. Set submit to press Enter after it.",
            json!({
                "type": "object",
                "properties": {
                    "device_id": device_id_schema(),
                    "host_id": host_id_schema(),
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
                    "host_id": host_id_schema(),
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

/// The device a call names, with its host. `host_id` completes an id that
/// has none and must agree with one that does.
fn device_id(arguments: &Value) -> Result<String, ToolError> {
    let id = string(arguments, "device_id")?;
    let Some(host) = arguments.get("host_id").and_then(Value::as_str) else {
        return Ok(id.to_owned());
    };
    let host = Some(host).filter(|host| *host != LOCAL_HOST);
    match split_id(id) {
        (None, raw) => Ok(full_id(host, raw)),
        (named, _) if named == host => Ok(id.to_owned()),
        (named, _) => Err(ToolError::invalid(format!(
            "`{id}` is on host {}, not {}",
            named.unwrap_or(LOCAL_HOST),
            host.unwrap_or(LOCAL_HOST)
        ))),
    }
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
                let only = arguments.get("host_id").and_then(Value::as_str);
                let mut listing = self.service.list_waiting(LIST_WAIT).await;
                // The listing can take seconds: agent access may have gone.
                if let Some(reason) = self.refusal(&context.scope) {
                    return Err(ToolError::tool(reason));
                }
                if let Some(only) = only {
                    if only != LOCAL_HOST && listing.hosts.iter().all(|host| host.id != only) {
                        return Err(ToolError::invalid(format!(
                            "there is no device host `{only}`; call device_list without host_id"
                        )));
                    }
                    listing
                        .devices
                        .retain(|device| device.host.as_deref().unwrap_or(LOCAL_HOST) == only);
                    listing.hosts.retain(|host| host.id == only);
                }
                let label = |id: &str| {
                    listing
                        .hosts
                        .iter()
                        .find(|host| host.id == id)
                        .map_or_else(|| id.to_owned(), |host| host.label.clone())
                };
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
                        let input = if device.accepts_input || device.state != DeviceState::Running
                        {
                            ""
                        } else {
                            ", no taps or typing"
                        };
                        let on = device
                            .host
                            .as_deref()
                            .map(|host| format!(" on {}", label(host)))
                            .unwrap_or_default();
                        let cost = match &device.lease {
                            Some(lease) if lease.billed => format!(
                                ", billed to the person's account, for {} minutes at most",
                                lease.max_minutes
                            ),
                            Some(lease) => format!(", for {} minutes at most", lease.max_minutes),
                            None => String::new(),
                        };
                        format!("{} — {}{on} ({state}{input}{cost})", device.id, device.name)
                    })
                    .collect();
                if lines.is_empty() {
                    lines.push("No devices are running or available.".into());
                }
                lines.extend(listing.hosts.iter().filter_map(|host| {
                    let state = match host.state {
                        DeviceHostState::Ready => return None,
                        DeviceHostState::Connecting => {
                            "still connecting, call device_list again".to_owned()
                        }
                        DeviceHostState::Unreachable => format!(
                            "not reachable: {}",
                            host.message.as_deref().unwrap_or("it did not answer")
                        ),
                    };
                    Some(format!("Host {} ({}) is {state}", host.id, host.label))
                }));
                lines.extend(listing.problems.iter().map(|p| format!("Problem: {p}")));
                Ok(CallToolResult {
                    content: vec![Content::text(lines.join("\n"))],
                    structured_content: Some(
                        json!({ "devices": listing.devices, "hosts": listing.hosts }),
                    ),
                    is_error: false,
                    meta: None,
                })
            }
            "device_open" => {
                let id = device_id(&arguments)?;
                // An answer the harness no longer waits for helps nobody.
                let wait = context.deadline.map_or(OPEN_WAIT, |deadline| {
                    deadline
                        .saturating_duration_since(Instant::now())
                        .saturating_sub(Duration::from_secs(5))
                        .min(OPEN_WAIT)
                });
                let opened = tokio::select! {
                    opened = self.service.open(thread, &id, wait) => opened.map_err(proto_error)?,
                    () = context.cancel.cancelled() => {
                        return Err(ToolError::tool("the call was cancelled; the device may still be starting"));
                    }
                };
                let OpenOutcome::Open {
                    device,
                    command,
                    problem,
                    shared_with,
                } = opened
                else {
                    return Ok(CallToolResult::text(
                        "The device is still starting. Call device_open again with the same id to go on waiting.",
                    ));
                };
                let mut lines = vec![format!(
                    "{} ({}) is running and shown in this thread's Device panel.",
                    device.name, device.id
                )];
                if let Some(lease) = &device.lease {
                    lines.push(format!(
                        "It ends {} minutes after it started{}. When you are done with it, call device_close with shutdown.",
                        lease.max_minutes,
                        if lease.billed {
                            ", and it is billed to the person's account until then"
                        } else {
                            ""
                        }
                    ));
                }
                if shared_with > 0 {
                    lines.push(
                        "Another thread's agent has this device open too and may be driving it."
                            .into(),
                    );
                }
                match (&command, &problem) {
                    (Some(command), _) => {
                        // A provider's device is driven from this computer.
                        let host = device
                            .host
                            .as_deref()
                            .filter(|host| !providers::is_provider_id(host));
                        let label = host.map(|host| {
                            self.service
                                .hosts()
                                .into_iter()
                                .find(|known| known.id == host)
                                .map_or_else(|| host.to_owned(), |known| known.label)
                        });
                        lines.push(agent_cli::quick_start(
                            command,
                            device.platform == DevicePlatform::Ios,
                            label.as_deref(),
                        ));
                    }
                    (None, problem) => lines.push(format!(
                        "There is no command for it: {}. Use device_screenshot, device_tap, device_swipe and device_type.",
                        problem.as_deref().unwrap_or("agent-device was not found")
                    )),
                }
                Ok(CallToolResult {
                    content: vec![Content::text(lines.join("\n"))],
                    structured_content: Some(json!({ "device": device, "command": command })),
                    is_error: false,
                    meta: None,
                })
            }
            "device_close" => {
                let id = arguments
                    .get("device_id")
                    .is_some()
                    .then(|| device_id(&arguments))
                    .transpose()?;
                let shutdown = arguments.get("shutdown").and_then(Value::as_bool) == Some(true);
                let closed = self
                    .service
                    .close(thread, id.as_deref(), shutdown)
                    .await
                    .map_err(proto_error)?;
                self.shots
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&(thread.clone(), closed.clone()));
                Ok(CallToolResult::text(if shutdown {
                    format!("Closed {closed} and turned it off.")
                } else {
                    format!("Closed {closed}. It is still running.")
                }))
            }
            "device_start" => {
                let device = device_id(&arguments)?;
                let running = tokio::select! {
                    running = self.service.start_and_wait(&device, InputOrigin::Agent) => {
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
                let device = device_id(&arguments)?;
                let device = device.as_str();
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
                let device = device_id(&arguments)?;
                let device = device.as_str();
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
                let device = device_id(&arguments)?;
                let device = device.as_str();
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
                let device = device_id(&arguments)?;
                let device = device.as_str();
                let text = arguments
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::invalid("`text` is required"))?;
                // The Enter goes where the text went, or nowhere.
                let aim = self
                    .service
                    .aim(device, InputOrigin::Agent)
                    .map_err(proto_error)?;
                if !text.is_empty() {
                    self.service
                        .input_at(
                            device,
                            Ok(aim.clone()),
                            DeviceInput::Text { text: text.into() },
                            InputOrigin::Agent,
                        )
                        .await
                        .map_err(proto_error)?;
                }
                if arguments.get("submit").and_then(Value::as_bool) == Some(true) {
                    self.service
                        .input_at(
                            device,
                            Ok(aim),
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
                let device = device_id(&arguments)?;
                let name = string(&arguments, "key")?;
                let key = KEYS
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, key)| *key)
                    .ok_or_else(|| {
                        ToolError::invalid("`key` must be back, home, recents, enter or backspace")
                    })?;
                self.service
                    .input(&device, DeviceInput::Key { key }, InputOrigin::Agent)
                    .await
                    .map_err(proto_error)?;
                Ok(CallToolResult::text("Pressed."))
            }
            _ => unreachable!("checked against TOOL_NAMES"),
        }
    }
}
