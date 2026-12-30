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
    Browse,
    Forge,
    Tools,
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
            BrowseDirectories { host, .. } => (Kind::Browse, Some(host)),
            FsList { host, .. } | FsFindFiles { host, .. } | FsBranches { host, .. } => {
                (Kind::Listing, Some(host))
            }
            FsDiff { host, .. } | FsDiffFiles { host, .. } | FsDiffCommits { host, .. } => {
                (Kind::Review, Some(host))
            }
            Mcp {
                request: rein_protocol::McpRequest::ListTools { .. },
            } => (Kind::Tools, None),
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
// operations. Enter the file lock in arrival order so reads can overlap
// each other but never cross a write. Older pages have an independent
// chain. Never wait for a permit on the interactive lane.
type Tail = Option<oneshot::Receiver<()>>;

fn append(tail: &mut Tail) -> (Tail, Option<oneshot::Sender<()>>) {
    let (done, wait) = oneshot::channel();
    (tail.replace(wait), Some(done))
}

const BYTES: usize = 32 * 1024 * 1024;

pub(super) struct Work {
    pub(super) files: Tail,
    access: Arc<tokio::sync::RwLock<()>>,
    pub(super) pages: Tail,
    slots: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    replies: Arc<Semaphore>,
    reviews: Arc<Semaphore>,
    generation: watch::Sender<()>,
    // The last admitted write completes after every earlier write. Readers
    // outside the file queue need only this edge, never the next file read.
    pub(super) last_write: Option<watch::Receiver<()>>,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            files: None,
            access: Default::default(),
            pages: None,
            slots: Arc::new(Semaphore::new(32)),
            requests: Arc::new(Semaphore::new(BYTES)),
            replies: Arc::new(Semaphore::new(BYTES)),
            reviews: Arc::new(Semaphore::new(3)),
            generation: watch::channel(()).0,
            last_write: None,
        }
    }
}

impl Work {
    // Charge requests delayed by a save to the same connection limits.
    pub(super) fn after_saves(
        &self,
        id: u64,
        size: usize,
    ) -> Result<impl Future<Output = ()> + Send + 'static + use<>, String> {
        let pending = self
            .last_write
            .clone()
            .filter(|rx| rx.has_changed().is_ok());
        let permits = if pending.is_some() {
            Some((
                self.slots
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| busy(id))?,
                self.requests
                    .clone()
                    .try_acquire_many_owned(size.try_into().unwrap_or(u32::MAX))
                    .map_err(|_| busy(id))?,
            ))
        } else {
            None
        };
        Ok(async move {
            if let Some(mut wait) = pending {
                let _ = wait.changed().await;
            }
            drop(permits);
        })
    }

    // A download owns its file handle once opened. Only opening belongs
    // in the file order, never the transfer over the link. Keep admission
    // independent of the stream task so cancellation cannot break the chain
    // between two saves waiting on either side of the download.
    pub(super) fn download_turn(&mut self) -> JoinHandle<tokio::sync::OwnedRwLockReadGuard<()>> {
        let (previous, done) = append(&mut self.files);
        let access = self.access.clone();
        tokio::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let turn = access.read_owned().await;
            drop(done);
            turn
        })
    }

    pub(super) fn cancel(&mut self) {
        self.generation.send_replace(());
        self.pages = None;
    }
}

pub(super) fn busy(id: u64) -> String {
    error_frame(
        id,
        ProtoError::new(
            ProtoErrorCode::RateLimited,
            "too much outstanding work on this connection",
            "Wait for earlier requests to finish and try again",
        ),
    )
}

// All requests which can wait on file order enter here or through Job.
// Thread moves have extra scope requirements and never enter this queue.
pub(super) struct Gate {
    state: AppState,
    origin: SessionOrigin,
    scope: rein_protocol::PairScope,
    thread: Option<rein_protocol::ThreadId>,
    generation: watch::Receiver<()>,
    tx: ReplySender,
    account: Option<rein_protocol::ForgeAccount>,
}

