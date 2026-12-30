//! Daemon-owned terminals: PTY processes, headless VT grid and viewers (ADR-007).
//!
//! One [`TerminalManager`] owns every PTY on this host. Opening a terminal
//! validates the working directory, spawns the requested shell through
//! `portable-pty`, starts a reader thread that feeds the `rein-vt` grid and
//! broadcasts numbered output chunks. Viewers attach independently; each has
//! its own credit window and its own requested viewport, while the PTY itself
//! runs at the smallest attached viewport so a phone never sees wrapped output.
//!
//! A terminal outlives its viewers: detaching (leaving the thread, closing the
//! socket) never kills the process, and the app attaches to a thread's
//! terminals again when it comes back (ADR-258). So the daemon decides when an
//! abandoned one ends. A terminal nobody views is closed after a grace period
//! (ADR-123): [`EXITED_TERMINAL_GRACE`] once its shell has exited,
//! [`UNVIEWED_TERMINAL_GRACE`] while the shell waits at its prompt. A thread's
//! terminal that runs a command is never closed for being out of sight.

mod activity;
pub mod audit;
pub mod env;
pub mod session;
pub mod shells;
mod workload;
pub use workload::init_launcher;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use futures::future::BoxFuture;
use portable_pty::{PtySize, native_pty_system};
use rein_protocol::{
    DeviceInfo, HostId, ProtoError, ProtoErrorCode, ResponseBody, TerminalId, TerminalInfo,
    TerminalShell, ThreadId,
};
use rein_vt::{MAX_COLUMNS, MAX_ROWS, MIN_COLUMNS, MIN_ROWS};
use tokio::sync::broadcast;
use tokio::time::Instant;

pub use audit::{AuditEntry, AuditSink, FileAudit, TracingAudit};
pub use session::{
    OUTPUT_CHUNK_BYTES, OUTPUT_RING_CAPACITY, OutputChunk, QueryReply, Snapshot, Viewer, ViewerId,
    run_viewer,
};

use session::{Session, lock};

/// Everything the daemon needs to spawn one terminal.
#[derive(Clone, Debug)]
pub struct OpenSpec {
    /// Owning thread, when opened from one.
    pub thread_id: Option<ThreadId>,
    /// Host that should run the PTY.
    pub host: HostId,
    /// Absolute working directory.
    pub cwd: String,
    /// Explicit shell executable, or the daemon default.
    pub shell: Option<String>,
    /// Extra shell arguments.
    pub args: Vec<String>,
    /// Extra environment for the shell, set after rein's own (a project
    /// action passes its command this way to `cmd.exe`, ADR-147).
    pub env: Vec<(String, String)>,
    /// Initial columns.
    pub cols: u16,
    /// Initial rows.
    pub rows: u16,
}

/// A terminal plus the viewer state a freshly attached connection needs.
pub struct Attached {
    /// Current terminal metadata.
    pub terminal: TerminalInfo,
    /// ANSI snapshot at `snapshot.seq`.
    pub snapshot: Snapshot,
    /// Live output subscription.
    pub output: broadcast::Receiver<Arc<OutputChunk>>,
    /// Flow-control handle for this viewer.
    pub viewer: Arc<Viewer>,
    /// Session the viewer belongs to.
    pub session: Arc<Session>,
    /// Whether the snapshot is sent as binary parts after the reply.
    pub parts: bool,
}

impl Attached {
    /// The attach reply.
    ///
    /// Always report the captured sequence so the client can discard queued
    /// output from an earlier viewer. Large snapshots follow in binary parts
    /// for viewers that requested them (ADR-192).
    pub(crate) fn response(&mut self) -> ResponseBody {
        ResponseBody::TerminalAttached {
            terminal: self.terminal.clone(),
            snapshot: if self.parts {
                String::new()
            } else {
                // The JSON reply only carries text (ADR-197). A client that
                // takes parts gets bytes that are not text in parts instead;
                // an older client gets the leading bytes of a character split
                // at the end in front of the next output it is sent.
                let (text, rest) =
                    rein_vt::snapshot_text_and_rest(std::mem::take(&mut self.snapshot.ansi));
                self.viewer.lead_next_chunk(rest);
                text
            },
            start_seq: self.snapshot.seq,
            snapshot_follows: self.parts,
        }
    }

