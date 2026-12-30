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
    assert!(manager.ungroup_threads("g1", None).await.is_err());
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

    assert_eq!(
        manager.ungroup_threads("g1", None).await.expect("ungroup"),
        2
    );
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

/// A late ungroup (sent when an offline computer came back) carries the
/// newest join time the device saw: an older member leaves, one that joined
/// the group after it stays.
#[tokio::test]
async fn a_late_ungroup_leaves_members_that_joined_after_its_cutoff() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    groups_on(&manager, true).await;
    let older = finished(&manager, &host, workspace.path(), "Older").await;
    let newer = finished(&manager, &host, workspace.path(), "Newer").await;
    let seen = manager
        .set_thread_group(&older.thread_id, Some(group("g1", "Beta", 0)))
        .await
        .expect("join")
        .group
        .expect("in the group")
        .joined_at;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let later = manager
        .set_thread_group(&newer.thread_id, Some(group("g1", "Beta", 0)))
        .await
        .expect("join")
        .group
        .expect("in the group")
        .joined_at;
    assert!(later > seen, "the second member joined later");

    assert_eq!(
        manager
            .ungroup_threads("g1", Some(seen))
            .await
            .expect("ungroup"),
        1
    );
    let left = |id: &ThreadId| {
        let manager = &manager;
        let id = id.clone();
        async move {
            manager
                .thread_summary(&id)
                .await
                .expect("summary")
                .group
                .map(|group| group.id)
        }
    };
    assert_eq!(left(&older.thread_id).await, None, "the older member left");
    assert_eq!(
        left(&newer.thread_id).await.as_deref(),
        Some("g1"),
        "the newer member stays"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_late_join_does_not_extend_an_ungroup_to_other_members() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    groups_on(&manager, true).await;
    let other = finished(&manager, &host, workspace.path(), "Other device")
        .await
        .thread_id;
    let late = finished(&manager, &host, workspace.path(), "Pending join")
        .await
        .thread_id;
    manager
        .set_thread_group(&other, Some(group("g1", "Beta", 0)))
        .await
        .unwrap();
    let joined = manager
        .set_thread_group(&late, Some(group("g1", "Beta", 0)))
        .await
        .unwrap()
        .group
        .unwrap()
        .joined_at;
    let ids = [late.clone(), ThreadId::new("unknown"), late.clone()];
    assert!(
        manager
            .ungroup_members("g1", None, Some(&vec![late.clone(); MAX_GROUP_THREADS + 1]))
            .await
            .is_err()
    );
    assert_eq!(
        manager
            .ungroup_members("g1", None, Some(&[]))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        manager
            .ungroup_members("g2", Some(joined), Some(&ids))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        manager
            .ungroup_members(
                "g1",
                Some(joined - chrono::Duration::milliseconds(1)),
                Some(&ids)
            )
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        manager
            .ungroup_members("g1", Some(joined), Some(&ids))
            .await
            .unwrap(),
        1
    );
    assert!(manager.thread_summary(&late).await.unwrap().group.is_none());
    assert!(
        manager
            .thread_summary(&other)
            .await
            .unwrap()
            .group
            .is_some()
    );
    manager.shutdown().await;
}

