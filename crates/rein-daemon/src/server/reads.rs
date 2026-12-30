//! Bounded work admitted after the handshake, scope and host checks.
use super::*;
mod shared;
pub(super) use shared::group as path_group;

// A timed-out syscall may still be in the kernel. Bound those workers
// across connections and keep them out of Tokio's shutdown path.
static FILES: shared::Pool<rein_protocol::FsFileContent> = shared::Pool::new(8);
static FOLDERS: shared::Pool<rein_protocol::DirectoryListing> = shared::Pool::new(4);
static ROOTS: shared::Pool<Root> = shared::Pool::new(8);
pub(super) const READ_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

pub(super) const REPOSITORY_LOOKUPS: usize = 4;

pub(super) async fn repository(path: String) -> Result<Option<String>, ProtoError> {
    static NAMES: shared::Pool<Option<String>> = shared::Pool::new(REPOSITORY_LOOKUPS);
    // These reads depend only on the absolute checkout path.
    NAMES
        .read(shared::Key::folder(0, Root::from(&path)), move || {
            crate::projects::repo::read_key(std::path::Path::new(&path))
                .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))
        })
        .await
        .map(Arc::unwrap_or_clone)
}

pub(super) fn read_timeout() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::RateLimited,
        "The filesystem did not respond in time.",
        "Check the drive or network mount and try again.",
    )
}

pub(super) async fn bounded_read<T: Send + 'static>(
    slots: &'static Semaphore,
    work: impl FnOnce() -> Result<T, ProtoError> + Send + 'static,
) -> Result<T, ProtoError> {
    let slot = tokio::time::timeout(std::time::Duration::from_millis(500), slots.acquire())
        .await
        .map_err(|_| {
            ProtoError::plain(
                ProtoErrorCode::RateLimited,
                "Too many filesystem reads in progress. Try again.",
            )
        })?
        .expect("read limits stay open");
    let (send, receive) = oneshot::channel();
    std::thread::Builder::new()
        .name("rein-read".into())
        .spawn(checked_worker(move || {
            let _slot = slot;
            if !send.is_closed() {
                let _ = send.send(check_effect().and_then(|()| work()));
            }
        }))
        .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?;
    receive
        .await
        .map_err(|_| ProtoError::plain(ProtoErrorCode::Internal, "Filesystem reader stopped."))?
}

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
        } => FILES
            .read(
                shared::Key {
                    service: Arc::as_ptr(&fs) as usize,
                    root: Root::from(&workspace),
                    file: Some((path.clone(), bytes_base64, max_bytes, frame_limit)),
                },
                move || {
                    fs.read_with(&workspace, &path, bytes_base64, max_bytes, frame_limit)
                        .map_err(FsError::into_proto)
                },
            )
            .await
            .map(|file| ResponseBody::FsFile {
                file: Arc::unwrap_or_clone(file),
            }),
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
    Project,
    CancelClone,
    Import,
    Forge,
    ForgeChange,
    LinearChange,
    JiraChange,
    LinkChange,
    LinkList,
    Tools,
    History,
    Recovery,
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
            ScanSessionImports { host } | ImportSessions { host, .. } => (Kind::Import, Some(host)),
            BrowseDirectories { host, .. } => (Kind::Browse, Some(host)),
            CancelProjectClone { host, .. } => (Kind::CancelClone, Some(host)),
            request if handlers::projects::host(request).is_some() => {
                (Kind::Project, handlers::projects::host(request))
            }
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
            RetryDamagedThread { .. } => (Kind::Recovery, None),
            ListThreadPullRequests { .. } | ListThreadIssues { .. } | ListPrThreads { .. } => {
                (Kind::LinkList, None)
            }
            LinkPullRequest { .. }
            | UnlinkPullRequest { .. }
            | WatchPullRequest { .. }
            | UnwatchPullRequest { .. }
            | LinkIssue { .. }
            | UnlinkIssue { .. } => (Kind::LinkChange, None),
            ForgeHandPrToAgent { target, .. } => {
                (Kind::ForgeChange, target.as_ref().map(|t| &t.host))
            }
            ForgeListAccounts
            | ForgeAddAccount { .. }
            | ForgeDeviceFlowStart { .. }
            | ForgeDeviceFlowPoll { .. }
            | ForgeImportCli { .. }
            | ForgeRemoveAccount { .. }
            | ForgeRerunChecks { .. }
            | ForgeCreateIssue { .. }
            | ForgeUpdateIssue { .. } => (Kind::ForgeChange, None),
            LinearListAccounts
            | LinearConnect { .. }
            | LinearRemoveAccount { .. }
            | LinearProjectTeams
            | LinearSetProjectTeam { .. }
            | LinearCreateIssue { .. }
            | LinearCommentIssue { .. } => (Kind::LinearChange, None),
            JiraListAccounts
            | JiraConnect { .. }
            | JiraRemoveAccount { .. }
            | JiraProjectBindings
            | JiraSetProjectBinding { .. }
            | JiraCreateIssue { .. }
            | JiraUpdateIssue { .. }
            | JiraTransitionIssue { .. }
            | JiraCommentIssue { .. } => (Kind::JiraChange, None),
            _ if handlers::forge::independent_read(body) => (Kind::Forge, None),
            _ => return None,
        };
        Some(Self { kind, host })
    }
}

