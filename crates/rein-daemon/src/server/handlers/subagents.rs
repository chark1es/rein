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
            .spawn(*request)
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
            after,
        } => native_transcript(conn, thread_id, task_id, after).await,
    }
}

/// Reads one of the harness's own subagents' transcript from the harness's
/// own record of it on this computer (ADR-156), as a scrubbed copy once its
/// thread family had a secret (ADR-157).
///
/// Only a subagent the thread's journal records is read, and the harness,
/// session, start and folder come from that record and the thread, never
/// from the request: a client can only read what the thread ran.
async fn native_transcript(
    conn: &Connection,
    thread_id: rein_protocol::ThreadId,
    task_id: String,
    after: Option<u64>,
) -> Result<ResponseBody, ProtoError> {
    use crate::threads::NativeTranscriptError;
    match conn
        .state
        .manager
        .native_transcript(&thread_id, &task_id, after)
        .await
    {
        Ok(transcript) => Ok(ResponseBody::NativeSubagentTranscript { transcript }),
        Err(NativeTranscriptError::NoThread(thread_id)) => Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::NotFound,
            format!("thread {thread_id} does not exist"),
            "Open the thread again from the list.",
        )),
        Err(NativeTranscriptError::NotRecorded { thread_id, task_id }) => Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::NotFound,
            format!("thread {thread_id} ran no subagent {task_id}"),
            "Open the subagent from the thread's Subagents tab.",
        )),
        Err(NativeTranscriptError::Failed(error)) => Err(ProtoError::new(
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
            full: FullPolicy::Wait,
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