    /// After queuing the reply, queue every promised part before accepting
    /// another attach on this connection. A second attach closes this viewer
    /// and may carry its own history inline, invisible to the first view.
    pub(crate) async fn start(self, viewer_id: ViewerId) {
        if self.parts
            && !self
                .viewer
                .send_snapshot(self.session.stream_id(), &self.snapshot, true)
                .await
        {
            self.session.remove_viewer_if(viewer_id, &self.viewer);
            return;
        }
        tokio::spawn(run_viewer(
            self.session,
            viewer_id,
            self.viewer,
            self.output,
            self.snapshot.seq,
        ));
    }
}

/// Registers `viewer` on `session` and captures the snapshot it starts from.
pub(crate) fn attach_viewer(
    session: Arc<Session>,
    viewer_id: ViewerId,
    viewer: Viewer,
    cols: Option<u16>,
    rows: Option<u16>,
    reply_positions_v2: bool,
) -> Attached {
    let current = session.info();
    let cols = clamp_cols(cols.unwrap_or(current.cols));
    let rows = clamp_rows(rows.unwrap_or(current.rows));

    let output = session.subscribe();
    let viewer = Arc::new(viewer);
    session.add_viewer(
        viewer_id,
        cols,
        rows,
        reply_positions_v2,
        Arc::clone(&viewer),
    );
    // The attach snapshot is never capped to one frame: inline it goes as
    // JSON text, which the writer splits, and a viewer that takes parts gets
    // it in binary parts.
    let (terminal, captured) = session.capture_for_attach();
    let snapshot = captured.render(rein_vt::MAX_SNAPSHOT_BYTES);
    let parts = viewer.attach_needs_parts(&snapshot);
    if !parts {
        // The snapshot replaces everything older, so the window starts empty.
        viewer.reset_credit(snapshot.seq);
    }

    Attached {
        terminal,
        snapshot,
        output,
        viewer,
        session,
        parts,
    }
}

/// Terminal failures that map onto [`ProtoError`].
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// The terminal id is unknown (or was closed).
    #[error("terminal {0} was not found")]
    NotFound(TerminalId),
    /// The request was well formed but cannot be served.
    #[error("{0}")]
    Invalid(String),
    /// The request names a host this daemon does not run.
    #[error("host {host} is not served by this daemon ({served})")]
    WrongHost {
        /// The host the request named.
        host: HostId,
        /// The host this daemon serves.
        served: HostId,
    },
    /// The process or PTY could not be started.
    #[error("could not start terminal: {0}")]
    Spawn(String),
    /// Input could not be written to the PTY.
    #[error("could not write terminal input: {0}")]
    Input(String),
    /// The terminal's input queue is full: the program is not reading its
    /// input as fast as it arrives.
    #[error("the terminal's input queue is full")]
    Backpressure,
    /// No part of a paste over the limit is sent to the shell.
    #[error("terminal paste exceeds 1 MiB")]
    PasteTooLarge,
}

impl TerminalError {
    /// Maps onto the wire error classes.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::NotFound(id) => ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("terminal {id} does not exist on this daemon"),
                "List terminals and attach to one that is still open",
            ),
            Self::Invalid(message) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                message,
                "Send an absolute working directory that exists on the host",
            ),
            Self::WrongHost { host, served } => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                format!("host {host} is not served by this daemon ({served})"),
                "Send terminal requests for that host to the daemon that runs it",
            ),
            Self::Spawn(message) => ProtoError::new(
                ProtoErrorCode::Internal,
                format!("the shell could not be started: {message}"),
                "Check the shell path and working directory, then try again",
            ),
            Self::Input(message) => ProtoError::new(
                ProtoErrorCode::Conflict,
                format!("the terminal is no longer accepting input: {message}"),
                "The process exited; open a new terminal",
            ),
            // An existing code, so clients that predate this case still read
            // the error.
            Self::PasteTooLarge => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "The paste exceeds 1 MiB. Nothing was sent.",
                "Paste a smaller selection",
            ),
            Self::Backpressure => ProtoError::new(
                ProtoErrorCode::RateLimited,
                "the program in this terminal is not reading its input, so this input was not sent",
                "Wait for the program to catch up and send it again, or close the terminal",
            ),
        }
    }
}

/// Finds the shells installed on the host; [`shells::detect`] unless a test
/// or embedder supplies its own.
pub type ShellDetector = Arc<dyn Fn() -> BoxFuture<'static, Vec<TerminalShell>> + Send + Sync>;

/// How long a detected shell list is reused. Detection reads `/etc/shells`
/// and `PATH`, and on Windows forks `wsl.exe`, so it is not redone for every
/// menu open; a shell installed meanwhile shows up within this time.
pub const SHELLS_TTL: Duration = Duration::from_secs(30);