// Dropping the sender releases all requests waiting for this change.
type Tail = Option<watch::Receiver<()>>;

fn append(tail: &mut Tail) -> (Tail, Option<watch::Sender<()>>) {
    let (done, wait) = watch::channel(());
    (tail.replace(wait), Some(done))
}

const BYTES: usize = 32 * 1024 * 1024;

// Record every earlier conflicting operation, not just the last one. If
// an intermediate reader is cancelled, the next write still sees its
// predecessors. Slots and download limits bound both lists. A closed
// channel means the operation finished. An empty path overlaps every root.
type Root = std::path::PathBuf;
#[derive(Clone)]
struct Access {
    root: watch::Receiver<Option<Arc<Root>>>,
    write: bool,
}

pub(super) struct Turn {
    before: Vec<Access>,
    announce: watch::Sender<Option<Arc<Root>>>,
    #[cfg(test)]
    held: Option<oneshot::Receiver<()>>,
}

async fn real_root(workspace: String) -> Root {
    // On saturation assume overlap with every other operation.
    tokio::time::timeout(
        READ_WAIT,
        ROOTS.read(shared::Key::folder(0, Root::from(&workspace)), move || {
            Ok(std::fs::canonicalize(workspace).unwrap_or_default())
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(Arc::unwrap_or_clone)
    .unwrap_or_default()
}

async fn wait_for(before: Vec<Access>, root: &Root) {
    for mut access in before {
        loop {
            if let Some(other) = access.root.borrow_and_update().as_ref()
                && !root.starts_with(other.as_path())
                && !other.starts_with(root)
            {
                break;
            }
            if access.root.changed().await.is_err() {
                break;
            }
        }
    }
}

impl Turn {
    pub(super) async fn enter(mut self, workspace: String) -> watch::Sender<Option<Arc<Root>>> {
        let root = Arc::new(real_root(workspace).await);
        self.announce.send_replace(Some(root.clone()));
        #[cfg(test)]
        if let Some(held) = self.held.take() {
            let _ = held.await;
        }
        wait_for(std::mem::take(&mut self.before), &root).await;
        self.announce
    }
}

fn workspace(body: &ClientRequest) -> Option<&str> {
    use ClientRequest::*;
    match body {
        FsRead { workspace, .. }
        | FsWrite { workspace, .. }
        | FsCreate { workspace, .. }
        | FsRename { workspace, .. }
        | FsDelete { workspace, .. }
        | FsRestore { workspace, .. }
        | FsTurnChanges { workspace, .. }
        | FsList { workspace, .. }
        | FsBranches { workspace, .. }
        | FsFindFiles { workspace, .. }
        | FsDiff { workspace, .. }
        | FsDiffFiles { workspace, .. }
        | FsDiffCommits { workspace, .. }
        | FsSearch { workspace, .. } => Some(workspace),
        CreateThread { workspace_path, .. } => Some(workspace_path),
        StartOnPullRequest { thread, .. } => self::workspace(thread),
        ClearWorktrees {
            paths: Some(paths), ..
        } if paths.len() == 1 => Some(&paths[0]),
        _ => None,
    }
}

pub(super) struct Work {
    #[cfg(test)]
    pub(super) files: Option<oneshot::Receiver<()>>,
    active: Vec<Access>,
    pub(super) pages: Tail,
    projects: Tail,
    links: Tail,
    forge_changes: Tail,
    linear_changes: Tail,
    jira_changes: Tail,
    cancel_slots: Arc<Semaphore>,
    cancel_input: Arc<Semaphore>,
    slots: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    pub(super) replies: Arc<Semaphore>,
    reviews: Arc<Semaphore>,
    // A generation change ends existing requests. A true value also
    // closes admission for frames still waiting on the ordered lane.
    pub(super) generation: watch::Sender<bool>,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            files: None,
            active: Vec::new(),
            pages: None,
            projects: None,
            links: None,
            forge_changes: None,
            linear_changes: None,
            jira_changes: None,
            cancel_slots: Arc::new(Semaphore::new(4)),
            cancel_input: Arc::new(Semaphore::new(64 * 1024)),
            slots: Arc::new(Semaphore::new(32)),
            requests: Arc::new(Semaphore::new(BYTES)),
            replies: Arc::new(Semaphore::new(BYTES)),
            reviews: Arc::new(Semaphore::new(3)),
            generation: watch::channel(false).0,
        }
    }
}

type Permits = (
    tokio::sync::OwnedSemaphorePermit,
    tokio::sync::OwnedSemaphorePermit,
);

impl Work {
    // Cancelling a known clone touches no registry state and cannot
    // wait on an offline drive or compete with the ordinary read budget.
    fn admit(&self, kind: Kind, size: usize) -> Option<Permits> {
        let (slots, requests) = if matches!(kind, Kind::CancelClone) {
            (&self.cancel_slots, &self.cancel_input)
        } else {
            (&self.slots, &self.requests)
        };
        Some((
            slots.clone().try_acquire_owned().ok()?,
            requests
                .clone()
                .try_acquire_many_owned(size.try_into().ok()?)
                .ok()?,
        ))
    }

    pub(super) fn order(&mut self, kind: Kind) -> (Tail, Option<watch::Sender<()>>) {
        match kind {
            Kind::History => append(&mut self.pages),
            Kind::Project => append(&mut self.projects),
            // An unlink must follow the slow lookup that creates the link.
            Kind::LinkChange => append(&mut self.links),
            Kind::LinkList => (self.links.clone(), None),
            Kind::ForgeChange => append(&mut self.forge_changes),
            Kind::LinearChange => append(&mut self.linear_changes),
            Kind::JiraChange => append(&mut self.jira_changes),
            _ => (None, None),
        }
    }

    pub(super) fn turn(&mut self, write: bool) -> Turn {
        self.active.retain(|item| item.root.has_changed().is_ok());
        let before = self
            .active
            .iter()
            .filter(|item| write || item.write)
            .cloned()
            .collect();
        let (announce, root) = watch::channel(None);
        self.active.push(Access { root, write });
        Turn {
            before,
            announce,
            #[cfg(test)]
            held: self.files.take(),
        }
    }

    // A repository action knows its folder from the thread. Multi-project
    // operations such as bulk clear must still follow every preceding save.
    pub(super) fn after_saves(
        &self,
        id: u64,
        size: usize,
        body: &ClientRequest,
        gate: &Gate,
    ) -> Result<impl Future<Output = Permits> + Send + 'static + use<>, String> {
        let pending: Vec<_> = self
            .active
            .iter()
            .filter(|_| waits_for_saves(body) || matches!(body, ClientRequest::FsSearch { .. }))
            .filter(|a| a.write && a.root.has_changed().is_ok())
            .cloned()
            .collect();
        // Admission covers both the wait and the handler, including the
        // common case where there is no outstanding save to wait for.
        let permits = (
            self.slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| busy(id))?,
            self.requests
                .clone()
                .try_acquire_many_owned(size.try_into().unwrap_or(u32::MAX))
                .map_err(|_| busy(id))?,
        );
        let folder = workspace(body).map(str::to_owned);
        let thread = gate.thread.clone();
        let manager = gate.state.manager.clone();
        Ok(async move {
            if !pending.is_empty() {
                let folder = match thread {
                    Some(id) => manager.thread_meta(&id).await.map(|m| m.workspace_path),
                    None => folder,
                };
                let root = match folder {
                    Some(folder) => real_root(folder).await,
                    None => Root::new(),
                };
                wait_for(pending, &root).await;
            }
            permits
        })
    }

    pub(super) fn cancel(&mut self) {
        self.generation.send_modify(|_| {});
        self.pages = None;
        self.projects = None;
        self.links = None;
        self.forge_changes = None;
        self.linear_changes = None;
        self.jira_changes = None;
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
// Thread moves additionally require an account app or administrator.
pub(super) struct Gate {
    _request: Option<ActiveRequest>,
    state: AppState,
    origin: SessionOrigin,
    scope: rein_protocol::PairScope,
    recovery: bool,
    account_or_admin: bool,
    thread: Option<rein_protocol::ThreadId>,
    generation: watch::Receiver<bool>,
    tx: ReplySender,
    account: handlers::forge::Account,
}

impl Gate {
    pub(super) fn new(conn: &Connection, body: &ClientRequest) -> Result<Self, ProtoError> {
        use ClientRequest::*;
        let generation = conn.reads.generation.subscribe();
        if *generation.borrow() {
            return Err(ProtoError::plain(
                ProtoErrorCode::Forbidden,
                "this session has ended",
            ));
        }
        let thread = match body {
            // Read-only recovery publishes a permanent history handle, never
            // a workspace. The session and device checks still apply.
            GetThread { thread_id, .. } if conn.state.manager.is_recovered_history(thread_id) => {
                None
            }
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
            | ForgeHandPrToAgent {
                thread_id: Some(thread_id),
                ..
            }
            | LinkPullRequest { thread_id, .. }
            | WatchPullRequest { thread_id, .. }
            | LinkIssue { thread_id, .. }
            | ListThreadPullRequests { thread_id }
            | ListThreadIssues { thread_id }
            | GetThread { thread_id, .. }
            | FsTurnChanges { thread_id, .. }
            | FsDiff {
                against: rein_protocol::DiffAgainst::AgentTurn { thread_id, .. },
                ..
            } => Some(thread_id.clone()),
            _ => None,
        };
        Ok(Self {
            // Watches and downloads can live as long as the connection.
            _request: if deferred(body) || Job::of(body).is_some() {
                conn.state.track_request(body)
            } else {
                None
            },
            state: conn.state.clone(),
            origin: conn.origin.clone(),
            scope: body.required_scope(),
            recovery: matches!(body, RetryDamagedThread { .. }),
            account_or_admin: matches!(
                body,
                ThreadMoveOptions { .. } | MoveThreadToComputer { .. } | CancelThreadMove { .. }
            ),
            thread,
            generation,
            tx: conn.replies(),
            account: handlers::forge::account(&conn.state, body)?,
        })
    }

    // A viewer can live for hours. Keep only the registry and the session
    // token here: retaining AppState would keep the viewer itself alive.
    pub(super) fn stream_permission(&self) -> Option<Permission> {
        if !self.origin.is_remote() && self.tx.paired.is_none() {
            return None;
        }
        let devices = self.state.devices.clone();
        let changes = devices.grant_changes();
        let version = changes.clone();
        let seen = AtomicU64::new(u64::MAX);
        let generation = self.generation.clone();
        let paired = self.tx.paired.clone();
        let origin = self.origin.clone();
        let scope = self.scope;
        let permission = Permission::stream(changes, move || {
            if !matches!(generation.has_changed(), Ok(false))
                || paired.as_ref().is_some_and(|s| s.check_engine().is_err())
            {
                return Err(ProtoError::plain(
                    ProtoErrorCode::Forbidden,
                    "this session has ended",
                ));
            }
            // Drop the watch read lock before looking up scopes. The registry
            // bumps the version while holding its entries write lock.
            let current = *version.borrow();
            if seen.load(Ordering::Acquire) != current {
                crate::remote::authorize_scope(&devices, &origin, scope)?;
                seen.store(current, Ordering::Release);
            }
            Ok(())
        });
        Some(permission)
    }

    // Local requests without an account have no revocable credentials.
    pub(super) fn permission(&self) -> Option<Permission> {
        self.permission_for(false)
    }

    // The live session is required through ready_workspace, after waiting
    // for earlier saves. From dispatch onwards a write can have made a
    // partial change. Keep checking its grants, even between stack layers,
    // but never abandon that change just because the viewer went away.
    pub(super) fn work_permission(&self, body: &ClientRequest) -> Option<Permission> {
        self.permission_for(durable_write(body))
    }

    fn permission_for(&self, durable: bool) -> Option<Permission> {
        if !self.origin.is_remote()
            && self.tx.paired.is_none()
            && matches!(self.account, handlers::forge::Account::None)
        {
            return None;
        }
        let state = self.state.clone();
        let session = (!durable).then(|| (self.generation.clone(), self.tx.paired.clone()));
        let origin = self.origin.clone();
        let scope = self.scope;
        let account_or_admin = self.account_or_admin;
        let recovery = self.recovery;
        let account = self.account.clone();
        Some(Permission::new(move || {
            if let Some((generation, paired)) = &session
                && (!matches!(generation.has_changed(), Ok(false))
                    || paired.as_ref().is_some_and(|s| s.check_engine().is_err()))
            {
                return Err(ProtoError::plain(
                    ProtoErrorCode::Forbidden,
                    "this session has ended",
                ));
            }
            crate::remote::authorize_scope(&state.devices, &origin, scope)?;
            if account_or_admin && !crate::remote::account_or_admin(&state.devices, &origin) {
                return Err(ProtoError::plain(
                    ProtoErrorCode::Forbidden,
                    "moving threads requires an account app or administrator",
                ));
            }
            if recovery && !crate::remote::may_recover_threads(&state.devices, &origin) {
                return Err(ProtoError::plain(
                    ProtoErrorCode::Forbidden,
                    "Thread recovery requires full access to this computer.",
                ));
            }
            account.publish(&state, |result| result)
        }))
    }

    pub(super) fn reply(&self, text: String) -> Outbound {
        self.tx.reply(text).guarded(self.permission())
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
        if self.account_or_admin
            && !crate::remote::account_or_admin(&self.state.devices, &self.origin)
        {
            return Err(ProtoError::plain(
                ProtoErrorCode::Forbidden,
                "moving threads requires an account app or administrator",
            ));
        }
        crate::remote::authorize_scope(&self.state.devices, &self.origin, self.scope)?;
        // The ordinary scope can survive a downgrade from full access.
        // This runs again after reserving space for the answer.
        if self.recovery && !crate::remote::may_recover_threads(&self.state.devices, &self.origin) {
            return Err(ProtoError::plain(
                ProtoErrorCode::Forbidden,
                "Thread recovery requires full access to this computer.",
            ));
        }
        self.account.publish(&self.state, |result| result)
    }

    pub(super) async fn ready(&self) -> Result<(), ProtoError> {
        self.ready_workspace().await.map(|_| ())
    }

    // Register Git interest from this same lookup, with no further wait
    // between checking the viewer's rights and recording the workspace.
    async fn ready_workspace(&self) -> Result<Option<String>, ProtoError> {
        let workspace = if let Some(id) = &self.thread {
            let meta = self.state.manager.thread_meta(id).await.ok_or_else(|| {
                ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    "this thread is no longer available",
                )
            })?;
            Some(meta.workspace_path)
        } else {
            None
        };
        self.check()?;
        Ok(workspace)
    }

    pub(super) async fn answer(&self, id: u64, text: String) -> Result<(), ()> {
        self.enqueue(id, text, false, None, false).await
    }

    // Keep the byte charge through the last fragment or until the queued
    // reply is dropped. A full queue can refuse a read, never a landed write.
    pub(super) async fn charged_reply<'a>(
        &self,
        id: u64,
        mut text: String,
        replies: &'a Semaphore,
        dispatched_write: bool,
        bulk: bool,
    ) -> Option<(tokio::sync::SemaphorePermit<'a>, oneshot::Receiver<()>)> {
        if text.len() > BYTES {
            text = error_frame(
                id,
                ProtoError::plain(
                    ProtoErrorCode::InvalidRequest,
                    "response exceeds the connection byte budget",
                ),
            );
        }
        let mut session = self.generation.clone();
        let budget = match replies.try_acquire_many(text.len() as u32) {
            Ok(permit) => permit,
            Err(_) => {
                if !dispatched_write {
                    text = busy(id);
                }
                tokio::select! {
                    _ = session.changed() => return None,
                    permit = replies.acquire_many(text.len() as u32) => permit.expect("connection budget"),
                }
            }
        };
        let (written, accepted) = oneshot::channel();
        self.enqueue(id, text, bulk, Some(written), dispatched_write)
            .await
            .ok()?;
        Some((budget, accepted))
    }

    async fn enqueue(
        &self,
        id: u64,
        text: String,
        bulk: bool,
        written: Option<oneshot::Sender<()>>,
        dispatched_write: bool,
    ) -> Result<(), ()> {
        // Neither publication check can turn a possibly completed change
        // into a refusal. Do not reveal the old account's result either.
        let withheld = |error| {
            let error = if dispatched_write {
                ProtoError::new(
                    ProtoErrorCode::DeliveryUnclear,
                    "The change may have been made, but its answer is no longer available.",
                    "Check the destination before trying again",
                )
            } else {
                error
            };
            self.tx.reply(error_frame(id, error))
        };
        let mut session = self.generation.clone();
        let room = tokio::select! {
            biased;
            _ = session.changed() => return Err(()),
            room = self.tx.tx.reserve() => room.map_err(|_| ())?,
        };
        if let Err(e) = self.ready().await {
            if !matches!(session.has_changed(), Ok(false)) {
                return Err(());
            }
            room.send(withheld(e));
            return Err(());
        }
        self.account.publish(&self.state, |result| match result {
            Ok(()) => {
                room.send(if written.is_some() {
                    Outbound::Reply {
                        permission: self.permission(),
                        text,
                        paired: self.tx.paired.clone().map(Box::new),
                        bulk,
                        written,
                    }
                } else {
                    self.reply(text)
                });
                Ok(())
            }
            Err(error) => {
                room.send(withheld(error));
                Err(())
            }
        })
    }
}

