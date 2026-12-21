//! ADR-246 on a real manager: `thread_search` and `thread_read {entries}`
//! answer in `thread_read`'s numbering, stay inside the calling thread and
//! its fork sources, and hide what a rewind cut away.

use super::*;

/// Turns Settings → Labs → Compaction checkpoints on and waits for the
/// recall index to open.
async fn recall_on(manager: &ThreadManager) {
    // The daemon's redactor: nothing is indexed without it.
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    let store = Arc::new(crate::compaction::CompactionSettingsStore::in_memory());
    store.set_checkpoints(true).expect("switch");
    manager.set_compaction_settings(store);
    assert!(
        wait_until(|| manager.thread_recall().is_some_and(|recall| recall.is_on())).await,
        "the recall index opened"
    );
}

async fn completed(events: &mut broadcast::Receiver<WireEvent>, turn_id: &TurnId) {
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), settled_turn(events, turn_id))
            .await
            .expect("the turn completed"),
        TurnStatus::Completed
    );
}

#[tokio::test]
async fn search_is_off_until_the_switch_is_on() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_recall");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "alpha"))
        .await
        .expect("create");
    completed(&mut events, &created.turn_id).await;
    let refused = manager
        .thread_search(&created.thread_id, "alpha", None, 10)
        .await
        .expect_err("off");
    assert!(refused.to_string().contains("Labs"), "{refused}");
    manager.shutdown().await;
}

#[tokio::test]
async fn search_finds_entries_by_their_numbers_and_a_rewind_hides_what_it_cut() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_recall");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    recall_on(&manager).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(
            host.clone(),
            workspace.path(),
            "Why does MemoryStore::open hang?",
        ))
        .await
        .expect("create");
    completed(&mut events, &created.turn_id).await;
    let b = manager
        .send_message(
            &created.thread_id,
            "Now the quokka migration".into(),
            Vec::new(),
        )
        .await
        .expect("send B");
    completed(&mut events, &b.turn_id).await;

    // An unrelated thread on the same computer.
    let other = manager
        .create_thread(new_thread(host, workspace.path(), "quokka elsewhere"))
        .await
        .expect("create other");
    completed(&mut events, &other.turn_id).await;

    // History: 1 the first prompt, 2 its echo, 3 B, 4 B's echo.
    let hits = manager
        .thread_search(&created.thread_id, "memory store", None, 10)
        .await
        .expect("search");
    let entries: Vec<u32> = hits.iter().map(|hit| hit.entry).collect();
    assert!(entries.contains(&1) && entries.contains(&2), "{hits:?}");
    let first = hits.iter().find(|hit| hit.entry == 1).unwrap();
    assert_eq!((first.role, first.kind), ("user", "message"));
    assert!(first.snippet.contains("MemoryStore::open"), "{first:?}");
    assert!(first.why.contains("memory"), "{first:?}");

    let quokka = manager
        .thread_search(&created.thread_id, "quokka", None, 10)
        .await
        .expect("search");
    let entries: Vec<u32> = quokka.iter().map(|hit| hit.entry).collect();
    assert_eq!(entries.len(), 2, "never the other thread's: {quokka:?}");
    assert!(
        entries.iter().all(|entry| [3, 4].contains(entry)),
        "{quokka:?}"
    );

    // Exactly the named entries; a number past the end is missing.
    let read = manager
        .thread_entries(&created.thread_id, &[3, 1, 9, 3])
        .await
        .expect("entries");
    let numbers: Vec<u32> = read.entries.iter().map(|entry| entry.entry).collect();
    assert_eq!(numbers, vec![1, 3]);
    assert_eq!(read.entries[1].text, "Now the quokka migration");
    assert_eq!(read.entries[1].role, "user");
    assert_eq!(read.missing, vec![9]);
    assert_eq!(read.total, 4);

    // Rewind B away: neither the search nor the read returns it.
    manager
        .rewind_thread(&created.thread_id, &user_item_id(&b.turn_id), false)
        .await
        .expect("edit B away");
    let after = manager
        .thread_search(&created.thread_id, "quokka", None, 10)
        .await
        .expect("search");
    assert!(after.is_empty(), "{after:?}");
    let read = manager
        .thread_entries(&created.thread_id, &[3])
        .await
        .expect("entries");
    assert!(read.entries.is_empty());
    assert_eq!(read.missing, vec![3]);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_fork_finds_its_sources_entries_but_not_what_came_after_the_fork() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_recall");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    recall_on(&manager).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(
            host,
            workspace.path(),
            "The wombat parser fails",
        ))
        .await
        .expect("create");
    completed(&mut events, &created.turn_id).await;
    let forked = manager
        .fork_thread(&created.thread_id, &created.turn_id)
        .await
        .expect("fork");
    // The source goes on after the fork.
    let later = manager
        .send_message(&created.thread_id, "zebra notes".into(), Vec::new())
        .await
        .expect("send");
    completed(&mut events, &later.turn_id).await;

    let hits = manager
        .thread_search(&forked.thread_id, "wombat parser", None, 10)
        .await
        .expect("search the fork");
    assert!(hits.iter().any(|hit| hit.entry == 1), "{hits:?}");
    let after = manager
        .thread_search(&forked.thread_id, "zebra", None, 10)
        .await
        .expect("search the fork");
    assert!(
        after.is_empty(),
        "the source's later turn is not the fork's: {after:?}"
    );
    manager.shutdown().await;
}

