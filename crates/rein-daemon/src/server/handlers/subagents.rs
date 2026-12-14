//! Subagent requests and transient progress (ADR-038).
//!
//! The supervisor lives in [`crate::subagents`]; this module is the protocol
//! edge. Durable spawn/finish rows travel through the parent's journal as
//! ordinary thread events, while progress updates are transient frames gated
//! on [`Topic::Threads`] so a client can ask for the subagent panel's live
//! counters without a second subscription.

use std::sync::atomic::{AtomicU64, Ordering};

use rein_protocol::{
    ClientRequest, Event, ProtoError, ResponseBody, ServerFrame, SubagentRequest, Topic,
};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::subagents::{SubagentError, SubagentEvent};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Subagent { .. })
}

/// Handles one subagent request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::Subagent { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    match request {
        SubagentRequest::ListSubagents {
            parent_thread,
            include_finished,
        } => Ok(ResponseBody::Subagents {
            subagents: conn
                .state
                .subagents
                .list(parent_thread.as_ref(), include_finished)
                .await,
        }),
        SubagentRequest::GetSubagent { subagent_id } => conn
            .state
            .subagents
            .get(&subagent_id)
            .await
            .map(|subagent| ResponseBody::Subagent { subagent })
            .ok_or_else(|| {
                SubagentError::NotFound(format!("subagent {subagent_id} does not exist"))
                    .into_proto()
            }),
        SubagentRequest::CancelSubagent { subagent_id } => conn
            .state
            .subagents
            .cancel(&subagent_id)
            .await
            .map(|subagent| ResponseBody::Subagent { subagent })
            .map_err(SubagentError::into_proto),
        SubagentRequest::SpawnSubagent { request } => conn
            .state
            .subagents
            .spawn(request)
            .await
            .map(|subagent| ResponseBody::Subagent { subagent })
            .map_err(SubagentError::into_proto),
        SubagentRequest::StopNativeSubagent { thread_id, task_id } => conn
            .state
            .manager
            .stop_native_subagent(&thread_id, &task_id)
            .await
            .map(|()| ResponseBody::Ack)
            .map_err(crate::threads::ManagerError::into_proto),
        SubagentRequest::StopNestedSubagent {
            subagent_id,
            nested_id,
        } => conn
            .state
            .subagents
            .stop_nested(&subagent_id, &nested_id)
            .await
            .map(|()| ResponseBody::Ack)
            .map_err(SubagentError::into_proto),
        SubagentRequest::FollowUpSubagent {
            subagent_id,
            message,
        } => conn
            .state
            .subagents
            .follow_up(&subagent_id, &message, None)
            .await
            .map(|subagent| ResponseBody::Subagent { subagent })
            .map_err(SubagentError::into_proto),
        SubagentRequest::GetNativeSubagentTranscript {
            thread_id,
            task_id,
            harness,
            session_id,
            started_at,
        } => native_transcript(conn, thread_id, task_id, harness, session_id, started_at).await,
    }
}

/// Reads one of the harness's own subagents' transcript from the harness's
/// own record of it on this computer (ADR-156).
async fn native_transcript(
    conn: &Connection,
    thread_id: rein_protocol::ThreadId,
    task_id: String,
    harness: Option<rein_protocol::HarnessKind>,
    session_id: Option<String>,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<ResponseBody, ProtoError> {
    let Some(summary) = conn.state.manager.thread_summary(&thread_id).await else {
        return Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::NotFound,
            format!("thread {thread_id} does not exist"),
            "Open the thread again from the list.",
        ));
    };
    let harness = harness.unwrap_or(summary.harness);
    let empty = rein_protocol::NativeSubagentTranscript {
        task_id: task_id.clone(),
        entries: Vec::new(),
        found: false,
        truncated: false,
    };
    let Some(home) = conn
        .state
        .import
        .harness_home(harness)
        .map(std::path::Path::to_path_buf)
    else {
        return Ok(ResponseBody::NativeSubagentTranscript { transcript: empty });
    };
    let workspace = std::path::PathBuf::from(summary.workspace_path);
    let read = tokio::task::spawn_blocking(move || {
        rein_harness::native_transcript::read_native_transcript(
            &home,
            &rein_harness::native_transcript::TranscriptLookup {
                harness,
                task_id: &task_id,
                session_id: session_id.as_deref(),
                workspace: Some(&workspace),
                started_at,
            },
        )
    })
    .await;
    match read {
        Ok(Ok(transcript)) => Ok(ResponseBody::NativeSubagentTranscript { transcript }),
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not read a subagent's transcript");
            Ok(ResponseBody::NativeSubagentTranscript { transcript: empty })
        }
        Err(error) => Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::Internal,
            format!("reading the transcript failed: {error}"),
            "Try again.",
        )),
    }
}

/// Spawns this service's transient-event forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.subagents.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "subagent broadcast",
            topic: Some(Topic::Threads),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |event: SubagentEvent, last: &AtomicU64| {
            let SubagentEvent::Updated(subagent) = event;
            Some(ForwardFrame::transient(ServerFrame::Event {
                seq: last.load(Ordering::Relaxed),
                event: Event::SubagentUpdated {
                    parent_thread_id: subagent.parent_thread_id.clone(),
                    subagent,
                },
            }))
        },
    ))
}
