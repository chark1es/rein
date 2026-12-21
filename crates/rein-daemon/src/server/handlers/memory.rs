//! Memory requests and the transient change stream (ADR-085).
//!
//! While Settings → Labs → Memory is off, only the settings, stats, the
//! exports and delete-all requests are answered; everything else is the "memory is off"
//! error. Changes travel as transient `MemoryChanged` frames on
//! [`Topic::Memory`]; a client that reconnects re-reads what it shows.

use std::sync::atomic::{AtomicU64, Ordering};

use rein_protocol::{
    ClientRequest, Event, MemoryRequest, ProtoError, ResponseBody, ServerFrame, Topic,
};
use tokio::task::JoinHandle;

use crate::memory::{MemoryEvent, memory_off};
use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Memory { .. })
}

/// What this connection may do, by the same checks the writes go through,
/// so a device sees the controls it may use and no others: settings, export
/// and delete-all need admin (`editable`); changing memories needs approve
/// (`can_write`).
fn reach(conn: &Connection) -> (bool, bool) {
    let allows =
        |scope| crate::remote::authorize_scope(&conn.state.devices, &conn.origin, scope).is_ok();
    (
        allows(rein_protocol::PairScope::Admin),
        allows(rein_protocol::PairScope::Approve),
    )
}

/// Handles one memory request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::Memory { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let memory = &conn.state.memory;
    if !memory.enabled() && !request.allowed_while_off() {
        return Err(memory_off());
    }
    match request {
        MemoryRequest::List {
            filter,
            cursor,
            limit,
        } => memory
            .list(filter, cursor, limit)
            .await
            .map(|page| ResponseBody::MemoryPage { page }),
        MemoryRequest::Search {
            query,
            filter,
            limit,
        } => memory
            .search(query, filter, limit)
            .await
            .map(|page| ResponseBody::MemoryPage { page }),
        MemoryRequest::Get { id } => memory
            .get(&id)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::Create { draft } => memory
            .create(draft)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::Update {
            id,
            patch,
            expected_revision,
        } => memory
            .update(&id, patch, expected_revision)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::SetPinned { id, pinned } => memory
            .set_pinned(&id, pinned)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::Archive { id } => memory
            .set_archived(&id, true)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::Restore { id } => memory
            .set_archived(&id, false)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::Delete { id } => memory
            .delete(&id)
            .await
            .map(|()| ResponseBody::MemoryDeleted { count: 1 }),
        MemoryRequest::Revisions { id } => memory
            .revisions(&id)
            .await
            .map(|revisions| ResponseBody::MemoryRevisions { id, revisions }),
        MemoryRequest::Review { id, decision } => {
            memory
                .review(&id, decision)
                .await
                .map(|result| match result {
                    Some(memory) => ResponseBody::MemoryItem { memory },
                    // A rejection, or an accepted forget, leaves nothing to show.
                    None => ResponseBody::MemoryDeleted { count: 1 },
                })
        }
        MemoryRequest::Accept { id } => memory
            .accept(&id)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::ResolveConflict { keep } => memory
            .resolve_conflict(&keep)
            .await
            .map(|memory| ResponseBody::MemoryItem { memory }),
        MemoryRequest::Thread { thread_id } => memory
            .thread_view(&thread_id)
            .await
            .map(|thread| ResponseBody::MemoryThread { thread }),
        MemoryRequest::SetThreadDisabled {
            thread_id,
            disabled,
        } => memory
            .set_thread_disabled(&thread_id, disabled)
            .await
            .map(|thread| ResponseBody::MemoryThread { thread }),
        MemoryRequest::GetSettings => {
            let (editable, can_write) = reach(conn);
            memory
                .settings_view(editable, can_write)
                .await
                .map(|settings| ResponseBody::MemorySettings { settings })
        }
        MemoryRequest::SetSettings { update } => {
            let (editable, can_write) = reach(conn);
            memory
                .set_settings(update, editable, can_write)
                .await
                .map(|settings| ResponseBody::MemorySettings { settings })
        }
        MemoryRequest::SetProjectExcluded { key, excluded } => {
            let (editable, can_write) = reach(conn);
            memory
                .set_project_excluded(&key, excluded, editable, can_write)
                .await
                .map(|settings| ResponseBody::MemorySettings { settings })
        }
        MemoryRequest::Stats => memory
            .stats()
            .await
            .map(|stats| ResponseBody::MemoryStats { stats }),
        MemoryRequest::Export => memory
            .export()
            .await
            .map(|export| ResponseBody::MemoryExport { export }),
        MemoryRequest::DeleteAll { scope } => memory
            .delete_all(scope)
            .await
            .map(|count| ResponseBody::MemoryDeleted { count }),
        // Delivery (ADR-243): who holds a note, and taking it back out.
        MemoryRequest::Deliveries { id } => {
            let shown = rein_memory::withdraw::deliveries(memory.store(), &id)
                .await
                .map_err(crate::memory::proto)?;
            let threads = conn.state.manager.memory_holders(shown).await;
            Ok(ResponseBody::MemoryDeliveries {
                deliveries: rein_protocol::MemoryDeliveries { id, threads },
            })
        }
        MemoryRequest::StartFresh { thread_ids } => Ok(ResponseBody::MemoryStartedFresh {
            result: conn.state.manager.start_fresh(&thread_ids).await,
        }),
        MemoryRequest::NotRelevant { id, thread_id: _ } => {
            rein_memory::withdraw::not_relevant(memory.store(), &id)
                .await
                .map_err(crate::memory::proto)?;
            Ok(ResponseBody::MemoryFeedback { id })
        }
        MemoryRequest::Project { action } => {
            let (editable, can_write) = reach(conn);
            let outcome = memory.project_action(action, editable, can_write).await;
            // A link, merge or split can change which project's
            // instructions a folder gets.
            conn.state.instructions.forget_projects();
            outcome.map(|outcome| ResponseBody::MemoryProject { outcome })
        }
        // Memory as text (ADR-240): Markdown, export and import, Try a
        // prompt. Export answers while memory is off, like the JSON one.
        MemoryRequest::Text { action } => memory
            .text(action)
            .await
            .map(|outcome| ResponseBody::MemoryText { outcome }),
    }
}

/// Spawns the change forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.memory.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "memory broadcast",
            topic: Some(Topic::Memory),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |event: MemoryEvent, last: &AtomicU64| {
            Some(ForwardFrame::transient(ServerFrame::Event {
                seq: last.load(Ordering::Relaxed),
                event: Event::MemoryChanged {
                    ids: event.ids,
                    reason: event.reason,
                    thread_id: event.thread_id,
                },
            }))
        },
    ))
}