impl Gate {
    pub(super) fn new(conn: &Connection, body: &ClientRequest) -> Result<Self, ProtoError> {
        use ClientRequest::*;
        let thread = match body {
            GitStatus { thread_id, .. }
            | GitCommit { thread_id, .. }
            | GitPush { thread_id, .. }
            | GitFetch { thread_id }
            | GitPull { thread_id, .. }
            | GitCreateBranch { thread_id, .. }
            | RestoreWorktree { thread_id, .. }
            | SetUpWorktree { thread_id }
            | GenerateGitCommitMessage { thread_id, .. }
            | GeneratePullRequestText { thread_id, .. }
            | ForgeOpenPr { thread_id, .. }
            | GetThread { thread_id, .. }
            | FsTurnChanges { thread_id, .. }
            | FsDiff {
                against: rein_protocol::DiffAgainst::AgentTurn { thread_id, .. },
                ..
            } => Some(thread_id.clone()),
            _ => None,
        };
        Ok(Self {
            state: conn.state.clone(),
            origin: conn.origin.clone(),
            scope: body.required_scope(),
            thread,
            generation: conn.reads.generation.subscribe(),
            tx: conn.replies(),
            account: handlers::forge::account(&conn.state, body)?,
        })
    }

    pub(super) fn check(&self) -> Result<(), ProtoError> {
        if !matches!(self.generation.has_changed(), Ok(false))
            || self
                .tx
                .paired
                .as_ref()
                .is_some_and(|s| s.check_engine().is_err())
        {
            return Err(ProtoError::plain(
                ProtoErrorCode::Forbidden,
                "this session has ended",
            ));
        }
        crate::remote::authorize_scope(&self.state.devices, &self.origin, self.scope)?;
        if let Some(a) = &self.account {
            drop(
                self.state
                    .forge
                    .current_account(a)
                    .map_err(|e| e.into_proto())?,
            );
        }
        Ok(())
    }

    pub(super) async fn ready(&self) -> Result<(), ProtoError> {
        if let Some(id) = &self.thread
            && self.state.manager.thread_meta(id).await.is_none()
        {
            return Err(ProtoError::plain(
                ProtoErrorCode::NotFound,
                "this thread is no longer available",
            ));
        }
        self.check()
    }

    pub(super) async fn answer(&self, id: u64, text: String) -> Result<(), ()> {
        let room = self.tx.tx.reserve().await.map_err(|_| ())?;
        if let Err(e) = self.ready().await {
            room.send(self.tx.reply(error_frame(id, e)));
            return Err(());
        }
        room.send(self.tx.reply(text));
        Ok(())
    }
}

pub(super) fn waits_for_saves(body: &ClientRequest) -> bool {
    handlers::git_actions::defers_reply(body)
        || handlers::worktrees::defers_reply(body)
        || handlers::forge::defers_reply(body)
        || handlers::pr_stacks::defers_reply(body)
        || matches!(
            body,
            ClientRequest::CreateThread {
                start_id: Some(_),
                ..
            } | ClientRequest::StartOnPullRequest { .. }
        )
}

