//! Thread settlement, pins, order and visits (ADR-056), and continuing
//! turns a restart cut short (ADR-117).
//!
//! Each request maps onto one [`crate::threads::ThreadManager`] command; the
//! manager writes the stored event and fires the settle hooks (guest links,
//! pull-request watches), so nothing here has side effects of its own.

use rein_protocol::{ActivePlacement, ClientRequest, ProtoError, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::threads::{ManagerError, ThreadArrangement};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::SettleThread { .. }
            | ClientRequest::UnsettleThread { .. }
            | ClientRequest::PinThread { .. }
            | ClientRequest::UnpinThread { .. }
            | ClientRequest::ReorderPinnedThread { .. }
            | ClientRequest::ReorderActiveThread { .. }
            | ClientRequest::SetThreadAutoSettle { .. }
            | ClientRequest::ContinueThread { .. }
            | ClientRequest::SetThreadContinueAfterRestart { .. }
            | ClientRequest::VisitThread { .. }
            | ClientRequest::GetThreadLifecycleSettings
            | ClientRequest::SetThreadLifecycleSettings { .. }
    )
}

/// Handles one lifecycle request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let manager = &conn.state.manager;
    let ack = |result: Result<rein_protocol::ThreadSummary, ManagerError>| {
        result
            .map(|_| ResponseBody::Ack)
            .map_err(ManagerError::into_proto)
    };
    match request {
        ClientRequest::SettleThread { thread_id } => ack(manager.settle_thread(&thread_id).await),
        ClientRequest::UnsettleThread {
            thread_id,
            restore,
            restore_unsettled_at,
            placement: Some(placement),
        } => ack(arrange_into_active(
            manager,
            &thread_id,
            placement,
            restore,
            restore_unsettled_at,
        )
        .await),
        ClientRequest::UnsettleThread {
            thread_id,
            restore,
            restore_unsettled_at,
            placement: None,
        } => ack(manager
            .unsettle_thread(&thread_id, restore, restore_unsettled_at)
            .await),
        ClientRequest::PinThread {
            thread_id,
            order_key,
            section_keys: Some(section_keys),
        } => ack(manager
            .arrange_thread(
                &thread_id,
                ThreadArrangement::Pin { order_key },
                section_keys,
            )
            .await),
        ClientRequest::PinThread {
            thread_id,
            order_key,
            section_keys: None,
        } => ack(manager.pin_thread(&thread_id, order_key).await),
        ClientRequest::UnpinThread {
            thread_id,
            placement: Some(placement),
        } => ack(arrange_into_active(manager, &thread_id, placement, false, None).await),
        ClientRequest::UnpinThread {
            thread_id,
            placement: None,
        } => ack(manager.unpin_thread(&thread_id).await),
        ClientRequest::ReorderPinnedThread {
            thread_id,
            order_key,
            section_keys,
        } => ack(manager
            .arrange_thread(
                &thread_id,
                ThreadArrangement::ReorderPinned { order_key },
                section_keys.unwrap_or_default(),
            )
            .await),
        ClientRequest::ReorderActiveThread {
            thread_id,
            order_key,
            section_keys,
        } => ack(manager
            .arrange_thread(
                &thread_id,
                ThreadArrangement::ReorderActive { order_key },
                section_keys.unwrap_or_default(),
            )
            .await),
        ClientRequest::SetThreadAutoSettle { thread_id, enabled } => {
            ack(manager.set_thread_auto_settle(&thread_id, enabled).await)
        }
        ClientRequest::ContinueThread { thread_id, turn_id } => manager
            .continue_thread(&thread_id, &turn_id)
            .await
            .map(|_| ResponseBody::Ack)
            .map_err(ManagerError::into_proto),
        ClientRequest::SetThreadContinueAfterRestart { thread_id, enabled } => ack(manager
            .set_thread_continue_after_restart(&thread_id, enabled)
            .await),
        ClientRequest::VisitThread { thread_id } => ack(manager.visit_thread(&thread_id).await),
        ClientRequest::GetThreadLifecycleSettings => Ok(ResponseBody::ThreadLifecycleSettings {
            settings: manager.thread_lifecycle_settings().await,
        }),
        ClientRequest::SetThreadLifecycleSettings { settings } => {
            let settings = manager
                .set_thread_lifecycle_settings(settings)
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "threads.lifecycle_settings_changed",
                Some("setting"),
                Some("thread_lifecycle"),
                serde_json::to_value(&settings).unwrap_or_default(),
            );
            Ok(ResponseBody::ThreadLifecycleSettings { settings })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// A drag into Active, as one request (`thread_lifecycle` 3).
pub(crate) async fn arrange_into_active(
    manager: &crate::threads::ThreadManager,
    thread_id: &rein_protocol::ThreadId,
    placement: ActivePlacement,
    restore: bool,
    restore_unsettled_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<rein_protocol::ThreadSummary, ManagerError> {
    manager
        .arrange_thread(
            thread_id,
            ThreadArrangement::IntoActive {
                order_key: placement.order_key,
                restore,
                restore_unsettled_at,
            },
            placement.section_keys.unwrap_or_default(),
        )
        .await
}

/// No transient events: every change is a stored thread event.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