// Only durable changes outlive the requesting session. Imports have
// their own boundary after discovery in ImportService::start_checked.
// Streams, interactive input and their queues always belong to the viewer.
fn durable_write(body: &ClientRequest) -> bool {
    use ClientRequest::*;
    // These lists follow earlier account changes but belong to the viewer.
    if matches!(
        body,
        ForgeListAccounts
            | LinearListAccounts
            | LinearProjectTeams
            | JiraListAccounts
            | JiraProjectBindings
    ) {
        return false;
    }
    matches!(
        body,
        FsWrite { .. }
            | FsCreate { .. }
            | FsRename { .. }
            | FsDelete { .. }
            | FsRestore { .. }
            | AddProject { .. }
            | RenameProject { .. }
            | RemoveProject { .. }
            | SetProjectSettings { .. }
            | StartProjectClone { .. }
            | CancelProjectClone { .. }
            | RetryDamagedThread { .. }
            | CreateThread { .. }
            | StartOnPullRequest { .. }
            | RegenerateThreadTitle { .. }
            | MoveThreadToComputer { .. }
            | CancelThreadMove { .. }
            | ClearWorktrees { .. }
            | SetWorktreeSettings { .. }
            | RestoreWorktree { .. }
            | SetUpWorktree { .. }
            | GitCommit { .. }
            | GitPush { .. }
            | GitFetch { .. }
            | GitPull { .. }
            | GitCreateBranch { .. }
            | ForgeActOnPr { .. }
            | ForgeOpenPr { .. }
            | ForgeComment { .. }
            | ForgeCommentIssue { .. }
            | ForgeReply { .. }
            | ForgeApplyPrLifecycle { .. }
            | ForgeWritePr { .. }
            | ForgeRestackPrs { .. }
            | ForgeMergePrStack { .. }
            | SkillsAddPackage { .. }
            | InstallAcpRegistryAgent { .. }
    ) || matches!(
        Job::of(body).map(|job| job.kind),
        Some(Kind::LinkChange | Kind::ForgeChange | Kind::LinearChange | Kind::JiraChange)
    )
}

