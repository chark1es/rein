//! Stopping a workflow the harness runs by itself leaves the conversation
//! around it running.

use super::*;
use rein_harness::NativeWorkflow;
use rein_protocol::NativeSubagentStatus;

fn workflow(id: &str, status: NativeSubagentStatus) -> NativeWorkflow {
    NativeWorkflow {
        task_id: id.into(),
        tool_call_id: Some(format!("toolu_{id}")),
        label: Some("review changes".into()),
        status,
    }
}

#[tokio::test]
async fn stopping_a_workflow_keeps_the_session_and_its_turns() {
    let (harness, workflows) = FakeHarness::new().with_native_workflows(vec![
        workflow("w1", NativeSubagentStatus::Running),
        workflow("w2", NativeSubagentStatus::Running),
    ]);
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (harness, sessions) = harness.with_session_count();
    let (harness, interrupts) = harness.with_interrupt_count();
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(harness).await;

    let stopped = manager
        .stop_native_workflow(&thread_id, " w1 ")
        .await
        .expect("stop by task id");
    assert!(!stopped.already_ended);
    assert_eq!(stopped.workflow.task_id, "w1");
    assert_eq!(stopped.workflow.status, NativeSubagentStatus::Stopped);
    let statuses: Vec<_> = manager
        .native_workflows(&thread_id)
        .await
        .expect("listed")
        .into_iter()
        .map(|workflow| workflow.status)
        .collect();
    assert_eq!(
        statuses,
        vec![NativeSubagentStatus::Stopped, NativeSubagentStatus::Running],
        "the other workflow goes on"
    );

    // The launching tool call names the same coordinator.
    manager
        .stop_native_workflow(&thread_id, "toolu_w2")
        .await
        .expect("stop by tool call");
    assert_eq!(workflows.stops(), vec!["w1", "w2"]);

    // Stopping it again sends nothing.
    let again = manager
        .stop_native_workflow(&thread_id, "w1")
        .await
        .expect("already ended");
    assert!(again.already_ended);
    assert_eq!(workflows.stops().len(), 2);

    assert_eq!(interrupts.get(), 0);
    assert_eq!(shutdowns.get(), 0);
    assert_eq!(sessions.get(), 1);
    assert!(session_is_live(&manager, &thread_id).await);
    manager.shutdown().await;
}

#[tokio::test]
async fn only_a_workflow_the_harness_reported_is_stopped() {
    let (harness, workflows) = FakeHarness::new()
        .with_native_workflows(vec![workflow("w1", NativeSubagentStatus::Running)]);
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(harness).await;
    let unknown = manager.stop_native_workflow(&thread_id, "a1").await;
    assert!(
        matches!(unknown, Err(ManagerError::NotFound(_))),
        "{unknown:?}"
    );
    let blank = manager.stop_native_workflow(&thread_id, "  ").await;
    assert!(
        matches!(blank, Err(ManagerError::InvalidRequest(_))),
        "{blank:?}"
    );
    assert!(workflows.stops().is_empty(), "nothing was sent");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_stop_the_harness_does_not_confirm_is_not_reported_as_stopped() {
    let (harness, workflows) = FakeHarness::new()
        .with_native_workflows(vec![workflow("w1", NativeSubagentStatus::Running)]);
    workflows.leave_stops_unconfirmed();
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(harness).await;
    let asked = manager
        .stop_native_workflow_within(&thread_id, "w1", Duration::from_millis(120))
        .await
        .expect("accepted");
    assert_eq!(workflows.stops(), vec!["w1"]);
    assert!(!asked.already_ended);
    assert_eq!(asked.workflow.status, NativeSubagentStatus::Running);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_harness_without_workflows_says_so() {
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(FakeHarness::new()).await;
    let refused = manager.stop_native_workflow(&thread_id, "w1").await;
    assert!(
        matches!(refused, Err(ManagerError::Unsupported(_))),
        "{refused:?}"
    );
    manager.shutdown().await;
}
