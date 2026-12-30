//! Simulators, emulators and Android phones beside a thread (ADR-153).
//!
//! Listing, starting, watching and input all run a device tool that can
//! take seconds, so the loop hands them to [`spawn_deferred`] and keeps
//! serving frames; unwatching answers at once. The scope a request needs is
//! checked centrally before it gets here.
//!
//! Reading and saving the Labs switches answer at once and never wait on a
//! listing, so a stalled tool cannot hold the Settings page.
//!
//! An input joins its device's queue while the loop still holds it, so the
//! inputs of one connection run in the order they arrived. A watch's reply
//! is queued before any still on its stream.

use std::sync::Arc;

use rein_protocol::{
    ClientRequest, DevicesRequest, DevicesSettingsView, DevicesView, PairScope, ProtoError,
    ProtoErrorCode, ResponseBody, ServerFrame, Topic,
};
use tokio::task::JoinHandle;

use crate::devices::{ConnectionDevices, InputOrigin};
use crate::remote::SessionOrigin;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::server::{AppState, Connection, ReplySender, error_frame, record_audit, response_frame};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Devices { .. })
}

/// Whether the loop should hand this request to [`spawn_deferred`].
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::Devices {
            request: DevicesRequest::List
                | DevicesRequest::Start { .. }
                | DevicesRequest::StartBilled { .. }
                | DevicesRequest::Stop { .. }
                | DevicesRequest::Watch { .. }
                | DevicesRequest::Input { .. }
        }
    )
}

/// What a deferred request needs from its connection.
pub(in crate::server) struct Deferred {
    pub(in crate::server) state: AppState,
    pub(in crate::server) origin: SessionOrigin,
    pub(in crate::server) watches: Arc<ConnectionDevices>,
    pub(in crate::server) replies: ReplySender,
    pub(in crate::server) frame_limit: Option<usize>,
}

async fn view(deferred: &Deferred) -> DevicesView {
    let service = &deferred.state.device_hub;
    let listing = service.list().await;
    // Read after the listing, which is empty if Devices went off during it.
    let enabled = service.settings().enabled;
    DevicesView {
        enabled,
        tools: if enabled {
            listing.tools.statuses()
        } else {
            Vec::new()
        },
        devices: listing.devices,
        problems: listing.problems,
        control: crate::remote::authorize_scope(
            &deferred.state.devices,
            &deferred.origin,
            PairScope::Terminal,
        )
        .is_ok(),
        hosts: listing.hosts,
        open: if enabled {
            service.opened()
        } else {
            Vec::new()
        },
    }
}

/// The switches as `origin` sees them, at `revision`.
fn settings_view(
    state: &AppState,
    origin: &SessionOrigin,
    (settings, revision): (crate::devices::DeviceSettings, u64),
) -> DevicesSettingsView {
    let allowed = |scope| crate::remote::authorize_scope(&state.devices, origin, scope).is_ok();
    DevicesSettingsView {
        enabled: settings.enabled,
        agent_tools: settings.agent_tools,
        revision,
        control: allowed(PairScope::Terminal),
        editable: allowed(PairScope::Admin),
        hosts: allowed(PairScope::Admin).then(|| state.device_hub.hosts()),
        providers: allowed(PairScope::Admin).then(|| state.device_hub.provider_entries()),
    }
}

/// Answers the deferred requests from their own task.
pub(in crate::server) fn spawn_deferred(id: u64, request: ClientRequest, deferred: Deferred) {
    let ClientRequest::Devices { request } = request else {
        return;
    };
    match request {
        // Queued now, before this task runs, so arrival order holds.
        DevicesRequest::Input { device_id, input } => {
            let done = deferred
                .state
                .device_hub
                .input(&device_id, input, InputOrigin::Person);
            crate::server::spawn_checked(async move {
                let frame = match done.await {
                    Ok(()) => response_frame(id, ResponseBody::Ack, deferred.frame_limit),
                    Err(error) => error_frame(id, error),
                };
                let _ = deferred.replies.send(frame).await;
            });
        }
        DevicesRequest::Watch { device_id } => {
            crate::server::spawn_checked(async move {
                let limit = deferred.frame_limit;
                let opened = deferred
                    .watches
                    .open(&deferred.state.device_hub, &device_id, |stream_id| {
                        deferred.replies.reply(response_frame(
                            id,
                            ResponseBody::DeviceWatch { stream_id },
                            limit,
                        ))
                    })
                    .await;
                if let Err(error) = opened {
                    let _ = deferred.replies.send(error_frame(id, error)).await;
                }
            });
        }
        request => {
            crate::server::spawn_checked(async move {
                let result = answer(&deferred, request).await;
                let frame = match result {
                    Ok(body) => response_frame(id, body, deferred.frame_limit),
                    Err(error) => error_frame(id, error),
                };
                let _ = deferred.replies.send(frame).await;
            });
        }
    }
}