impl Connection {
    pub(super) fn after_saves(&self, id: u64, size: usize, body: ClientRequest) -> Option<String> {
        let gate = match Gate::new(self, &body) {
            Ok(g) => g,
            Err(e) => return Some(error_frame(id, e)),
        };
        let saved = match self.reads.after_saves(id, size) {
            Ok(saved) => saved,
            Err(frame) => return Some(frame),
        };
        let state = self.state.clone();
        let origin = self.origin.clone();
        let viewer = self.viewer_id;
        let view = self.git_view.clone();
        let limit = self.frame_limit();
        // Reserve a settings ticket at admission, before any asynchronous work.
        let task = if handlers::worktrees::defers_reply(&body) {
            Err(handlers::worktrees::Deferred::arrive(&state, body))
        } else {
            Ok(body)
        };
        tokio::spawn(async move {
            saved.await;
            let result = async {
                gate.ready().await?;
                match task {
                    Err(deferred) => handlers::worktrees::handle_deferred(&state, deferred).await,
                    Ok(body) if handlers::git_actions::defers_reply(&body) => {
                        let change = view.arrive(&state, &body, &gate.tx).await;
                        gate.ready().await?;
                        let result =
                            handlers::git_actions::handle_deferred(&state, &origin, body).await?;
                        if let Some(path) = change {
                            let _ = state.fs.git_changes.send((viewer, path));
                        }
                        Ok(result)
                    }
                    Ok(body) if handlers::forge::defers_reply(&body) => {
                        handlers::forge::handle_deferred(&state, &origin, body).await
                    }
                    Ok(body) if handlers::pr_stacks::defers_reply(&body) => {
                        handlers::pr_stacks::handle_deferred(&state, &origin, body).await
                    }
                    Ok(body) => create_thread_for_client(&state, &origin, body).await,
                }
            }
            .await;
            let _ = gate.answer(id, outcome_frame(id, result, limit)).await;
        });
        None
    }

