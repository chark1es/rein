//! A native fork's copy of its source's memory deliveries (ADR-243, council
//! B7): the fork is written with a marker, the copy is retried until it
//! completes (before the fork's first prompt, and at the next start after a
//! crash), and only a completed copy clears the marker.

use std::collections::VecDeque;

use rein_harness::SentPrompts;

use super::*;
use crate::memory::{MemoryContextRequest, MemoryContextSource, PreparedMemory};

/// One `inherit_deliveries` call: source, fork, copied turns.
type Call = (ThreadId, ThreadId, Vec<TurnId>);

/// Memory that only copies: every copy is recorded, and answers from
/// `answers` in order (complete once they run out).
#[derive(Default)]
struct Copies {
    calls: std::sync::Mutex<Vec<Call>>,
    answers: std::sync::Mutex<VecDeque<bool>>,
}

impl Copies {
    fn answering(answers: &[bool]) -> Arc<Self> {
        Arc::new(Self {
            calls: Default::default(),
            answers: std::sync::Mutex::new(answers.iter().copied().collect()),
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl MemoryContextSource for Copies {
    fn warm(&self, _workspace_path: &str) {}

    async fn prompt_context(&self, _request: MemoryContextRequest) -> Option<PreparedMemory> {
        None
    }

    async fn still_valid(&self, _prepared: &PreparedMemory) -> bool {
        false
    }

    fn still_fresh(&self, _prepared: &PreparedMemory) -> bool {
        false
    }

    fn delivered(&self, _prepared: PreparedMemory, _turn_id: Option<TurnId>) {}

    fn note_timeout(&self) {}

    async fn inherit_deliveries(
        &self,
        from: &ThreadId,
        to: &ThreadId,
        _since: Option<DateTime<Utc>>,
        turns: &[TurnId],
        _untagged_until: DateTime<Utc>,
    ) -> bool {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((from.clone(), to.clone(), turns.to_vec()));
        self.answers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or(true)
    }
}

/// The fork's stored marker, as the journal holds it.
async fn stored_marker(
    journal: &Arc<dyn Journal>,
    fork: &ThreadId,
) -> Option<crate::instructions::MemoryInheritance> {
    journal
        .list_threads()
        .await
        .expect("threads")
        .into_iter()
        .find(|meta| meta.thread_id == *fork)
        .expect("the fork's row")
        .instructions
        .memory_inherit
}

/// Waits until the fork's stored marker is gone.
async fn marker_cleared(journal: &Arc<dyn Journal>, fork: &ThreadId) {
    let started = std::time::Instant::now();
    while stored_marker(journal, fork).await.is_some() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the fork's copy never completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn forked_source(
    journal: &Arc<dyn Journal>,
    memory: Arc<Copies>,
) -> (
    ThreadManager,
    SentPrompts,
    ThreadId,
    TurnId,
    ThreadId,
    tempfile::TempDir,
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_fork_memory");
    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(journal)).await;
    manager.set_memory_source(memory);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "remember the parser"))
        .await
        .expect("create");
    settled_turn(&mut events, &created.turn_id).await;
    let fork = manager
        .fork_thread(&created.thread_id, &created.turn_id)
        .await
        .expect("fork");
    (
        manager,
        prompts,
        created.thread_id,
        created.turn_id,
        fork.thread_id,
        workspace,
    )
}

/// The copy right after the fork could not complete (a delivery of the
/// source was still being recorded): the fork's row keeps the marker, and
/// the fork's first prompt completes the copy before memory is read for it.
#[tokio::test]
async fn an_unfinished_fork_copy_completes_before_the_forks_first_prompt() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let memory = Copies::answering(&[false]);
    let (manager, prompts, source, turn, fork, _workspace) =
        forked_source(&journal, Arc::clone(&memory)).await;
    assert_eq!(
        memory.calls(),
        [(source.clone(), fork.clone(), vec![turn.clone()])],
        "the fork copies its source's deliveries of the turns it copied"
    );
    let marker = stored_marker(&journal, &fork)
        .await
        .expect("an unfinished copy keeps its marker on the fork's row");
    assert_eq!(marker.source, source);
    assert_eq!(marker.turns, std::slice::from_ref(&turn));

    manager
        .send_message(&fork, "carry on".into(), Vec::new())
        .await
        .expect("send");
    assert!(
        wait_until(|| prompts.get().len() >= 2).await,
        "{:?}",
        prompts.get()
    );
    assert_eq!(
        memory.calls().len(),
        2,
        "the first prompt copied again: {:?}",
        memory.calls()
    );
    assert_eq!(stored_marker(&journal, &fork).await, None);
    manager.shutdown().await;
}

/// A crash right after the fork, before its copy completed: the next start
/// finishes it as soon as memory is attached, with the same source and
/// turns, and clears the marker.
#[tokio::test]
async fn a_fork_copy_a_crash_cut_short_completes_at_the_next_start() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let first_memory = Copies::answering(&[false]);
    let (first, _prompts, source, turn, fork, _workspace) =
        forked_source(&journal, Arc::clone(&first_memory)).await;
    assert!(stored_marker(&journal, &fork).await.is_some());
    // A crash: nothing shuts the manager down.
    drop(first);

    let second = open_test_manager_with_journal(
        FakeHarness::new(),
        HostId::new("host_fork_memory"),
        Arc::clone(&journal),
    )
    .await;
    let second_memory = Copies::answering(&[]);
    second.set_memory_source(Arc::clone(&second_memory) as Arc<dyn MemoryContextSource>);
    marker_cleared(&journal, &fork).await;
    assert_eq!(
        second_memory.calls(),
        [(source, fork, vec![turn])],
        "the restart copied what the fork's marker names"
    );
    second.shutdown().await;
}
