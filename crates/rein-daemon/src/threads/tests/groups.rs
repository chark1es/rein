//! ADR-145 on a real manager: thread groups are stored on each thread's row,
//! survive a restart, rename only forward, ungroup, refuse while the switch
//! is off, and forks join their source's group.

use rein_protocol::{ThreadGroup, ThreadLifecycleSettings};

use super::*;
use crate::threads::groups::{fork_group, groupable, membership};

fn group(id: &str, name: &str, at_secs: i64) -> ThreadGroup {
    ThreadGroup {
        id: id.into(),
        name: name.into(),
        named_at: DateTime::from_timestamp(1_800_000_000 + at_secs, 0).expect("time"),
    }
}

async fn groups_on(manager: &ThreadManager, on: bool) {
    manager
        .set_thread_lifecycle_settings(ThreadLifecycleSettings {
            thread_groups: Some(on),
            ..ThreadLifecycleSettings::default()
        })
        .await
        .expect("save settings");
}

async fn finished(
    manager: &ThreadManager,
    host: &HostId,
    workspace: &std::path::Path,
    prompt: &str,
) -> CreatedThread {
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace, prompt))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    created
}

#[tokio::test]
async fn groups_are_refused_while_the_switch_is_off() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = finished(&manager, &host, workspace.path(), "Ship the beta").await;
    assert!(!manager.thread_groups_enabled().await, "off by default");
    let error = manager
        .set_thread_group(&created.thread_id, Some(group("g1", "Beta", 0)))
        .await
        .expect_err("off refuses");
    assert!(matches!(error, ManagerError::Refused { .. }), "{error:?}");
    assert!(manager.ungroup_threads("g1").await.is_err());
    assert!(
        manager
            .rename_thread_group(group("g1", "Beta", 1))
            .await
            .is_err()
    );
    // A start in a group while it is off is an ordinary thread.
    assert!(
        manager
            .join_new_thread_group(&created.thread_id, group("g1", "Beta", 0))
            .await
            .expect("ignored")
            .is_none()
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_group_is_stored_on_the_row_and_survives_a_restart() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    groups_on(&manager, true).await;
    let created = finished(&manager, &host, workspace.path(), "Ship the beta").await;
    let summary = manager
        .set_thread_group(&created.thread_id, Some(group("g1", "Beta", 0)))
        .await
        .expect("join");
    let joined = *summary.group.clone().expect("in the group");
    assert_eq!((joined.id.as_str(), joined.name.as_str()), ("g1", "Beta"));

    // Joining again with an older name keeps the newer name and the place.
    let again = manager
        .set_thread_group(&created.thread_id, Some(group("g1", "Old", -10)))
        .await
        .expect("rejoin");
    assert_eq!(again.group.as_deref(), Some(&joined));
    manager.shutdown().await;

    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    let summary = reopened
        .thread_summary(&created.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.group.as_deref(), Some(&joined));
    reopened.shutdown().await;
}

