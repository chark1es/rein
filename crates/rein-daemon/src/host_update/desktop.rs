//! The bundled daemon's control channel to the desktop app (ADR-095).
//!
//! The desktop app starts `reind serve` with [`super::DESKTOP_CONTROL_ENV`]
//! set and keeps the child's stdin and stdout, like T3 Code's control fd: only
//! the process that started this daemon can write to its stdin or read its
//! stdout, so no other program on the machine can drive the app's updater.
//!
//! Wire format, one JSON object per line:
//!
//! - app → daemon, on stdin: [`FromShell`] (`hello` once, then `report`s,
//!   and `available` whenever the app's own updater learns of a newer
//!   release, ADR-138);
//! - daemon → app, on stdout: [`CONTROL_PREFIX`] followed by a [`ToShell`].
//!   Log lines share stdout and never start with the prefix.
//!
//! The daemon offers updates (`desktop`) only after the app's `hello`, and
//! stops when stdin closes. Every wait on the app is bounded: no first report
//! within [`FIRST_REPORT_TIMEOUT`] fails the request, and the service bounds
//! the rest.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rein_protocol::{HostUpdateFailure, HostUpdateStage, SelfUpdateBlock, SelfUpdateMethod};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use super::{Backend, COMMIT_TIMEOUT, Capability, Failure, Progress};

/// Marks a control line on stdout. ASCII record separator, then a name.
pub const CONTROL_PREFIX: &str = "\u{1e}rein-control ";

/// The channel's version; the app sends it in its `hello`.
pub const CONTROL_VERSION: u32 = 1;

/// How long the app has to answer a request with its first report.
pub const FIRST_REPORT_TIMEOUT: Duration = Duration::from_secs(30);

/// Longest line read from the app; anything longer is dropped.
const MAX_LINE: usize = 64 * 1024;

/// What the daemon asks of the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToShell {
    /// Check and download; report until ready, up to date or failed.
    Prepare {
        /// The client's request id.
        request_id: String,
    },
    /// Install what was prepared under this id.
    Commit {
        /// The prepared request id.
        request_id: String,
    },
    /// Stop or forget a preparation.
    Cancel {
        /// The request id.
        request_id: String,
    },
    /// The loopback HTTP/WebSocket listener is bound and accepting connections
    /// (ADR-163). Older desktop shells ignore unknown control lines.
    Ready {
        /// Bound loopback port.
        port: u16,
        /// The daemon's journal id, when already created.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        journal_id: Option<String>,
    },
}

/// What the app tells the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromShell {
    /// The app holds the channel.
    Hello {
        /// [`CONTROL_VERSION`] of the app.
        version: u32,
        /// Whether the app can update itself (a build with an updater key).
        enabled: bool,
        /// A version whose install did not take.
        #[serde(default)]
        not_applied_version: Option<String>,
        /// The newer release the app's updater knows of (ADR-138). An older
        /// app leaves it out.
        #[serde(default)]
        available_version: Option<String>,
    },
    /// The newer release the app's updater knows of changed (ADR-138):
    /// `None` when it knows of none. An older daemon drops the line.
    Available {
        /// The version.
        #[serde(default)]
        version: Option<String>,
    },
    /// A stage of one request.
    Report {
        /// The request.
        request_id: String,
        /// Its new stage.
        state: HostUpdateStage,
    },
}

/// One control line for stdout.
pub fn encode(message: &ToShell) -> String {
    let json = serde_json::to_string(message).expect("control messages serialize");
    format!("{CONTROL_PREFIX}{json}\n")
}

/// Announces to the desktop shell on stdout that the loopback listener is bound
/// and ready to accept connections (ADR-163).
pub fn emit_ready(port: u16, journal_id: Option<String>) {
    let line = encode(&ToShell::Ready { port, journal_id });
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.flush();
}

