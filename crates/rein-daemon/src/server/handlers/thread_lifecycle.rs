//! Thread settlement, the archive, pins, order and visits (ADR-056), continuing turns a
//! restart cut short (ADR-117), and thread groups (ADR-145).
//!
//! Each request maps onto one [`crate::threads::ThreadManager`] command; the
//! manager writes the stored event and fires the settle hooks (guest links,
//! pull-request watches), so nothing here has side effects of its own.

use rein_protocol::{ActivePlacement, ClientRequest, ProtoError, ResponseBody, ServerFrame, Topic};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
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
            | ClientRequest::AnswerInterruptedQuestion { .. }
            | ClientRequest::SetThreadContinueAfterRestart { .. }
            | ClientRequest::VisitThread { .. }
            | ClientRequest::ArchiveThread { .. }
            | ClientRequest::UnarchiveThread { .. }
            | ClientRequest::MarkThreadUnread { .. }
            | ClientRequest::GetThreadLifecycleSettings
            | ClientRequest::SetThreadLifecycleSettings { .. }
            | ClientRequest::GetJournalSpace
            | ClientRequest::ReclaimJournalSpace
            | ClientRequest::SetThreadGroup { .. }
            | ClientRequest::RenameThreadGroup { .. }
            | ClientRequest::UngroupThreads { .. }
            | ClientRequest::PinGroupMember { .. }
            | ClientRequest::SetThreadGroupsEnabled { .. }
            | ClientRequest::SetThreadMovesEnabled { .. }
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
        ClientRequest::AnswerInterruptedQuestion {
            thread_id,
            turn_id,
            approval_id,
            answers,
        } => manager
            .answer_interrupted_question(&thread_id, &turn_id, &approval_id, &answers)
            .await
            .map(|_| ResponseBody::Ack)
            .map_err(ManagerError::into_proto),
        ClientRequest::ContinueThread { thread_id, turn_id } => manager
            .continue_thread(&thread_id, &turn_id)
            .await
            .map(|_| ResponseBody::Ack)
            .map_err(ManagerError::into_proto),
        ClientRequest::SetThreadContinueAfterRestart { thread_id, enabled } => ack(manager
            .set_thread_continue_after_restart(&thread_id, enabled)
            .await),
        ClientRequest::VisitThread { thread_id } => ack(manager.visit_thread(&thread_id).await),
        ClientRequest::ArchiveThread { thread_id } => ack(manager.archive_thread(&thread_id).await),
        ClientRequest::UnarchiveThread { thread_id } => {
            ack(manager.unarchive_thread(&thread_id).await)
        }
        ClientRequest::MarkThreadUnread { thread_id } => {
            ack(manager.mark_thread_unread(&thread_id).await)
        }
        ClientRequest::GetThreadLifecycleSettings => {
            Ok(settings_body(manager.thread_lifecycle_settings().await))
        }
        ClientRequest::SetThreadLifecycleSettings { mut settings } => {
            // Only the dedicated Labs request may change this opt-in.
            // A stale general settings form must not turn transfers back on.
            settings.thread_moves = None;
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
            Ok(settings_body(settings))
        }
        ClientRequest::GetJournalSpace => manager
            .journal_space()
            .await
            .map(|space| ResponseBody::JournalSpace { space })
            .map_err(ManagerError::into_proto),
        ClientRequest::ReclaimJournalSpace => {
            let space = manager
                .reclaim_journal_space()
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "threads.journal_space_reclaimed",
                None,
                None,
                serde_json::to_value(&space).unwrap_or_default(),
            );
            Ok(ResponseBody::JournalSpace { space })
        }
        ClientRequest::SetThreadGroup { thread_id, group } => {
            ack(manager.set_thread_group(&thread_id, group).await)
        }
        ClientRequest::RenameThreadGroup { group } => {
            let id = group.id.clone();
            let threads = manager
                .rename_thread_group(group)
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "threads.group_renamed",
                Some("thread_group"),
                Some(&id),
                serde_json::json!({ "threads": threads }),
            );
            Ok(ResponseBody::ThreadGroupChanged { threads })
        }
        ClientRequest::UngroupThreads {
            group_id,
            joined_before,
            thread_ids,
        } => {
            let threads = manager
                .ungroup_members(&group_id, joined_before, thread_ids.as_deref())
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "threads.group_ungrouped",
                Some("thread_group"),
                Some(&group_id),
                serde_json::json!({ "threads": threads, "joined_before": joined_before }),
            );
            Ok(ResponseBody::ThreadGroupChanged { threads })
        }
        ClientRequest::PinGroupMember {
            thread_id,
            group_id,
            pinned,
        } => ack(manager
            .pin_group_member(&thread_id, &group_id, pinned)
            .await),
        ClientRequest::SetThreadMovesEnabled { enabled } => {
            let settings = manager
                .set_thread_moves_enabled(enabled)
                .await
                .map_err(ManagerError::into_proto)?;
            Ok(settings_body(settings))
        }
        ClientRequest::SetThreadGroupsEnabled { enabled } => {
            let settings = manager
                .set_thread_groups_enabled(enabled)
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "threads.groups_switch_changed",
                Some("setting"),
                Some("thread_groups"),
                serde_json::json!({ "enabled": enabled }),
            );
            Ok(settings_body(settings))
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// The settings as a client reads them: without the keep-awake switch where
/// this daemon cannot keep the computer awake (ADR-262).
fn settings_body(mut settings: rein_protocol::ThreadLifecycleSettings) -> ResponseBody {
    if !crate::keep_awake::supported() {
        settings.keep_awake = None;
    }
    ResponseBody::ThreadLifecycleSettings { settings }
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

/// Every change is a stored thread event, except the Thread groups switch
/// (ADR-145), which every connection hears at once so each device lists
/// this machine's threads in or out of their groups.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let groups = forward_loop(
        conn.state.manager.subscribe_thread_groups(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "thread groups switch",
            topic: Some(Topic::Threads),
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |enabled: bool, _last| {
            Some(ForwardFrame::transient(ServerFrame::ThreadGroupsChanged {
                enabled,
            }))
        },
    );
    let moves = forward_loop(
        conn.state.manager.subscribe_thread_moves(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "thread moves switch",
            topic: Some(Topic::Threads),
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |enabled: bool, _last| {
            Some(ForwardFrame::transient(ServerFrame::ThreadMovesChanged {
                enabled,
            }))
        },
    );
    let damage = damage_counts(conn);
    tokio::spawn(async move {
        tokio::select! { _ = groups => (), _ = moves => (), _ = damage => () }
    })
}

/// Subscribe delivers a current count, closing the gap since Hello. While
/// the connection is busy only the most recent count needs to survive.
fn damage_counts(conn: &Connection) -> impl Future<Output = ()> + Send + 'static + use<> {
    let mut watching = conn.watch_damage.subscribe();
    let mut counts = conn.state.manager.watch_damaged_count();
    let tx = conn.tx.clone();
    let gate = conn.answer_gate.clone();
    let devices = conn.state.devices.clone();
    let origin = conn.origin.clone();
    let grant = crate::server::Permission::new(move || {
        crate::remote::authorize_scopes(&devices, &origin, &ClientRequest::ListDamagedThreads)
    });
    async move {
        loop {
            tokio::select! {
                result = watching.changed() => if result.is_err() {return},
                result = counts.changed() => if result.is_err() {return},
            }
            if !*watching.borrow() || grant.check().is_err() {
                continue;
            }
            // Neither a stale Hello nor a list already being written may
            // follow the count that corrects it. Check access at write too.
            let _answer = gate.read().await;
            let Ok(slot) = tx.reserve().await else { return };
            if !*watching.borrow_and_update() || grant.check().is_err() {
                continue;
            }
            let count = *counts.borrow_and_update();
            if let Ok(text) =
                serde_json::to_string(&ServerFrame::DamagedThreadCountChanged { count })
            {
                slot.send(crate::server::Outbound::Text(text).guarded(Some(grant.clone())));
            }
        }
    }
}
