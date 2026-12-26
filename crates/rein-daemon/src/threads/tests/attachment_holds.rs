//! A refused message leaves none of its files on the thread, and one that was
//! accepted, or may have been delivered, keeps them.

use super::*;
use crate::blobs::{BlobStore, UploadOwner};
use crate::threads::agent_delivery::AgentMessage;

/// The real store, which can press the person's Stop on a thread right after
/// it took a message's files there.
struct StopWhileResolving {
    store: Arc<BlobStore>,
    stop: std::sync::Mutex<Option<ThreadHandle>>,
}

#[async_trait::async_trait]
impl AttachmentResolver for StopWhileResolving {
    async fn resolve(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
    ) -> Result<Vec<Attachment>, BlobError> {
        self.store.resolve(thread_id, ids).await
    }

    async fn release(&self, thread_id: &ThreadId, ids: &[AttachmentId]) -> Result<(), BlobError> {
        AttachmentResolver::release(self.store.as_ref(), thread_id, ids).await
    }

    async fn resolve_for(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
        holder: &str,
    ) -> Result<Vec<Attachment>, BlobError> {
        let resolved = self.store.resolve_for(thread_id, ids, holder).await?;
        let stop = self.stop.lock().unwrap().take();
        if let Some(handle) = stop {
            handle.lock().await.meta.restart.stopped_at = Some(Utc::now());
        }
        Ok(resolved)
    }

    async fn confirm_hold(&self, holder: &str) -> Result<(), BlobError> {
        self.store.confirm_hold(holder).await
    }

    async fn release_hold(&self, holder: &str) -> Result<(), BlobError> {
        self.store.release_hold(holder).await
    }
}

struct Setup {
    manager: ThreadManager,
    resolver: Arc<StopWhileResolving>,
    created: CreatedThread,
    file: AttachmentId,
    events: broadcast::Receiver<WireEvent>,
    dir: tempfile::TempDir,
    _workspace: tempfile::TempDir,
}

impl Setup {
    /// A thread on `harness` with its first prompt sent, and one uploaded file.
    async fn new(harness: FakeHarness, kind: HarnessKind) -> Self {
        let workspace = tempfile::tempdir().expect("workspace");
        let dir = tempfile::tempdir().expect("store dir");
        let store = Arc::new(
            BlobStore::open(
                dir.path().join("blobs"),
                dir.path().join("attachments"),
                1024 * 1024,
                Duration::from_secs(60),
            )
            .await
            .expect("store"),
        );
        let bytes = b"what the other agent found";
        let upload = store
            .begin_upload(UploadOwner::Local, "notes.txt", bytes.len() as u64, None)
            .expect("upload");
        store
            .append_chunk(UploadOwner::Local, upload.stream_id, 0, bytes)
            .expect("chunk");
        let file = store
            .commit_upload(
                UploadOwner::Local,
                &upload.upload_id,
                blake3::hash(bytes).to_hex().as_str(),
            )
            .await
            .expect("commit")
            .id;
        let resolver = Arc::new(StopWhileResolving {
            store,
            stop: std::sync::Mutex::new(None),
        });
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let host = HostId::new("host_holds");
        let manager = ThreadManager::open(
            journal,
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
            host.clone(),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            Some(Arc::clone(&resolver) as Arc<dyn AttachmentResolver>),
        )
        .await
        .expect("manager");
        let events = manager.subscribe();
        let created = manager
            .create_thread(NewThread {
                harness: kind,
                ..new_thread(host, workspace.path(), "first")
            })
            .await
            .expect("create");
        Self {
            manager,
            resolver,
            created,
            file,
            events,
            dir,
            _workspace: workspace,
        }
    }

    /// The file's references, and the copies in the thread's folder.
    async fn kept(&self) -> (i64, usize) {
        let folder = self
            .dir
            .path()
            .join("attachments")
            .join(self.created.thread_id.as_str());
        let copies = std::fs::read_dir(folder).map_or(0, |entries| entries.count());
        let refs = self.resolver.store.refcount(&self.file).await;
        (refs.expect("refcount"), copies)
    }