#[tokio::test]
async fn rename_moves_only_forward_and_ungroup_empties_the_group() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    groups_on(&manager, true).await;
    let first = finished(&manager, &host, workspace.path(), "One").await;
    let second = finished(&manager, &host, workspace.path(), "Two").await;
    let other = finished(&manager, &host, workspace.path(), "Three").await;
    for thread in [&first, &second] {
        manager
            .set_thread_group(&thread.thread_id, Some(group("g1", "Beta", 10)))
            .await
            .expect("join");
    }
    manager
        .set_thread_group(&other.thread_id, Some(group("g2", "Other", 10)))
        .await
        .expect("join");

    // A rename an offline computer sends late, older than the one stored, changes nothing.
    assert_eq!(
        manager
            .rename_thread_group(group("g1", "Stale", 5))
            .await
            .expect("rename"),
        0
    );
    assert_eq!(
        manager
            .rename_thread_group(group("g1", "Launch", 20))
            .await
            .expect("rename"),
        2
    );
    // Asking twice is harmless.
    assert_eq!(
        manager
            .rename_thread_group(group("g1", "Launch", 20))
            .await
            .expect("rename"),
        0
    );
    let summary = manager
        .thread_summary(&second.thread_id)
        .await
        .expect("summary");
    assert_eq!(
        summary.group.as_ref().map(|group| group.name.as_str()),
        Some("Launch")
    );
    let other_summary = manager
        .thread_summary(&other.thread_id)
        .await
        .expect("summary");
    assert_eq!(
        other_summary
            .group
            .as_ref()
            .map(|group| group.name.as_str()),
        Some("Other")
    );

    assert_eq!(manager.ungroup_threads("g1").await.expect("ungroup"), 2);
    let summary = manager
        .thread_summary(&first.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.group, None);
    assert!(
        manager
            .thread_summary(&other.thread_id)
            .await
            .expect("summary")
            .group
            .is_some()
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_fork_joins_its_sources_group_or_starts_one_with_it() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;

    // Off: a fork is an ordinary thread.
    let plain = finished(&manager, &host, workspace.path(), "Plain").await;
    let fork = manager
        .fork_thread(&plain.thread_id, &plain.turn_id)
        .await
        .expect("fork");
    assert_eq!(fork.summary.group, None);

    groups_on(&manager, true).await;
    let source = finished(&manager, &host, workspace.path(), "Refactor the parser").await;
    let first_fork = manager
        .fork_thread(&source.thread_id, &source.turn_id)
        .await
        .expect("fork");
    let made = first_fork
        .summary
        .group
        .clone()
        .expect("the fork joined a new group");
    let source_group = manager
        .thread_summary(&source.thread_id)
        .await
        .expect("summary")
        .group
        .expect("the source joined it too");
    assert_eq!(made.id, source_group.id);
    let source_title = manager
        .thread_summary(&source.thread_id)
        .await
        .expect("summary")
        .title;
    assert_eq!(made.name, source_title, "named after the source");

    // A second fork joins the same group.
    let second_fork = manager
        .fork_thread(&source.thread_id, &source.turn_id)
        .await
        .expect("fork");
    assert_eq!(
        second_fork.summary.group.map(|group| group.id),
        Some(made.id.clone())
    );

    // A thread taken out of its group gets a new group with its next fork,
    // never the one it left.
    manager
        .set_thread_group(&source.thread_id, None)
        .await
        .expect("leave");
    let third = manager
        .fork_thread(&source.thread_id, &source.turn_id)
        .await
        .expect("fork");
    let fresh = third.summary.group.expect("a new group");
    assert_ne!(fresh.id, made.id);
    manager.shutdown().await;
}

#[test]
fn subagents_and_side_chats_never_join_a_group() {
    let now = Utc::now();
    let mut meta = ThreadMeta::for_tests(
        ThreadId::new("th_a"),
        HostId::new("host"),
        HarnessKind::ClaudeCode,
        now,
    );
    assert!(groupable(&meta));
    meta.side_chat_of = Some(ThreadId::new("th_parent"));
    assert!(!groupable(&meta));
    assert!(fork_group(&meta, now).is_none());
    meta.side_chat_of = None;
    meta.parent_thread_id = Some(ThreadId::new("th_parent"));
    assert!(!groupable(&meta));
}

#[test]
fn joining_the_same_group_keeps_the_join_time_and_the_newer_name() {
    let joined = Utc::now() - chrono::Duration::hours(2);
    let current = membership(None, group("g1", "Beta", 10), joined);
    assert_eq!(current.joined_at, joined);
    let newer = membership(Some(&current), group("g1", "Launch", 20), Utc::now());
    assert_eq!((newer.name.as_str(), newer.joined_at), ("Launch", joined));
    let older = membership(Some(&newer), group("g1", "Beta", 10), Utc::now());
    assert_eq!(older.name, "Launch");
    let moved = membership(Some(&newer), group("g2", "Other", 0), Utc::now());
    assert!(
        moved.joined_at > joined,
        "moving to another group joins it now"
    );
}