/// How long a terminal whose shell exited stays open with no viewer.
pub const EXITED_TERMINAL_GRACE: Duration = Duration::from_secs(60);

/// How long a shell at its prompt stays open with no viewer. Long enough for
/// a client that lost its connection to come back and attach again.
pub const UNVIEWED_TERMINAL_GRACE: Duration = Duration::from_secs(60 * 60);

/// How often the reaper looks for terminals nobody views.
const TERMINAL_REAP_INTERVAL: Duration = Duration::from_secs(30);

/// Owns every PTY on this daemon.
pub struct TerminalManager {
    pub(crate) threads: std::sync::OnceLock<std::sync::Weak<crate::threads::ThreadManager>>,
    host: HostId,
    audit: Arc<dyn AuditSink>,
    sessions: Mutex<HashMap<TerminalId, Arc<Session>>>,
    stream_ids: Mutex<HashMap<u32, TerminalId>>,
    next_stream: AtomicU64,
    next_viewer: AtomicU64,
    detect_shells: ShellDetector,
    /// The last detected shell list and when it was taken. The lock is held
    /// across a detection, so concurrent callers wait for that one run
    /// instead of starting their own.
    shells: tokio::sync::Mutex<Option<(Instant, Vec<TerminalShell>)>>,
    /// How many terminal closes are still ending their shells. A close runs
    /// in its own task, so it finishes even when its caller goes away, and
    /// [`Self::shutdown`] waits for every one before the daemon exits.
    closing: tokio::sync::watch::Sender<usize>,
}

impl std::fmt::Debug for TerminalManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalManager")
            .field("host", &self.host)
            .field("terminals", &self.terminal_count())
            .finish_non_exhaustive()
    }
}