pub(super) fn waits_for_saves(body: &ClientRequest) -> bool {
    handlers::git_actions::defers_reply(body)
        || handlers::worktrees::defers_reply(body)
        || handlers::forge::defers_reply(body)
        || handlers::pr_stacks::defers_reply(body)
        || matches!(
            body,
            ClientRequest::CreateThread { .. }
                | ClientRequest::StartOnPullRequest { .. }
                | ClientRequest::MoveThreadToComputer { .. }
        )
}

// All deferred jobs share admission and publication. Only checkout-dependent
// ones wait for saves. Stream setup and ordered input stay on their own paths.
pub(super) fn deferred(body: &ClientRequest) -> bool {
    waits_for_saves(body)
        || handlers::pr_actions::defers_reply(body)
        || handlers::pr_artifacts::defers_reply(body)
        || handlers::pr_review::defers_reply(body)
        || handlers::account_limits::defers_reply(body)
        || handlers::secrets::defers_reply(body)
        || handlers::acp_agents::defers_reply(body)
        || handlers::text_generation::runs_off_loop(body)
        || handlers::skills::defers_reply(body).is_some()
        || matches!(
            body,
            ClientRequest::TerminalShells { .. }
                | ClientRequest::RegenerateThreadTitle { .. }
                | ClientRequest::ThreadMoveOptions { .. }
                | ClientRequest::CancelThreadMove { .. }
        )
}

