//! A turn never launches a harness CLI an update is replacing (ADR-227,
//! t3code #55391): its session start waits for the update, says so in the
//! thread, and starts once the update has finished. Other harnesses start as
//! usual.

use super::*;
use crate::harness_versions::UpdateGate;

#[tokio::test]
async fn a_turn_waits_for_an_update_of_its_cli_while_another_harness_starts() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (claude, claude_sessions) = FakeHarness::new().with_session_count();
    let (codex, codex_sessions) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_session_count();
    let manager = open_switch_manager(claude, codex).await;
    let gate = UpdateGate::new();
    manager.set_update_gate(gate.clone());
    let mut events = manager.subscribe();

    // Claude Code's CLI is being replaced.
    let updating = gate.close(HarnessKind::ClaudeCode);

    // A Codex thread is not held by it.
    let mut codex_thread = new_thread(host.clone(), workspace.path(), "codex");
    codex_thread.harness = HarnessKind::Codex;
    manager.create_thread(codex_thread).await.expect("codex");
    tokio::time::timeout(Duration::from_secs(10), codex_sessions.wait_for(1))
        .await
        .expect("a Codex session starts during a Claude Code update");

    // A Claude Code thread waits, and says why.
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "claude"))
        .await
        .expect("claude");
    let notice = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = next_event(&mut events).await;
            if let Event::Error {
                thread_id: Some(thread_id),
                message,
                retryable,
                ..
            } = wire.event
                && thread_id == created.thread_id
            {
                return (message, retryable);
            }
        }
    })
    .await
    .expect("the waiting thread says why");
    assert!(notice.0.contains("being updated"), "{}", notice.0);
    assert!(!notice.1, "a wait is not a failure");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        claude_sessions.get(),
        0,
        "no Claude Code process starts while its CLI is being replaced"
    );

    // The update ends: the turn starts on the new CLI and completes.
    drop(updating);
    tokio::time::timeout(Duration::from_secs(10), claude_sessions.wait_for(1))
        .await
        .expect("the session starts once the update finished");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let wire = next_event(&mut events).await;
                if let Event::TurnCompleted {
                    thread_id, status, ..
                } = wire.event
                    && thread_id == created.thread_id
                {
                    return status;
                }
            }
        })
        .await
        .expect("the waiting turn completes"),
        TurnStatus::Completed
    );
    manager.shutdown().await;
}