/// Group times are stamped at millisecond precision, the precision a client
/// reads them at: two members that joined in the same millisecond share one
/// join time, so an ungroup whose cutoff is either one's takes out both.
#[tokio::test]
async fn members_that_join_in_one_millisecond_leave_with_one_cutoff() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        FakeHarness::new(),
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    groups_on(&manager, true).await;
    let first = finished(&manager, &host, workspace.path(), "First").await;
    let second = finished(&manager, &host, workspace.path(), "Second").await;

    // 100 µs into a millisecond, then 800 µs later: the same millisecond.
    let into = i64::from(clock.now().timestamp_subsec_nanos() % 1_000_000);
    clock.shift_wall(chrono::Duration::nanoseconds(100_000 - into));
    let joined = |id: &ThreadId| {
        let manager = &manager;
        let id = id.clone();
        async move {
            manager
                .set_thread_group(&id, Some(group("g1", "Beta", 0)))
                .await
                .expect("join")
                .group
                .expect("in the group")
                .joined_at
        }
    };
    let first_at = joined(&first.thread_id).await;
    clock.shift_wall(chrono::Duration::microseconds(800));
    let second_at = joined(&second.thread_id).await;
    assert_eq!(
        first_at.timestamp_subsec_nanos() % 1_000_000,
        0,
        "whole milliseconds"
    );
    assert_eq!(first_at, second_at, "one millisecond, one join time");

    // The cutoff a client picks from the list is either member's time.
    assert_eq!(
        manager
            .ungroup_threads("g1", Some(first_at))
            .await
            .expect("ungroup"),
        2
    );
    for id in [&first.thread_id, &second.thread_id] {
        let summary = manager.thread_summary(id).await.expect("summary");
        assert_eq!(summary.group, None, "both left");
    }

    // A fork made in the same millisecond as its source's join: both leave.
    let source = finished(&manager, &host, workspace.path(), "Source").await;
    let fork = manager
        .fork_thread(&source.thread_id, &source.turn_id)
        .await
        .expect("fork");
    let made = fork.summary.group.expect("the fork joined a new group");
    assert_eq!(made.named_at.timestamp_subsec_nanos() % 1_000_000, 0);
    let cutoff = manager
        .thread_summary(&source.thread_id)
        .await
        .expect("summary")
        .group
        .expect("the source joined too")
        .joined_at;
    assert_eq!(
        manager
            .ungroup_threads(&made.id, Some(cutoff))
            .await
            .expect("ungroup"),
        2
    );
    manager.shutdown().await;
}

/// A queued Pin group or Unpin group reaches a thread only while it is still
/// in that group; the group is checked on the daemon, under the thread's lock.
#[tokio::test]
async fn a_group_pin_changes_only_threads_still_in_the_group() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    groups_on(&manager, true).await;
    let member = finished(&manager, &host, workspace.path(), "Member").await;
    let left = finished(&manager, &host, workspace.path(), "Left").await;
    for id in [&member.thread_id, &left.thread_id] {
        manager
            .set_thread_group(id, Some(group("g1", "Beta", 0)))
            .await
            .expect("join");
    }
    manager
        .set_thread_group(&left.thread_id, None)
        .await
        .expect("leave");

    let pinned = |id: &ThreadId, pin: bool| {
        let manager = &manager;
        let id = id.clone();
        async move {
            manager
                .pin_group_member(&id, "g1", pin)
                .await
                .expect("answered")
                .pinned
        }
    };
    assert!(pinned(&member.thread_id, true).await, "a member is pinned");
    assert!(
        !pinned(&left.thread_id, true).await,
        "a thread that left is not"
    );

    // Unpin: a thread pinned outside the group keeps its pin.
    manager
        .pin_thread(&left.thread_id, None)
        .await
        .expect("pin");
    assert!(
        !pinned(&member.thread_id, false).await,
        "a member is unpinned"
    );
    assert!(
        pinned(&left.thread_id, false).await,
        "a thread that left keeps its pin"
    );
    manager.shutdown().await;
}

/// The Labs switch changes only itself: another device's stale copy of the
/// lifecycle settings never reaches this computer through it.
#[tokio::test]
async fn the_groups_switch_changes_nothing_else() {
    let host = HostId::new("host_groups");
    let manager = open_test_manager(FakeHarness::new(), host).await;
    let own = ThreadLifecycleSettings {
        auto_settle_after_days: Some(3),
        settle_on_merge: false,
        keep_pull_requests: true,
        continue_after_restart: false,
        thread_groups: Some(false),
        ..ThreadLifecycleSettings::default()
    };
    manager
        .set_thread_lifecycle_settings(own.clone())
        .await
        .expect("save");
    let saved = manager
        .set_thread_groups_enabled(true)
        .await
        .expect("switch");
    assert_eq!(
        saved,
        ThreadLifecycleSettings {
            thread_groups: Some(true),
            ..own.clone()
        }
    );
    assert!(manager.thread_groups_enabled().await);
    assert_eq!(manager.thread_lifecycle_settings().await, saved);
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
