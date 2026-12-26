//! Workflow requests and the transient change stream (ADR-152).
//!
//! Reads answer while Settings → Labs → Workflows is off, so the page can show
//! what is in the folder; starting, answering, signalling and retrying are refused with
//! the "workflows are off" error. Changes travel as transient
//! `WorkflowChanged` frames on [`Topic::Workflows`]; a client that reconnects
//! re-reads what it shows.

use std::sync::atomic::{AtomicU64, Ordering};

use rein_protocol::{
    ClientRequest, Event, ProtoError, ResponseBody, ServerFrame, Topic, WorkflowRequest,
};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::workflows::{RunFilter, SignalRequest, StartRequest, WorkflowEvent};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Workflow { .. })
}

/// What this connection may do, by the same checks the requests go through:
/// settings and webhook paths need admin; runs need approve.
fn reach(conn: &Connection) -> (bool, bool) {
    let allows =
        |scope| crate::remote::authorize_scope(&conn.state.devices, &conn.origin, scope).is_ok();
    (
        allows(rein_protocol::PairScope::Admin),
        allows(rein_protocol::PairScope::Approve),
    )
}

/// Handles one workflow request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::Workflow { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let workflows = &conn.state.workflows;
    let result = match request {
        WorkflowRequest::GetSettings => {
            let (editable, can_run) = reach(conn);
            Ok(ResponseBody::WorkflowSettings {
                settings: workflows.settings_view(editable, can_run),
            })
        }
        WorkflowRequest::SetSettings { settings } => {
            let (editable, can_run) = reach(conn);
            workflows
                .set_settings(settings)
                .await
                .map(|()| ResponseBody::WorkflowSettings {
                    settings: workflows.settings_view(editable, can_run),
                })
        }
        WorkflowRequest::List => workflows
            .list()
            .await
            .map(|definitions| ResponseBody::WorkflowDefinitions { definitions }),
        WorkflowRequest::Runs {
            workflow,
            limit,
            tags,
            subject,
        } => workflows
            .find_runs(
                &RunFilter {
                    workflow,
                    tags,
                    subject,
                },
                limit,
            )
            .await
            .map(|runs| ResponseBody::WorkflowRuns { runs }),
        WorkflowRequest::Run { run_id } => workflows
            .run(&run_id)
            .await
            .map(|run| ResponseBody::WorkflowRun { run }),
        WorkflowRequest::Asks => workflows
            .asks()
            .await
            .map(|asks| ResponseBody::WorkflowAsks { asks }),
        WorkflowRequest::Start {
            workflow,
            payload,
            tags,
            subject,
            idempotency_key,
        } => workflows
            .start_with(StartRequest {
                workflow,
                values: payload,
                tags,
                subject,
                idempotency_key,
                ..StartRequest::default()
            })
            .await
            .map(|run| ResponseBody::WorkflowRuns { runs: vec![run] }),
        WorkflowRequest::Answer {
            run_id,
            step_id,
            choice,
        } => match workflows.answer(&run_id, &step_id, &choice).await {
            Ok(()) => workflows
                .run(&run_id)
                .await
                .map(|run| ResponseBody::WorkflowRun { run }),
            Err(error) => Err(error),
        },
        WorkflowRequest::Signal {
            run_id,
            name,
            payload,
            signal_id,
        } => {
            let signal = SignalRequest {
                run_id: run_id.clone(),
                name,
                payload,
                signal_id,
                untrusted: false,
            };
            match workflows.signal(signal).await {
                Ok(()) => workflows
                    .run(&run_id)
                    .await
                    .map(|run| ResponseBody::WorkflowRun { run }),
                Err(error) => Err(error),
            }
        }
        WorkflowRequest::Cancel { run_id } => match workflows.cancel(&run_id).await {
            Ok(()) => workflows
                .run(&run_id)
                .await
                .map(|run| ResponseBody::WorkflowRun { run }),
            Err(error) => Err(error),
        },
        WorkflowRequest::Retry { run_id } => match workflows.retry(&run_id).await {
            Ok(()) => workflows
                .run(&run_id)
                .await
                .map(|run| ResponseBody::WorkflowRun { run }),
            Err(error) => Err(error),
        },
        WorkflowRequest::WebhookUrl { workflow } => workflows
            .webhook_path(&workflow)
            .await
            .map(|path| ResponseBody::WorkflowWebhookUrl { workflow, path }),
        WorkflowRequest::RotateWebhook { workflow } => workflows
            .rotate_webhook(&workflow)
            .await
            .map(|path| ResponseBody::WorkflowWebhookUrl { workflow, path }),
    };
    result.map_err(crate::workflows::WorkflowError::into_proto)
}

/// Spawns the change forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.workflows.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "workflow broadcast",
            topic: Some(Topic::Workflows),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |event: WorkflowEvent, last: &AtomicU64| {
            Some(ForwardFrame::transient(ServerFrame::Event {
                seq: last.load(Ordering::Relaxed),
                event: Event::WorkflowChanged {
                    reason: event.reason,
                    workflow: event.workflow,
                    run_id: event.run_id,
                    ask: event.ask,
                },
            }))
        },
    ))
}
