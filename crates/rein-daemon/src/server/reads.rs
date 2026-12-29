//! Bounded work admitted after the handshake, scope and host checks.
use super::*;

async fn file(
    state: &AppState,
    origin: &SessionOrigin,
    device: Option<String>,
    frame_limit: Option<usize>,
    body: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let fs = Arc::clone(&state.fs);
    match body {
        ClientRequest::FsRead {
            host: _,
            workspace,
            path,
            bytes_base64,
            max_bytes,
        } => fs_block(fs, move |fs| {
            fs.read_with(&workspace, &path, bytes_base64, max_bytes, frame_limit)
        })
        .await
        .map(|file| ResponseBody::FsFile { file }),
        ClientRequest::FsWrite {
            host: _,
            workspace,
            path,
            content,
            revert,
            base_etag,
        } => {
            let audit_path = path.clone();
            let audit_workspace = workspace.clone();
            let written = fs_block(fs, move |fs| {
                fs.write_checked(
                    &workspace,
                    &path,
                    &content,
                    base_etag.as_deref(),
                    device.as_deref(),
                    revert.as_ref(),
                )
            })
            .await;
            if written.is_ok() {
                record_audit(
                    state,
                    origin,
                    "file.written",
                    Some("file"),
                    Some(&audit_path),
                    json!({"workspace": audit_workspace}),
                );
            }
            written.map(|result| ResponseBody::FsWritten { result })
        }
        ClientRequest::FsCreate {
            host: _,
            workspace,
            path,
            kind,
        } => fs_block(fs, move |fs| {
            fs.create(&workspace, &path, kind, device.as_deref())
        })
        .await
        .map(|entry| ResponseBody::FsEntryCreated { entry }),
        ClientRequest::FsRename {
            host: _,
            workspace,
            from,
            to,
        } => fs_block(fs, move |fs| {
            fs.rename(&workspace, &from, &to, device.as_deref())
        })
        .await
        .map(|entry| ResponseBody::FsEntryCreated { entry }),
        ClientRequest::FsDelete {
            host: _,
            workspace,
            path,
            revert,
            base_etag,
        } => fs_block(fs, move |fs| {
            fs.delete_checked(
                &workspace,
                &path,
                base_etag.as_deref(),
                device.as_deref(),
                revert.as_ref(),
            )
        })
        .await
        .map(|result| ResponseBody::FsDeleted { result }),
        ClientRequest::FsRestore {
            host: _,
            workspace,
            trash_id,
        } => fs_block(fs, move |fs| {
            fs.restore(&workspace, &trash_id, device.as_deref())
        })
        .await
        .map(|path| ResponseBody::FsRestored { path }),
        ClientRequest::FsTurnChanges {
            host: _,
            workspace,
            thread_id,
            turn_id,
        } => fs_block(fs, move |fs| {
            fs.turn_changes(&workspace, &thread_id, &turn_id)
        })
        .await
        .map(|changes| ResponseBody::FsTurnChanges { changes }),
        other => Err(not_implemented(&other)),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Read,
    Write,
    Review,
    Listing,
    Forge,
    History,
}

pub(super) struct Job<'a> {
    pub(super) kind: Kind,
    host: Option<&'a rein_protocol::HostId>,
}

impl<'a> Job<'a> {
    pub(super) fn host(&self) -> Option<&'a rein_protocol::HostId> {
        self.host
    }

    pub(super) fn of(body: &'a ClientRequest) -> Option<Self> {
        use ClientRequest::*;
        let (kind, host) = match body {
            FsRead { host, .. } | FsTurnChanges { host, .. } => (Kind::Read, Some(host)),
            FsWrite { host, .. }
            | FsCreate { host, .. }
            | FsDelete { host, .. }
            | FsRestore { host, .. }
            | FsRename { host, .. } => (Kind::Write, Some(host)),
            FsList { host, .. } | FsFindFiles { host, .. } | FsBranches { host, .. } => {
                (Kind::Listing, Some(host))
            }
            FsDiff { host, .. } | FsDiffFiles { host, .. } | FsDiffCommits { host, .. } => {
                (Kind::Review, Some(host))
            }
            GetThread {
                before_seq: Some(_),
                ..
            } => (Kind::History, None),
            _ if handlers::forge::independent_read(body) => (Kind::Forge, None),
            _ => return None,
        };
        Some(Self { kind, host })
    }
}

// File names can alias each other through symlinks, moves and directory
// operations. Chain these in arrival order, with an independent chain for
// older pages. Never wait for a permit on the interactive lane.
type Tail = Option<oneshot::Receiver<()>>;

fn append(tail: &mut Tail) -> (Tail, Option<oneshot::Sender<()>>) {
    let (done, wait) = oneshot::channel();
    (tail.replace(wait), Some(done))
}