async fn dispatch(
    state: &AppState,
    origin: &SessionOrigin,
    body: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    use handlers::*;
    match body {
        ClientRequest::TerminalShells { host } => state
            .terminals
            .shells(&host)
            .await
            .map(|shells| ResponseBody::TerminalShells { shells })
            .map_err(|e| e.into_proto()),
        ClientRequest::RegenerateThreadTitle { .. }
        | ClientRequest::ThreadMoveOptions { .. }
        | ClientRequest::MoveThreadToComputer { .. }
        | ClientRequest::CancelThreadMove { .. } => {
            thread_extras::thread_off_loop(state, origin, body).await
        }
        _ if text_generation::runs_off_loop(&body) => {
            text_generation::off_loop(state, origin, body).await
        }
        _ if skills::defers_reply(&body).is_some() => {
            skills::handle_deferred(state.skills.clone(), body).await
        }
        _ if account_limits::defers_reply(&body) => {
            account_limits::handle_deferred(state, body).await
        }
        _ if secrets::defers_reply(&body) => secrets::handle_deferred(state, body).await,
        _ if pr_actions::defers_reply(&body) => {
            pr_actions::handle_deferred(state, origin, body).await
        }
        _ if pr_artifacts::defers_reply(&body) => pr_artifacts::handle_deferred(state, body).await,
        _ if pr_review::defers_reply(&body) => {
            pr_review::handle_deferred(state, origin, body).await
        }
        _ if acp_agents::defers_reply(&body) => acp_agents::handle_deferred(state, body).await,
        _ => create_thread_for_client(state, origin, body).await,
    }
}