/// One line from stdin, or `None` when it is not a control message.
pub fn decode(line: &str) -> Option<FromShell> {
    let line = line.trim();
    if line.is_empty() || line.len() > MAX_LINE {
        return None;
    }
    serde_json::from_str(line).ok()
}

/// The control channel's stdin, moved off the process's standard input at
/// startup (ADR-099).
static CONTROL_INPUT: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// Keeps the stdin [`crate::process_tree::take_stdin`] took for the channel's
/// reader. When it could not be taken, the reader falls back to this
/// process's stdin, and children spawned without an explicit stdin share it.
pub fn keep_control_input(taken: std::io::Result<std::fs::File>) {
    match taken {
        Ok(file) => {
            *CONTROL_INPUT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(file);
        }
        // Tracing is not up yet; stderr reaches the desktop app's log.
        Err(error) => eprintln!(
            "reind: could not move the control channel off stdin ({error}); \
             children may share it"
        ),
    }
}

fn take_control_input() -> Option<std::fs::File> {
    CONTROL_INPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

#[derive(Clone, Debug, Default)]
struct Attached {
    attached: bool,
    enabled: bool,
    not_applied_version: Option<String>,
    available_version: Option<String>,
}

/// The channel and the backend that uses it.
pub struct DesktopChannel {
    send: Box<dyn Fn(&ToShell) -> bool + Send + Sync>,
    state: Mutex<Attached>,
    reports: broadcast::Sender<(String, HostUpdateStage)>,
    /// Told each change of the release this machine offers (ADR-138).
    listener: std::sync::OnceLock<super::AvailableListener>,
}

impl DesktopChannel {
    /// A channel that writes with `send` (false when the write failed).
    pub fn new(send: Box<dyn Fn(&ToShell) -> bool + Send + Sync>) -> Arc<Self> {
        let (reports, _) = broadcast::channel(64);
        Arc::new(Self {
            send,
            state: Mutex::new(Attached::default()),
            reports,
            listener: std::sync::OnceLock::new(),
        })
    }

    /// The channel on this process's stdin and stdout.
    ///
    /// Reads the stdin that [`keep_control_input`] kept, so no child shares
    /// it; this process's own stdin only when that could not be taken.
    pub fn spawn_stdio() -> Arc<Self> {
        let channel = Self::new(Box::new(|message| {
            let line = encode(message);
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(line.as_bytes()).is_ok() && stdout.flush().is_ok()
        }));
        // A plain thread, outside Tokio's blocking pool: a blocking read
        // cannot be cancelled, and the runtime waits for its pool's threads
        // when it shuts down. The app keeps stdin open while it waits for
        // this daemon to exit after SIGTERM, so a pool thread here would hold
        // the graceful exit until the app gave up. Nothing waits for this one.
        let reader = Arc::clone(&channel);
        let input = take_control_input();
        let spawned = std::thread::Builder::new()
            .name("rein-control".to_owned())
            .spawn(move || match input {
                Some(input) => reader.read_blocking(std::io::BufReader::new(input)),
                None => reader.read_blocking(std::io::stdin().lock()),
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not read the desktop app's control channel");
        }
        tracing::info!("waiting for the desktop app on the control channel");
        channel
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Attached> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reads the app's lines until it closes the channel, on the calling
    /// thread.
    pub fn read_blocking(&self, mut input: impl std::io::BufRead) {
        let mut line = String::new();
        loop {
            line.clear();
            match input.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Some(message) = decode(&line) {
                        self.receive(message);
                    }
                }
            }
        }
        self.detach();
    }

    fn detach(&self) {
        self.announcing(|| {
            let mut state = self.lock();
            if state.attached {
                tracing::info!("the desktop app closed the control channel");
            }
            state.attached = false;
        });
    }

    /// The newer release the attached app knows of.
    fn offered(&self) -> Option<String> {
        let state = self.lock();
        if !state.attached {
            return None;
        }
        state
            .available_version
            .clone()
            .filter(|version| crate::update::is_newer(version, crate::version()))
    }

    /// Runs `change` and tells the listener when it changed what this
    /// machine offers.
    fn announcing(&self, change: impl FnOnce()) {
        let before = self.offered();
        change();
        let after = self.offered();
        if before != after
            && let Some(listener) = self.listener.get()
        {
            listener(after);
        }
    }

    /// Applies one message from the app.
    pub fn receive(&self, message: FromShell) {
        self.announcing(|| self.apply(message));
    }

    fn apply(&self, message: FromShell) {
        match message {
            FromShell::Hello {
                version,
                enabled,
                not_applied_version,
                available_version,
            } => {
                if version != CONTROL_VERSION {
                    tracing::warn!(version, "the desktop app speaks another control version");
                    return;
                }
                tracing::info!(enabled, "the desktop app attached its control channel");
                *self.lock() = Attached {
                    attached: true,
                    enabled,
                    not_applied_version,
                    available_version,
                };
            }
            FromShell::Available { version } => {
                let mut state = self.lock();
                if state.attached {
                    state.available_version = version;
                }
            }
            FromShell::Report { request_id, state } => {
                let _ = self.reports.send((request_id, state));
            }
        }
    }

    /// Sends `message`, subscribed first so no fast report is missed.
    fn ask(
        &self,
        message: ToShell,
    ) -> Result<broadcast::Receiver<(String, HostUpdateStage)>, Failure> {
        let reports = self.reports.subscribe();
        if !self.lock().attached || !(self.send)(&message) {
            return Err((
                HostUpdateFailure::AppUnresponsive,
                Some("the desktop app is not attached".to_owned()),
            ));
        }
        Ok(reports)
    }
}

/// The next report for `request_id`, within `wait`.
async fn next_report(
    reports: &mut broadcast::Receiver<(String, HostUpdateStage)>,
    request_id: &str,
    wait: Duration,
) -> Result<HostUpdateStage, Failure> {
    let unresponsive = |detail: &str| (HostUpdateFailure::AppUnresponsive, Some(detail.to_owned()));
    tokio::time::timeout(wait, async {
        loop {
            match reports.recv().await {
                Ok((id, state)) if id == request_id => return Ok(state),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(unresponsive("the control channel closed"));
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err(unresponsive("the desktop app did not answer in time")))
}

#[async_trait]
impl Backend for DesktopChannel {
    fn capability(&self) -> Capability {
        let state = self.lock().clone();
        if !state.attached {
            return Capability::blocked(SelfUpdateBlock::DesktopNotAttached);
        }
        if !state.enabled {
            return Capability {
                not_applied_version: state.not_applied_version,
                ..Capability::blocked(SelfUpdateBlock::DevBuild)
            };
        }
        Capability {
            method: SelfUpdateMethod::Desktop,
            blocked: None,
            not_applied_version: state.not_applied_version,
        }
    }

    fn available_version(&self) -> Option<String> {
        // The app checks its own feed every few hours (ADR-043) and says what
        // it found; nothing here asks the feed.
        self.offered()
    }

    fn watch_available(&self, listener: super::AvailableListener) {
        let _ = self.listener.set(listener);
    }

    async fn prepare(&self, request_id: &str, progress: Progress) -> HostUpdateStage {
        let mut reports = match self.ask(ToShell::Prepare {
            request_id: request_id.to_owned(),
        }) {
            Ok(reports) => reports,
            Err((failure, detail)) => return HostUpdateStage::Failed { failure, detail },
        };
        // The first report must come quickly; after that the app downloads
        // at its own pace, bounded by the service's overall deadline.
        let mut wait = FIRST_REPORT_TIMEOUT;
        loop {
            match next_report(&mut reports, request_id, wait).await {
                Ok(stage) if stage.is_terminal() => return stage,
                Ok(stage) => progress(stage),
                Err((failure, detail)) => return HostUpdateStage::Failed { failure, detail },
            }
            wait = super::PREPARE_TIMEOUT;
        }
    }

    async fn commit(&self, request_id: &str, progress: Progress) -> Result<String, Failure> {
        let mut reports = self.ask(ToShell::Commit {
            request_id: request_id.to_owned(),
        })?;
        // Success stops this daemon, so only a failure comes back. A daemon
        // still here when the time runs out reports that; the app installs
        // only after it stopped this daemon, so nothing is left half-done.
        let deadline = tokio::time::Instant::now() + COMMIT_TIMEOUT;
        loop {
            let wait = deadline.saturating_duration_since(tokio::time::Instant::now());
            match next_report(&mut reports, request_id, wait).await? {
                HostUpdateStage::Failed { failure, detail } => return Err((failure, detail)),
                // The service already said "installing".
                HostUpdateStage::Installing { .. } => {}
                stage @ HostUpdateStage::Restarting { .. } => progress(stage),
                _ => {}
            }
        }
    }

    async fn cancel(&self, request_id: &str) {
        let _ = (self.send)(&ToShell::Cancel {
            request_id: request_id.to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Sent = Arc<Mutex<Vec<ToShell>>>;

    fn channel() -> (Arc<DesktopChannel>, Sent) {
        let sent: Sent = Arc::default();
        let sink = Arc::clone(&sent);
        let channel = DesktopChannel::new(Box::new(move |message| {
            sink.lock().unwrap().push(message.clone());
            true
        }));
        (channel, sent)
    }

    fn hello(enabled: bool) -> FromShell {
        FromShell::Hello {
            version: CONTROL_VERSION,
            enabled,
            not_applied_version: None,
            available_version: None,
        }
    }

    #[test]
    fn the_framing_matches_what_the_desktop_app_reads_and_writes() {
        // The shell's `control.rs` tests use these same lines.
        assert_eq!(
            encode(&ToShell::Prepare {
                request_id: "r1".into()
            }),
            "\u{1e}rein-control {\"type\":\"prepare\",\"request_id\":\"r1\"}\n"
        );
        assert_eq!(
            encode(&ToShell::Commit {
                request_id: "r1".into()
            }),
            "\u{1e}rein-control {\"type\":\"commit\",\"request_id\":\"r1\"}\n"
        );
        assert_eq!(
            encode(&ToShell::Ready {
                port: 47800,
                journal_id: Some("jrn_abc".into()),
            }),
            "\u{1e}rein-control {\"type\":\"ready\",\"port\":47800,\"journal_id\":\"jrn_abc\"}\n"
        );
        assert_eq!(
            encode(&ToShell::Ready {
                port: 47800,
                journal_id: None,
            }),
            "\u{1e}rein-control {\"type\":\"ready\",\"port\":47800}\n"
        );
        assert_eq!(
            decode(r#"{"type":"hello","version":1,"enabled":true,"not_applied_version":"2.3.0"}"#),
            Some(FromShell::Hello {
                version: 1,
                enabled: true,
                not_applied_version: Some("2.3.0".into()),
                available_version: None,
            })
        );
        assert_eq!(
            decode(r#"{"type":"available","version":"2.6.0"}"#),
            Some(FromShell::Available {
                version: Some("2.6.0".into())
            })
        );
        assert_eq!(
            decode(r#"{"type":"available","version":null}"#),
            Some(FromShell::Available { version: None })
        );
        assert_eq!(
            decode(
                r#"{"type":"report","request_id":"r1","state":{"stage":"downloading","percent":40}}"#
            ),
            Some(FromShell::Report {
                request_id: "r1".into(),
                state: HostUpdateStage::Downloading { percent: Some(40) }
            })
        );
        assert_eq!(
            decode(
                r#"{"type":"report","request_id":"r1","state":{"stage":"failed","failure":{"kind":"not_applied","version":"2.3.0"},"detail":null}}"#
            ),
            Some(FromShell::Report {
                request_id: "r1".into(),
                state: HostUpdateStage::Failed {
                    failure: HostUpdateFailure::NotApplied {
                        version: "2.3.0".into()
                    },
                    detail: None
                }
            })
        );
        assert_eq!(decode("not json"), None);
        assert_eq!(decode(""), None);
        assert_eq!(decode(&"x".repeat(MAX_LINE + 1)), None);
    }

    fn newer() -> String {
        let current = semver::Version::parse(crate::version()).expect("semver");
        format!("{}.{}.{}", current.major, current.minor + 1, 0)
    }

    #[tokio::test]
    async fn the_app_says_which_newer_release_it_knows_of() {
        let (channel, _) = channel();
        // Before the hello nothing is known.
        channel.receive(FromShell::Available {
            version: Some(newer()),
        });
        assert_eq!(channel.available_version(), None);
        channel.receive(FromShell::Hello {
            version: CONTROL_VERSION,
            enabled: true,
            not_applied_version: None,
            available_version: Some(newer()),
        });
        assert_eq!(channel.available_version(), Some(newer()));
        channel.receive(FromShell::Available { version: None });
        assert_eq!(channel.available_version(), None);
        // The running version is not an update.
        channel.receive(FromShell::Available {
            version: Some(crate::version().to_owned()),
        });
        assert_eq!(channel.available_version(), None);
        channel.receive(FromShell::Available {
            version: Some(newer()),
        });
        // The app closing stdin forgets it.
        channel.read_blocking(&b""[..]);
        assert_eq!(channel.available_version(), None);
    }

    #[tokio::test]
    async fn each_change_of_the_offered_release_is_announced() {
        let (channel, _) = channel();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&heard);
        channel.watch_available(Arc::new(move |version| {
            sink.lock().unwrap().push(version);
        }));
        channel.receive(FromShell::Hello {
            version: CONTROL_VERSION,
            enabled: true,
            not_applied_version: None,
            available_version: None,
        });
        // The app's updater finds a release after the phone connected.
        channel.receive(FromShell::Available {
            version: Some(newer()),
        });
        // Said again: no change, nothing announced.
        channel.receive(FromShell::Available {
            version: Some(newer()),
        });
        // The app goes away: nothing is offered any more.
        channel.read_blocking(&b""[..]);
        assert_eq!(*heard.lock().unwrap(), vec![Some(newer()), None]);
    }

    #[tokio::test]
    async fn updates_are_offered_only_once_the_app_says_hello() {
        let (channel, _) = channel();
        assert_eq!(
            channel.capability().blocked,
            Some(SelfUpdateBlock::DesktopNotAttached)
        );
        channel.receive(hello(false));
        assert_eq!(
            channel.capability().blocked,
            Some(SelfUpdateBlock::DevBuild)
        );
        channel.receive(hello(true));
        assert_eq!(channel.capability().method, SelfUpdateMethod::Desktop);

        // The app closing stdin detaches it.
        channel.read_blocking(&b""[..]);
        assert_eq!(
            channel.capability().blocked,
            Some(SelfUpdateBlock::DesktopNotAttached)
        );
    }

    /// A blocking reader over chunks sent from another thread; it ends when
    /// the sender is dropped, as a pipe does when its writer closes.
    struct Piped {
        chunks: std::sync::mpsc::Receiver<Vec<u8>>,
        rest: Vec<u8>,
    }

    impl std::io::Read for Piped {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.rest.is_empty() {
                match self.chunks.recv() {
                    Ok(chunk) => self.rest = chunk,
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.rest.len());
            buf[..n].copy_from_slice(&self.rest[..n]);
            self.rest.drain(..n);
            Ok(n)
        }
    }

    #[tokio::test]
    async fn the_app_s_lines_attach_it_and_carry_reports() {
        let (channel, _) = channel();
        let input = b"noise\n{\"type\":\"hello\",\"version\":1,\"enabled\":true}\n";
        let reader = Arc::clone(&channel);
        // Keep the stream open after the lines so the channel stays attached.
        let (client, server) = std::sync::mpsc::channel::<Vec<u8>>();
        let task = std::thread::spawn(move || {
            reader.read_blocking(std::io::BufReader::new(Piped {
                chunks: server,
                rest: Vec::new(),
            }));
        });
        client.send(input.to_vec()).unwrap();
        for _ in 0..50 {
            if channel.capability().method == SelfUpdateMethod::Desktop {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(channel.capability().method, SelfUpdateMethod::Desktop);
        drop(client);
        task.join().unwrap();
        assert_eq!(channel.capability().method, SelfUpdateMethod::None);
    }

    #[tokio::test]
    async fn prepare_forwards_the_app_s_reports_until_ready() {
        let (channel, sent) = channel();
        channel.receive(hello(true));
        let stages = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&stages);
        let progress: Progress = Arc::new(move |stage| seen.lock().unwrap().push(stage));
        let app = Arc::clone(&channel);
        let reporter = tokio::spawn(async move {
            while app.reports.receiver_count() == 0 {
                tokio::task::yield_now().await;
            }
            for state in [
                HostUpdateStage::Checking,
                HostUpdateStage::Downloading { percent: Some(50) },
                HostUpdateStage::ReadyToInstall {
                    target_version: "2.3.0".into(),
                },
            ] {
                app.receive(FromShell::Report {
                    request_id: "other".into(),
                    state: HostUpdateStage::Cancelled,
                });
                app.receive(FromShell::Report {
                    request_id: "r1".into(),
                    state,
                });
            }
        });
        let terminal = channel.prepare("r1", progress).await;
        reporter.await.unwrap();
        assert_eq!(
            terminal,
            HostUpdateStage::ReadyToInstall {
                target_version: "2.3.0".into()
            }
        );
        assert_eq!(
            *stages.lock().unwrap(),
            vec![
                HostUpdateStage::Checking,
                HostUpdateStage::Downloading { percent: Some(50) }
            ]
        );
        assert_eq!(
            *sent.lock().unwrap(),
            vec![ToShell::Prepare {
                request_id: "r1".into()
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_never_answers_does_not_hang_the_request() {
        let (channel, _) = channel();
        channel.receive(hello(true));
        let stage = channel.prepare("r1", Arc::new(|_| {})).await;
        assert!(matches!(
            stage,
            HostUpdateStage::Failed {
                failure: HostUpdateFailure::AppUnresponsive,
                ..
            }
        ));
        let failure = channel.commit("r1", Arc::new(|_| {})).await.unwrap_err();
        assert_eq!(failure.0, HostUpdateFailure::AppUnresponsive);
    }

    #[tokio::test]
    async fn a_detached_app_refuses_at_once_and_a_failed_install_comes_back() {
        let (channel, sent) = channel();
        assert!(matches!(
            channel.prepare("r1", Arc::new(|_| {})).await,
            HostUpdateStage::Failed {
                failure: HostUpdateFailure::AppUnresponsive,
                ..
            }
        ));
        assert!(sent.lock().unwrap().is_empty(), "nothing is written");

        channel.receive(hello(true));
        let app = Arc::clone(&channel);
        let reporter = tokio::spawn(async move {
            while app.reports.receiver_count() == 0 {
                tokio::task::yield_now().await;
            }
            app.receive(FromShell::Report {
                request_id: "r1".into(),
                state: HostUpdateStage::Failed {
                    failure: HostUpdateFailure::InstallFailed,
                    detail: Some("reind.exe is still in use".into()),
                },
            });
        });
        let failure = channel.commit("r1", Arc::new(|_| {})).await.unwrap_err();
        reporter.await.unwrap();
        assert_eq!(failure.0, HostUpdateFailure::InstallFailed);
        channel.cancel("r1").await;
        assert_eq!(
            sent.lock().unwrap().last(),
            Some(&ToShell::Cancel {
                request_id: "r1".into()
            })
        );
    }
}