/// Entries a rewind removed can outrank everything the history still holds
/// (short, strong matches): the search pages past them instead of answering
/// with nothing.
#[tokio::test]
async fn removed_entries_never_crowd_out_what_the_history_still_holds() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_recall");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    recall_on(&manager).await;
    let mut events = manager.subscribe();
    // One long entry with the word once: a weak match.
    let long = format!(
        "{} the wombat importer {}",
        "alpha beta gamma ".repeat(40),
        "delta epsilon ".repeat(40)
    );
    let created = manager
        .create_thread(new_thread(host, workspace.path(), &long))
        .await
        .expect("create");
    completed(&mut events, &created.turn_id).await;
    // Twenty short, strong matches (forty entries with their echoes), more
    // than one page of candidates, then rewound away.
    let mut cut = None;
    for n in 0..20 {
        let sent = manager
            .send_message(&created.thread_id, format!("wombat {n}"), Vec::new())
            .await
            .expect("send");
        completed(&mut events, &sent.turn_id).await;
        cut.get_or_insert(sent.turn_id);
    }
    manager
        .rewind_thread(&created.thread_id, &user_item_id(&cut.unwrap()), false)
        .await
        .expect("rewind");
    let hits = manager
        .thread_search(&created.thread_id, "wombat", None, 1)
        .await
        .expect("search");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!([1, 2].contains(&hits[0].entry), "{hits:?}");
    manager.shutdown().await;
}

/// A value only `detect` knows (a vendor key the forge rules miss) never
/// comes back from `thread_search` or `thread_read {entries}`, even in the
/// person's own message.
#[tokio::test]
async fn search_and_entries_never_return_a_detect_only_secret() {
    use crate::compaction::mask::tests::fake_key;
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_recall");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    recall_on(&manager).await;
    let mut events = manager.subscribe();
    let key = fake_key("AKIA");
    let created = manager
        .create_thread(new_thread(
            host,
            workspace.path(),
            &format!("The deploy with {key} fails as unauthorized"),
        ))
        .await
        .expect("create");
    completed(&mut events, &created.turn_id).await;
    let hits = manager
        .thread_search(&created.thread_id, "unauthorized deploy", None, 10)
        .await
        .expect("search");
    assert!(!hits.is_empty());
    for hit in &hits {
        assert!(!hit.snippet.contains(&key), "{hit:?}");
    }
    assert!(
        manager
            .thread_search(&created.thread_id, &key, None, 10)
            .await
            .expect("search")
            .is_empty()
    );
    let read = manager
        .thread_entries(&created.thread_id, &[1, 2])
        .await
        .expect("entries");
    assert_eq!(read.entries.len(), 2);
    for entry in &read.entries {
        assert!(!entry.text.contains(&key), "{entry:?}");
        assert!(entry.text.contains("unauthorized"), "{entry:?}");
    }
    manager.shutdown().await;
}