impl TerminalManager {
    /// Creates an empty manager for `host`, recording opens in `audit`.
    pub fn new(host: HostId, audit: Arc<dyn AuditSink>) -> Self {
        Self {
            threads: Default::default(),
            host,
            audit,
            sessions: Mutex::new(HashMap::new()),
            stream_ids: Mutex::new(HashMap::new()),
            next_stream: AtomicU64::new(0),
            next_viewer: AtomicU64::new(0),
            detect_shells: Arc::new(|| Box::pin(shells::detect())),
            shells: tokio::sync::Mutex::new(None),
            closing: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Replaces how installed shells are found (tests and embedders).
    #[must_use]
    pub fn with_shell_detector(mut self, detector: ShellDetector) -> Self {
        self.detect_shells = detector;
        self
    }

    /// Host every terminal belongs to.
    pub fn host(&self) -> &HostId {
        &self.host
    }

    /// Allocates a viewer id for one WebSocket connection.
    pub fn next_viewer_id(&self) -> ViewerId {
        self.next_viewer.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Number of live and exited-but-open terminals.
    pub fn terminal_count(&self) -> usize {
        lock(&self.sessions).len()
    }

    /// Terminals whose shell or command still runs, watched or not: what a
    /// restart of this daemon would end.
    pub fn running_count(&self) -> usize {
        self.sessions_where(Session::is_alive).len()
    }

    /// Shells installed on `host`, default first (ADR-063).
    ///
    /// A list detected within [`SHELLS_TTL`] is reused, and callers that
    /// arrive while a detection runs share its result. Detection can take
    /// seconds on Windows, so the server answers this from its own task.
    pub async fn shells(&self, host: &HostId) -> Result<Vec<TerminalShell>, TerminalError> {
        self.require_host(host)?;
        let mut cached = self.shells.lock().await;
        if let Some((taken, shells)) = cached.as_ref()
            && taken.elapsed() < SHELLS_TTL
        {
            return Ok(shells.clone());
        }
        let shells = (self.detect_shells)().await;
        *cached = Some((Instant::now(), shells.clone()));
        Ok(shells)
    }

    fn require_host(&self, host: &HostId) -> Result<(), TerminalError> {
        if *host == self.host {
            Ok(())
        } else {
            Err(TerminalError::WrongHost {
                host: host.clone(),
                served: self.host.clone(),
            })
        }
    }

    /// Opens a PTY and starts feeding it.
    pub async fn open(
        &self,
        spec: OpenSpec,
        device: &DeviceInfo,
    ) -> Result<TerminalInfo, TerminalError> {
        self.open_session(spec, device, false).await
    }

    /// Opens a PTY that runs one command (a project action, ADR-147) rather
    /// than a shell to type in: while it lives, it is working (ADR-258).
    pub async fn open_command(
        &self,
        spec: OpenSpec,
        device: &DeviceInfo,
    ) -> Result<TerminalInfo, TerminalError> {
        self.open_session(spec, device, true).await
    }

    async fn open_session(
        &self,
        spec: OpenSpec,
        device: &DeviceInfo,
        command: bool,
    ) -> Result<TerminalInfo, TerminalError> {
        self.require_host(&spec.host)?;
        let cwd = validate_cwd(&spec.cwd)?;
        let shell = match spec.shell {
            Some(shell) if !shell.trim().is_empty() => shell,
            _ => default_shell(),
        };
        // A request with no arguments is an interactive terminal: start the
        // shell the way the platform's own terminal does.
        let args = if spec.args.is_empty() {
            shells::interactive_args(&shell, shells::Platform::current())
        } else {
            spec.args
        };
        let cols = clamp_cols(spec.cols);
        let rows = clamp_rows(spec.rows);

        let family = match spec.thread_id.as_ref() {
            Some(id) => self
                .threads
                .get()
                .and_then(std::sync::Weak::upgrade)
                .map(|threads| threads.workload_family(id))
                .unwrap_or_else(|| id.clone())
                .to_string(),
            None => "unattached-terminals".to_owned(),
        };
        let spawned = spawn_shell(family, &shell, &args, &spec.env, &cwd, cols, rows).await?;
        let stream_id = session::next_stream_id(&self.next_stream);
        let id = TerminalId::new_uuid_v7();
        let session = Session::new(
            id.clone(),
            stream_id,
            spec.thread_id.clone(),
            self.host.clone(),
            cwd.clone(),
            shell.clone(),
            cols,
            rows,
            spawned.master,
            spawned.child,
            spawned.writer,
        );
        let session = Arc::new(if command {
            session.for_command()
        } else {
            session
        });
        *lock(&session.workload) = spawned.workload;
        session.start_reader(spawned.reader);

        {
            let mut sessions = lock(&self.sessions);
            let mut streams = lock(&self.stream_ids);
            streams.insert(stream_id, id.clone());
            sessions.insert(id.clone(), Arc::clone(&session));
        }

        self.audit.record(&AuditEntry {
            at: Utc::now(),
            terminal_id: id.to_string(),
            thread_id: spec.thread_id.as_ref().map(ToString::to_string),
            device_id: device.device_id.to_string(),
            device_name: device.name.clone(),
            device_platform: device.platform.clone(),
            host: self.host.to_string(),
            cwd,
            shell,
            cols,
            rows,
        });

        Ok(session.info())
    }

    /// Attaches a viewer and returns the snapshot it should render first.
    ///
    /// `reply_positions_v2` says the viewer names each marked reply by the
    /// output chunk where its query **starts** (protocol 2). A client that
    /// does not declare it is legacy: its answers are written under the
    /// single-owner rule and never correlated with a position.
    pub fn attach(
        &self,
        terminal_id: &TerminalId,
        viewer_id: ViewerId,
        viewer: Viewer,
        cols: Option<u16>,
        rows: Option<u16>,
        reply_positions_v2: bool,
    ) -> Result<Attached, TerminalError> {
        let session = self.session(terminal_id)?;
        Ok(attach_viewer(
            session,
            viewer_id,
            viewer,
            cols,
            rows,
            reply_positions_v2,
        ))
    }

    /// Resizes one viewer and applies the smallest attached viewport.
    pub fn resize(
        &self,
        terminal_id: &TerminalId,
        viewer_id: ViewerId,
        cols: u16,
        rows: u16,
    ) -> Result<(), TerminalError> {
        let session = self.session(terminal_id)?;
        if !session.has_viewer(viewer_id) {
            return Err(TerminalError::Invalid(
                "this connection is not attached to the terminal".into(),
            ));
        }
        session.resize_viewer(viewer_id, clamp_cols(cols), clamp_rows(rows));
        Ok(())
    }

    /// Queues raw input for a terminal selected by its binary stream id, on
    /// behalf of one connection.
    ///
    /// This never waits for the PTY: the session's writer thread writes the
    /// queue in order (see [`Session::write_viewer_input`]). A program that
    /// is not reading its input therefore cannot stall the connection, and a
    /// full queue is refused with [`TerminalError::Backpressure`].
    ///
    /// The connection must have an attached viewer on that terminal. A stream
    /// id alone is not a capability: ids are sequential and guessable, so a
    /// connection that never attached (or is not allowed to) is refused with
    /// the same error as an unknown stream.
    ///
    /// A marked reply is xterm's answer to a terminal query. When it names the
    /// output chunk that carried the query's first byte and the query's index
    /// among the queries that start there, the first viewer to answer that
    /// pair is written and exact duplicates are dropped. A position the viewer
    /// was never sent is ignored. A reply from an older client names no
    /// position and keeps the previous single-owner rule.
    pub fn input_by_stream(
        &self,
        stream_id: u32,
        viewer_id: ViewerId,
        data: &[u8],
        reply: QueryReply,
    ) -> Result<(), TerminalError> {
        let terminal_id = lock(&self.stream_ids).get(&stream_id).cloned();
        let not_found = || TerminalError::NotFound(TerminalId::new(format!("stream {stream_id}")));
        let terminal_id = terminal_id.ok_or_else(not_found)?;
        let session = self.session(&terminal_id)?;
        session
            .write_viewer_input(viewer_id, data, reply)
            .map_err(|error| match error {
                session::ViewerInputError::NotAttached => not_found(),
                session::ViewerInputError::Backpressure => TerminalError::Backpressure,
                session::ViewerInputError::PasteTooLarge => TerminalError::PasteTooLarge,
                session::ViewerInputError::Io(error) => TerminalError::Input(error.to_string()),
            })
    }

    /// Frees viewer credit through `up_to_chunk`.
    pub fn ack(
        &self,
        terminal_id: &TerminalId,
        viewer_id: ViewerId,
        up_to_chunk: u64,
    ) -> Result<(), TerminalError> {
        let session = self.session(terminal_id)?;
        session.ack_viewer(viewer_id, up_to_chunk);
        Ok(())
    }

    /// The exit of `terminal_id` once published, for a project action
    /// waiting on its command (ADR-147). `None` for an unknown terminal.
    pub fn exit_watch(
        &self,
        terminal_id: &TerminalId,
    ) -> Option<tokio::sync::watch::Receiver<Option<rein_protocol::TerminalExit>>> {
        self.session(terminal_id)
            .ok()
            .map(|session| session.exit_watch())
    }

    /// Whether `terminal_id` is still open, so a client can attach to it. A
    /// closed or reaped terminal is gone from the moment it is removed,
    /// before its shell is ended.
    pub fn contains(&self, terminal_id: &TerminalId) -> bool {
        lock(&self.sessions).contains_key(terminal_id)
    }

    /// Keeps `terminal_id` after it exits as long as a running terminal, so
    /// a failed action's output stays reachable. Returns whether it exists.
    pub fn keep_after_exit(&self, terminal_id: &TerminalId) -> bool {
        self.session(terminal_id)
            .map(|session| session.keep_after_exit())
            .is_ok()
    }

    /// Ends `terminal_id`'s shell the way [`Self::close`] does, but keeps the
    /// terminal, its viewers and its output, as long as a running one: a
    /// project action rein stopped for running too long can still be read
    /// (ADR-147). Returns whether it exists.
    pub async fn stop(&self, terminal_id: &TerminalId) -> bool {
        let Ok(session) = self.session(terminal_id) else {
            return false;
        };
        session.keep_after_exit();
        session.kill_with_grace().await;
        true
    }

    /// The shell process of every running terminal opened from a thread,
    /// for the thread's dev-server list (ADR-158).
    pub fn thread_processes(&self) -> Vec<(ThreadId, TerminalId, u32)> {
        lock(&self.sessions)
            .values()
            .filter_map(|session| {
                let info = session.info();
                let thread_id = info.thread_id?;
                let pid = session.running_shell_pid()?;
                Some((thread_id, info.terminal_id, pid))
            })
            .collect()
    }

    /// Lists terminals, optionally filtered to one thread.
    pub fn list(&self, thread_id: Option<&ThreadId>) -> Vec<TerminalInfo> {
        let sessions = lock(&self.sessions);
        let mut terminals: Vec<TerminalInfo> = sessions
            .values()
            .filter(|session| match thread_id {
                Some(thread) => session.info().thread_id.as_ref() == Some(thread),
                None => true,
            })
            .map(|session| session.info())
            .collect();
        terminals.sort_by(|left, right| left.terminal_id.cmp(&right.terminal_id));
        terminals
    }

    /// Closes one terminal: viewers are closed, then the shell is hung up and
    /// given time to forward the hangup to its jobs, terminated with a grace
    /// period, and finally killed with its process group. Windows has no
    /// POSIX signals; the ConPTY ends when the PTY is dropped, which closes
    /// the console processes attached to it.
    pub async fn close(&self, terminal_id: &TerminalId) -> Result<(), TerminalError> {
        let _ = self.start_close(terminal_id)?.await;
        Ok(())
    }

    /// Starts [`Self::close`] and returns its task, which ends once the shell
    /// has. The terminal is gone for every later request from the moment this
    /// returns, so a caller need not wait (a shell that ignores its hangup
    /// takes over two seconds).
    pub fn start_close(
        &self,
        terminal_id: &TerminalId,
    ) -> Result<tokio::task::JoinHandle<()>, TerminalError> {
        self.close_if(terminal_id, |_| true)
            .ok_or_else(|| TerminalError::NotFound(terminal_id.clone()))
    }

    /// Removes `terminal_id` and starts ending it if `due` still holds, judged
    /// under the session map lock: one a client attached to meanwhile is kept.
    fn close_if(
        &self,
        terminal_id: &TerminalId,
        due: impl Fn(&Session) -> bool,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let session = {
            let mut sessions = lock(&self.sessions);
            match sessions.get(terminal_id) {
                Some(session) if due(session) => sessions.remove(terminal_id),
                Some(_) | None => None,
            }
        }?;
        lock(&self.stream_ids).retain(|_, id| id != terminal_id);
        Some(self.spawn_close(session))
    }

    /// Ends a terminal already removed from the map, in a task of its own.
    ///
    /// The task finishes even when the caller's future is dropped (a
    /// connection that closed while its close request ran), and it is
    /// counted in [`Self::closing`] until the shell is ended, so a shutdown
    /// that starts meanwhile waits for it instead of leaving the shell's
    /// jobs behind.
    fn spawn_close(&self, session: Arc<Session>) -> tokio::task::JoinHandle<()> {
        self.closing.send_modify(|count| *count += 1);
        let guard = ClosingGuard(self.closing.clone());
        tokio::spawn(async move {
            let _guard = guard;
            session.close_viewers();
            session.kill_with_grace().await;
        })
    }

    /// Closes the terminals nobody has viewed for their grace period at `now`
    /// and returns how many it closed (ADR-123, ADR-258).
    ///
    /// A thread's terminal that runs a command is not abandoned: its grace
    /// starts over while the command runs, so what it printed can still be
    /// read afterwards. A terminal without a thread gets no such care, since
    /// no client can find it again. Each terminal is judged again right before
    /// it is removed, so one a client attached to meanwhile is kept.
    pub async fn reap_unviewed(&self, now: std::time::Instant) -> usize {
        let findable: Vec<Arc<Session>> = self.sessions_where(|session| {
            session.is_alive()
                && session.thread_id().is_some()
                && session.unviewed_for(now).is_some()
        });
        let working = self.working(&findable).await;
        if let Some(working) = &working {
            for session in &findable {
                if working.contains(session.id()) {
                    session.note_working(now);
                }
            }
        }
        let due = |session: &Session| {
            if working.is_none() && session.is_alive() && session.thread_id().is_some() {
                // It could not be asked this time.
                return false;
            }
            let long = if session.is_alive() {
                !session.is_winding_down()
            } else {
                session.kept_after_exit()
            };
            let grace = if long {
                UNVIEWED_TERMINAL_GRACE
            } else {
                EXITED_TERMINAL_GRACE
            };
            session.unviewed_for(now).is_some_and(|idle| idle >= grace)
        };
        let mut closes = Vec::new();
        for session in self.sessions_where(due) {
            let Some(close) = self.close_if(session.id(), due) else {
                continue;
            };
            tracing::info!(terminal = %session.id(), alive = session.is_alive(), "closed a terminal nobody viewed");
            // Every due terminal is ended at once: each close may wait for
            // its shell's hangup, and those waits overlap.
            closes.push(close);
        }
        let closed = closes.len();
        futures::future::join_all(closes).await;
        closed
    }

    fn sessions_where(&self, wanted: impl Fn(&Session) -> bool) -> Vec<Arc<Session>> {
        lock(&self.sessions)
            .values()
            .filter(|session| wanted(session))
            .cloned()
            .collect()
    }

    /// Which of `sessions` run a command now, or `None` when the process
    /// table could not be read.
    ///
    /// A shell the table cannot see into ([`activity::is_opaque`]) counts as
    /// one at its prompt.
    async fn working(&self, sessions: &[Arc<Session>]) -> Option<HashSet<TerminalId>> {
        let mut working = HashSet::new();
        let mut shells = Vec::new();
        for session in sessions.iter().filter(|session| session.is_alive()) {
            if session.is_command() || session.foreground_job() {
                working.insert(session.id().clone());
            } else if let Some(pid) = session.running_shell_pid() {
                shells.push((session.id().clone(), pid, session.shell().to_owned()));
            }
        }
        if shells.is_empty() {
            return Some(working);
        }
        let found = tokio::task::spawn_blocking(move || {
            let pids: Vec<u32> = shells.iter().map(|(_, pid, _)| *pid).collect();
            let members = rein_harness::resources::members_by_leader(&pids);
            let rows = crate::local_servers::process_table()?;
            let processes = activity::Processes::of(&rows);
            Ok::<_, std::io::Error>(
                shells
                    .into_iter()
                    .filter(|(_, pid, shell)| {
                        let members = members.get(pid).map(Vec::as_slice).unwrap_or_default();
                        processes.runs_command(*pid, shell, members)
                    })
                    .map(|(id, _, _)| id)
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .map_err(std::io::Error::other);
        match found.and_then(|found| found) {
            Ok(found) => working.extend(found),
            // Nothing will ever tell on this system: only the grace is left.
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {}
            Err(error) => {
                tracing::warn!(%error, "could not see what the open terminals run");
                return None;
            }
        }
        Some(working)
    }

    /// `thread_id` settled: its shells at their prompt close after
    /// [`EXITED_TERMINAL_GRACE`] instead of the hour, unless somebody opens
    /// or types in one again. One that runs a command keeps the usual rules,
    /// which the reaper finds out; so does one it cannot see into.
    pub fn wind_down(&self, thread_id: &ThreadId) {
        for session in self.sessions_where(|session| {
            session.thread_id() == Some(thread_id)
                && !session.is_command()
                && !activity::is_opaque(session.shell())
        }) {
            session.wind_down();
        }
    }

    /// Closes the shells at their prompt that were started inside `dir` and
    /// that nobody views, before its folder is removed (a worktree clear).
    /// One that runs a command, or that somebody is looking at, keeps the
    /// folder in use, and the clear says so.
    pub async fn close_idle_in(&self, dir: &Path) {
        let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let dir = real(dir);
        let now = std::time::Instant::now();
        let mut inside = self.sessions_where(|session| session.unviewed_for(now).is_some());
        inside.retain(|session| real(Path::new(session.cwd())).starts_with(&dir));
        let Some(working) = self.working(&inside).await else {
            return;
        };
        let closes: Vec<_> = inside
            .iter()
            .filter(|session| {
                !working.contains(session.id()) && !activity::is_opaque(session.shell())
            })
            .filter_map(|session| {
                self.close_if(session.id(), |session| session.unviewed_for(now).is_some())
            })
            .collect();
        futures::future::join_all(closes).await;
    }

    /// Starts the task that closes terminals nobody views. It ends when the
    /// manager is dropped.
    pub fn spawn_reaper(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(TERMINAL_REAP_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                manager.reap_unviewed(std::time::Instant::now()).await;
            }
        })
    }

    /// Removes one connection's viewer from one terminal and leaves the
    /// terminal running (the person left its thread). Once nobody views it,
    /// it is closed after its grace period (see [`Self::reap_unviewed`]).
    pub fn detach(
        &self,
        terminal_id: &TerminalId,
        viewer_id: ViewerId,
    ) -> Result<(), TerminalError> {
        self.session(terminal_id)?.remove_viewer(viewer_id);
        Ok(())
    }

    /// Removes every viewer belonging to one connection (socket closed).
    pub fn detach_viewer(&self, viewer_id: ViewerId) {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        for session in sessions {
            session.remove_viewer(viewer_id);
        }
    }

    /// Kills every terminal process group (daemon shutdown).
    ///
    /// Every terminal is ended at the same time rather than one after
    /// another: each close can wait up to its hangup grace for the shell, and
    /// the desktop gives the whole daemon a few seconds to quit. Closes that
    /// were already running when shutdown began are waited for too.
    pub async fn shutdown(&self) {
        let sessions: Vec<Arc<Session>> = {
            let mut sessions = lock(&self.sessions);
            sessions.drain().map(|(_, session)| session).collect()
        };
        lock(&self.stream_ids).clear();
        for session in sessions {
            drop(self.spawn_close(session));
        }
        let mut closing = self.closing.subscribe();
        let _ = closing.wait_for(|count| *count == 0).await;
    }

    fn session(&self, terminal_id: &TerminalId) -> Result<Arc<Session>, TerminalError> {
        lock(&self.sessions)
            .get(terminal_id)
            .cloned()
            .ok_or_else(|| TerminalError::NotFound(terminal_id.clone()))
    }
}

/// Settling a thread winds its idle shells down (ADR-258).
#[async_trait::async_trait]
impl crate::threads::SettleHook for TerminalManager {
    async fn settled(&self, _thread_id: &ThreadId) {}

    async fn settled_now(self: Arc<Self>, thread_id: &ThreadId) {
        self.wind_down(thread_id);
    }
}

/// The auto-settle sweep leaves a thread alone while a command somebody typed
/// runs in one of its terminals (ADR-258). A project action does not count:
/// it says for itself whether it stops on settle (ADR-147).
#[async_trait::async_trait]
impl crate::threads::ThreadTerminals for TerminalManager {
    async fn runs_command(&self, thread_id: &ThreadId) -> bool {
        let shells = self.sessions_where(|session| {
            session.is_alive() && !session.is_command() && session.thread_id() == Some(thread_id)
        });
        // A sweep comes every minute, so a failed look only waits for the next.
        self.working(&shells)
            .await
            .is_none_or(|working| !working.is_empty())
    }
}

/// Counts one running close in [`TerminalManager::closing`] until dropped.
struct ClosingGuard(tokio::sync::watch::Sender<usize>);

impl Drop for ClosingGuard {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

struct SpawnedPty {
    workload: Option<workload::Workload>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    reader: Box<dyn std::io::Read + Send>,
    writer: Box<dyn std::io::Write + Send>,
}

async fn spawn_shell(
    family: String,
    shell: &str,
    args: &[String],
    env: &[(String, String)],
    cwd: &str,
    cols: u16,
    rows: u16,
) -> Result<SpawnedPty, TerminalError> {
    let shell = shell.to_owned();
    let args = args.to_vec();
    let env = env.to_vec();
    let cwd = cwd.to_owned();
    tokio::task::spawn_blocking(move || {
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system()
            .openpty(size)
            .map_err(|error| TerminalError::Spawn(error.to_string()))?;

        let (mut command, workload) = workload::Workload::command(&family, &shell)
            .map_err(|error| TerminalError::Spawn(error.to_string()))?;
        for arg in &args {
            command.arg(arg);
        }
        command.cwd(&cwd);
        // The daemon's multiplexer session and secrets stay out, and the
        // request's own variables are set last (ADR-206).
        crate::terminal::env::apply(&mut command, &env);

        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| TerminalError::Spawn(error.to_string()))?;
        if let Some(workload) = &workload
            && let Err(error) = workload.release(child.as_ref())
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TerminalError::Spawn(error.to_string()));
        }
        // The slave handle must close in the parent so the master sees EOF
        // when the child exits.
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| TerminalError::Spawn(error.to_string()))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|error| TerminalError::Spawn(error.to_string()))?;

        Ok(SpawnedPty {
            workload,
            master: pair.master,
            child,
            reader,
            writer,
        })
    })
    .await
    .map_err(|error| TerminalError::Spawn(error.to_string()))?
}

fn validate_cwd(cwd: &str) -> Result<String, TerminalError> {
    let path = PathBuf::from(cwd);
    if cwd.trim().is_empty() || !path.is_absolute() {
        return Err(TerminalError::Invalid(
            "the terminal working directory must be an absolute path".into(),
        ));
    }
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_dir() => Ok(cwd.to_owned()),
        Ok(_) => Err(TerminalError::Invalid(format!(
            "the terminal working directory {cwd} is not a directory"
        ))),
        Err(error) => Err(TerminalError::Invalid(format!(
            "the terminal working directory {cwd} is not available: {error}"
        ))),
    }
}

/// The daemon user's login shell, or the platform fallback.
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("ComSpec")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "pwsh".to_owned())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_owned())
    }
}

fn clamp_cols(cols: u16) -> u16 {
    cols.clamp(MIN_COLUMNS, MAX_COLUMNS)
}

fn clamp_rows(rows: u16) -> u16 {
    rows.clamp(MIN_ROWS, MAX_ROWS)
}