// The initiating viewer usually consumes the status in the reply. A commit
// also invalidates open diffs, which have no access to that reply. A new
// session on the same viewer cannot use the old session's replies either.
pub(super) enum GitNotice {
    All,
    Push(std::time::Instant),
    Others,
}

impl GitNotice {
    pub(super) fn for_request(request: &ClientRequest) -> Self {
        match request {
            ClientRequest::GitCommit { .. } => Self::All,
            ClientRequest::GitPush { .. } => Self::Push(std::time::Instant::now()),
            _ => Self::Others,
        }
    }

    pub(super) fn source(self, viewer: u64, gate: &Gate, failed: bool) -> u64 {
        match self {
            Self::All => u64::MAX,
            Self::Push(started) if failed || started.elapsed() >= Duration::from_secs(180) => {
                u64::MAX
            }
            _ if gate.check().is_err() => u64::MAX,
            _ => viewer,
        }
    }
}

impl Connection {
    pub(super) fn after_saves(&self, id: u64, size: usize, body: ClientRequest) -> Option<String> {
        let gate = match Gate::new(self, &body) {
            Ok(g) => g,
            Err(e) => return Some(error_frame(id, e)),
        };
        let saved = match self.reads.after_saves(id, size, &body, &gate) {
            Ok(saved) => saved,
            Err(frame) => return Some(frame),
        };
        let state = self.state.clone();
        let origin = self.origin.clone();
        let viewer = self.viewer_id;
        let view = self.git_view.clone();
        let limit = self.frame_limit();
        let permission = gate.work_permission(&body);
        let write = durable_write(&body);
        let replies = self.reads.replies.clone();
        // Reserve a settings ticket at admission, before any asynchronous work.
        enum Task {
            Worktree(handlers::worktrees::Deferred),
            Request(ClientRequest),
        }
        let task = if handlers::worktrees::defers_reply(&body) {
            Task::Worktree(handlers::worktrees::Deferred::arrive(&state, body))
        } else {
            Task::Request(body)
        };
        let mut cancel = gate.generation.clone();
        tokio::spawn(async move {
            let _permits = tokio::select! {
                biased;
                _ = cancel.changed() => return,
                permits = saved => permits,
            };
            let mut dispatched_write = false;
            let result = checked_task(permission, async {
                let workspace = gate.ready_workspace().await?;
                dispatched_write = write;
                match task {
                    Task::Worktree(deferred) => {
                        handlers::worktrees::handle_deferred(&state, deferred).await
                    }
                    Task::Request(body) if handlers::git_actions::defers_reply(&body) => {
                        let change = view.arrive(&state.fs, workspace, &body, &gate.tx).await;
                        let notice = GitNotice::for_request(&body);
                        let result =
                            handlers::git_actions::handle_deferred(&state, &origin, body).await;
                        if let Some(path) = change {
                            let source = notice.source(viewer, &gate, result.is_err());
                            let _ = state.fs.git_changes.send((source, path));
                        }
                        result
                    }
                    Task::Request(body) if handlers::forge::defers_reply(&body) => {
                        let opening = matches!(body, ClientRequest::ForgeOpenPr { .. });
                        let work = handlers::forge::handle_deferred(&state, &origin, body);
                        let result =
                            if let handlers::forge::Account::Inferred(selected) = &gate.account {
                                crate::forge::OPEN_ACCOUNT
                                    .scope(selected.clone(), work)
                                    .await
                            } else {
                                work.await
                            };
                        // The push can land even if creation on the forge failed.
                        if opening && let Some(path) = workspace {
                            let _ = state.fs.git_changes.send((u64::MAX, path));
                        }
                        result
                    }
                    Task::Request(body) if handlers::pr_stacks::defers_reply(&body) => {
                        handlers::pr_stacks::handle_deferred(&state, &origin, body).await
                    }
                    Task::Request(body) => dispatch(&state, &origin, body).await,
                }
            })
            .await;
            if let Some((_budget, accepted)) = gate
                .charged_reply(
                    id,
                    outcome_frame(id, result, limit),
                    &replies,
                    dispatched_write,
                    false,
                )
                .await
            {
                let _ = accepted.await;
            }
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
            Ok(gate) => gate,
            Err(error) => return Some(error_frame(id, error)),
        };
        let work = &mut self.reads;
        let Some((slot, input)) = work.admit(kind, size) else {
            return Some(busy(id));
        };
        let (previous, done) = work.order(kind);
        let write = durable_write(&body);
        let permission = gate.work_permission(&body);
        let file_turn = workspace(&body).map(|path| (work.turn(write), path.to_owned()));
        let mut cancel = gate.generation.clone();
        let reviews = work.reviews.clone();
        let replies = work.replies.clone();
        let tx = self.replies();
        let state = self.state.clone();
        let origin = self.origin.clone();
        let viewer = self.viewer_id;
        let device = self.device_id().map(|id| id.as_str().to_owned());
        let limit = self.frame_limit();

        let timed = matches!(
            &body,
            ClientRequest::FsRead { .. }
                | ClientRequest::BrowseDirectories { .. }
                | ClientRequest::FsFindFiles { .. }
                | ClientRequest::FsBranches { .. }
        );
        let deadline = tokio::time::Instant::now() + READ_WAIT;
        tokio::spawn(async move {
            let _slot = slot;
            let access = tokio::select! {
                biased;
                _ = cancel.changed() => return,
                _ = tokio::time::sleep_until(deadline), if timed => None,
                access = async {
                    if let Some(mut previous) = previous {
                        let _ = previous.changed().await;
                    }
                    match file_turn {
                        Some((turn, path)) => Some(turn.enter(path).await),
                        None => None,
                    }
                } => access,
            };
            let current = || gate.check().is_ok();
            // Once writing, a save finishes and is audited even if the socket goes away.
            let mut pending = None;
            let mut dispatched_write = false;
            let execute = async {
                if timed && tokio::time::Instant::now() >= deadline {
                    return Err(read_timeout());
                }
                gate.ready().await?;
                dispatched_write = write;
                match kind {
                    Kind::Read | Kind::Write => file(&state, &origin, device, limit, body).await,
                    Kind::Import => {
                        handlers::import::deferred(&state.import, body, || gate.check()).await
                    }
                    Kind::Project | Kind::CancelClone => {
                        handlers::projects::deferred(state.projects.clone(), body).await
                    }
                    Kind::Browse => {
                        let ClientRequest::BrowseDirectories { path, .. } = body else {
                            unreachable!()
                        };
                        let projects = state.projects.clone();
                        let root = projects.browse_path(path.as_deref())?;
                        let key = shared::Key::folder(Arc::as_ptr(&projects) as usize, root);
                        FOLDERS
                            .read(key, move || projects.browse(path.as_deref()))
                            .await
                            .map(|listing| ResponseBody::Directories {
                                listing: Arc::unwrap_or_clone(listing),
                            })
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
                    Kind::LinkChange
                    | Kind::ForgeChange
                    | Kind::LinearChange
                    | Kind::JiraChange => {
                        handlers::forge::change(&state, &origin, viewer, current, body).await
                    }
                    Kind::Forge | Kind::LinkList => {
                        handlers::forge::read(&state, &gate.account, viewer, current, body).await
                    }
                    Kind::Recovery => {
                        let ClientRequest::RetryDamagedThread { thread_id } = body else {
                            unreachable!()
                        };
                        state
                            .manager
                            .retry_damaged_thread(&thread_id)
                            .await
                            .map(|()| ResponseBody::Ack)
                            .map_err(crate::threads::ManagerError::into_proto)
                    }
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
                _ = tokio::time::sleep_until(deadline), if timed => Err(read_timeout()),
                result = checked_task(permission, execute) => result,
            };

            drop(input);
            let text = outcome_frame(id, outcome, limit);
            let Some((budget, accepted)) = gate
                .charged_reply(
                    id,
                    text,
                    &replies,
                    dispatched_write,
                    matches!(kind, Kind::History),
                )
                .await
            else {
                return;
            };
            drop((access, done));
            // Hold the charge through the actual write, including a
            // fragmented reply. A replacement drops the old writer.
            if accepted.await.is_err() || !matches!(cancel.has_changed(), Ok(false)) {
                return;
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
                            permission: gate.permission(),
                            text,
                            paired: tx.paired.clone().map(Box::new),
                            bulk: false,
                            written: Some(written),
                        })
                        .is_ok()
                    {
                        let _ = accepted.await;
                    }
                }
            }
        });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_has_room_and_no_predecessor_even_with_a_stuck_project_list() {
        let mut work = Work::default();
        let (_, held) = work.order(Kind::Project);
        let _slots = work.slots.clone().try_acquire_many_owned(32).unwrap();
        let _bytes = work
            .requests
            .clone()
            .try_acquire_many_owned(BYTES as u32)
            .unwrap();
        let request = ClientRequest::CancelProjectClone {
            host: rein_protocol::HostId::new("here"),
            clone_id: "cln_running".into(),
        };
        let kind = Job::of(&request).unwrap().kind;
        assert!(work.admit(kind, 100).is_some());
        assert!(work.order(kind).0.is_none());
        assert!(work.admit(Kind::Project, 100).is_none());
        let next = work.order(Kind::Project).0.unwrap();
        assert!(!next.has_changed().unwrap());
        drop(held);
    }

    #[tokio::test]
    async fn abandoned_reads_keep_the_worker_limit_until_the_syscall_returns() {
        static SLOT: Semaphore = Semaphore::const_new(1);
        let (started, wait) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let job = tokio::spawn(bounded_read(&SLOT, move || {
            let _ = started.send(());
            let _ = blocked.recv();
            Ok(())
        }));
        wait.await.unwrap();
        job.abort();
        let _ = job.await;
        assert_eq!(
            bounded_read(&SLOT, || Ok(())).await.unwrap_err().code,
            ProtoErrorCode::RateLimited
        );
        release.send(()).unwrap();
        let _permit = SLOT.acquire().await.unwrap();
    }

    #[tokio::test]
    async fn an_open_save_orders_nested_and_aliased_folders_only() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("a");
        let nested = folder.join("nested");
        let other = temp.path().join("another");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(&other).unwrap();
        #[cfg(unix)]
        let alias = temp.path().join("alias");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&folder, &alias).unwrap();
        #[cfg(not(unix))]
        let alias = folder.clone();
        let mut work = Work::default();
        let held = work.turn(true).enter(nested.display().to_string()).await;
        let wait = work.turn(false).enter(alias.display().to_string());
        tokio::pin!(wait);
        tokio::select! {
            _=&mut wait=>panic!("a read of the parent passed a nested save"),
            _=work.turn(true).enter(other.display().to_string())=>{}
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut wait)
                .await
                .is_err()
        );
        drop(held);
        drop(wait.await);
    }
}

