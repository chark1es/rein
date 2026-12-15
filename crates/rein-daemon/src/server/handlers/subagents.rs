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
            after,
        } => native_transcript(conn, thread_id, task_id, after).await,
    }
}

/// Transcripts open in a client, read on from where the last read stopped
/// (ADR-156): a running subagent's view costs only its new lines, and the
/// file is found once.
type Tails = std::collections::HashMap<
    (rein_protocol::ThreadId, String),
    std::sync::Arc<std::sync::Mutex<rein_harness::native_transcript::TranscriptTail>>,
>;

/// How many open transcripts are kept.
const MAX_TAILS: usize = 32;

static TAILS: std::sync::LazyLock<std::sync::Mutex<Tails>> =
    std::sync::LazyLock::new(Default::default);

/// Reads one of the harness's own subagents' transcript from the harness's
/// own record of it on this computer (ADR-156).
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
    let Some(summary) = conn.state.manager.thread_summary(&thread_id).await else {
        return Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::NotFound,
            format!("thread {thread_id} does not exist"),
            "Open the thread again from the list.",
        ));
    };
    let key = (thread_id.clone(), task_id.clone());
    let cached = TAILS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned();
    let tail = match cached {
        Some(tail) => tail,
        None => {
            let record = conn
                .state
                .manager
                .native_subagents(&thread_id)
                .await
                .map_err(crate::threads::ManagerError::into_proto)?
                .into_iter()
                .find(|subagent| subagent.task_id == task_id);
            let Some(record) = record else {
                return Err(ProtoError::new(
                    rein_protocol::ProtoErrorCode::NotFound,
                    format!("thread {thread_id} ran no subagent {task_id}"),
                    "Open the subagent from the thread's Subagents tab.",
                ));
            };
            let harness = record.harness.unwrap_or(summary.harness);
            let Some(home) = conn
                .state
                .import
                .harness_home(harness)
                .map(std::path::Path::to_path_buf)
            else {
                return Ok(ResponseBody::NativeSubagentTranscript {
                    transcript: rein_harness::native_transcript::not_found(&task_id),
                });
            };
            let workspace = std::path::PathBuf::from(&summary.workspace_path);
            let opened = tokio::task::spawn_blocking(move || {
                rein_harness::native_transcript::TranscriptTail::open(
                    &home,
                    &rein_harness::native_transcript::TranscriptLookup {
                        harness,
                        task_id: &record.task_id,
                        session_id: record.session_id.as_deref(),
                        workspace: Some(&workspace),
                        started_at: Some(record.started_at),
                    },
                )
            })
            .await
            .map_err(|error| {
                ProtoError::new(
                    rein_protocol::ProtoErrorCode::Internal,
                    format!("reading the transcript failed: {error}"),
                    "Try again.",
                )
            })?;
            // Not written yet: looked for again on the next read.
            let Some(opened) = opened else {
                return Ok(ResponseBody::NativeSubagentTranscript {
                    transcript: rein_harness::native_transcript::not_found(&task_id),
                });
            };
            let tail = std::sync::Arc::new(std::sync::Mutex::new(opened));
            let mut tails = TAILS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if tails.len() >= MAX_TAILS
                && let Some(oldest) = tails.keys().next().cloned()
            {
                tails.remove(&oldest);
            }
            std::sync::Arc::clone(tails.entry(key.clone()).or_insert(tail))
        }
    };
    let read = tokio::task::spawn_blocking(move || {
        let mut tail = tail.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        tail.advance().map(|()| tail.answer_touched(after))
    })
    .await;
    match read {
        // Read straight from the harness's own record, so it is shown only
        // as a scrubbed copy when its thread family had a secret (ADR-157),
        // whether this read opened the file or carried on from a cached one.
        Ok(Ok((transcript, touched))) => Ok(ResponseBody::NativeSubagentTranscript {
            transcript: conn
                .state
                .manager
                .scrubbed_native_transcript(&thread_id, transcript, &touched)
                .await,
        }),
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not read a subagent's transcript");
            TAILS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&key);
            Ok(ResponseBody::NativeSubagentTranscript {
                transcript: rein_harness::native_transcript::not_found(&task_id),
            })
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