async fn answer(deferred: &Deferred, request: DevicesRequest) -> Result<ResponseBody, ProtoError> {
    let service = &deferred.state.device_hub;
    let audit = |action: &str, device: Option<&str>, metadata: serde_json::Value| {
        record_audit(
            &deferred.state,
            &deferred.origin,
            action,
            device.map(|_| "device"),
            device,
            metadata,
        );
    };
    match request {
        DevicesRequest::List => Ok(ResponseBody::Devices {
            view: view(deferred).await,
        }),
        DevicesRequest::Start { device_id } => {
            service.start(&device_id, InputOrigin::Person).await?;
            audit("device.start", Some(&device_id), serde_json::json!({}));
            Ok(ResponseBody::Ack)
        }
        DevicesRequest::StartBilled {
            device_id,
            approved_minutes,
        } => {
            service
                .start_approved(&device_id, InputOrigin::Person, Some(approved_minutes))
                .await?;
            audit(
                "device.start_billed",
                Some(&device_id),
                serde_json::json!({ "approved_minutes": approved_minutes }),
            );
            Ok(ResponseBody::Ack)
        }
        DevicesRequest::Stop { device_id } => {
            service.stop(&device_id, InputOrigin::Person).await?;
            audit("device.stop", Some(&device_id), serde_json::json!({}));
            Ok(ResponseBody::Ack)
        }
        DevicesRequest::Unwatch { .. }
        | DevicesRequest::Watch { .. }
        | DevicesRequest::Input { .. }
        | DevicesRequest::Settings
        | DevicesRequest::SetSettings { .. }
        | DevicesRequest::SaveHost { .. }
        | DevicesRequest::RemoveHost { .. }
        | DevicesRequest::SaveProvider { .. }
        | DevicesRequest::RemoveProvider { .. } => {
            Err(crate::server::not_implemented(&ClientRequest::Devices {
                request,
            }))
        }
    }
}

/// Handles the requests that answer at once: unwatching, and reading or
/// saving the switches and device hosts, which never wait on a device tool.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let service = &conn.state.device_hub;
    match request {
        ClientRequest::Devices {
            request: DevicesRequest::Settings,
        } => Ok(ResponseBody::DevicesSettings {
            settings: settings_view(&conn.state, &conn.origin, service.versioned()),
        }),
        ClientRequest::Devices {
            request:
                DevicesRequest::SetSettings {
                    enabled,
                    agent_tools,
                },
        } => {
            let saved = service
                .set_settings(enabled, agent_tools)
                .map_err(|error| {
                    ProtoError::new(
                        ProtoErrorCode::Internal,
                        format!("the device settings could not be saved: {error}"),
                        "Check that rein can write its data folder, then try again",
                    )
                })?;
            record_audit(
                &conn.state,
                &conn.origin,
                "devices.settings",
                None,
                None,
                serde_json::json!({ "enabled": enabled, "agent_tools": agent_tools }),
            );
            Ok(ResponseBody::DevicesSettings {
                settings: settings_view(&conn.state, &conn.origin, saved),
            })
        }
        ClientRequest::Devices {
            request: DevicesRequest::SaveHost { id, label, target },
        } => {
            service.save_host(id.as_deref(), &label, &target)?;
            record_audit(
                &conn.state,
                &conn.origin,
                "devices.save_host",
                Some("device_host"),
                id.as_deref(),
                serde_json::json!({ "label": label, "target": target }),
            );
            Ok(ResponseBody::DevicesSettings {
                settings: settings_view(&conn.state, &conn.origin, service.versioned()),
            })
        }
        ClientRequest::Devices {
            request: DevicesRequest::RemoveHost { id },
        } => {
            service.remove_host(&id)?;
            record_audit(
                &conn.state,
                &conn.origin,
                "devices.remove_host",
                Some("device_host"),
                Some(&id),
                serde_json::json!({}),
            );
            Ok(ResponseBody::DevicesSettings {
                settings: settings_view(&conn.state, &conn.origin, service.versioned()),
            })
        }
        ClientRequest::Devices {
            request:
                DevicesRequest::SaveProvider {
                    id,
                    label,
                    setup,
                    token,
                },
        } => {
            // The address and limits, never the token.
            let audited = serde_json::json!({
                "label": label,
                "setup": setup,
                "new_token": token.is_some(),
            });
            service.save_provider(
                id.as_deref(),
                &label,
                setup,
                token.as_ref().map(|token| token.0.as_str()),
            )?;
            record_audit(
                &conn.state,
                &conn.origin,
                "devices.save_provider",
                Some("device_provider"),
                id.as_deref(),
                audited,
            );
            Ok(ResponseBody::DevicesSettings {
                settings: settings_view(&conn.state, &conn.origin, service.versioned()),
            })
        }
        ClientRequest::Devices {
            request: DevicesRequest::RemoveProvider { id },
        } => {
            service.remove_provider(&id)?;
            record_audit(
                &conn.state,
                &conn.origin,
                "devices.remove_provider",
                Some("device_provider"),
                Some(&id),
                serde_json::json!({}),
            );
            Ok(ResponseBody::DevicesSettings {
                settings: settings_view(&conn.state, &conn.origin, service.versioned()),
            })
        }
        ClientRequest::Devices {
            request: DevicesRequest::Unwatch { stream_id },
        } => {
            conn.devices.stop(stream_id);
            Ok(ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Sends each later change of the Devices switch to this connection, on the
/// `hosts` topic, so its Device tab appears or goes without a reconnect, and
/// each device an agent opens or closes, so the tab can show it. Each watch's stills forward from their own task.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let panels = forward_loop(
        conn.state.device_hub.subscribe_panels(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "device panels",
            topic: Some(Topic::Hosts),
            // A listing says what is open, so a missed one is made good.
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |change: crate::devices::PanelChange, _last| {
            Some(ForwardFrame::transient(ServerFrame::DevicePanel {
                thread_id: change.thread,
                device_id: change.device,
                open: change.open,
            }))
        },
    );
    let switches = forward_loop(
        conn.state.device_hub.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "devices switch",
            topic: Some(Topic::Hosts),
            // Each frame carries the whole switch, so the next one makes
            // good a missed one.
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |(settings, revision), _last| {
            Some(ForwardFrame::transient(ServerFrame::DevicesEnabled {
                enabled: settings.enabled,
                agent_tools: settings.agent_tools,
                revision,
            }))
        },
    );
    // Both end with the connection or the daemon.
    tokio::spawn(async move {
        tokio::join!(switches, panels);
    })
}