const BYTES: usize = 32 * 1024 * 1024;

pub(super) struct Work {
    pub(super) files: Tail,
    pub(super) pages: Tail,
    slots: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    replies: Arc<Semaphore>,
    reviews: Arc<Semaphore>,
    generation: watch::Sender<()>,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            files: None,
            pages: None,
            slots: Arc::new(Semaphore::new(32)),
            requests: Arc::new(Semaphore::new(BYTES)),
            replies: Arc::new(Semaphore::new(BYTES)),
            reviews: Arc::new(Semaphore::new(3)),
            generation: watch::channel(()).0,
        }
    }
}

impl Work {
    pub(super) fn cancel(&mut self) {
        self.generation.send_replace(());
        self.pages = None;
    }
}

fn busy(id: u64) -> String {
    error_frame(
        id,
        ProtoError::new(
            ProtoErrorCode::RateLimited,
            "too much outstanding work on this connection",
            "Wait for earlier requests to finish and try again",
        ),
    )
}

impl Connection {
    pub(super) fn start_read(
        &mut self,
        id: u64,
        kind: Kind,
        body: ClientRequest,
        size: usize,
    ) -> Option<String> {
        let work = &mut self.reads;
        let Ok(slot) = work.slots.clone().try_acquire_owned() else {
            return Some(busy(id));
        };
        let Ok(input) = work
            .requests
            .clone()
            .try_acquire_many_owned(u32::try_from(size).ok().unwrap_or(u32::MAX))
        else {
            return Some(busy(id));
        };
        let (previous, done) = match kind {
            Kind::Read | Kind::Write => append(&mut work.files),
            Kind::History => append(&mut work.pages),
            _ => (None, None),
        };
        let mut cancel = work.generation.subscribe();
        let reviews = work.reviews.clone();
        let replies = work.replies.clone();
        let tx = self.replies();
        let state = self.state.clone();
        let origin = self.origin.clone();
        let viewer = self.viewer_id;
        let device = self.device_id().map(|id| id.as_str().to_owned());
        let limit = self.frame_limit();
        tokio::spawn(async move {
            let _slot = slot;
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let generation = cancel.clone();
            let current = || {
                matches!(generation.has_changed(), Ok(false))
                    && tx
                        .paired
                        .as_ref()
                        .is_none_or(|sender| sender.check_engine().is_ok())
            };
            let write = matches!(kind, Kind::Write);
            // Accepted saves still finish and are audited if the socket goes away.
            let execute = async {
                crate::remote::authorize_scopes(&state.devices, &origin, &body)?;
                match kind {
                    Kind::Read | Kind::Write => file(&state, &origin, device, limit, body).await,
                    Kind::Review | Kind::Listing => {
                        let _turn = if matches!(kind, Kind::Review) {
                            reviews.acquire().await.ok()
                        } else {
                            None
                        };
                        git_backed_fs(state.fs.clone(), body).await
                    }
                    Kind::Forge => handlers::forge::read(&state, viewer, current, body).await,
                    Kind::History => {
                        let ClientRequest::GetThread {
                            ref thread_id,
                            since_seq,
                            before_seq,
                            tail_turns,
                            skip_summaries,
                        } = body
                        else {
                            unreachable!()
                        };
                        let page = state
                            .manager
                            .get_thread_window(
                                thread_id,
                                since_seq,
                                before_seq,
                                tail_turns,
                                limit.map(|_| (THREAD_PAGE_EVENTS, THREAD_PAGE_BYTES)),
                                skip_summaries,
                            )
                            .await;
                        crate::remote::authorize_scopes(&state.devices, &origin, &body)?;
                        thread_response(page)
                    }
                }
            };
            let outcome = tokio::select! {
                biased;
                _ = cancel.changed(), if !write => return,
                result = execute => result,
            };
            drop(input);
            if !current() {
                return;
            }
            let mut text = outcome_frame(id, outcome, limit);
            let charge = text.len();
            if charge > BYTES {
                text = error_frame(
                    id,
                    ProtoError::plain(
                        ProtoErrorCode::InvalidRequest,
                        "response exceeds the connection byte budget",
                    ),
                );
            }
            let _budget = tokio::select! {
                _ = cancel.changed() => return,
                bytes = replies.acquire_many(text.len() as u32) => bytes,
            };
            let (written, accepted) = oneshot::channel();
            let reply = Outbound::Reply {
                text,
                paired: tx.paired.map(Box::new),
                bulk: matches!(kind, Kind::History),
                written: Some(written),
            };
            tokio::select! {
                _ = cancel.changed() => return,
                _ = tx.tx.send(reply) => {}
            }
            drop(done);
            // Charge a queued frame until the writer actually takes it.
            let _ = accepted.await;
        });
        None
    }
}