#[test]
fn a_recovery_retry_does_not_join_the_ordered_connection_queue() {
    let request = ClientRequest::RetryDamagedThread {
        thread_id: rein_protocol::ThreadId::new("held"),
    };
    assert!(matches!(
        Job::of(&request).map(|job| job.kind),
        Some(Kind::Recovery)
    ));
}

#[test]
fn forge_changes_keep_their_host_check_and_grant_after_dispatch() {
    let repo = rein_protocol::ForgeRepoRef {
        forge: rein_protocol::ForgeKind::GitHub,
        base_url: "https://github.com".into(),
        owner: "parent".into(),
        repo: "widget".into(),
    };
    let host = rein_protocol::HostId::new("another-host");
    let handoff = ClientRequest::ForgeHandPrToAgent {
        account_id: None,
        repo: repo.clone(),
        number: 7,
        thread_id: None,
        target: Some(rein_protocol::ForgeAgentTarget {
            host: host.clone(),
            harness: rein_protocol::HarnessKind::ClaudeCode,
            model: "model".into(),
            workspace_path: "/work".into(),
        }),
        review_thread_id: None,
    };
    assert_eq!(Job::of(&handoff).unwrap().host(), Some(&host));
    assert!(durable_write(&handoff));
    let mut work = Work::default();
    let (_, slow) = work.order(Kind::LinkChange);
    let unlink = ClientRequest::UnlinkPullRequest {
        thread_id: rein_protocol::ThreadId::new("linked"),
        repo,
        number: 7,
    };
    assert!(durable_write(&unlink));
    let prior = work.order(Job::of(&unlink).unwrap().kind).0.unwrap();
    assert!(!prior.has_changed().unwrap());
    drop(slow);
    assert!(prior.has_changed().is_err());
}