    /// Presses Stop on the thread once the next message's files are taken.
    async fn stop_during_next_resolve(&self) {
        let handle = self.manager.inner.handle(&self.created.thread_id).await;
        *self.resolver.stop.lock().unwrap() = Some(handle.expect("handle"));
    }

    /// Sends the file as the agent of another thread.
    async fn send_from_agent(&self, after_stop: bool) -> Result<AcceptedMessage, ManagerError> {
        self.manager
            .deliver_agent_message(
                &self.created.thread_id,
                AgentMessage {
                    from: &ThreadId::new("th_sender"),
                    title: "Sender",
                    mark: None,
                    text: "see the notes",
                    attachments: vec![self.file.clone()],
                    mode: SendMode::Queue,
                    turn_id: None,
                    message_id: Some("m1"),
                    after_stop,
                },
            )
            .await
    }
}

#[tokio::test]
async fn a_stop_while_files_are_taken_leaves_none_and_a_retry_keeps_them() {
    let mut setup = Setup::new(FakeHarness::new(), HarnessKind::ClaudeCode).await;
    next_turn_status(&mut setup.events).await;

    setup.stop_during_next_resolve().await;
    let refused = setup.send_from_agent(false).await;
    assert!(
        matches!(refused, Err(ManagerError::Refused { .. })),
        "the Stop refuses the message, got {refused:?}"
    );
    assert_eq!(setup.kept().await, (0, 0), "the refused message left files");

    setup
        .send_from_agent(true)
        .await
        .expect("the retry is accepted");
    assert_eq!(setup.kept().await, (1, 1));
    next_turn_status(&mut setup.events).await;

    // The file now belongs to a message; another refusal must not take it.
    setup.stop_during_next_resolve().await;
    let refused = setup.send_from_agent(false).await;
    assert!(matches!(refused, Err(ManagerError::Refused { .. })));
    assert_eq!(setup.kept().await, (1, 1), "the accepted message lost it");
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn a_refused_queue_edit_leaves_no_files() {
    let harness = FakeHarness::with_events(running_script());
    let mut setup = Setup::new(harness, HarnessKind::ClaudeCode).await;
    wait_for_running_turn(&mut setup.events).await;
    let thread_id = setup.created.thread_id.clone();
    let queued = setup
        .manager
        .send_message(&thread_id, "next".into(), Vec::new())
        .await
        .expect("queue")
        .queued_message_id
        .expect("queued id");
    let edit = || QueueAction::Edit {
        text: "next, with notes".into(),
        attachments: vec![setup.file.clone()],
    };

    // The message already started, or the person removed it.
    let gone = setup
        .manager
        .queue_message(&thread_id, &QueuedMessageId::new_uuid_v7(), edit())
        .await;
    assert!(matches!(gone, Err(ManagerError::Conflict(_))));
    assert_eq!(setup.kept().await, (0, 0));

    setup.manager.fail_next_append("disk full");
    let unsaved = setup
        .manager
        .queue_message(&thread_id, &queued, edit())
        .await;
    assert!(matches!(unsaved, Err(ManagerError::Internal(_))));
    assert_eq!(setup.kept().await, (0, 0));

    setup
        .manager
        .queue_message(&thread_id, &queued, edit())
        .await
        .expect("edit");
    assert_eq!(setup.kept().await, (1, 1));
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn a_steer_that_may_have_been_delivered_keeps_its_files() {
    let harness = FakeHarness::with_events(running_script())
        .with_kind(HarnessKind::Codex)
        .with_steer_failure("codex turn/steer timed out");
    let mut setup = Setup::new(harness, HarnessKind::Codex).await;
    wait_for_running_turn(&mut setup.events).await;

    let unclear = setup
        .manager
        .send_message_with(
            &setup.created.thread_id,
            "use these".into(),
            vec![setup.file.clone()],
            SendMode::Steer,
            Some(setup.created.turn_id.clone()),
        )
        .await;
    assert!(
        matches!(unclear, Err(ManagerError::DeliveryUnclear(_))),
        "got {unclear:?}"
    );
    assert_eq!(setup.kept().await, (1, 1), "its row still shows the file");
    setup.manager.shutdown().await;
}
