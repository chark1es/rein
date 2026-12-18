//! All request producers share the same close boundary. Only the supervisor
//! owns the child and publishes the final report, after stdout and stderr.
use super::*;
use crate::claude_code::process::StderrRing;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant, timeout};

const EXIT_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone, Default)]
pub(super) struct Transport {
    pub health: TransportHealth,
    pub pending: Pending,
    pub stderr: StderrRing,
    failure: watch::Sender<Option<String>>,
    /// When the supervisor reaped the process.
    reaped: watch::Sender<Option<Instant>>,
    exit: watch::Sender<Option<String>>,
}

impl Transport {
    pub fn register(&self, key: String, sender: oneshot::Sender<RpcReply>) -> bool {
        let mut pending = lock(&self.pending);
        if self.health.is_closed() {
            return false;
        }
        pending.insert(key, sender);
        true
    }

    pub fn close(&self, kind: TransportCloseKind, message: String) {
        // Serialize registration with closing so no waiter can miss the drain.
        let mut pending = lock(&self.pending);
        if !self.health.is_closed() {
            self.health.close_with(kind);
            self.failure.send_replace(Some(message));
        }
        pending.clear();
    }

    async fn failure_detail(&self) -> Option<String> {
        let mut failure = self.failure.subscribe();
        failure.wait_for(Option::is_some).await.ok()?.clone()
    }

    pub async fn detail(&self) -> String {
        let mut exit = self.exit.subscribe();
        let _ = timeout(EXIT_GRACE, exit.wait_for(Option::is_some)).await;
        if let Some(report) = exit.borrow().clone() {
            return report;
        }
        let message = self
            .failure
            .borrow()
            .clone()
            .unwrap_or_else(|| "codex app-server closed".into());
        with_stderr(message, &self.stderr.snapshot())
    }

    pub fn reaped(&self) -> bool {
        self.reaped.borrow().is_some()
    }

    // Race only a pending read against this deadline. A descendant may
    // inherit stdout, but a full event queue must never cost a turn's tail.
    // The deadline is one window from the reap or from the last JSON-RPC
    // frame, whichever is later: a descendant's banners never extend it.
    pub async fn stdout_idle_after_exit(&self, last_frame: Instant) {
        let mut reaped = self.reaped.subscribe();
        let Ok(at) = reaped.wait_for(Option::is_some).await.map(|at| *at) else {
            return std::future::pending().await;
        };
        let at = at.unwrap_or_else(Instant::now);
        tokio::time::sleep_until(at.max(last_frame) + EXIT_GRACE).await
    }
}

pub(super) struct Supervisor {
    pub transport: Transport,
    pub shutting_down: Arc<AtomicBool>,
    pub reader: JoinHandle<()>,
    pub diagnostics: JoinHandle<()>,
    pub writer: JoinHandle<()>,
    pub events: mpsc::Sender<HarnessEvent>,
    pub shared: Arc<Mutex<SharedState>>,
}

impl Supervisor {
    pub async fn run(mut self, mut child: crate::agent_process::Child) {
        let status = tokio::select! {
            biased;
            result = child.wait() => result,
            detail = self.transport.failure_detail() => {
                self.writer.abort();
                // Never block reaping or waking requests on an event backlog.
                // The definitive exit report below always goes through.
                if !self.shutting_down.load(Ordering::SeqCst)
                    && let Some(kind) = self.transport.health.close_kind()
                    && let Some(message) = detail
                {
                    let _ = self.events.try_send(HarnessEvent::TransportClosed {
                        message,
                        retryable: kind == TransportCloseKind::Eof,
                        kind,
                        reset_at: None,
                    });
                }
                wait_after_close(&mut child).await
            }
        };
        self.transport.reaped.send_replace(Some(Instant::now()));
        self.writer.abort();
        // Refuse new work immediately. Let already-buffered responses and
        // deltas through before dropping waiters and ending the stream.
        self.transport.health.close_with(TransportCloseKind::Exit);
        let _ = tokio::join!(self.reader, drain_stderr(&mut self.diagnostics));
        lock(&self.transport.pending).clear();

        let tail = self.transport.stderr.snapshot();
        let message = match status {
            Ok(status) => format!("codex exited with {status}"),
            Err(error) => format!("failed to wait for codex: {error}"),
        };
        let message = with_stderr(message, &tail);
        self.transport.exit.send_replace(Some(message.clone()));
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }

        let limit = limit::detect_limit(&tail, &Value::Null, chrono::Utc::now());
        let reset_at = limit.as_ref().and_then(|signal| signal.reset_at);
        // A turn that dies on a quota with no limit frame reaches the daemon
        // only through this report, which mid-turn keeps just the message.
        // Raise the typed limit first, as the ACP bridge does, so the turn
        // pauses instead of the next queued prompt starting at once. An idle
        // death and a turn that already reported its limit keep the single
        // path through the report's reset.
        let mid_turn = matches!(
            lock(&self.shared).state,
            AgentState::Thinking
                | AgentState::Searching
                | AgentState::Reading
                | AgentState::Editing
                | AgentState::RunningTool
                | AgentState::AwaitingApproval
        );
        if mid_turn && let Some(signal) = limit {
            let _ = self
                .events
                .send(HarnessEvent::LimitHit {
                    reset_at: signal.reset_at,
                    auto_resume: signal.reset_at.is_some(),
                })
                .await;
        }
        let _ = self
            .events
            .send(HarnessEvent::TransportClosed {
                message,
                retryable: false,
                kind: TransportCloseKind::Exit,
                reset_at,
            })
            .await;
    }
}

fn with_stderr(mut message: String, tail: &str) -> String {
    if let Some(summary) = crate::models::stderr_summary(tail) {
        message.push_str(": ");
        message.push_str(&summary);
    }
    message
}

// A broken pipe often precedes a real exit by a few ms. Give Codex
// time to report its own status before terminating a stranded process.
async fn wait_after_close(
    child: &mut crate::agent_process::Child,
) -> std::io::Result<std::process::ExitStatus> {
    if let Ok(status) = timeout(EXIT_GRACE, child.wait()).await {
        return status;
    }
    if let Some(pid) = child.id() {
        signal_group(pid, GroupSignal::Terminate);
    }
    if let Ok(status) = timeout(SHUTDOWN_GRACE, child.wait()).await {
        return status;
    }
    let _ = child.start_kill();
    child.wait().await
}

// A descendant may still hold an inherited pipe after the leader exited.
async fn drain_stderr(task: &mut JoinHandle<()>) {
    if timeout(EXIT_GRACE, &mut *task).await.is_err() {
        task.abort();
    }
}