#[test]
fn a_stalled_tracker_blocks_only_changes_to_its_own_service() {
    let mut work = Work::default();
    let jira = ClientRequest::JiraTransitionIssue {
        account_id: "jira".into(),
        issue_id: "OPS-3".into(),
        transition_id: "2".into(),
    };
    let linear = ClientRequest::LinearCommentIssue {
        account_id: "linear".into(),
        issue_id: "ENG-4".into(),
        body: "Done".into(),
    };
    let (_, held) = work.order(Job::of(&jira).unwrap().kind);
    assert!(work.order(Job::of(&linear).unwrap().kind).0.is_none());
    assert!(work.order(Kind::ForgeChange).0.is_none());
    let next = work.order(Job::of(&jira).unwrap().kind).0.unwrap();
    assert!(!next.has_changed().unwrap());
    drop(held);
    assert!(next.has_changed().is_err());
}

#[test]
fn linked_lists_wait_for_the_last_change_but_never_for_each_other() {
    let mut work = Work::default();
    let (_, change) = work.order(Kind::LinkChange);
    let (first, _reading) = work.order(Kind::LinkList);
    let (second, _also_reading) = work.order(Kind::LinkList);
    let (unlink, _removing) = work.order(Kind::LinkChange);
    let waits = [first, second, unlink].map(Option::unwrap);
    assert!(waits.iter().all(|wait| !wait.has_changed().unwrap()));
    drop(change);
    assert!(waits.iter().all(|wait| wait.has_changed().is_err()));
}

#[test]
fn linked_lists_use_the_bounded_forge_readers() {
    let thread_id = rein_protocol::ThreadId::new("linked");
    for request in [
        ClientRequest::ListThreadPullRequests {
            thread_id: thread_id.clone(),
        },
        ClientRequest::ListThreadIssues { thread_id },
    ] {
        assert!(matches!(
            Job::of(&request).map(|job| job.kind),
            Some(Kind::LinkList)
        ));
        assert!(!durable_write(&request));
    }
}