    pub(super) fn start_read(
        &mut self,
        id: u64,
        kind: Kind,
        body: ClientRequest,
        size: usize,
    ) -> Option<String> {
        let gate = match Gate::new(self, &body) {
            Ok(account) => account,
            Err(error) => return Some(error_frame(id, error)),
        };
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
        let (previous, mut done) = match kind {
            Kind::Read | Kind::Write | Kind::Review | Kind::Listing => append(&mut work.files),
            Kind::History => append(&mut work.pages),
            _ => (None, None),
        };
        let written = matches!(kind, Kind::Write).then(|| {
            let (done, wait) = watch::channel(());
            work.last_write = Some(wait);
            done
        });
        let access = work.access.clone();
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
            // Hand the next request its turn only once this one owns
            // the lock. Keep the lock until its reply has been enqueued.
            // Holding it across an accepted save also protects a reader
            // on a replacement engine while the save finishes.
            let write = matches!(kind, Kind::Write);
            let exclusive = if write {
                Some(access.write().await)
            } else {
                None
            };
            let shared = if matches!(kind, Kind::Read | Kind::Review | Kind::Listing) {
                Some(access.read().await)
            } else {
                None
            };
            if exclusive.is_some() || shared.is_some() {
                drop(done.take());
            }
            let current = || gate.check().is_ok();
            // Accepted saves still finish and are audited if the socket goes away.
            let mut pending = None;
            let execute = async {
                gate.ready().await?;
                match kind {
                    Kind::Read | Kind::Write => file(&state, &origin, device, limit, body).await,
                    Kind::Browse => {
                        let ClientRequest::BrowseDirectories { path, .. } = body else {
                            unreachable!()
                        };
                        let projects = state.projects.clone();
                        tokio::task::spawn_blocking(move || projects.browse(path.as_deref()))
                            .await
                            .map_err(|error| {
                                ProtoError::plain(ProtoErrorCode::Internal, error.to_string())
                            })?
                            .map(|listing| ResponseBody::Directories { listing })
                    }
                    Kind::Review | Kind::Listing => {
                        if let ClientRequest::FsList {
                            host,
                            workspace,
                            path,
                            listing_id,
                        } = body
                        {
                            let id = listing_id.filter(|id| !id.is_empty() && id.len() <= 128);
                            let (listing, late) = state
                                .fs
                                .list_async(workspace.clone(), path.clone(), id.is_some())
                                .await
                                .map_err(FsError::into_proto)?;
                            pending = late
                                .zip(id)
                                .map(|(late, id)| (late, host, workspace, path, id));
                            return Ok(ResponseBody::FsListing { listing });
                        }

                        let _turn = if matches!(kind, Kind::Review) {
                            reviews.acquire().await.ok()
                        } else {
                            None
                        };
                        gate.ready().await?;
                        git_backed_fs(state.fs.clone(), body).await
                    }
                    Kind::Tools => {
                        let ClientRequest::Mcp { request } = body else {
                            unreachable!()
                        };
                        state.mcp.handle(request).await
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
                                Some((THREAD_PAGE_EVENTS, THREAD_PAGE_BYTES)),
                                skip_summaries,
                            )
                            .await;
                        gate.ready().await?;
                        thread_response(page)
                    }
                }
            };
            let outcome = tokio::select! {
                biased;
                _ = cancel.changed(), if !write => return,
                result = execute => result,
            };
            drop(written);
            drop(input);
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
            // Never queue a large answer behind the byte limit. The one
            // ordered write may wait for room so a save that landed is never
            // reported as refused. Other readers can retry on overload.
            let budget = match replies.try_acquire_many(text.len() as u32) {
                Ok(bytes) => bytes,
                Err(_) => {
                    if !write {
                        text = busy(id);
                    }
                    tokio::select! {
                        _ = cancel.changed() => return,
                        bytes = replies.acquire_many(text.len() as u32) => bytes.expect("connection budget"),
                    }
                }
            };
            let (written, accepted) = oneshot::channel();
            let room = tokio::select! {
                _ = cancel.changed() => return,
                room = tx.tx.reserve() => match room {Ok(room)=>room,Err(_)=>return},
            };
            {
                if let Err(error) = gate.ready().await {
                    room.send(tx.reply(error_frame(id, error)));
                    return;
                }
                let _account = match gate
                    .account
                    .as_ref()
                    .map(|a| state.forge.current_account(a))
                    .transpose()
                {
                    Ok(guard) => guard,
                    Err(error) => {
                        room.send(tx.reply(error_frame(id, error.into_proto())));
                        return;
                    }
                };
                room.send(Outbound::Reply {
                    text,
                    paired: tx.paired.clone().map(Box::new),
                    bulk: matches!(kind, Kind::History),
                    written: Some(written),
                });
            }
            drop((exclusive, shared, done));
            // Hold the charge through the actual write, including a
            // fragmented reply. A replacement drops the old writer.
            tokio::select! {
                _ = cancel.changed() => return,
                result = accepted => if result.is_err() { return; }
            }
            drop(budget);
            if let Some((late, host, workspace, path, listing_id)) = pending {
                let badges = tokio::select! {
                    _ = cancel.changed() => return,
                    badges = late.finish() => badges,
                };
                let request = ClientRequest::FsList {
                    host,
                    workspace: workspace.clone(),
                    path: path.clone(),
                    listing_id: None,
                };
                if badges.is_empty()
                    || !current()
                    || crate::remote::authorize_scopes(&state.devices, &origin, &request).is_err()
                {
                    return;
                }
                let root = workspace.clone();
                if fs_block(state.fs, move |fs| fs.workspace(&root))
                    .await
                    .is_err()
                {
                    return;
                }
                let frame = ServerFrame::FolderBadges {
                    workspace,
                    path,
                    listing_id,
                    badges,
                };
                if let Ok(text) = serde_json::to_string(&frame)
                    && text.len() <= MAX_RESPONSE_BYTES
                    && current()
                    && let Ok(_budget) = replies.try_acquire_many(text.len() as u32)
                {
                    let (written, accepted) = oneshot::channel();
                    if tx
                        .tx
                        .try_send(Outbound::Reply {
                            text,
                            paired: tx.paired.clone().map(Box::new),
                            bulk: false,
                            written: Some(written),
                        })
                        .is_ok()
                    {
                        tokio::select! {
                            _ = cancel.changed() => {},
                            _ = accepted => {},
                        }
                    }
                }
            }
        });
        None
    }
}
