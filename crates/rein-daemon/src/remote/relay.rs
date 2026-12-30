//! The authenticated relay connector and its transport `Link` adapter.
//!
//! The daemon holds one WebSocket to `rein-connect` for its whole lifetime. The
//! relay speaks JSON `RelayFrame`s with base64 payloads while the transport
//! speaks binary `HR` packets, so this module is the adapter: an `open` frame
//! starts a [`crate::server::serve_secure_link`] task, `data` frames are pushed
//! into that task's inbound queue, and the task's outgoing packets become
//! `data` frames with the same `conn_id`.
//!
//! The relay is untrusted: it routes ciphertext and can lie about a device id,
//! but Noise still authenticates the client's static key. Device events are
//! used only to maintain the allowlist, never to bypass a handshake.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures::{SinkExt as _, StreamExt as _};
use rein_protocol::{
    ConnectDevice, RelayFrame, RelayFrameKind, RelayLinkError, RelayLinkState, RelayLinkStatus,
    RelayOpen, RelayServerEvent, RelayService,
};
use rein_transport::keys::KEY_LEN;
use rein_transport::relay::{
    RelayError, RelayFrame as LinkFrame, RelayLink as TransportRelayLink, RelayRequest, RelayRole,
};
use rein_transport::server::{Link, LinkError, SecureService};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use super::registry::{ConnectEntry, DeviceRegistry};
use super::{ConnectClient, Credentials, SessionIdentity, SessionOrigin};
use crate::server::{AppState, serve_secure_link};

/// How often the daemon pings the relay.
///
/// Each tick sends a WebSocket Ping, which any relay answers with a Pong, and
/// the relay's own JSON ping, which keeps presence warm.
const PING_INTERVAL: Duration = Duration::from_secs(15);

/// How long the relay may stay silent before the socket is treated as dead.
///
/// Two ping intervals: a live relay answers every ping, so silence this long
/// means a half-open TCP connection (a laptop that slept, a NAT that forgot
/// the mapping) that would otherwise look connected forever.
const SILENCE_LIMIT: Duration = Duration::from_secs(30);

/// How long one WebSocket dial (TCP, TLS and the upgrade) may take.
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// The first reconnect delay, before jitter.
const MIN_BACKOFF: Duration = Duration::from_secs(1);

/// Reconnect backoff ceiling, before jitter.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// A connection that stayed up this long resets the backoff, however it
/// ended (a clean close, a write error or silence).
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// The spread of reconnects after the relay announces a restart.
///
/// Close code 1012 means the relay is restarting on purpose. A relay with many
/// daemons names a longer spread in the close reason
/// ([`rein_protocol::relay_restart`]); without one every daemon
/// comes back within this window, spread so they do not arrive at once, and
/// ahead of client reconnect jitter so clients find the daemon already online
/// (ADR-127, ADR-178). The first restart since the link was last stable is not
/// counted as a failure; another one before the link is stable again counts as
/// a failure and backs off.
const RESTART_JITTER: Duration = Duration::from_millis(1_500);

/// The shortest wait after a failed token refresh. Connect being down or
/// slow is not helped by asking again within a second.
const REFRESH_RETRY_FLOOR: Duration = Duration::from_secs(5);

/// How often a signed-out daemon looks for a `reind login`, and a connected
/// one for a `reind logout`, made by another process.
const CREDENTIALS_POLL: Duration = Duration::from_secs(5);

/// WebSocket close code for "service restart" (RFC 6455 registry), the
/// relay's restart contract (ADR-089).
const CLOSE_SERVICE_RESTART: u16 = rein_protocol::RELAY_RESTART_CLOSE_CODE;

/// The code a restarting relay puts in its close reason and in the body of a
/// 503 answer to a new upgrade.
const RELAY_RESTARTING: &[u8] = rein_protocol::RELAY_RESTART_CLOSE_REASON.as_bytes();

/// How often the link compares the wall clock with the monotonic clock.
///
/// The monotonic clock behind every timer here stops while the computer is
/// suspended (Linux and macOS), so after a wake the ping and silence timers
/// act as though no time passed. The wall clock does not stop (ADR-204).
const WAKE_CHECK: Duration = Duration::from_secs(2);

/// How much further the wall clock may move than the monotonic clock
/// between two checks before the computer counts as having slept.
///
/// Above any NTP slew, and an NTP step that passes it only costs one ping.
const SLEEP_GAP: Duration = Duration::from_secs(5);

/// How long the relay has to answer the ping sent after a wake before the
/// socket is replaced without a backoff.
const WAKE_PROBE_DEADLINE: Duration = Duration::from_secs(3);

/// The wall clock the link compares against; tests move it by hand.
type WallClock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Notices that the computer was suspended between two looks (ADR-204).
struct SleepWatch {
    clock: WallClock,
    wall: SystemTime,
    mono: tokio::time::Instant,
}

impl SleepWatch {
    fn new(clock: WallClock) -> Self {
        let wall = clock();
        Self {
            clock,
            wall,
            mono: tokio::time::Instant::now(),
        }
    }

    /// Whether the wall clock moved more than [`SLEEP_GAP`] further than the
    /// monotonic clock since the last look. Each look starts the next one
    /// from now; a wall clock set backwards counts as no sleep.
    fn slept(&mut self) -> bool {
        let wall = (self.clock)();
        let mono = tokio::time::Instant::now();
        let wall_elapsed = wall.duration_since(self.wall).unwrap_or(Duration::ZERO);
        let mono_elapsed = mono.duration_since(self.mono);
        self.wall = wall;
        self.mono = mono;
        wall_elapsed.saturating_sub(mono_elapsed) > SLEEP_GAP
    }
}

/// Waits out `delay`, or less when the computer wakes from sleep meanwhile:
/// a backoff planned before a suspend has nothing to do with the network
/// after it. Returns whether a wake cut the wait short.
async fn wait_or_wake(delay: Duration, clock: &WallClock) -> bool {
    if delay <= WAKE_CHECK {
        tokio::time::sleep(delay).await;
        return false;
    }
    let deadline = tokio::time::sleep(delay);
    tokio::pin!(deadline);
    let mut watch = SleepWatch::new(Arc::clone(clock));
    let mut check = tokio::time::interval_at(tokio::time::Instant::now() + WAKE_CHECK, WAKE_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = &mut deadline => return false,
            _ = check.tick() => {
                if watch.slept() {
                    return true;
                }
            }
        }
    }
}

/// What a relay session's inbound queue carries.
enum RelayInbound {
    /// Ciphertext for the Noise session.
    Data(Vec<u8>),
    /// The relay ended the session (for example `peer_offline`).
    Error(String),
}

/// Relay error codes that end the session they name.
///
/// Everything else is informational for a live session: `relay_backpressure`
/// in particular means the relay could not queue one frame. A lost sealed
/// record requires path replacement and resume. Unknown codes are advisory,
/// so a newer relay's advisory errors never cut a session; a newer relay's
/// refusal of an `open` then costs the dialler its establish timeout instead
/// of failing at once.
const TERMINAL_RELAY_ERRORS: &[&str] = &[
    "peer_offline",
    "daemon_offline",
    "daemon_missing",
    "session_not_found",
    "session_forbidden",
    "machine_forbidden",
    "machine_not_found",
    "machine_invalid",
    "host_disabled",
    "open_invalid",
];

/// Whether a relay error with this code ends the session it names.
fn ends_session(code: &str) -> bool {
    TERMINAL_RELAY_ERRORS.contains(&code)
}

/// How long an upload may stay silent before it is dropped.
///
/// A browser that keeps sending chunks refreshes this on every frame, so a
/// large body is never cut off for taking long; a browser that disappears
/// gives its upload slot back at the next ping instead of pinning it.
const GUEST_UPLOAD_IDLE: Duration = Duration::from_secs(30);

/// How long a refusal marker keeps dropping late chunks for one request id.
const GUEST_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// How many guest exchanges may use the surface at once.
///
/// A snapshot, a blob read and the work of a finished upload are bounded here.
/// Uploads wait on their own cap first, so a slow body never takes a slot a
/// read needs.
const GUEST_EXCHANGE_CONCURRENCY: usize = 4;

/// How many uploads may hold buffered bytes at once.
///
/// This is deliberately smaller than [`GUEST_EXCHANGE_CONCURRENCY`] and
/// separate from it: a browser trickling a body occupies an upload slot, never
/// the slot a state read or a snapshot needs. It also bounds the daemon's
/// pre-authorization buffers.
const GUEST_UPLOAD_CONCURRENCY: usize = 2;

/// How much of an upload may be buffered before its link is authorized.
///
/// A chunked submission's body starts arriving while the token and link check
/// runs. Only a couple of chunks can precede a completed check, so this caps
/// what an unauthorized or abandoned upload can pin before it is refused;
/// after authorization the exchange's own 21 MB limit applies.
const GUEST_PREAUTH_BYTES: usize = 4 * rein_protocol::GUEST_CHUNK_BYTES;

/// One guest body that is still arriving in chunks.
struct PendingGuest {
    conn_id: String,
    request: rein_protocol::GuestHttpRequest,
    body: Vec<u8>,
    next_seq: u64,
    /// When this upload last showed life (its request or its latest chunk), so
    /// an abandoned browser cannot pin a slot.
    updated: std::time::Instant,
    /// A submission may only be buffered once `check_submission` accepted its
    /// link; until then chunks wait here.
    checking: bool,
    /// The last chunk arrived while the check was still running.
    complete: bool,
    /// The upload permit, held from the link check until the body is complete
    /// and its exchange takes over. It bounds buffered uploads only; reads use
    /// their own permits.
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    /// Wakes the link check when the relay cancels this upload.
    ///
    /// The check owns the upload permit while it runs, so a cancel must reach
    /// it instead of waiting for the surface and the outbound queue: otherwise
    /// an abandoned upload would pin its slot until both answered.
    cancel: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
struct GuestState {
    pending: HashMap<String, PendingGuest>,
    /// Request ids refused before their body was read, with the time they were
    /// refused, so later chunks are dropped and the set cannot grow forever.
    rejected: HashMap<String, std::time::Instant>,
}

/// A guest HTTP surface, separate from `AppState` so the relay framing can be
/// tested with a fake surface and no daemon.
#[async_trait]
trait GuestSurface: Send + Sync {
    /// Refuses a submission before its body is buffered, when it can.
    async fn check_submission(
        &self,
        input: &crate::guest::GuestHttpInput,
    ) -> Result<(), crate::guest::GuestHttpOutput>;
    /// Answers one exchange.
    async fn exchange(&self, input: crate::guest::GuestHttpInput) -> crate::guest::GuestHttpOutput;
}

#[async_trait]
impl GuestSurface for AppState {
    async fn check_submission(
        &self,
        input: &crate::guest::GuestHttpInput,
    ) -> Result<(), crate::guest::GuestHttpOutput> {
        self.guest.check_submission(input).await
    }

    async fn exchange(&self, input: crate::guest::GuestHttpInput) -> crate::guest::GuestHttpOutput {
        self.guest.handle(input).await
    }
}

/// Answers guest frames for one relay connection.
///
/// Every exchange runs in its own task with its own `out_tx` clone and a
/// concurrency permit, so a large chunked answer, a snapshot or a 10 MB fsync
/// can never block the loop that drains the shared relay socket.
#[derive(Clone)]
struct GuestRelay {
    surface: Arc<dyn GuestSurface>,
    out_tx: mpsc::Sender<RelayFrame>,
    state: Arc<Mutex<GuestState>>,
    /// Bounds concurrent exchange work: snapshots, blob reads and the answer a
    /// finished upload produces.
    permits: Arc<tokio::sync::Semaphore>,
    /// Bounds uploads that may buffer a body, separately from those permits.
    uploads: Arc<tokio::sync::Semaphore>,
}

impl GuestRelay {
    fn new(surface: Arc<dyn GuestSurface>, out_tx: mpsc::Sender<RelayFrame>) -> Self {
        Self {
            surface,
            out_tx,
            state: Arc::new(Mutex::new(GuestState::default())),
            permits: Arc::new(tokio::sync::Semaphore::new(GUEST_EXCHANGE_CONCURRENCY)),
            uploads: Arc::new(tokio::sync::Semaphore::new(GUEST_UPLOAD_CONCURRENCY)),
        }
    }

    /// Handles one `GuestHttp` frame without waiting on anything.
    fn dispatch(&self, frame: &RelayFrame) {
        let request: rein_protocol::GuestHttpRequest = match serde_json::from_slice(&frame.payload)
        {
            Ok(request) => request,
            Err(_) => {
                tracing::warn!("relay sent a guest HTTP frame that is not JSON");
                return;
            }
        };
        let request_id = request.request_id.clone();
        if self.lock().rejected.contains_key(&request_id) {
            return;
        }
        if request.chunked {
            // A new upload is a good moment to let go of bodies a browser
            // abandoned, so their slots are free before this one asks.
            self.expire();
            let checking = guest_method(&request.method) == crate::guest::Method::Post;
            let mut state = self.lock();
            let uploading = state
                .pending
                .values()
                .filter(|pending| pending.checking)
                .count();
            if checking && uploading >= GUEST_UPLOAD_CONCURRENCY {
                // Every upload slot is taken, so accepting another buffered
                // body would grow memory past the cap the upload permits
                // promise. Reads are never counted here.
                drop(state);
                self.refuse_busy(frame.conn_id.clone(), request_id);
                return;
            }
            state.pending.insert(
                request_id.clone(),
                PendingGuest {
                    conn_id: frame.conn_id.clone(),
                    request,
                    body: Vec::new(),
                    next_seq: 0,
                    updated: std::time::Instant::now(),
                    checking,
                    complete: false,
                    permit: None,
                    cancel: Arc::new(tokio::sync::Notify::new()),
                },
            );
            drop(state);
            if checking {
                self.spawn_check(request_id);
            }
            return;
        }
        // Check the link before any part of a body is buffered.
        self.spawn_exchange(frame.conn_id.clone(), request, None, None);
    }

    /// Handles one `GuestHttpChunk` frame without waiting on anything.
    fn dispatch_chunk(&self, frame: &RelayFrame) {
        let chunk: rein_protocol::GuestHttpChunk = match serde_json::from_slice(&frame.payload) {
            Ok(chunk) => chunk,
            Err(_) => {
                tracing::warn!("relay sent a guest chunk that is not JSON");
                return;
            }
        };
        let mut state = self.lock();
        if state.rejected.contains_key(&chunk.request_id) {
            if chunk.last {
                state.rejected.remove(&chunk.request_id);
            }
            return;
        }
        let Some(pending) = state.pending.get_mut(&chunk.request_id) else {
            return;
        };
        if chunk.seq != pending.next_seq {
            tracing::warn!("relay sent a guest body out of order");
            state.pending.remove(&chunk.request_id);
            state
                .rejected
                .insert(chunk.request_id.clone(), std::time::Instant::now());
            return;
        }
        pending.next_seq += 1;
        pending.updated = std::time::Instant::now();
        // While the link check runs, only a bounded amount may accumulate: an
        // unauthorized upload must not be able to buffer its whole body before
        // it is refused. Once authorized, the exchange limit applies instead.
        let limit = if pending.checking {
            GUEST_PREAUTH_BYTES
        } else {
            rein_protocol::GUEST_MAX_EXCHANGE_BYTES
        };
        if pending.body.len().saturating_add(chunk.body.len()) > limit {
            state.pending.remove(&chunk.request_id);
            state
                .rejected
                .insert(chunk.request_id.clone(), std::time::Instant::now());
            self.reply_now(
                frame.conn_id.clone(),
                chunk.request_id.clone(),
                413,
                vec![(
                    "content-type".to_owned(),
                    "text/plain; charset=utf-8".to_owned(),
                )],
                b"That message is over the 20 MB guest limit.".to_vec(),
            );
            return;
        }
        pending.body.extend_from_slice(&chunk.body);
        if !chunk.last {
            return;
        }
        if pending.checking {
            pending.complete = true;
            return;
        }
        let Some(mut pending) = state.pending.remove(&chunk.request_id) else {
            return;
        };
        drop(state);
        // The body is complete, but its upload slot stays counted until the
        // exchange actually holds a work permit. Freeing it here would let
        // completed bodies pile up uncounted while every work permit is busy.
        let upload = pending.permit.take();
        self.spawn_finished_upload(pending.conn_id, pending.request, pending.body, upload);
    }

    /// Drops one upload the relay gave up on before sending its body.
    ///
    /// Connect cancels an admission it timed out on. An admitted upload holds
    /// its upload permit in the pending row, so removing the row releases the
    /// slot at once instead of at the idle timeout; a link check still running
    /// finds the row gone and drops the permit it was about to store. Late
    /// chunks are ignored because their request id is no longer pending.
    fn dispatch_cancel(&self, frame: &RelayFrame) {
        let cancel: rein_protocol::GuestHttpAdmission = match serde_json::from_slice(&frame.payload)
        {
            Ok(cancel) => cancel,
            Err(_) => {
                tracing::warn!("relay sent a guest cancel that is not JSON");
                return;
            }
        };
        let mut state = self.lock();
        if let Some(pending) = state.pending.remove(&cancel.request_id) {
            // A check still running holds the upload permit. Wake it so the
            // slot returns now, not when the surface and the queue answer.
            pending.cancel.notify_one();
        }
    }

    /// Checks a chunked submission's link before its body is trusted.
    ///
    /// The check holds an upload permit. On success the daemon tells the
    /// browser it may send the body, and that permit stays with the pending
    /// upload until the body is complete; the finished exchange then takes a
    /// normal work permit. Nothing the guest uploads can therefore occupy a
    /// slot a read needs, and a refusal never reads a byte of it.
    fn spawn_check(&self, request_id: String) {
        let relay = self.clone();
        let surface = Arc::clone(&self.surface);
        tokio::spawn(async move {
            let permit = relay
                .uploads
                .clone()
                .acquire_owned()
                .await
                .expect("the guest upload semaphore is never closed");
            let (conn_id, input, cancel) = {
                let state = relay.lock();
                let Some(pending) = state.pending.get(&request_id) else {
                    return;
                };
                (
                    pending.conn_id.clone(),
                    crate::server::guest_input(
                        guest_method(&pending.request.method),
                        pending.request.path.clone(),
                        pending.request.public_prefix.clone(),
                        &guest_headers(&pending.request),
                        Vec::new(),
                    ),
                    Arc::clone(&pending.cancel),
                )
            };
            // Both waits below are cancellable: a cancel drops this task's
            // upload permit at once instead of pinning the slot until the
            // surface or the outbound queue answers.
            let cancelled = cancel.notified();
            tokio::pin!(cancelled);
            let checked = tokio::select! {
                result = surface.check_submission(&input) => result,
                _ = &mut cancelled => return,
            };
            match checked {
                Ok(()) => {
                    // The admitted state is committed before the go-ahead is
                    // sent, so the pre-authorization cap covers exactly the
                    // bytes that arrived before authorization.
                    let mut upload = Some(permit);
                    let started = {
                        let mut state = relay.lock();
                        let Some(pending) = state.pending.get_mut(&request_id) else {
                            // Refused for its size, or dropped as abandoned;
                            // it must not be told to send its body.
                            return;
                        };
                        pending.checking = false;
                        if !pending.complete {
                            // The body still arrives: the upload slot stays
                            // with it, bounding what it may buffer.
                            pending.permit = upload.take();
                            None
                        } else {
                            let Some(pending) = state.pending.remove(&request_id) else {
                                return;
                            };
                            // The body is complete, so the upload slot is done
                            // when this task returns. The exchange takes a
                            // work permit of its own.
                            Some((pending.conn_id, pending.request, pending.body))
                        }
                    };
                    // The go-ahead goes before anything else this exchange
                    // sends, so a browser that waits for it never races the
                    // answer. A cancel in this window means the browser has
                    // gone: the answer is dropped with it.
                    tokio::select! {
                        _ = relay.send_admission(conn_id, request_id.clone()) => {}
                        _ = &mut cancelled => return,
                    }
                    if let Some((conn_id, request, body)) = started {
                        // The body is complete. The upload slot is handed to
                        // the exchange together with the work permit it waits
                        // for, so the slot is never free while a body waits.
                        relay.spawn_finished_upload(conn_id, request, body, upload.take());
                    }
                }
                Err(output) => {
                    // The refusal only needs queue space, never the upload
                    // slot: release it first so another upload is admitted
                    // while this answer waits for the outbound queue.
                    drop(permit);
                    let conn_id = {
                        let mut state = relay.lock();
                        let conn_id = state
                            .pending
                            .remove(&request_id)
                            .map(|pending| pending.conn_id)
                            .unwrap_or_else(|| format!("guest-{request_id}"));
                        state
                            .rejected
                            .insert(request_id.clone(), std::time::Instant::now());
                        conn_id
                    };
                    relay.send_output(conn_id, request_id, &output).await;
                }
            }
        });
    }

    /// Tells a browser that its chunked body may now be sent.
    async fn send_admission(&self, conn_id: String, request_id: String) {
        let admission = rein_protocol::GuestHttpAdmission { request_id };
        let Ok(payload) = serde_json::to_vec(&admission) else {
            tracing::warn!("could not serialise a guest admission");
            return;
        };
        let _ = self
            .out_tx
            .send(RelayFrame {
                conn_id,
                kind: RelayFrameKind::GuestHttpAdmit,
                payload,
            })
            .await;
    }

    /// Hands a complete upload body to an exchange without free counting it.
    ///
    /// The work permit is taken while the upload slot is still held, and only
    /// then is the upload slot released. A finished body therefore always
    /// occupies either its own slot or a work slot, so bodies waiting on busy
    /// work permits can never exceed [`GUEST_UPLOAD_CONCURRENCY`].
    fn spawn_finished_upload(
        &self,
        conn_id: String,
        request: rein_protocol::GuestHttpRequest,
        body: Vec<u8>,
        upload: Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let relay = self.clone();
        tokio::spawn(async move {
            let work = relay
                .permits
                .clone()
                .acquire_owned()
                .await
                .expect("the guest exchange semaphore is never closed");
            drop(upload);
            relay.spawn_exchange(conn_id, request, Some(body), Some(work));
        });
    }

    /// Runs one exchange in its own task, capped by the semaphore.
    ///
    /// A caller that already holds a permit passes it in; otherwise the task
    /// acquires one. The permit is held until the last frame is queued, so a
    /// large answer is not free simply because the surface call returned.
    fn spawn_exchange(
        &self,
        conn_id: String,
        request: rein_protocol::GuestHttpRequest,
        body: Option<Vec<u8>>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let relay = self.clone();
        let surface = Arc::clone(&self.surface);
        let request_id = request.request_id.clone();
        tokio::spawn(async move {
            let _permit = match permit {
                Some(permit) => permit,
                None => relay
                    .permits
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("the guest exchange semaphore is never closed"),
            };
            let headers = guest_headers(&request);
            let input = crate::server::guest_input(
                guest_method(&request.method),
                request.path,
                request.public_prefix,
                &headers,
                body.unwrap_or(request.body),
            );
            let output = surface.exchange(input).await;
            relay.send_output(conn_id, request_id, &output).await;
        });
    }

    /// Sends a prepared answer as one frame, plus chunks when it is large.
    async fn send_output(
        &self,
        conn_id: String,
        request_id: String,
        output: &crate::guest::GuestHttpOutput,
    ) {
        let mut headers = vec![("content-type".to_owned(), output.content_type.to_owned())];
        headers.extend(output.headers.clone());
        // The cookie also rides as a header for a relay built before the reply
        // frame had its own field; a new relay prefers the field.
        if let Some(cookie) = &output.set_cookie {
            headers.push(("set-cookie".to_owned(), cookie.clone()));
        }
        self.queue_frames(
            conn_id,
            request_id,
            output.status,
            headers,
            output.body.clone(),
            output.set_cookie.clone(),
        )
        .await;
    }

    /// Refuses an upload that would overfill the buffer slots.
    fn refuse_busy(&self, conn_id: String, request_id: String) {
        self.lock()
            .rejected
            .insert(request_id.clone(), std::time::Instant::now());
        self.reply_now(
            conn_id,
            request_id,
            503,
            vec![(
                "content-type".to_owned(),
                "text/plain; charset=utf-8".to_owned(),
            )],
            b"This machine is busy with other guest uploads. Try again.".to_vec(),
        );
    }

    /// Queues one answer from the relay loop without waiting on the queue.
    ///
    /// The relay loop drains this same bounded channel, so it must never wait
    /// on it; the frames are produced in their own task.
    fn reply_now(
        &self,
        conn_id: String,
        request_id: String,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) {
        let relay = self.clone();
        tokio::spawn(async move {
            relay
                .queue_frames(conn_id, request_id, status, headers, body, None)
                .await;
        });
    }

    /// Queues one answer's frames, in order.
    ///
    /// Awaiting this is safe from a spawned exchange: it waits on the shared
    /// outbound queue, never on the task that drains it.
    async fn queue_frames(
        &self,
        conn_id: String,
        request_id: String,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        set_cookie: Option<String>,
    ) {
        let chunked = body.len() > rein_protocol::GUEST_CHUNK_BYTES;
        let reply = rein_protocol::GuestHttpResponse {
            request_id: request_id.clone(),
            status,
            chunked,
            headers,
            body: if chunked { Vec::new() } else { body.clone() },
            set_cookie,
        };
        let Ok(payload) = serde_json::to_vec(&reply) else {
            tracing::warn!("could not serialise a guest answer");
            return;
        };
        let _ = self
            .out_tx
            .send(RelayFrame {
                conn_id: conn_id.clone(),
                kind: RelayFrameKind::GuestHttp,
                payload,
            })
            .await;
        if !chunked {
            return;
        }
        let chunks: Vec<&[u8]> = body.chunks(rein_protocol::GUEST_CHUNK_BYTES).collect();
        let total = chunks.len();
        for (index, chunk) in chunks.into_iter().enumerate() {
            let frame = rein_protocol::GuestHttpChunk {
                request_id: request_id.clone(),
                seq: index as u64,
                last: index + 1 == total,
                body: chunk.to_vec(),
            };
            let Ok(payload) = serde_json::to_vec(&frame) else {
                continue;
            };
            let _ = self
                .out_tx
                .send(RelayFrame {
                    conn_id: conn_id.clone(),
                    kind: RelayFrameKind::GuestHttpChunk,
                    payload,
                })
                .await;
        }
    }

    /// Drops uploads whose browser went away and old refusal markers.
    ///
    /// A dropped upload drops the permit it was holding, so its slot is free
    /// for the next body instead of waiting on the abandoned one.
    fn expire(&self) {
        let now = std::time::Instant::now();
        let mut state = self.lock();
        state
            .pending
            .retain(|_, guest| now.duration_since(guest.updated) < GUEST_UPLOAD_IDLE);
        state
            .rejected
            .retain(|_, at| now.duration_since(*at) < GUEST_UPLOAD_TIMEOUT);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GuestState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// In-flight relay connections, keyed by `conn_id`. It holds both sessions
/// this daemon serves (inbound) and sessions it dialled through the same
/// authenticated relay socket (outbound).
type Connections = Arc<Mutex<HashMap<String, mpsc::Sender<RelayInbound>>>>;

/// A handle for opening peer MCP sessions over the daemon's one relay socket.
///
/// rein-connect keys a relay peer by device id, so a second WebSocket
/// authenticated as this daemon would evict its control connection. Peer
/// dialling therefore multiplexes new `conn_id`s through the socket that
/// [`run_relay`] already owns. When the relay is offline the dialer reports
/// unreachable and the multipath engine retries later.
pub struct RelayDialer {
    state: Mutex<Option<DialerState>>,
    next: AtomicU64,
    /// The link's state for `GetRelayStatus`.
    status: tokio::sync::watch::Sender<RelayLinkStatus>,
    /// The signed-in session the connector works for, `None` while signed
    /// out or refused. Everything the connector holds belongs to it.
    session: Mutex<Option<SessionIdentity>>,
    /// Bumped each time a socket attaches or the session changes, so the
    /// alert outbox can flush, or drop what another session left.
    generation: tokio::sync::watch::Sender<u64>,
    /// Wakes a connector that waits for a session, so a sign-in this daemon
    /// saved itself (ADR-096) is used at once rather than at the next poll.
    session_saved: tokio::sync::Notify,
}

impl Default for RelayDialer {
    fn default() -> Self {
        Self {
            state: Mutex::new(None),
            next: AtomicU64::new(0),
            status: tokio::sync::watch::Sender::new(RelayLinkStatus::default()),
            session: Mutex::new(None),
            generation: tokio::sync::watch::Sender::new(0),
            session_saved: tokio::sync::Notify::new(),
        }
    }
}

impl std::fmt::Debug for RelayDialer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayDialer")
            .field("connected", &self.is_connected())
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct DialerState {
    outbound: mpsc::Sender<RelayFrame>,
    connections: Connections,
    /// Alerts, each with a receipt the writer fires once its frame is
    /// written to the socket.
    alerts: mpsc::Sender<(RelayFrame, oneshot::Sender<()>)>,
    /// The session that authenticated this socket.
    session: SessionIdentity,
}

impl RelayDialer {
    /// Creates a dialer with no socket yet.
    pub fn new() -> Self {
        Self::default()
    }

    fn attach(&self, state: DialerState) {
        *self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(state);
        self.generation.send_modify(|generation| *generation += 1);
    }

    /// The signed-in session the connector works for.
    pub fn session(&self) -> Option<SessionIdentity> {
        self.session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Records the session the connector works for; a change wakes the
    /// alert outbox so it drops what the old session left.
    fn set_session(&self, session: Option<SessionIdentity>) {
        let changed = {
            let mut current = self
                .session
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changed = *current != session;
            *current = session;
            changed
        };
        if changed {
            self.generation.send_modify(|generation| *generation += 1);
        }
    }

    /// Sets the first status before the connector task runs, so the first
    /// request after start already has the truth.
    pub fn prime(&self, signed_in: bool) {
        self.set_status(RelayLinkStatus::new(if signed_in {
            RelayLinkState::Connecting
        } else {
            RelayLinkState::NotSignedIn
        }));
    }

    /// Tells the connector a session was just saved, so it reads it now
    /// instead of at the next credentials poll.
    pub fn session_saved(&self) {
        self.session_saved.notify_one();
    }

    /// The relay link's current state.
    pub fn status(&self) -> RelayLinkStatus {
        self.status.borrow().clone()
    }

    /// Follows the relay link's state.
    pub fn watch_status(&self) -> tokio::sync::watch::Receiver<RelayLinkStatus> {
        self.status.subscribe()
    }

    /// Follows reconnects: the value changes each time a socket attaches or
    /// the session changes.
    pub fn watch_reconnects(&self) -> tokio::sync::watch::Receiver<u64> {
        self.generation.subscribe()
    }

    pub(super) fn set_status(&self, status: RelayLinkStatus) {
        self.status.send_replace(status);
    }

    /// Clears the dialer only when it still points at this socket.
    fn detach(&self, connections: &Connections) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let same = state
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.connections, connections));
        if same {
            *state = None;
        }
    }

    /// Whether the daemon's relay socket is currently attached.
    pub fn is_connected(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Hands one agent-activity transition to the shared relay socket,
    /// without waiting.
    ///
    /// Connect reads only this fixed payload (ADR-051). It is queued only on a
    /// socket that `session` authenticated; the receipt fires once the writer
    /// has written its frame, and is dropped unfired if the socket dies
    /// first. `None` means it could not be queued: not attached, another
    /// session's socket, or a full queue.
    pub fn send_activity(
        &self,
        activity: rein_protocol::AgentActivity,
        session: Option<&SessionIdentity>,
    ) -> Option<oneshot::Receiver<()>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        if session != Some(&state.session) {
            return None;
        }
        let payload = match serde_json::to_vec(&activity) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(%error, "could not serialise an agent activity");
                return None;
            }
        };
        let frame = RelayFrame {
            conn_id: String::new(),
            kind: RelayFrameKind::Activity,
            payload,
        };
        let (written, receipt) = oneshot::channel();
        state.alerts.try_send((frame, written)).ok()?;
        Some(receipt)
    }

    /// [`Self::send_activity`], then waits for the receipt.
    #[cfg(test)]
    async fn publish_activity(
        &self,
        activity: rein_protocol::AgentActivity,
        session: Option<&SessionIdentity>,
    ) -> bool {
        let Some(receipt) = self.send_activity(activity, session) else {
            return false;
        };
        matches!(
            tokio::time::timeout(crate::alerts::ALERT_WRITE_WAIT, receipt).await,
            Ok(Ok(()))
        )
    }

    /// Opens one peer MCP session to `machine_id` over the shared socket.
    pub async fn dial(
        &self,
        machine_id: &str,
        service: RelayService,
        request: RelayRequest,
    ) -> Result<Box<dyn TransportRelayLink>, RelayError> {
        let Some(state) = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Err(RelayError::Unreachable(
                "the daemon's relay socket is not connected".into(),
            ));
        };
        let session_id = request.session_id;
        let conn_id = format!(
            "peer-{}-{}",
            hex::encode(session_id),
            self.next.fetch_add(1, Ordering::Relaxed)
        );
        let (in_tx, in_rx) = mpsc::channel(256);
        state
            .connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(conn_id.clone(), in_tx);
        let frame = RelayFrame::open_service(conn_id.clone(), machine_id, service);
        if state.outbound.send(frame).await.is_err() {
            state
                .connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&conn_id);
            return Err(RelayError::Closed);
        }
        Ok(Box::new(RelayPathLink {
            conn_id,
            session_id,
            inbound: in_rx,
            outbound: state.outbound,
            connections: state.connections,
            _role: request.role,
        }))
    }
}

/// The client side of one multiplexed peer session.
struct RelayPathLink {
    conn_id: String,
    session_id: [u8; rein_transport::wire::SESSION_ID_LEN],
    inbound: mpsc::Receiver<RelayInbound>,
    outbound: mpsc::Sender<RelayFrame>,
    connections: Connections,
    _role: RelayRole,
}

impl std::fmt::Debug for RelayPathLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayPathLink")
            .field("conn_id", &self.conn_id)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl TransportRelayLink for RelayPathLink {
    async fn send(&mut self, frame: LinkFrame) -> Result<(), RelayError> {
        let frame = match frame {
            LinkFrame::Register { .. } => return Ok(()),
            LinkFrame::Data { packet, .. } => RelayFrame::data(self.conn_id.clone(), packet),
            LinkFrame::Close { .. } => RelayFrame::close(self.conn_id.clone()),
        };
        self.outbound
            .send(frame)
            .await
            .map_err(|_| RelayError::Closed)
    }

    async fn recv(&mut self) -> Result<Option<LinkFrame>, RelayError> {
        match self.inbound.recv().await {
            Some(RelayInbound::Data(packet)) => Ok(Some(LinkFrame::Data {
                session_id: self.session_id,
                packet,
            })),
            Some(RelayInbound::Error(message)) => Err(RelayError::Rejected(message)),
            None => Ok(None),
        }
    }

    async fn close(&mut self) -> Result<(), RelayError> {
        let _ = self
            .outbound
            .try_send(RelayFrame::close(self.conn_id.clone()));
        Ok(())
    }
}

impl Drop for RelayPathLink {
    fn drop(&mut self) {
        self.connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.conn_id);
        let _ = self
            .outbound
            .try_send(RelayFrame::close(self.conn_id.clone()));
    }
}

/// Everything one relay connection needs from the daemon.
struct RelayContext {
    state: AppState,
    service: Arc<SecureService>,
    client: Arc<ConnectClient>,
    registry: Arc<DeviceRegistry>,
    dialer: Arc<RelayDialer>,
    /// The wall clock a wake from sleep is measured against (ADR-204).
    wall_clock: WallClock,
    /// A random number in `[0, 1)` that spreads out a reconnect; tests fix it.
    jitter: fn() -> f64,
}

/// One upgraded relay socket.
trait RelaySocket:
    futures::Stream<Item = Result<Message, WsError>>
    + futures::Sink<Message, Error = WsError>
    + Send
    + Unpin
{
}

impl<T> RelaySocket for T where
    T: futures::Stream<Item = Result<Message, WsError>>
        + futures::Sink<Message, Error = WsError>
        + Send
        + Unpin
{
}

/// Why a dial did not produce a socket.
#[derive(Debug, PartialEq, Eq)]
enum DialFailure {
    /// No stored session.
    NotSignedIn,
    /// The relay answered the upgrade with 401: the access token is stale.
    Unauthorized,
    /// rein-connect refused the session itself (`invalid_grant`, a revoked
    /// device). Retrying cannot help until the computer signs in again.
    SignedOut,
    /// Another process changed the stored session during a refresh.
    SessionChanged,
    /// The relay is restarting and refused the upgrade with 503
    /// `relay_restarting`; treated like close code 1012.
    Restarting,
    /// Anything worth retrying later.
    Failed {
        reason: RelayLinkError,
        http_status: Option<u16>,
    },
}

impl DialFailure {
    fn failed(reason: RelayLinkError) -> Self {
        Self::Failed {
            reason,
            http_status: None,
        }
    }
}

/// How the connector reaches the relay. Tests replace the network with
/// in-memory sockets so the reconnect policy runs on a paused clock.
#[async_trait]
trait RelayDial: Send + Sync {
    /// Opens one authenticated relay socket.
    async fn dial(&self, client: &ConnectClient) -> Result<Box<dyn RelaySocket>, DialFailure>;
    /// Refreshes the access token after the relay refused it.
    async fn refresh(&self, client: &ConnectClient) -> Result<(), DialFailure>;
}

/// The real dialler: a WebSocket to rein-connect's `/relay`.
struct WebSocketDial;

#[async_trait]
impl RelayDial for WebSocketDial {
    async fn dial(&self, client: &ConnectClient) -> Result<Box<dyn RelaySocket>, DialFailure> {
        if !client.is_logged_in() {
            return Err(DialFailure::NotSignedIn);
        }
        // The daemon's link reads binary data frames, so it asks for them
        // (ADR-211); every other relay client keeps the JSON URL.
        let url = client
            .binary_relay_websocket_url()
            .await
            .map_err(|error| session_failure(client, &error))?;
        let dialled = tokio::time::timeout(DIAL_TIMEOUT, open_socket(&url)).await;
        match dialled {
            Err(_) => Err(DialFailure::failed(RelayLinkError::Timeout)),
            Ok(Ok(socket)) => Ok(Box::new(socket)),
            Ok(Err(error)) => Err(upgrade_failure(&error)),
        }
    }

    async fn refresh(&self, client: &ConnectClient) -> Result<(), DialFailure> {
        client
            .refresh()
            .await
            .map(|_| ())
            .map_err(|error| session_failure(client, &error))
    }
}

/// Opens the relay's WebSocket on whichever of its addresses answers first.
async fn open_socket(
    url: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsError,
> {
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let parsed = url::Url::parse(url).map_err(|_| invalid())?;
    let port = parsed.port_or_known_default().ok_or_else(invalid)?;
    let host = match parsed.host().ok_or_else(invalid)? {
        url::Host::Domain(name) => name.to_owned(),
        url::Host::Ipv4(address) => address.to_string(),
        url::Host::Ipv6(address) => address.to_string(),
    };
    let stream = super::dial::connect(&host, port).await?;
    stream.set_nodelay(true)?;
    let (socket, _) =
        tokio_tungstenite::client_async_tls_with_config(url, stream, None, None).await?;
    Ok(socket)
}

/// Maps a failed WebSocket dial to a reason without keeping its text: a
/// dial error can quote the URL, whose query carries the access token.
fn upgrade_failure(error: &WsError) -> DialFailure {
    match error {
        WsError::Http(response) if response.status().as_u16() == 401 => DialFailure::Unauthorized,
        WsError::Http(response)
            if response.status().as_u16() == 503
                && response.body().as_deref().is_some_and(|body| {
                    body.windows(RELAY_RESTARTING.len())
                        .any(|window| window == RELAY_RESTARTING)
                }) =>
        {
            DialFailure::Restarting
        }
        WsError::Http(response) => DialFailure::Failed {
            reason: RelayLinkError::Refused,
            http_status: Some(response.status().as_u16()),
        },
        _ => DialFailure::failed(RelayLinkError::Unreachable),
    }
}

/// Maps a failed token refresh: connect refusing the session ends the loop,
/// anything else (usually the network) is retried.
fn session_failure(client: &ConnectClient, error: &anyhow::Error) -> DialFailure {
    if !client.is_logged_in() {
        return DialFailure::NotSignedIn;
    }
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<super::SessionChanged>().is_some())
    {
        return DialFailure::SessionChanged;
    }
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<super::SessionRefused>().is_some())
    {
        return DialFailure::SignedOut;
    }
    if super::connect::refuses_session(error) {
        DialFailure::SignedOut
    } else {
        DialFailure::failed(RelayLinkError::RefreshFailed)
    }
}

/// How one connection or attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkEnd {
    /// The relay is restarting (close code 1012); its daemons come back spread
    /// over this long.
    Restarting(Duration),
    /// Another process changed the stored session; reconnect at once with it.
    CredentialsChanged,
    /// The stored session is gone.
    NotSignedIn,
    /// rein-connect refused the session.
    SignedOut,
    /// The computer woke from sleep and the relay did not answer a ping in
    /// time; redial at once (ADR-204).
    Woke,
    /// Anything else, with its reason.
    Failed(RelayLinkError, Option<u16>),
}

impl From<DialFailure> for LinkEnd {
    fn from(failure: DialFailure) -> Self {
        match failure {
            DialFailure::NotSignedIn => Self::NotSignedIn,
            DialFailure::SignedOut => Self::SignedOut,
            DialFailure::Restarting => Self::Restarting(RESTART_JITTER),
            DialFailure::SessionChanged => Self::CredentialsChanged,
            DialFailure::Unauthorized => Self::Failed(RelayLinkError::Refused, Some(401)),
            DialFailure::Failed {
                reason,
                http_status,
            } => Self::Failed(reason, http_status),
        }
    }
}

/// How long a restarting relay's daemons take to come back: what its close
/// reason asks for, and never less than [`RESTART_JITTER`].
fn restart_spread(reason: &str) -> Duration {
    rein_protocol::relay_restart::relay_restart_spread(reason).map_or(RESTART_JITTER, |secs| {
        Duration::from_secs(u64::from(secs)).max(RESTART_JITTER)
    })
}

/// The reconnect delay policy: half-jitter exponential backoff.
#[derive(Debug, Default)]
struct Backoff {
    /// Failures since the link was last stable.
    failures: u32,
    /// Relay restarts since the link was last stable.
    restarts: u32,
}

impl Backoff {
    /// The wait before the next attempt.
    ///
    /// `connected_for` is how long the connection that just ended was up, if
    /// one came up at all; `unit` is a uniform random number in `[0, 1)`.
    fn next_delay(&mut self, end: LinkEnd, connected_for: Option<Duration>, unit: f64) -> Duration {
        if connected_for.is_some_and(|up| up >= STABLE_AFTER) {
            self.failures = 0;
            self.restarts = 0;
        }
        match end {
            LinkEnd::Restarting(spread) if self.restarts == 0 => {
                self.restarts = 1;
                spread.mul_f64(unit)
            }
            // A relay that is still restarting: back off like any failure,
            // but never sooner than a first restart could have been.
            LinkEnd::Restarting(spread) => {
                self.restarts = self.restarts.saturating_add(1);
                self.failure_delay(unit).max(spread.mul_f64(unit))
            }
            LinkEnd::CredentialsChanged
            | LinkEnd::NotSignedIn
            | LinkEnd::SignedOut
            | LinkEnd::Woke => Duration::ZERO,
            LinkEnd::Failed(RelayLinkError::RefreshFailed, _) => {
                self.failure_delay(unit).max(REFRESH_RETRY_FLOOR)
            }
            LinkEnd::Failed(..) => self.failure_delay(unit),
        }
    }

    /// The half-jittered exponential delay for one more failure.
    fn failure_delay(&mut self, unit: f64) -> Duration {
        let base = MIN_BACKOFF
            .saturating_mul(1u32 << self.failures.min(16))
            .min(MAX_BACKOFF);
        self.failures = self.failures.saturating_add(1);
        base / 2 + (base / 2).mul_f64(unit)
    }
}

/// Runs the relay connector for the daemon's lifetime.
///
/// The connector follows the stored rein-connect session: it starts when the
/// computer signs in (`reind login` in another process, picked up within
/// [`CREDENTIALS_POLL`]), stops on sign-out, and stops retrying when connect
/// refuses the session until the computer signs in again. A failed reconnect
/// is expected on a laptop that sleeps or changes networks; sessions stay
/// resumable in [`SecureService`] while the relay is away. The daemon aborts
/// this task on shutdown.
pub async fn run_relay(
    state: AppState,
    service: Arc<SecureService>,
    client: Arc<ConnectClient>,
    registry: Arc<DeviceRegistry>,
    dialer: Arc<RelayDialer>,
) {
    let context = RelayContext {
        state,
        service,
        client,
        registry,
        dialer,
        wall_clock: Arc::new(SystemTime::now),
        jitter: rand::random::<f64>,
    };
    supervise(&context, &WebSocketDial).await;
}

async fn supervise(context: &RelayContext, dial: &dyn RelayDial) {
    let client = &context.client;
    let dialer = &context.dialer;
    let mut backoff = Backoff::default();
    let mut last_error: Option<(RelayLinkError, Option<u16>)> = None;
    // Said once per signed-out stretch: a computer that never signs in is
    // otherwise silent about why nothing can reach it.
    let mut idle_logged = false;
    let mut ever_connected = false;
    loop {
        client.reload_credentials();
        let Some(session) = client.credentials() else {
            if !idle_logged {
                idle_logged = true;
                tracing::info!(
                    "not signed in to rein-connect; other devices cannot reach this computer \
                     until it signs in (the desktop app does this, or `reind login`)"
                );
            }
            dialer.set_session(None);
            dialer.set_status(RelayLinkStatus {
                connect_url: unsigned_connect_url(client),
                ..RelayLinkStatus::new(RelayLinkState::NotSignedIn)
            });
            backoff = Backoff::default();
            last_error = None;
            wait_for_session_change(client, dialer, None).await;
            continue;
        };
        if idle_logged {
            idle_logged = false;
            tracing::info!(
                connect_url = %session.connect_url,
                "signed in to rein-connect; connecting this computer to the relay"
            );
        }
        // One owner: a new identity drops what the old one left behind.
        dialer.set_session(Some(session.identity()));
        let connect_url = session.identity().connect_url;
        dialer.set_status(connecting(&connect_url, last_error, backoff.failures, None));
        let (end, connected_for) = connect_once(context, dial, &session.identity()).await;
        if connected_for.is_some() && !ever_connected {
            ever_connected = true;
            tracing::info!(
                connect_url = %session.connect_url,
                "this computer is reachable through rein-connect"
            );
        }
        match end {
            LinkEnd::NotSignedIn => continue,
            LinkEnd::SignedOut => {
                tracing::warn!(
                    "rein-connect refused this computer's session; sign in again with `reind login`"
                );
                // A refused or revoked session owns nothing any more. The
                // refusal itself marked it on the client (the refresh that
                // was refused, or the revocation below), so nothing else in
                // the daemon keeps calling connect with it.
                dialer.set_session(None);
                dialer.set_status(RelayLinkStatus {
                    connect_url: Some(session.identity().connect_url),
                    ..RelayLinkStatus::new(RelayLinkState::SignedOut)
                });
                backoff = Backoff::default();
                last_error = None;
                wait_for_session_change(client, dialer, Some(&session)).await;
                continue;
            }
            LinkEnd::CredentialsChanged => {
                backoff = Backoff::default();
                last_error = None;
                continue;
            }
            LinkEnd::Restarting(_) => {
                tracing::info!("the relay is restarting; reconnecting shortly");
                last_error = Some((RelayLinkError::Restarting, None));
            }
            LinkEnd::Woke => {
                last_error = Some((RelayLinkError::Silent, None));
            }
            LinkEnd::Failed(reason, status) => {
                tracing::warn!(?reason, ?status, "relay connection ended; backing off");
                last_error = Some((reason, status));
            }
        }
        let delay = backoff.next_delay(end, connected_for, (context.jitter)());
        dialer.set_status(connecting(
            &connect_url,
            last_error,
            backoff.failures,
            chrono::Duration::from_std(delay)
                .ok()
                .map(|delay| chrono::Utc::now() + delay),
        ));
        if wait_or_wake(delay, &context.wall_clock).await {
            tracing::info!("this computer woke from sleep; reconnecting to the relay now");
        }
    }
}

/// The status while dialling or waiting for the next attempt.
fn connecting(
    connect_url: &str,
    last_error: Option<(RelayLinkError, Option<u16>)>,
    attempts: u32,
    next_retry_at: Option<chrono::DateTime<chrono::Utc>>,
) -> RelayLinkStatus {
    RelayLinkStatus {
        connect_url: Some(connect_url.to_owned()),
        last_error: last_error.map(|(reason, _)| reason),
        http_status: last_error.and_then(|(_, status)| status),
        attempts,
        next_retry_at,
        ..RelayLinkStatus::new(RelayLinkState::Connecting)
    }
}

/// The rein-connect URL a signed-out computer would sign in to, when the
/// daemon knows one.
fn unsigned_connect_url(client: &ConnectClient) -> Option<String> {
    client.public_base_url().or_else(|| {
        rein_protocol::legacy::env_var("REIN_CONNECT_URL")
            .map(|url| url.trim_end_matches('/').to_owned())
            .filter(|url| !url.is_empty())
    })
}

/// Waits until the stored session differs from `current`: at each
/// credentials poll, or at once when this daemon saved a session itself.
async fn wait_for_session_change(
    client: &ConnectClient,
    dialer: &RelayDialer,
    current: Option<&Credentials>,
) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(CREDENTIALS_POLL) => {}
            () = dialer.session_saved.notified() => {}
        }
        client.reload_credentials();
        if client.credentials().as_ref() != current {
            return;
        }
    }
}

/// Dials once as `session`, retrying a stale token once, then serves the
/// socket.
///
/// A dial can finish after another process signed out or in. The socket is
/// attached only if the stored session is still the one it was dialled for;
/// otherwise it is dropped unused. Returns how the attempt ended and, when a
/// socket came up, for how long.
async fn connect_once(
    context: &RelayContext,
    dial: &dyn RelayDial,
    session: &SessionIdentity,
) -> (LinkEnd, Option<Duration>) {
    let client = &context.client;
    let socket = match dial.dial(client).await {
        Ok(socket) => socket,
        Err(DialFailure::Unauthorized) => {
            // The token was refused even though it looked fresh (a clock
            // skew, a rotated key): refresh it and dial once more.
            if let Err(failure) = dial.refresh(client).await {
                return (failure.into(), None);
            }
            match dial.dial(client).await {
                Ok(socket) => socket,
                Err(failure) => return (failure.into(), None),
            }
        }
        Err(failure) => return (failure.into(), None),
    };
    client.reload_credentials();
    let current = client
        .credentials()
        .map(|credentials| credentials.identity());
    if current.as_ref() != Some(session) {
        tracing::info!("the stored session changed during the dial; dropping that socket");
        return (
            if current.is_none() {
                LinkEnd::NotSignedIn
            } else {
                LinkEnd::CredentialsChanged
            },
            None,
        );
    }
    let started = tokio::time::Instant::now();
    let end = serve_socket(context, socket, session.clone()).await;
    (end, Some(started.elapsed()))
}

/// What the socket loop asks the writer to do besides forwarding frames.
enum WriterControl {
    /// Send a WebSocket ping and the relay's JSON ping.
    Ping,
    /// Send a close frame and stop.
    Close,
}

/// Owns the socket's write half.
///
/// Writes run here, apart from the loop that reads, so a write the relay is
/// not taking can never hold up the silence deadline or the credential
/// check. A write that cannot finish within [`SILENCE_LIMIT`] ends the task,
/// and so the socket. An alert's receipt fires only once its frame is
/// written; a frame left behind drops its receipt, so the alert stays held.
async fn run_writer(
    mut sink: impl futures::Sink<Message, Error = WsError> + Unpin,
    mut outbound: mpsc::Receiver<RelayFrame>,
    mut alerts: mpsc::Receiver<(RelayFrame, oneshot::Sender<()>)>,
    mut control: mpsc::Receiver<WriterControl>,
    binary: Arc<AtomicBool>,
) {
    let text = |frame: &RelayFrame| serde_json::to_string(frame).ok();
    // A data frame goes as a binary message once the relay has sent one,
    // which says it reads them (ADR-211); everything else stays JSON.
    let data = |frame: &RelayFrame| {
        if binary.load(Ordering::Relaxed)
            && let Some(bytes) = frame.encode_binary()
        {
            return Some(Message::Binary(bytes.into()));
        }
        text(frame).map(|body| Message::Text(body.into()))
    };
    loop {
        tokio::select! {
            biased;
            command = control.recv() => match command {
                Some(WriterControl::Ping) => {
                    let ping = RelayFrame {
                        conn_id: String::new(),
                        kind: RelayFrameKind::Ping,
                        payload: Vec::new(),
                    };
                    // A WebSocket ping draws a pong from any relay; the JSON
                    // ping is what an older relay counts as presence.
                    let Some(ping) = text(&ping) else { continue };
                    if !write(&mut sink, Message::Ping(Vec::new().into())).await
                        || !write(&mut sink, Message::Text(ping.into())).await
                    {
                        return;
                    }
                }
                Some(WriterControl::Close) | None => {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        sink.send(Message::Close(None)),
                    )
                    .await;
                    return;
                }
            },
            alert = alerts.recv() => {
                let Some((frame, written)) = alert else { return };
                let Some(body) = text(&frame) else { continue };
                if !write(&mut sink, Message::Text(body.into())).await {
                    return;
                }
                let _ = written.send(());
            }
            frame = outbound.recv() => {
                let Some(frame) = frame else { return };
                let Some(message) = data(&frame) else { continue };
                if !write(&mut sink, message).await {
                    return;
                }
            }
        }
    }
}

/// Serves one relay socket, authenticated as `session`, until it closes,
/// goes silent, its writes stall or the session changes.
async fn serve_socket(
    context: &RelayContext,
    socket: Box<dyn RelaySocket>,
    session: SessionIdentity,
) -> LinkEnd {
    let RelayContext {
        state,
        service,
        client,
        registry,
        dialer,
        wall_clock,
        jitter: _,
    } = context;
    tracing::info!(machine = ?client.machine_id(), "relay connected");
    let (mut sink, mut stream) = socket.split();
    // Say what this daemon understands before any guest exchange can start.
    // The relay then knows a chunked upload is admitted before its body is
    // sent, instead of guessing from how long the daemon takes to answer.
    let hello = RelayFrame {
        conn_id: String::new(),
        kind: RelayFrameKind::Hello,
        payload: serde_json::to_vec(&relay_hello()).unwrap_or_default(),
    };
    let Ok(hello) = serde_json::to_string(&hello) else {
        return LinkEnd::Failed(RelayLinkError::Closed, None);
    };
    if !write(&mut sink, Message::Text(hello.into())).await {
        return LinkEnd::Failed(RelayLinkError::Closed, None);
    }
    let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
    let (out_tx, out_rx) = mpsc::channel::<RelayFrame>(256);
    let (alerts_tx, alerts_rx) = mpsc::channel(64);
    let (control_tx, control_rx) = mpsc::channel(4);
    // Set by the first binary message from the relay: a relay that writes
    // them reads them too (ADR-211).
    let binary = Arc::new(AtomicBool::new(false));
    let mut writer = tokio::spawn(run_writer(
        sink,
        out_rx,
        alerts_rx,
        control_rx,
        Arc::clone(&binary),
    ));
    dialer.attach(DialerState {
        outbound: out_tx.clone(),
        connections: Arc::clone(&connections),
        alerts: alerts_tx,
        session: session.clone(),
    });
    dialer.set_status(RelayLinkStatus {
        connected_since: Some(chrono::Utc::now()),
        connect_url: Some(session.connect_url.clone()),
        ..RelayLinkStatus::new(RelayLinkState::Connected)
    });
    let start = tokio::time::Instant::now();
    let mut ping = tokio::time::interval_at(start + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut credentials = tokio::time::interval_at(start + CREDENTIALS_POLL, CREDENTIALS_POLL);
    credentials.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let silence = tokio::time::sleep_until(start + SILENCE_LIMIT);
    tokio::pin!(silence);
    // A wake from sleep pings at once and gives the relay a short deadline
    // (ADR-204); `woke_at` is set while that ping waits for any frame.
    let mut wake_check = tokio::time::interval_at(start + WAKE_CHECK, WAKE_CHECK);
    wake_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sleep_watch = SleepWatch::new(Arc::clone(wall_clock));
    let wake_deadline = tokio::time::sleep_until(start + WAKE_PROBE_DEADLINE);
    tokio::pin!(wake_deadline);
    let mut woke_at: Option<tokio::time::Instant> = None;
    // Track last inbound timestamp and reset `silence` lazily when it fires,
    // avoiding per-frame Tokio timer-wheel churn.
    let mut last_inbound = start;
    // Guest frames never run on this loop: each exchange is a task with its
    // own queue clone and a concurrency permit.
    let guests = GuestRelay::new(Arc::new(state.clone()), out_tx.clone());

    let end = loop {
        tokio::select! {
            _ = &mut writer => {
                break LinkEnd::Failed(RelayLinkError::Closed, None);
            }
            incoming = stream.next() => {
                // Any frame at all, control frames included, proves the relay
                // is alive.
                last_inbound = tokio::time::Instant::now();
                woke_at = None;
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let event: RelayServerEvent = match serde_json::from_str(&text) {
                            Ok(event) => event,
                            Err(error) => {
                                tracing::warn!(%error, "ignoring a malformed relay event");
                                continue;
                            }
                        };
                        if is_own_revocation(&event, &session) {
                            tracing::warn!("rein-connect revoked this computer; leaving the relay");
                            // Every token of a revoked device is dead, but only
                            // this device's: a newer sign-in is left alone.
                            client.mark_refused(&session, None);
                            break LinkEnd::SignedOut;
                        }
                        let event = match event {
                            RelayServerEvent::Snapshot { .. }
                            | RelayServerEvent::DevicePaired { .. }
                            | RelayServerEvent::DeviceRevoked { .. } => {
                                // Only the session the grants belong to may
                                // change them, for the whole change: a sign-in
                                // that committed meanwhile already dropped this
                                // account's devices (ADR-097).
                                let applied = registry.as_owner(&session, || {
                                    apply_device_event(service, registry, event);
                                });
                                if applied.is_none() {
                                    tracing::info!(
                                        "ignoring devices from a rein-connect session this computer left"
                                    );
                                } else if let Some(mcp) = state.mcp.sync() {
                                    // A machine joined, was approved or was
                                    // revoked: MCP sync looks at the account's
                                    // machines again now (ADR-136), rather than
                                    // at its next timed sync.
                                    mcp.devices_changed(&session.sync_session());
                                }
                                continue;
                            }
                            // Kept as this socket's session's: a notice
                            // from a session that is over (another account
                            // signed in meanwhile) changes nothing (ADR-135).
                            RelayServerEvent::SyncChanged {
                                kind,
                                seq,
                                library_sync,
                                revision,
                            } => {
                                // The vault follows its own switch (ADR-249).
                                if matches!(kind, rein_protocol::LibrarySyncKind::Vault) {
                                    state.vault.notice(library_sync, revision);
                                    continue;
                                }
                                sync_notice(
                                    &state.skills,
                                    state.mcp.sync().as_ref(),
                                    &session,
                                    kind,
                                    seq,
                                    library_sync,
                                    revision,
                                );
                                continue;
                            }
                            event => event,
                        };
                        if let Err(error) = handle_event(
                            event, state, service, client, registry, &connections, &out_tx, &guests,
                        )
                        .await
                        {
                            tracing::warn!(%error, "relay sent an event the daemon could not use");
                            break LinkEnd::Failed(RelayLinkError::Closed, None);
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        // A `data` frame in its binary form (ADR-211).
                        let frame = match RelayFrame::decode_binary(&bytes) {
                            Ok(frame) => frame,
                            Err(error) => {
                                tracing::warn!(error = error.as_str(), "ignoring a malformed binary relay frame");
                                continue;
                            }
                        };
                        binary.store(true, Ordering::Relaxed);
                        if let Err(error) = handle_event(
                            RelayServerEvent::Frame { frame },
                            state,
                            service,
                            client,
                            registry,
                            &connections,
                            &out_tx,
                            &guests,
                        )
                        .await
                        {
                            tracing::warn!(%error, "relay sent an event the daemon could not use");
                            break LinkEnd::Failed(RelayLinkError::Closed, None);
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let restart = frame
                            .as_ref()
                            .filter(|frame| u16::from(frame.code) == CLOSE_SERVICE_RESTART);
                        break match restart {
                            Some(frame) => LinkEnd::Restarting(restart_spread(&frame.reason)),
                            None => LinkEnd::Failed(RelayLinkError::Closed, None),
                        };
                    }
                    Some(Err(_)) | None => break LinkEnd::Failed(RelayLinkError::Closed, None),
                    // Pongs and pings: the WebSocket layer answers pings.
                    Some(Ok(_)) => {}
                }
            }
            _ = ping.tick() => {
                // A full control queue means the writer is already behind;
                // the silence and write deadlines decide, not this tick.
                let _ = control_tx.try_send(WriterControl::Ping);
            }
            _ = wake_check.tick() => {
                if sleep_watch.slept() && woke_at.is_none() {
                    // The socket may have died while the computer slept; a
                    // relay that answers keeps it.
                    tracing::info!("this computer woke from sleep; checking the relay link");
                    let now = tokio::time::Instant::now();
                    woke_at = Some(now);
                    let _ = control_tx.try_send(WriterControl::Ping);
                    wake_deadline.as_mut().reset(now + WAKE_PROBE_DEADLINE);
                }
            }
            () = &mut wake_deadline, if woke_at.is_some() => {
                tracing::warn!(
                    deadline = ?WAKE_PROBE_DEADLINE,
                    "the relay did not answer after this computer woke; reconnecting now"
                );
                break LinkEnd::Woke;
            }
            _ = credentials.tick() => {
                client.reload_credentials();
                match client.credentials() {
                    None => break LinkEnd::NotSignedIn,
                    Some(current) if current.identity() != session => {
                        break LinkEnd::CredentialsChanged;
                    }
                    Some(_) => {}
                }
            }
            _ = &mut silence => {
                let deadline = last_inbound + SILENCE_LIMIT;
                if tokio::time::Instant::now() < deadline {
                    silence.as_mut().reset(deadline);
                    continue;
                }
                tracing::warn!(
                    limit = ?SILENCE_LIMIT,
                    "the relay went silent; dropping the socket and reconnecting"
                );
                break LinkEnd::Failed(RelayLinkError::Silent, None);
            }
        }
    };
    dialer.detach(&connections);
    if matches!(
        end,
        LinkEnd::NotSignedIn | LinkEnd::CredentialsChanged | LinkEnd::SignedOut
    ) && !writer.is_finished()
    {
        // Leaving on purpose: say so instead of letting the relay time out.
        let _ = control_tx.try_send(WriterControl::Close);
        if tokio::time::timeout(Duration::from_secs(2), &mut writer)
            .await
            .is_err()
        {
            writer.abort();
        }
    } else {
        writer.abort();
    }
    end
}

/// Whether `event` revokes the device this socket is authenticated as.
///
/// rein-connect tells a daemon's own socket when a device is revoked. For any
/// other device that is a paired device leaving; for this daemon's own device
/// it means the session is gone, and the socket must not stay up as if it
/// were still signed in.
fn is_own_revocation(event: &RelayServerEvent, session: &SessionIdentity) -> bool {
    matches!(
        event,
        RelayServerEvent::DeviceRevoked { device_id, .. } if *device_id == session.device_id
    )
}

/// Writes one message, giving up when the relay stops taking bytes.
///
/// A dead peer can leave a write pending until TCP gives up minutes later;
/// bounding it by the silence limit keeps the loop's own deadline honest.
async fn write<S>(sink: &mut S, message: Message) -> bool
where
    S: futures::Sink<Message, Error = WsError> + Unpin,
{
    matches!(
        tokio::time::timeout(SILENCE_LIMIT, sink.send(message)).await,
        Ok(Ok(()))
    )
}

#[allow(clippy::too_many_arguments)]
async fn handle_event(
    event: RelayServerEvent,
    state: &AppState,
    service: &Arc<SecureService>,
    client: &Arc<ConnectClient>,
    registry: &Arc<DeviceRegistry>,
    connections: &Connections,
    out_tx: &mpsc::Sender<RelayFrame>,
    guests: &GuestRelay,
) -> anyhow::Result<()> {
    match event {
        RelayServerEvent::Frame { frame } => match frame.kind {
            RelayFrameKind::Open => {
                let open: RelayOpen = serde_json::from_slice(&frame.payload)
                    .map_err(|_| anyhow::anyhow!("relay open payload is not RelayOpen JSON"))?;
                if Some(open.machine_id.as_str()) != client.machine_id().as_deref() {
                    tracing::warn!(
                        machine = %open.machine_id,
                        "relay opened a session for a machine this daemon does not own"
                    );
                    return Ok(());
                }
                let (in_tx, in_rx) = mpsc::channel::<RelayInbound>(256);
                connections
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(frame.conn_id.clone(), in_tx);
                // The relay's device id is a claim. The session's identity is
                // the Noise key authenticated by the handshake; a disagreeing
                // claim is discarded by the registry check.
                let origin = SessionOrigin::relay(open.device_id, None);
                let link = RelayLink {
                    conn_id: frame.conn_id,
                    inbound: in_rx,
                    outbound: out_tx.clone(),
                    connections: Arc::clone(connections),
                };
                let service = Arc::clone(service);
                let state = state.clone();
                match open.service {
                    RelayService::Secure => {
                        tokio::spawn(async move {
                            serve_secure_link(service, Box::new(link), state, origin).await;
                        });
                    }
                    RelayService::SecureMcp => {
                        // Peer-only: `serve_secure_mcp` resolves the caller's
                        // machine from the device registry and refuses a user
                        // device key before any tunnel frame is read.
                        let mcp = Arc::clone(&state.mcp);
                        tokio::spawn(async move {
                            mcp.serve_secure_mcp(service, Box::new(link)).await;
                        });
                    }
                }
            }
            RelayFrameKind::Data => {
                let sender = connections
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&frame.conn_id)
                    .cloned();
                // Never wait here: this loop also routes every other
                // session, the pings and the silence deadline. A session too
                // slow to keep up loses this packet. The next record fails
                // authentication and the session can resume on a new path.
                if let Some(sender) = sender {
                    match sender.try_send(RelayInbound::Data(frame.payload)) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            tracing::debug!(conn = %frame.conn_id, "relay session queue full; dropped a packet");
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            tracing::debug!(conn = %frame.conn_id, "relay session already closed");
                        }
                    }
                }
            }
            RelayFrameKind::Close => {
                connections
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&frame.conn_id);
            }
            RelayFrameKind::GuestHttp
            | RelayFrameKind::GuestHttpChunk
            | RelayFrameKind::Activity
            | RelayFrameKind::GuestHttpCancel
            | RelayFrameKind::Ping => {
                handle_unblocked_frame(&frame, guests);
            }
            // A daemon only sends these: a relayed admission or hello
            // addressed back to the daemon has nothing to act on.
            RelayFrameKind::GuestHttpAdmit | RelayFrameKind::Hello => {}
        },
        event @ (RelayServerEvent::Snapshot { .. }
        | RelayServerEvent::DevicePaired { .. }
        | RelayServerEvent::DeviceRevoked { .. }) => apply_device_event(service, registry, event),
        // Handled in the socket loop, which knows the session it came over
        // ([`sync_notice`]).
        RelayServerEvent::SyncChanged { .. } => {}
        RelayServerEvent::MachineRenamed { renamed } => {
            // A device renamed this computer through rein-connect (ADR-141).
            // Another machine's new name reaches the peers with the next
            // machine read.
            if Some(renamed.machine_id.as_str()) == client.machine_id().as_deref() {
                state.computer_names.relay_name(&renamed.name);
            } else {
                registry.topology().notify_one();
            }
        }
        RelayServerEvent::Presence { presence } => {
            registry.topology().notify_one();
            tracing::debug!(
                machine = %presence.machine_id,
                online = presence.online,
                "relay presence update"
            );
        }
        RelayServerEvent::Error { conn_id, error } => {
            tracing::warn!(
                conn = ?conn_id,
                code = %error.code,
                message = %error.message,
                "relay reported an error"
            );
            // Only an error that names a session and says it is over ends it
            // (see [`TERMINAL_RELAY_ERRORS`]); backpressure and other advisory
            // codes leave it running. A dialled peer session sees the error as
            // a rejected path, so the multipath engine settles the attempt.
            if let Some(conn_id) = conn_id
                && ends_session(&error.code)
            {
                let sender = connections
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&conn_id);
                if let Some(sender) = sender {
                    // Removing the entry ends the session even when its queue
                    // is full; the error, when it fits, says why.
                    let _ = sender.try_send(RelayInbound::Error(format!(
                        "{}: {}",
                        error.code, error.message
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Another machine changed something the account syncs (ADR-135): pull it
/// now rather than on the next timer. Runs on its own task, so the socket
/// loop never waits on the registry. A notice that the account's sync
/// switch moved is remembered at once, unless one with a newer revision
/// already was: off, nothing is built or sent from then on. MCP servers
/// follow the same notices (ADR-136).
fn sync_notice(
    skills: &Arc<rein_skills::SkillsService>,
    mcp: Option<&Arc<rein_mcp::sync::McpSync>>,
    session: &SessionIdentity,
    kind: rein_protocol::LibrarySyncKind,
    seq: Option<String>,
    library_sync: Option<bool>,
    revision: Option<i64>,
) {
    match kind {
        rein_protocol::LibrarySyncKind::Skills if library_sync.is_some() => {
            skills.library_sync_changed(
                &session.sync_session(),
                library_sync == Some(true),
                revision,
            );
        }
        rein_protocol::LibrarySyncKind::Mcp if library_sync.is_some() => {
            if let Some(mcp) = mcp {
                mcp.library_sync_changed(
                    &session.sync_session(),
                    library_sync == Some(true),
                    revision,
                );
            }
        }
        rein_protocol::LibrarySyncKind::Skills => {
            let skills = Arc::clone(skills);
            let session = session.sync_session();
            tokio::spawn(async move { skills.remote_changed(&session, seq.as_deref()).await });
        }
        rein_protocol::LibrarySyncKind::Mcp => {
            if let Some(mcp) = mcp {
                let mcp = Arc::clone(mcp);
                let session = session.sync_session();
                tokio::spawn(async move { mcp.remote_changed(&session, seq.as_deref()).await });
            }
        }
        // The socket loop hands vault notices to the vault task before this
        // (ADR-249).
        rein_protocol::LibrarySyncKind::Vault => {}
    }
}

/// Applies a change to the devices that may reach this machine: a snapshot,
/// a pairing or a revocation. The socket loop runs it only while its session
/// owns the connect grants ([`DeviceRegistry::as_owner`]).
fn apply_device_event(service: &SecureService, registry: &DeviceRegistry, event: RelayServerEvent) {
    match event {
        RelayServerEvent::Snapshot { devices, .. } => {
            apply_snapshot(service, registry, &devices);
        }
        RelayServerEvent::DevicePaired { device, .. } if device.revoked_at.is_none() => {
            register_device(service, registry, &device);
        }
        RelayServerEvent::DeviceRevoked { device_id, .. }
        | RelayServerEvent::DevicePaired {
            device: ConnectDevice { id: device_id, .. },
            ..
        } => {
            let before = registry.grants_before(registry.key_for_device(&device_id));
            let (key, persisted) = registry.remove(&device_id);
            if key.is_some() {
                super::settle_grants(service, registry, before);
                tracing::info!(device = %device_id, "revoked a paired device");
            }
            if let Err(error) = persisted {
                tracing::warn!(device = %device_id, %error, "the device revocation could not be saved");
            }
        }
        _ => return,
    }
    registry.topology().notify_one();
}

/// Handles the relay frames that must never wait on the relay loop's own queue.
///
/// `handle_event` routes every guest frame and every echoed ping here; the
/// tests below feed real wire frames through the same function.
fn handle_unblocked_frame(frame: &RelayFrame, guests: &GuestRelay) {
    match frame.kind {
        RelayFrameKind::GuestHttp => guests.dispatch(frame),
        RelayFrameKind::GuestHttpChunk => guests.dispatch_chunk(frame),
        RelayFrameKind::GuestHttpCancel => guests.dispatch_cancel(frame),
        RelayFrameKind::Ping => {
            // The relay echoes the daemon's ping; use the quiet moment to
            // drop uploads a browser abandoned.
            guests.expire();
        }
        _ => {}
    }
}

/// Maps the wire method to the guest surface's method.
fn guest_method(method: &str) -> crate::guest::Method {
    if method.eq_ignore_ascii_case("post") {
        crate::guest::Method::Post
    } else {
        crate::guest::Method::Get
    }
}

/// Rebuilds the forwarded request headers for the guest surface.
fn guest_headers(request: &rein_protocol::GuestHttpRequest) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    for (name, value) in &request.headers {
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::try_from(name.as_str()),
            axum::http::HeaderValue::try_from(value.as_str()),
        ) {
            headers.insert(name, value);
        }
    }
    headers
}

/// Makes a connect snapshot authoritative for connect-managed devices.
///
/// A snapshot is the full list of devices paired with this machine, so any
/// connect-managed key missing from it was revoked while the daemon was
/// offline: it leaves the registry, the transport allowlist and every live
/// session. Direct pairings and peer daemons are not connect's to revoke.
pub fn apply_snapshot(
    service: &SecureService,
    registry: &DeviceRegistry,
    devices: &[ConnectDevice],
) {
    let entries: Vec<ConnectEntry> = devices.iter().filter_map(connect_entry).collect();
    let mut touched = registry.connect_client_keys();
    touched.extend(entries.iter().map(|entry| entry.key));
    touched.sort_unstable();
    touched.dedup();
    let before = registry.grants_before(touched);
    let (removed, persisted) = registry.reconcile_connect(&entries);
    if let Err(error) = persisted {
        tracing::warn!(%error, "the connect snapshot could not be persisted");
    }
    // A snapshot is authoritative for scopes, never for admission: a pending
    // device stays off the allowlist until the host confirms it. A key that
    // lost a grant keeps its sessions only while what is left still allows
    // everything it could do.
    super::settle_grants(service, registry, before);
    let daemon_key = service.public_identity().noise_public;
    for device in devices {
        let Some(entry) = connect_entry(device) else {
            continue;
        };
        if registry.is_pending(&entry.key) {
            // Rebuild the host's confirmation card after a restart: the key is
            // persisted but the in-memory SAS list is not.
            registry.note_confirmation(&entry.device_id, &device.name, &entry.key, &daemon_key);
        }
    }
    for key in removed {
        tracing::info!(key = %hex::encode(key), "revoked a device missing from the connect snapshot");
    }
}

/// What this daemon tells the relay it understands.
///
/// `account_links`: it admits a device the relay marks `account_trusted`
/// without a code (ADR-097). A relay vouches for the account's devices to a
/// machine only after its daemon said so.
fn relay_hello() -> rein_protocol::RelayHello {
    rein_protocol::RelayHello {
        features: vec![
            rein_protocol::RELAY_FEATURE_GUEST_ADMISSION.to_owned(),
            rein_protocol::RELAY_FEATURE_ACCOUNT_LINKS.to_owned(),
        ],
    }
}

/// Parses a connect device into a registry entry, skipping malformed keys.
fn connect_entry(device: &ConnectDevice) -> Option<ConnectEntry> {
    if device.revoked_at.is_some() {
        return None;
    }
    let encoded = device.noise_static_public_key.as_deref()?;
    let Some(key) = decode_key(encoded) else {
        tracing::warn!(device = %device.id, "paired device has a malformed Noise key");
        return None;
    };
    Some(ConnectEntry {
        device_id: device.id.clone(),
        key,
        scopes: device.scopes.clone(),
        account_trusted: device.account_trusted,
        // Only an account link lapses; a pairing stays until it is revoked.
        expires_at: device
            .account_trusted
            .then_some(device.link_expires_at)
            .flatten(),
    })
}

/// Records a newly paired device from the relay.
///
/// A device rein-connect vouches for through the account (ADR-097: it is
/// signed in to the same account as this computer) is admitted at once. The
/// account, and the relay that holds it, are the trust root for it.
///
/// Any other key is a pairing: it is stored but *not* admitted. A relay that
/// substituted a device key must not receive the scopes before a person
/// compares the short authentication string and confirms the pairing on the
/// host, and the phone shows the same code. Only
/// [`DeviceRegistry::decide_pending`] may promote it. That holds for a key
/// the account had already vouched for, too: a claimed code is confirmed on
/// both screens. A key the host confirmed before stays admitted.
fn register_device(service: &SecureService, registry: &DeviceRegistry, device: &ConnectDevice) {
    let Some(entry) = connect_entry(device) else {
        return;
    };
    let before = registry.grants_before(
        std::iter::once(entry.key).chain(
            registry
                .key_for_device(&entry.device_id)
                .filter(|key| *key != entry.key),
        ),
    );
    let written = if entry.account_trusted {
        registry.insert_account(
            entry.device_id.clone(),
            entry.key,
            entry.scopes,
            entry.expires_at,
        )
    } else {
        registry.provision_scoped(entry.device_id.clone(), entry.key, entry.scopes)
    };
    if let Err(error) = written {
        // Not recorded, so neither confirmed nor admitted; the next snapshot
        // retries the write.
        tracing::warn!(device = %device.name, %error, "could not record a relay device");
        return;
    }
    super::settle_grants(service, registry, before);
    if entry.account_trusted {
        tracing::info!(device = %device.name, "a device signed in to this account can reach this computer");
        return;
    }
    if !registry.is_pending(&entry.key) {
        return;
    }
    let daemon_key = service.public_identity().noise_public;
    registry.note_confirmation(&entry.device_id, &device.name, &entry.key, &daemon_key);
    tracing::info!(
        device = %device.name,
        sas = %rein_transport::pairing::short_auth_string(&entry.key, &daemon_key),
        "new device paired: waiting for the host to confirm the code"
    );
}

fn decode_key(value: &str) -> Option<[u8; KEY_LEN]> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value.trim())
        .ok()?;
    bytes.as_slice().try_into().ok()
}

/// One relay connection's view as a transport [`Link`].
struct RelayLink {
    conn_id: String,
    inbound: mpsc::Receiver<RelayInbound>,
    outbound: mpsc::Sender<RelayFrame>,
    connections: Connections,
}

#[async_trait]
impl Link for RelayLink {
    fn is_relay(&self) -> bool {
        true
    }

    async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
        self.outbound
            .send(RelayFrame::data(self.conn_id.clone(), packet))
            .await
            .map_err(|_| LinkError::Closed)
    }

    async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        match self.inbound.recv().await {
            Some(RelayInbound::Data(packet)) => Ok(Some(packet)),
            Some(RelayInbound::Error(message)) => {
                tracing::debug!(conn = %self.conn_id, %message, "relay rejected a session");
                Ok(None)
            }
            None => Ok(None),
        }
    }
}

impl Drop for RelayLink {
    fn drop(&mut self) {
        self.connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.conn_id);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use rein_protocol::PairScope;

    /// A guest surface with no daemon behind it.
    struct FakeSurface {
        refuse: bool,
        body: Vec<u8>,
        exchanges: Arc<AtomicUsize>,
        /// When set, the link check waits for it, so a test can fill an
        /// upload's pre-authorization buffer.
        check_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        check_arrived: tokio::sync::Notify,
        /// How many link checks have started.
        checks_started: Arc<AtomicUsize>,
    }

    impl FakeSurface {
        fn new(body: Vec<u8>) -> Arc<Self> {
            Arc::new(Self {
                refuse: false,
                body,
                exchanges: Arc::new(AtomicUsize::new(0)),
                check_gate: Mutex::new(None),
                check_arrived: tokio::sync::Notify::new(),
                checks_started: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn refusing() -> Arc<Self> {
            Arc::new(Self {
                refuse: true,
                body: Vec::new(),
                exchanges: Arc::new(AtomicUsize::new(0)),
                check_gate: Mutex::new(None),
                check_arrived: tokio::sync::Notify::new(),
                checks_started: Arc::new(AtomicUsize::new(0)),
            })
        }

        /// An allowed surface whose check waits at `gate`.
        fn allowing_at(gate: Arc<tokio::sync::Notify>) -> Arc<Self> {
            let surface = Self::new(b"ok".to_vec());
            *surface
                .check_gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate);
            surface
        }

        /// An unauthorized surface whose check waits at `gate`.
        fn refusing_at(gate: Arc<tokio::sync::Notify>) -> Arc<Self> {
            let surface = Self::refusing();
            *surface
                .check_gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate);
            surface
        }
    }

    #[async_trait]
    impl GuestSurface for FakeSurface {
        async fn check_submission(
            &self,
            _input: &crate::guest::GuestHttpInput,
        ) -> Result<(), crate::guest::GuestHttpOutput> {
            self.checks_started.fetch_add(1, Ordering::SeqCst);
            let gate = self
                .check_gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(gate) = gate {
                self.check_arrived.notify_one();
                gate.notified().await;
            }
            if self.refuse {
                Err(crate::guest::GuestHttpOutput::text(410, "gone"))
            } else {
                Ok(())
            }
        }

        async fn exchange(
            &self,
            input: crate::guest::GuestHttpInput,
        ) -> crate::guest::GuestHttpOutput {
            self.exchanges.fetch_add(1, Ordering::SeqCst);
            let body = if self.body.is_empty() {
                input.body
            } else {
                self.body.clone()
            };
            crate::guest::GuestHttpOutput {
                status: 200,
                content_type: "application/octet-stream",
                body: body.clone(),
                set_cookie: None,
                headers: vec![("content-length".to_owned(), body.len().to_string())],
            }
        }
    }

    fn guest_frame(request_id: &str, chunked: bool) -> RelayFrame {
        let request = rein_protocol::GuestHttpRequest {
            request_id: request_id.to_owned(),
            method: "POST".to_owned(),
            path: "/guest/tok/messages".to_owned(),
            public_prefix: Some("/guest/m/tok".to_owned()),
            chunked,
            headers: vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("origin".to_owned(), "https://relay.test".to_owned()),
                ("host".to_owned(), "relay.test".to_owned()),
            ],
            body: Vec::new(),
        };
        RelayFrame {
            conn_id: format!("guest-{request_id}"),
            kind: RelayFrameKind::GuestHttp,
            payload: serde_json::to_vec(&request).expect("request json"),
        }
    }

    fn chunk_frame(request_id: &str, seq: u64, last: bool, body: Vec<u8>) -> RelayFrame {
        let chunk = rein_protocol::GuestHttpChunk {
            request_id: request_id.to_owned(),
            seq,
            last,
            body,
        };
        RelayFrame {
            conn_id: format!("guest-{request_id}"),
            kind: RelayFrameKind::GuestHttpChunk,
            payload: serde_json::to_vec(&chunk).expect("chunk json"),
        }
    }

    fn ping_frame() -> RelayFrame {
        RelayFrame {
            conn_id: String::new(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        }
    }

    fn cancel_frame(request_id: &str) -> RelayFrame {
        let cancel = rein_protocol::GuestHttpAdmission {
            request_id: request_id.to_owned(),
        };
        RelayFrame {
            conn_id: format!("guest-{request_id}"),
            kind: RelayFrameKind::GuestHttpCancel,
            payload: serde_json::to_vec(&cancel).expect("cancel json"),
        }
    }

    /// Waits for a non-chunk guest answer frame.
    async fn next_answer(rx: &mut mpsc::Receiver<RelayFrame>) -> RelayFrame {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = rx.recv().await.expect("relay queue open");
                if frame.kind == RelayFrameKind::GuestHttp {
                    return frame;
                }
            }
        })
        .await
        .expect("a guest answer in time")
    }

    fn get_frame(request_id: &str, path: &str) -> RelayFrame {
        let request = rein_protocol::GuestHttpRequest {
            request_id: request_id.to_owned(),
            method: "GET".to_owned(),
            path: path.to_owned(),
            public_prefix: None,
            chunked: false,
            headers: Vec::new(),
            body: Vec::new(),
        };
        RelayFrame {
            conn_id: format!("guest-{request_id}"),
            kind: RelayFrameKind::GuestHttp,
            payload: serde_json::to_vec(&request).expect("request json"),
        }
    }

    /// Waits for one frame of any kind.
    async fn next_frame(rx: &mut mpsc::Receiver<RelayFrame>) -> RelayFrame {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("a guest frame in time")
            .expect("relay queue open")
    }

    #[tokio::test]
    async fn a_chunked_guest_body_is_answered_in_order_and_off_the_queue() {
        let surface = FakeSurface::new(Vec::new());
        let exchanges = Arc::clone(&surface.exchanges);
        let (tx, mut rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);

        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        handle_unblocked_frame(&chunk_frame("g1", 0, false, b"{\"text\":".to_vec()), &relay);
        handle_unblocked_frame(&chunk_frame("g1", 1, true, b"\"hi\"}".to_vec()), &relay);

        let answer = next_answer(&mut rx).await;
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 200);
        assert_eq!(exchanges.load(Ordering::SeqCst), 1);
        assert_eq!(
            response.body, b"{\"text\":\"hi\"}",
            "the chunks were not reassembled in order"
        );
    }

    #[tokio::test]
    async fn an_out_of_order_body_is_dropped_without_running_the_turn() {
        let surface = FakeSurface::new(b"ok".to_vec());
        let exchanges = Arc::clone(&surface.exchanges);
        let (tx, _rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);

        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        handle_unblocked_frame(&chunk_frame("g1", 1, true, b"\"hi\"}".to_vec()), &relay);
        handle_unblocked_frame(&chunk_frame("g1", 0, false, b"{\"text\":".to_vec()), &relay);
        // The missing first chunk never arrives.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);
        assert!(relay.lock().pending.is_empty());
        assert!(relay.lock().rejected.contains_key("g1"));
    }

    #[tokio::test]
    async fn a_body_over_the_exchange_cap_is_refused() {
        let surface = FakeSurface::new(b"ok".to_vec());
        let exchanges = Arc::clone(&surface.exchanges);
        let (tx, mut rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);

        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        handle_unblocked_frame(
            &chunk_frame(
                "g1",
                0,
                true,
                vec![b'x'; rein_protocol::GUEST_MAX_EXCHANGE_BYTES + 1],
            ),
            &relay,
        );

        let answer = next_answer(&mut rx).await;
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 413);
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);
        // Later chunks for the refused request are ignored.
        handle_unblocked_frame(&chunk_frame("g1", 1, true, b"x".to_vec()), &relay);
        assert!(!relay.lock().pending.contains_key("g1"));
    }

    #[tokio::test]
    async fn a_rejected_upload_never_reaches_the_surface() {
        let surface = FakeSurface::refusing();
        let exchanges = Arc::clone(&surface.exchanges);
        let (tx, mut rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);

        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        handle_unblocked_frame(&chunk_frame("g1", 0, true, b"{}".to_vec()), &relay);

        let answer = next_answer(&mut rx).await;
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 410);
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);
        // Late chunks are dropped, and the marker is trimmed by age.
        handle_unblocked_frame(&chunk_frame("g1", 1, false, b"x".to_vec()), &relay);
        {
            let mut state = relay.lock();
            let old = std::time::Instant::now() - GUEST_UPLOAD_TIMEOUT - Duration::from_secs(1);
            state.rejected.insert("g1".to_owned(), old);
        }
        handle_unblocked_frame(&ping_frame(), &relay);
        assert!(!relay.lock().rejected.contains_key("g1"));
    }

    #[tokio::test]
    async fn an_unauthorized_upload_is_refused_before_its_body_is_read() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let surface = FakeSurface::refusing_at(Arc::clone(&gate));
        let exchanges = Arc::clone(&surface.exchanges);
        let arrived = {
            // The surface announces when the check is running.
            let surface = Arc::clone(&surface);
            async move { surface.check_arrived.notified().await }
        };
        let (tx, mut rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);
        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        arrived.await;

        // Fill up to the pre-authorization bound; not one byte more may be kept
        // while the link is still unproven.
        let chunk = vec![b'x'; rein_protocol::GUEST_CHUNK_BYTES];
        let mut seq = 0;
        for _ in 0..(GUEST_PREAUTH_BYTES / rein_protocol::GUEST_CHUNK_BYTES) {
            handle_unblocked_frame(&chunk_frame("g1", seq, false, chunk.clone()), &relay);
            seq += 1;
        }
        assert!(
            relay
                .lock()
                .pending
                .get("g1")
                .is_some_and(|pending| pending.body.len() <= GUEST_PREAUTH_BYTES),
            "the pre-authorization buffer exceeded its bound"
        );
        // One chunk past the bound is refused and the buffer is released.
        handle_unblocked_frame(&chunk_frame("g1", seq, false, chunk), &relay);
        let answer = next_answer(&mut rx).await;
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 413);
        assert!(!relay.lock().pending.contains_key("g1"));

        // The check finishes, but the surface never sees the body.
        gate.notify_waiters();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn uploads_past_the_cap_are_refused_instead_of_buffered() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let surface = FakeSurface::refusing_at(Arc::clone(&gate));
        let (tx, mut rx) = mpsc::channel(16);
        let relay = GuestRelay::new(surface, tx);
        for index in 0..GUEST_EXCHANGE_CONCURRENCY {
            handle_unblocked_frame(&guest_frame(&format!("g{index}"), true), &relay);
        }
        // Every buffer slot is taken by a check in flight.
        handle_unblocked_frame(&guest_frame("over", true), &relay);
        assert!(
            relay.lock().pending.len() <= GUEST_EXCHANGE_CONCURRENCY,
            "an upload past the cap was buffered"
        );
        let answer = next_answer(&mut rx).await;
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 503);
        assert!(!relay.lock().pending.contains_key("over"));
        gate.notify_waiters();
    }

    #[tokio::test]
    async fn an_authorized_upload_holds_its_slot_before_the_admission_is_queued() {
        let surface = FakeSurface::new(b"ok".to_vec());
        let (tx, mut rx) = mpsc::channel(1);
        let relay = GuestRelay::new(surface, tx.clone());

        // Fill the outbound queue, so the go-ahead cannot be queued yet. The
        // check itself answers immediately, which leaves the task held exactly
        // between committing the admitted state and sending the go-ahead.
        tx.send(RelayFrame {
            conn_id: "existing".to_owned(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        })
        .await
        .expect("fill queue");
        handle_unblocked_frame(&guest_frame("g1", true), &relay);

        // The admitted state is committed before the go-ahead is attempted:
        // the check is over and the upload slot is already stored on the row
        // while the queue is still full. Waiting for the state transition, not
        // for a duration, makes that ordering the assertion.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let ready = {
                    let state = relay.lock();
                    state
                        .pending
                        .get("g1")
                        .is_some_and(|pending| !pending.checking)
                };
                if ready {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the admission was never prepared");
        {
            let state = relay.lock();
            let pending = state.pending.get("g1").expect("the admitted upload");
            assert!(!pending.checking, "the link check was still running");
            assert!(
                pending.permit.is_some(),
                "the admission was queued before its upload slot was held"
            );
            assert!(pending.body.is_empty(), "the body arrived unasked");
        }

        // Draining the queue releases the go-ahead the state above preceded.
        assert_eq!(next_frame(&mut rx).await.kind, RelayFrameKind::Ping);
        let admission = next_frame(&mut rx).await;
        assert_eq!(admission.kind, RelayFrameKind::GuestHttpAdmit);
        let admission: rein_protocol::GuestHttpAdmission =
            serde_json::from_slice(&admission.payload).expect("admission json");
        assert_eq!(admission.request_id, "g1");
        // No body is needed to learn that this upload is allowed.
        assert!(
            relay
                .lock()
                .pending
                .get("g1")
                .is_some_and(|pending| pending.body.is_empty()),
            "the surface ran before the body finished"
        );
    }

    #[tokio::test]
    async fn a_refused_upload_is_answered_without_an_admission() {
        let surface = FakeSurface::refusing();
        let exchanges = Arc::clone(&surface.exchanges);
        let (tx, mut rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);

        // The request alone is enough to refuse: no byte of the body is read.
        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        let answer = next_frame(&mut rx).await;
        assert_ne!(
            answer.kind,
            RelayFrameKind::GuestHttpAdmit,
            "a refused upload was admitted"
        );
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 410);
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);
        assert!(!relay.lock().pending.contains_key("g1"));
    }

    #[tokio::test]
    async fn a_refusal_frees_its_upload_slot_before_it_is_queued() {
        // The check refuses while the outbound queue is full, so the answer
        // waits for room. The upload slot it held must already be back: the
        // refusal needs no slot, and another upload may be admitted meanwhile.
        let surface = FakeSurface::refusing();
        let (tx, mut rx) = mpsc::channel(1);
        let mut relay = GuestRelay::new(surface, tx.clone());
        relay.uploads = Arc::new(tokio::sync::Semaphore::new(1));
        tx.send(RelayFrame {
            conn_id: "existing".to_owned(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        })
        .await
        .expect("fill queue");

        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        // Waiting for the row to leave and the slot to return is the same
        // state the answer is queued from, so no duration is assumed.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let freed =
                    relay.lock().pending.is_empty() && relay.uploads.available_permits() == 1;
                if freed {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a refused upload kept its slot until the answer could be queued");
        assert_eq!(
            relay.uploads.available_permits(),
            1,
            "a refused upload still held its slot while its answer waited"
        );

        // A cancel for the refused request finds nothing to release, and the
        // slot stays free.
        handle_unblocked_frame(&cancel_frame("g1"), &relay);
        assert_eq!(relay.uploads.available_permits(), 1);

        // The refusal itself still arrives once the queue drains.
        assert_eq!(next_frame(&mut rx).await.kind, RelayFrameKind::Ping);
        let answer = next_answer(&mut rx).await;
        let response: rein_protocol::GuestHttpResponse =
            serde_json::from_slice(&answer.payload).expect("answer json");
        assert_eq!(response.status, 410);
    }

    /// Waits until the fake surface has started `count` exchanges.
    async fn wait_for_exchanges(exchanges: &AtomicUsize, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while exchanges.load(Ordering::SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the exchange never reached the surface");
    }

    #[tokio::test]
    async fn an_admitted_post_keeps_its_work_slot_until_its_last_frame_is_queued() {
        // One work permit and room for one queued frame: the admitted POST
        // answers with a header and two chunks. Its work slot must stay held
        // through the final chunk, not merely the header, or a second exchange
        // could overtake the answer it was admitted for.
        let surface = FakeSurface::new(vec![b'a'; rein_protocol::GUEST_CHUNK_BYTES * 2]);
        let exchanges = Arc::clone(&surface.exchanges);
        let (tx, mut rx) = mpsc::channel(1);
        let mut relay = GuestRelay::new(surface, tx.clone());
        relay.permits = Arc::new(tokio::sync::Semaphore::new(1));

        // The upload is admitted, then its body finishes in one chunk.
        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        let admission = next_frame(&mut rx).await;
        assert_eq!(admission.kind, RelayFrameKind::GuestHttpAdmit);
        handle_unblocked_frame(&chunk_frame("g1", 0, true, b"{}".to_vec()), &relay);
        wait_for_exchanges(&exchanges, 1).await;

        // A state read on another link waits for the work slot.
        handle_unblocked_frame(&get_frame("g2", "/guest/tok/blob/two"), &relay);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            exchanges.load(Ordering::SeqCst),
            1,
            "a second exchange ran while the first still held buffered frames"
        );

        // The header alone frees a queue slot; the work slot must still be
        // held until both body chunks have been queued.
        let header = rx.recv().await.expect("queue open");
        assert_eq!(header.kind, RelayFrameKind::GuestHttp);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            exchanges.load(Ordering::SeqCst),
            1,
            "the permit was released once only the header was queued"
        );

        // Drain the queue: the first answer finishes and gives up its permit,
        // then the second exchange runs.
        tokio::time::timeout(Duration::from_secs(5), async {
            while exchanges.load(Ordering::SeqCst) < 2 {
                let _ = rx.recv().await.expect("queue open");
            }
        })
        .await
        .expect("the held permit was never released after the final frame");
    }

    #[tokio::test]
    async fn a_finished_upload_keeps_its_slot_until_a_work_permit_is_held() {
        // Every work permit is busy with other exchanges. A completed upload
        // must keep its upload slot while it waits, or bodies waiting for work
        // would pile up past the upload cap uncounted.
        let surface = FakeSurface::new(b"ok".to_vec());
        let (tx, mut rx) = mpsc::channel(32);
        let relay = GuestRelay::new(surface, tx);
        let busy = relay
            .permits
            .clone()
            .acquire_many_owned(GUEST_EXCHANGE_CONCURRENCY as u32)
            .await
            .expect("hold every work permit");

        for index in 0..GUEST_UPLOAD_CONCURRENCY {
            let id = format!("up{index}");
            handle_unblocked_frame(&guest_frame(&id, true), &relay);
            assert_eq!(
                next_frame(&mut rx).await.kind,
                RelayFrameKind::GuestHttpAdmit
            );
            handle_unblocked_frame(&chunk_frame(&id, 0, true, b"{}".to_vec()), &relay);
            assert!(
                !relay.lock().pending.contains_key(&id),
                "a complete body was left in the pending map"
            );
            assert_eq!(
                relay.uploads.available_permits(),
                GUEST_UPLOAD_CONCURRENCY - 1 - index,
                "a completed body freed its upload slot before its exchange held a work permit"
            );
        }

        // Both completed bodies are waiting for work, so a third upload must
        // not be admitted (or buffered) past the upload cap.
        handle_unblocked_frame(&guest_frame("over", true), &relay);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "an upload was admitted while the completed bodies still waited"
        );
        assert_eq!(relay.uploads.available_permits(), 0);
        assert_eq!(
            relay.lock().pending.len(),
            1,
            "more than the waiting upload"
        );

        // Once the work is free, the two bodies run and the third is admitted.
        drop(busy);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = rx.recv().await.expect("queue open");
                if frame.kind != RelayFrameKind::GuestHttpAdmit {
                    continue;
                }
                let admission: rein_protocol::GuestHttpAdmission =
                    serde_json::from_slice(&frame.payload).expect("admission json");
                if admission.request_id == "over" {
                    return;
                }
            }
        })
        .await
        .expect("the third upload was never admitted after the work freed up");
    }

    #[tokio::test]
    async fn a_cancelled_admission_releases_its_upload_slot_at_once() {
        // Connect timed out waiting for this admission and will never send a
        // body. The daemon must free the slot on the cancel, not pin it until
        // the idle timeout, so the next upload is served immediately.
        let surface = FakeSurface::new(b"ok".to_vec());
        let (tx, mut rx) = mpsc::channel(8);
        let relay = GuestRelay::new(surface, tx);
        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        assert_eq!(
            next_frame(&mut rx).await.kind,
            RelayFrameKind::GuestHttpAdmit
        );
        assert_eq!(
            relay.uploads.available_permits(),
            GUEST_UPLOAD_CONCURRENCY - 1
        );

        handle_unblocked_frame(&cancel_frame("g1"), &relay);
        assert!(!relay.lock().pending.contains_key("g1"));
        assert_eq!(
            relay.uploads.available_permits(),
            GUEST_UPLOAD_CONCURRENCY,
            "a cancelled admission kept its upload slot"
        );

        handle_unblocked_frame(&guest_frame("g2", true), &relay);
        assert_eq!(
            next_frame(&mut rx).await.kind,
            RelayFrameKind::GuestHttpAdmit,
            "the next upload waited for the cancelled one's idle timeout"
        );
    }

    #[tokio::test]
    async fn slow_uploads_never_take_a_state_reads_slot() {
        // More uploads than the upload cap, all waiting on their link check.
        // With one shared cap they would hold every work permit and the read
        // would wait for an upload that may never finish.
        let gate = Arc::new(tokio::sync::Notify::new());
        let surface = FakeSurface::refusing_at(Arc::clone(&gate));
        let started = Arc::clone(&surface.checks_started);
        let (tx, mut rx) = mpsc::channel(64);
        let mut relay = GuestRelay::new(surface, tx);
        // Make the pools the same size: if uploads borrowed the work permits,
        // the two admitted uploads below would hold every one of them.
        relay.permits = Arc::new(tokio::sync::Semaphore::new(GUEST_UPLOAD_CONCURRENCY));
        for index in 0..GUEST_UPLOAD_CONCURRENCY + 2 {
            handle_unblocked_frame(&guest_frame(&format!("up{index}"), true), &relay);
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while started.load(Ordering::SeqCst) < GUEST_UPLOAD_CONCURRENCY {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the admitted upload checks never started");

        // A state read on another link is answered while the uploads wait.
        handle_unblocked_frame(&get_frame("read", "/guest/tok/state"), &relay);
        let response = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = rx.recv().await.expect("queue open");
                if frame.kind != RelayFrameKind::GuestHttp {
                    continue;
                }
                let response: rein_protocol::GuestHttpResponse =
                    serde_json::from_slice(&frame.payload).expect("answer json");
                if response.request_id == "read" {
                    return response;
                }
            }
        })
        .await
        .expect("a state read waited behind a slow upload");
        assert_eq!(response.status, 200);
        gate.notify_waiters();
    }

    #[tokio::test]
    async fn an_abandoned_upload_gives_its_slot_back() {
        let surface = FakeSurface::new(b"ok".to_vec());
        let (tx, mut rx) = mpsc::channel(64);
        let relay = GuestRelay::new(surface, tx);
        for index in 0..GUEST_UPLOAD_CONCURRENCY {
            handle_unblocked_frame(&guest_frame(&format!("up{index}"), true), &relay);
            let admission = next_frame(&mut rx).await;
            assert_eq!(admission.kind, RelayFrameKind::GuestHttpAdmit);
        }
        // The slots are held by uploads that never sent a body.
        {
            let mut state = relay.lock();
            for pending in state.pending.values_mut() {
                pending.updated =
                    std::time::Instant::now() - GUEST_UPLOAD_IDLE - Duration::from_secs(1);
            }
        }
        // The quiet moment after a ping drops them, and the slot is free.
        handle_unblocked_frame(&ping_frame(), &relay);
        assert!(relay.lock().pending.is_empty());
        handle_unblocked_frame(&guest_frame("next", true), &relay);
        let admission = next_frame(&mut rx).await;
        assert_eq!(
            admission.kind,
            RelayFrameKind::GuestHttpAdmit,
            "an abandoned upload kept its slot"
        );
    }

    #[tokio::test]
    async fn a_full_channel_does_not_block_a_large_guest_answer() {
        let surface = FakeSurface::new(vec![b'a'; rein_protocol::GUEST_CHUNK_BYTES * 2]);
        let (tx, mut rx) = mpsc::channel(1);
        let relay = GuestRelay::new(surface, tx.clone());
        // The loop's own queue is full: a synchronous send would deadlock the
        // relay, because the same task drains this channel.
        tx.send(RelayFrame {
            conn_id: "existing".to_owned(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        })
        .await
        .expect("fill queue");

        // Neither a request nor another frame waits on the full channel.
        tokio::time::timeout(Duration::from_millis(200), async {
            handle_unblocked_frame(
                &RelayFrame {
                    conn_id: "guest-g1".to_owned(),
                    kind: RelayFrameKind::GuestHttp,
                    payload: serde_json::to_vec(&rein_protocol::GuestHttpRequest {
                        request_id: "g1".to_owned(),
                        method: "GET".to_owned(),
                        path: "/guest/tok/blob/abc".to_owned(),
                        public_prefix: None,
                        chunked: false,
                        headers: Vec::new(),
                        body: Vec::new(),
                    })
                    .expect("request"),
                },
                &relay,
            );
            handle_unblocked_frame(&ping_frame(), &relay);
        })
        .await
        .expect("dispatching a guest frame must not wait on the relay queue");

        // Drain: the spawned answer and its chunks arrive once there is room.
        let mut seen = 0;
        let mut chunked = 0;
        tokio::time::timeout(Duration::from_secs(5), async {
            while seen == 0 || chunked == 0 {
                let frame = rx.recv().await.expect("relay queue open");
                match frame.kind {
                    RelayFrameKind::GuestHttp => seen += 1,
                    RelayFrameKind::GuestHttpChunk => chunked += 1,
                    _ => {}
                }
            }
        })
        .await
        .expect("the answer arrives after the queue drains");
    }

    fn device(id: &str, key: u8, scopes: Vec<PairScope>) -> ConnectDevice {
        use base64::Engine as _;
        ConnectDevice {
            id: id.into(),
            kind: rein_protocol::ConnectDeviceKind::Mobile,
            name: id.into(),
            machine_id: None,
            proof_public_key: String::new(),
            noise_static_public_key: Some(
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([key; KEY_LEN]),
            ),
            platform: None,
            created_at: chrono::Utc::now(),
            last_seen: None,
            revoked_at: None,
            scopes,
            account_trusted: false,
            link_expires_at: None,
            host_machine_id: None,
        }
    }

    #[test]
    fn a_reconnect_snapshot_revokes_devices_missing_from_it() {
        let service = SecureService::new(rein_transport::server::SecureOptions::new(
            rein_transport::keys::DeviceIdentity::generate().unwrap(),
        ));
        let registry = DeviceRegistry::in_memory();
        // Both were paired before the daemon went offline; `gone` was then
        // revoked, and a direct pairing exists alongside.
        apply_snapshot(
            &service,
            &registry,
            &[
                device("kept", 1, vec![PairScope::View]),
                device("gone", 2, vec![PairScope::View]),
            ],
        );
        // The host confirmed `kept` while both were present.
        let kept = registry.key_for_device("kept").expect("kept key");
        registry.decide_current("kept", true).1.expect("persist");
        service.allow(kept);
        registry
            .insert_direct([3u8; KEY_LEN], PairScope::ALL.to_vec())
            .expect("persist");
        service.allow([3u8; KEY_LEN]);
        apply_snapshot(
            &service,
            &registry,
            &[device("kept", 1, vec![PairScope::View, PairScope::Approve])],
        );
        assert!(
            !service.is_allowed(&[2u8; KEY_LEN]),
            "revoked key still allowed"
        );
        assert!(registry.authorization(&[2u8; KEY_LEN]).is_none());
        assert!(service.is_allowed(&[1u8; KEY_LEN]));
        assert_eq!(
            registry.scopes_for_key(&[1u8; KEY_LEN]),
            Some(vec![PairScope::View, PairScope::Approve]),
            "scopes follow the latest snapshot"
        );
        assert!(
            service.is_allowed(&[3u8; KEY_LEN]),
            "direct pairing was dropped"
        );
        assert!(registry.authorization(&[3u8; KEY_LEN]).is_some());
    }

    fn trusted(id: &str, key: u8) -> ConnectDevice {
        ConnectDevice {
            account_trusted: true,
            ..device(id, key, PairScope::DEFAULT.to_vec())
        }
    }

    #[test]
    fn a_failed_snapshot_revokes_live_keys_and_never_allows_their_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let registry = DeviceRegistry::open(&path);
        let service = SecureService::new(rein_transport::server::SecureOptions::new(
            rein_transport::keys::DeviceIdentity::generate().unwrap(),
        ));
        apply_snapshot(
            &service,
            &registry,
            &[trusted("phone", 1), trusted("tablet", 2)],
        );
        assert!(service.is_allowed(&[1; KEY_LEN]));
        assert!(service.is_allowed(&[2; KEY_LEN]));
        let mut revoked = trusted("tablet", 2);
        revoked.revoked_at = Some(chrono::Utc::now());
        let snapshot = [
            device("phone", 3, PairScope::ALL.to_vec()),
            revoked,
            trusted("new", 4),
        ];
        registry.fail_persist_once();
        apply_snapshot(&service, &registry, &snapshot);
        for n in 1..=4 {
            assert!(!service.is_allowed(&[n; KEY_LEN]));
            assert!(registry.authorization(&[n; KEY_LEN]).is_none());
        }
        assert!(path.with_file_name("devices.revoked").exists());
        apply_snapshot(&service, &registry, &snapshot);
        assert!(service.is_allowed(&[4; KEY_LEN]));
        assert!(!service.is_allowed(&[2; KEY_LEN]));
        assert!(!service.is_allowed(&[3; KEY_LEN]));
        assert!(registry.is_pending(&[3; KEY_LEN]));
        assert_eq!(registry.pending_confirmations().len(), 1);

        let mut revoked = trusted("new", 4);
        revoked.revoked_at = Some(chrono::Utc::now());
        apply_device_event(
            &service,
            &registry,
            RelayServerEvent::DevicePaired {
                machine_id: "machine".into(),
                device: revoked,
            },
        );
        assert!(!service.is_allowed(&[4; KEY_LEN]));
        assert!(service.is_revoked(&[4; KEY_LEN]));
    }

    #[test]
    fn a_device_of_this_account_is_admitted_at_once_and_leaves_with_its_link() {
        let service = SecureService::new(rein_transport::server::SecureOptions::new(
            rein_transport::keys::DeviceIdentity::generate().unwrap(),
        ));
        let registry = DeviceRegistry::in_memory();

        // A phone that signs in after the computer enrolled arrives live.
        register_device(&service, &registry, &trusted("phone", 7));
        assert!(service.is_allowed(&[7u8; KEY_LEN]));
        assert!(!registry.is_pending(&[7u8; KEY_LEN]));
        assert_eq!(
            registry.scopes_for_key(&[7u8; KEY_LEN]),
            Some(PairScope::DEFAULT.to_vec())
        );
        assert!(registry.pending_confirmations().is_empty());

        // A reconnect snapshot admits every device of the account in bulk,
        // promotes a key that was waiting for a code comparison, and keeps
        // an untrusted newcomer waiting.
        register_device(
            &service,
            &registry,
            &device("waiting", 8, vec![PairScope::View]),
        );
        assert!(registry.is_pending(&[8u8; KEY_LEN]));
        let mut promoted = trusted("waiting", 8);
        promoted.scopes = vec![PairScope::View];
        apply_snapshot(
            &service,
            &registry,
            &[
                trusted("phone", 7),
                promoted,
                trusted("laptop", 9),
                trusted("browser", 10),
                device("untrusted", 11, vec![PairScope::View]),
            ],
        );
        for key in [7u8, 8, 9, 10] {
            assert!(service.is_allowed(&[key; KEY_LEN]), "key {key}");
            assert!(
                registry.authorization(&[key; KEY_LEN]).is_some(),
                "key {key}"
            );
        }
        assert_eq!(
            registry.scopes_for_key(&[8u8; KEY_LEN]),
            Some(vec![PairScope::View]),
            "the link's own scopes are kept"
        );
        assert!(
            registry
                .pending_confirmations()
                .iter()
                .all(|entry| entry.device_id != "waiting")
        );
        assert!(registry.is_pending(&[11u8; KEY_LEN]));
        assert!(!service.is_allowed(&[11u8; KEY_LEN]));

        // Signing out or revocation drops the link: the next snapshot no
        // longer lists it, and its key is refused.
        apply_snapshot(&service, &registry, &[trusted("phone", 7)]);
        for key in [8u8, 9, 10, 11] {
            assert!(!service.is_allowed(&[key; KEY_LEN]), "key {key}");
            assert!(!service.is_revoked(&[key; KEY_LEN]), "key {key}");
            assert!(
                registry.authorization(&[key; KEY_LEN]).is_none(),
                "key {key}"
            );
        }
        assert!(service.is_allowed(&[7u8; KEY_LEN]));
        apply_device_event(
            &service,
            &registry,
            RelayServerEvent::DeviceRevoked {
                machine_id: "machine".into(),
                device_id: "phone".into(),
            },
        );
        assert!(!service.is_allowed(&[7; KEY_LEN]));
        assert!(service.is_revoked(&[7; KEY_LEN]));
    }

    #[test]
    fn the_hello_says_this_daemon_admits_account_devices() {
        let hello = relay_hello();
        assert!(
            hello
                .features
                .iter()
                .any(|feature| feature == rein_protocol::RELAY_FEATURE_ACCOUNT_LINKS)
        );
        assert!(
            hello
                .features
                .iter()
                .any(|feature| feature == rein_protocol::RELAY_FEATURE_GUEST_ADMISSION)
        );
    }

    /// A phone claims a QR or typed code for this computer, as an older
    /// phone always does, even when the account had already linked it. The
    /// phone then shows a code and asks the person to compare it with the
    /// computer's. The computer shows the same code on a card, computed from
    /// the same two keys, and admits the pairing only once it is confirmed,
    /// as before account links. Only account links skip the card.
    #[test]
    fn a_claimed_code_shows_the_same_code_on_both_screens() {
        let identity = rein_transport::keys::DeviceIdentity::generate().unwrap();
        let daemon_key = identity.public().noise_public;
        let service = SecureService::new(rein_transport::server::SecureOptions::new(identity));
        let registry = DeviceRegistry::in_memory();
        let key = [13u8; KEY_LEN];

        // Linked through the account: admitted, no card.
        apply_snapshot(&service, &registry, &[trusted("phone", 13)]);
        assert!(service.is_allowed(&key));
        assert!(registry.pending_confirmations().is_empty());

        // The phone claims a view-only code. The relay now lists the link as
        // a pairing, which nothing vouches for: the host shows the code the
        // phone shows, and the key waits.
        let claimed = device("phone", 13, vec![PairScope::View]);
        apply_snapshot(&service, &registry, std::slice::from_ref(&claimed));
        let cards = registry.pending_confirmations();
        assert_eq!(cards.len(), 1, "{cards:?}");
        assert_eq!(
            cards[0].sas,
            rein_transport::pairing::short_auth_string(&key, &daemon_key),
            "the phone computes its code from the same two keys"
        );
        assert!(
            !service.is_allowed(&key),
            "not admitted before the host confirms"
        );
        assert!(registry.authorization(&key).is_none());

        // The same through the older relays' pairing event.
        let registry = DeviceRegistry::in_memory();
        register_device(&service, &registry, &trusted("phone", 13));
        assert!(service.is_allowed(&key));
        register_device(&service, &registry, &claimed);
        assert_eq!(registry.pending_confirmations().len(), 1);
        assert!(!service.is_allowed(&key));

        // The person confirms on the host: admitted with the pairing's
        // scopes, and a later list keeps it confirmed with no new card.
        let (decided, persisted) = registry.decide_current("phone", true);
        persisted.expect("persist");
        assert_eq!(decided, Some((key, true)));
        service.allow(key);
        apply_snapshot(&service, &registry, std::slice::from_ref(&claimed));
        assert!(service.is_allowed(&key));
        assert_eq!(registry.scopes_for_key(&key), Some(vec![PairScope::View]));
        assert!(registry.pending_confirmations().is_empty());
    }

    #[test]
    fn a_direct_pairing_keeps_its_access_when_the_account_link_leaves() {
        let service = SecureService::new(rein_transport::server::SecureOptions::new(
            rein_transport::keys::DeviceIdentity::generate().unwrap(),
        ));
        let registry = DeviceRegistry::in_memory();
        let key = [12u8; KEY_LEN];
        // Paired over the LAN, view only.
        registry
            .insert_direct(key, vec![PairScope::View])
            .expect("persist");
        service.allow(key);

        // The phone signs in to the account: the link adds its scopes.
        register_device(&service, &registry, &trusted("phone", 12));
        assert!(service.is_allowed(&key));
        assert_eq!(
            registry.scopes_for_key(&key),
            Some(PairScope::normalize(PairScope::DEFAULT.to_vec()))
        );

        // Signing out drops the link. The LAN pairing stays, view only.
        apply_snapshot(&service, &registry, &[]);
        assert!(
            service.is_allowed(&key),
            "the direct pairing still admits it"
        );
        assert_eq!(registry.scopes_for_key(&key), Some(vec![PairScope::View]));

        // The same through a live revocation event.
        register_device(&service, &registry, &trusted("phone", 12));
        let before = registry.grants_before([key]);
        let (removed, persisted) = registry.remove("phone");
        persisted.expect("persist");
        assert_eq!(removed, Some(key));
        super::super::settle_grants(&service, &registry, before);
        assert!(service.is_allowed(&key));
        assert_eq!(registry.scopes_for_key(&key), Some(vec![PairScope::View]));
        assert_eq!(registry.direct_devices().len(), 1);
    }

    #[test]
    fn a_new_device_stays_pending_until_the_host_confirms() {
        // Regression for E4: registering a relay key must not grant scopes or
        // admit it on the transport before a person compares the SAS.
        let identity = rein_transport::keys::DeviceIdentity::generate().unwrap();
        let daemon_key = identity.public().noise_public;
        let service = SecureService::new(rein_transport::server::SecureOptions::new(identity));
        let registry = DeviceRegistry::in_memory();
        register_device(&service, &registry, &device("d1", 7, vec![PairScope::View]));
        assert!(!service.is_allowed(&[7u8; KEY_LEN]));
        assert!(registry.is_pending(&[7u8; KEY_LEN]));
        assert!(registry.authorization(&[7u8; KEY_LEN]).is_none());
        assert!(registry.scopes_for_key(&[7u8; KEY_LEN]).is_none());
        let pending = registry.pending_confirmations();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].sas,
            rein_transport::pairing::short_auth_string(&[7u8; KEY_LEN], &daemon_key)
        );

        // A snapshot that keeps listing it must never promote it.
        apply_snapshot(
            &service,
            &registry,
            &[device("d1", 7, vec![PairScope::View])],
        );
        assert!(registry.is_pending(&[7u8; KEY_LEN]));
        assert!(!service.is_allowed(&[7u8; KEY_LEN]));

        // Only the host's decision admits it.
        let (key, confirm) = registry
            .decide_pending("d1", true, pending[0].confirmation_id.as_deref())
            .unwrap()
            .0
            .expect("the pending pairing");
        assert_eq!(key, [7u8; KEY_LEN]);
        assert!(confirm);
        service.allow(key);
        assert!(service.is_allowed(&[7u8; KEY_LEN]));
        assert_eq!(
            registry.scopes_for_key(&[7u8; KEY_LEN]),
            Some(vec![PairScope::View])
        );
        assert!(registry.pending_confirmations().is_empty());

        // A revoked device is no longer listed.
        registry.remove("d1").1.expect("persist");
        assert!(registry.pending_confirmations().is_empty());
    }

    #[test]
    fn rejecting_a_pending_device_leaves_it_unpaired() {
        let service = SecureService::new(rein_transport::server::SecureOptions::new(
            rein_transport::keys::DeviceIdentity::generate().unwrap(),
        ));
        let registry = DeviceRegistry::in_memory();
        register_device(&service, &registry, &device("d1", 3, vec![PairScope::View]));
        let (key, confirm) = registry
            .decide_pending("d1", false, None)
            .unwrap()
            .0
            .expect("the pending pairing");
        assert!(!confirm);
        super::super::settle_grants(&service, &registry, vec![(key, None)]);
        assert!(!service.is_revoked(&key));
        assert!(registry.authorization(&[3u8; KEY_LEN]).is_none());
        assert!(!service.is_allowed(&[3u8; KEY_LEN]));
        assert!(registry.pending_confirmations().is_empty());
        assert!(
            registry.decide_current("d1", true).0.is_none(),
            "already decided"
        );
    }

    /// Builds the real daemon state so this test drives `handle_event`, the
    /// function the relay loop actually awaits, and not a stand-in for it.
    async fn real_daemon_state() -> (crate::server::AppState, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("daemon dir");
        let config = crate::config::Config {
            data_dir: dir.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            tailscale: crate::remote::TailscaleMode::Off,
            network_access: None,
            network_port: 0,
            log_level: "off".to_owned(),
        };
        let daemon = crate::daemon::DaemonBuilder::new(config)
            .with_local_host(
                rein_protocol::HostId::new("host_relay_queue_test"),
                "queue test",
            )
            .without_title_agents()
            .with_harness(Arc::new(rein_harness::FakeHarness::new()))
            .build()
            .await
            .expect("build daemon");
        let bound = daemon.bind().await.expect("bind daemon");
        (bound.app_state().clone(), dir)
    }

    #[tokio::test]
    async fn a_saturated_queue_still_delivers_another_session_frame() {
        let (state, _dir) = real_daemon_state().await;
        let surface = FakeSurface::new(vec![b'a'; rein_protocol::GUEST_CHUNK_BYTES * 2]);
        let (out_tx, mut out_rx) = mpsc::channel(1);
        let guests = GuestRelay::new(surface, out_tx.clone());
        // The shared relay queue is saturated: a synchronous send from the loop
        // would deadlock it, because the same task drains this channel.
        out_tx
            .send(RelayFrame {
                conn_id: "existing".to_owned(),
                kind: RelayFrameKind::Ping,
                payload: Vec::new(),
            })
            .await
            .expect("fill the relay queue");

        // An independent session has its own inbound queue; its frame must be
        // routed even while the guest answer is waiting for queue space.
        let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
        let (session_tx, mut session_rx) = mpsc::channel(4);
        connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert("other".to_owned(), session_tx);

        let service = Arc::new(SecureService::new(
            rein_transport::server::SecureOptions::new(
                rein_transport::keys::DeviceIdentity::generate().expect("identity"),
            ),
        ));
        let identity = rein_transport::keys::DeviceIdentity::generate().expect("identity");
        let client = Arc::new(
            ConnectClient::new(
                _dir.path(),
                identity.clone(),
                crate::remote::ProofKey::ephemeral(identity),
            )
            .expect("connect client"),
        );
        let registry = Arc::new(DeviceRegistry::in_memory());

        let request = rein_protocol::GuestHttpRequest {
            request_id: "g1".to_owned(),
            method: "GET".to_owned(),
            path: "/guest/tok/blob/abc".to_owned(),
            public_prefix: None,
            chunked: false,
            headers: Vec::new(),
            body: Vec::new(),
        };
        let frame = RelayFrame {
            conn_id: "guest-g1".to_owned(),
            kind: RelayFrameKind::GuestHttp,
            payload: serde_json::to_vec(&request).expect("request json"),
        };
        tokio::time::timeout(
            Duration::from_millis(500),
            handle_event(
                RelayServerEvent::Frame { frame },
                &state,
                &service,
                &client,
                &registry,
                &connections,
                &out_tx,
                &guests,
            ),
        )
        .await
        .expect("the relay loop must not wait for a guest answer")
        .expect("guest frame handled");

        // The independent session's frame makes progress while the answer is
        // blocked on the saturated queue.
        tokio::time::timeout(
            Duration::from_millis(500),
            handle_event(
                RelayServerEvent::Frame {
                    frame: RelayFrame::data("other", b"progress".to_vec()),
                },
                &state,
                &service,
                &client,
                &registry,
                &connections,
                &out_tx,
                &guests,
            ),
        )
        .await
        .expect("another session must make progress")
        .expect("data frame handled");
        match session_rx.recv().await.expect("session frame") {
            RelayInbound::Data(payload) => assert_eq!(payload, b"progress"),
            RelayInbound::Error(message) => panic!("unexpected session error: {message}"),
        }

        // Drain the queue: the guest answer and its chunks arrive once there is
        // room, so nothing was silently dropped.
        let mut answer = false;
        let mut chunked = false;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !(answer && chunked) {
                let frame = out_rx.recv().await.expect("relay queue open");
                match frame.kind {
                    RelayFrameKind::GuestHttp => answer = true,
                    RelayFrameKind::GuestHttpChunk => chunked = true,
                    _ => {}
                }
            }
        })
        .await
        .expect("the guest answer arrives after the queue drains");
    }

    #[tokio::test]
    async fn a_cancel_releases_the_upload_slot_before_the_admission_is_queued() {
        // The check holds the only upload permit, and the queue is full, so a
        // task that waited for either would pin the slot. A cancel must free it
        // at once: the relay gave up on this body, and another upload needs the
        // slot now.
        let gate = Arc::new(tokio::sync::Notify::new());
        let surface = FakeSurface::allowing_at(Arc::clone(&gate));
        let checks = Arc::clone(&surface.checks_started);
        let (tx, _rx) = mpsc::channel(8);
        let mut relay = GuestRelay::new(surface, tx);
        relay.uploads = Arc::new(tokio::sync::Semaphore::new(1));

        handle_unblocked_frame(&guest_frame("g1", true), &relay);
        tokio::time::timeout(Duration::from_secs(5), async {
            while checks.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the link check never started");
        assert_eq!(
            relay.uploads.available_permits(),
            0,
            "the check did not hold the upload slot"
        );

        // Cancelled while the surface is still deciding. No admission frame is
        // queued for it, and the slot returns immediately.
        handle_unblocked_frame(&cancel_frame("g1"), &relay);
        assert!(relay.lock().pending.is_empty());
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if relay.uploads.available_permits() == 1 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a cancelled upload kept its slot until the check answered");
        assert!(
            relay.lock().pending.is_empty(),
            "a cancelled upload came back into the book"
        );
    }

    // ------------------------------------------------------------------
    // The connector loop (ADR-090). Sockets are in-memory WebSockets and the
    // clock is paused, so the reconnect policy runs in virtual time.
    // ------------------------------------------------------------------

    use std::collections::VecDeque;
    use tokio::io::DuplexStream;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;
    use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    type ServerSocket = WebSocketStream<DuplexStream>;

    /// A dialler whose attempts follow a script; a successful one hands the
    /// relay end of an in-memory socket to the test.
    struct FakeDial {
        script: Mutex<VecDeque<Option<DialFailure>>>,
        refreshes: Mutex<VecDeque<Result<(), DialFailure>>>,
        servers: mpsc::UnboundedSender<ServerSocket>,
        dials: AtomicUsize,
        /// Bytes the in-memory socket buffers each way; small means a relay
        /// that stops reading stalls the daemon's writes.
        buffer: std::sync::atomic::AtomicUsize,
        /// Runs while a dial is in flight, once.
        during_dial: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl FakeDial {
        fn new(
            script: Vec<Option<DialFailure>>,
        ) -> (Arc<Self>, mpsc::UnboundedReceiver<ServerSocket>) {
            let (servers, rx) = mpsc::unbounded_channel();
            (
                Arc::new(Self {
                    script: Mutex::new(script.into()),
                    refreshes: Mutex::new(VecDeque::new()),
                    servers,
                    dials: AtomicUsize::new(0),
                    buffer: std::sync::atomic::AtomicUsize::new(4 << 20),
                    during_dial: Mutex::new(None),
                }),
                rx,
            )
        }

        fn dials(&self) -> usize {
            self.dials.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl RelayDial for FakeDial {
        async fn dial(&self, client: &ConnectClient) -> Result<Box<dyn RelaySocket>, DialFailure> {
            self.dials.fetch_add(1, Ordering::SeqCst);
            if !client.is_logged_in() {
                return Err(DialFailure::NotSignedIn);
            }
            let scripted = self
                .script
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front()
                .flatten();
            if let Some(failure) = scripted {
                return Err(failure);
            }
            let hook = self
                .during_dial
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(hook) = hook {
                hook();
            }
            let (daemon_end, relay_end) = tokio::io::duplex(self.buffer.load(Ordering::SeqCst));
            let daemon = WebSocketStream::from_raw_socket(daemon_end, Role::Client, None).await;
            let relay = WebSocketStream::from_raw_socket(relay_end, Role::Server, None).await;
            let _ = self.servers.send(relay);
            Ok(Box::new(daemon))
        }

        async fn refresh(&self, _client: &ConnectClient) -> Result<(), DialFailure> {
            self.refreshes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front()
                .unwrap_or(Ok(()))
        }
    }

    /// A stored session built at runtime, never a literal credential.
    fn session(dir: &std::path::Path, generation: u32) -> Credentials {
        let token = |kind: &str| format!("{kind}-{}-{generation}", uuid::Uuid::now_v7());
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: "https://connect.invalid".to_owned(),
            user_id: "user-1".to_owned(),
            device_id: "device-1".to_owned(),
            machine_id: format!("machine-{}", dir.display().to_string().len()),
            access_token: token("access"),
            refresh_token: token("refresh"),
            expires_at: chrono::Utc::now().timestamp() + 3600,
            token_type: "Bearer".to_owned(),
        }
    }

    struct Harness {
        context: Arc<RelayContext>,
        dir: tempfile::TempDir,
        _daemon_dir: tempfile::TempDir,
        /// The wall clock the connector reads. It stands still unless a test
        /// moves it, the way a suspended computer's wall clock jumps on wake.
        wall: Arc<Mutex<SystemTime>>,
    }

    impl Harness {
        /// Builds a real daemon state, then pauses the clock.
        async fn new(signed_in: bool) -> Self {
            let (state, daemon_dir) = real_daemon_state().await;
            let dir = tempfile::tempdir().expect("connect dir");
            if signed_in {
                session(dir.path(), 0)
                    .save(dir.path())
                    .expect("save session");
            }
            let identity = rein_transport::keys::DeviceIdentity::generate().expect("identity");
            let client = Arc::new(
                ConnectClient::new(
                    dir.path(),
                    identity.clone(),
                    crate::remote::ProofKey::ephemeral(identity),
                )
                .expect("connect client"),
            );
            let service = Arc::new(SecureService::new(
                rein_transport::server::SecureOptions::new(
                    rein_transport::keys::DeviceIdentity::generate().expect("identity"),
                ),
            ));
            let registry = Arc::new(DeviceRegistry::in_memory());
            crate::remote::follow_connect_owner(&client, &registry, Some(Arc::clone(&service)));
            tokio::time::pause();
            let wall = Arc::new(Mutex::new(
                SystemTime::UNIX_EPOCH + Duration::from_secs(1 << 30),
            ));
            let read = Arc::clone(&wall);
            Self {
                context: Arc::new(RelayContext {
                    state,
                    service,
                    client,
                    registry,
                    dialer: Arc::new(RelayDialer::new()),
                    wall_clock: Arc::new(move || {
                        *read.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
                    }),
                    jitter: || 0.5,
                }),
                dir,
                _daemon_dir: daemon_dir,
                wall,
            }
        }

        /// Moves the wall clock on by `by` without the monotonic clock: the
        /// computer slept that long.
        fn sleep_computer(&self, by: Duration) {
            let mut wall = self
                .wall
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *wall += by;
        }

        fn start(&self, dial: Arc<FakeDial>) -> tokio::task::JoinHandle<()> {
            let context = Arc::clone(&self.context);
            tokio::spawn(async move { supervise(&context, &*dial).await })
        }

        fn status(&self) -> RelayLinkStatus {
            self.context.dialer.status()
        }
    }

    /// Checks that a relay that went silent `waited` ago was redialled when it
    /// should: after the silence limit and the first backoff, whose jitter
    /// [`Harness`] fixes. Only the paused clock counts here, however busy the
    /// computer is, and it moves in whole milliseconds of tokio's timers: each
    /// of the two waits ends on the first one at or after its deadline.
    fn assert_redialled_after_silence(waited: Duration) {
        let due = SILENCE_LIMIT + MIN_BACKOFF.mul_f64(0.75);
        let ticks = Duration::from_millis(2);
        assert!(
            waited >= due && waited <= due + ticks,
            "redialled after {waited:?}, due after {due:?}"
        );
    }

    /// Waits (in virtual time) for the next socket the connector dials.
    async fn next_socket(
        servers: &mut mpsc::UnboundedReceiver<ServerSocket>,
        within: Duration,
    ) -> ServerSocket {
        tokio::time::timeout(within, servers.recv())
            .await
            .expect("the connector dials again in time")
            .expect("dialler open")
    }

    /// Reads the daemon's hello, the first frame on every socket.
    async fn read_hello(socket: &mut ServerSocket) {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => assert!(text.contains("hello"), "{text}"),
            other => panic!("expected the hello, got {other:?}"),
        }
    }

    /// Answers every JSON ping the way rein-connect does (it echoes them).
    fn echo_pings(mut socket: ServerSocket) -> tokio::task::JoinHandle<ServerSocket> {
        tokio::spawn(async move {
            while let Some(Ok(message)) = socket.next().await {
                if let Message::Text(text) = &message
                    && text.contains("\"ping\"")
                {
                    let echo = serde_json::to_string(&RelayServerEvent::Frame {
                        frame: RelayFrame {
                            conn_id: String::new(),
                            kind: RelayFrameKind::Ping,
                            payload: Vec::new(),
                        },
                    })
                    .expect("echo json");
                    if socket.send(Message::Text(echo.into())).await.is_err() {
                        break;
                    }
                }
            }
            socket
        })
    }

    async fn close_with(socket: &mut ServerSocket, code: u16) {
        socket
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::from(code),
                reason: "relay_restarting".into(),
            })))
            .await
            .expect("send close");
    }

    #[test]
    fn backoff_is_half_jittered_capped_and_resets_after_a_stable_connection() {
        let failed = LinkEnd::Failed(RelayLinkError::Unreachable, None);
        let mut backoff = Backoff::default();
        // Lowest and highest draw for each step: [base/2, base).
        let expected = [1u64, 2, 4, 8, 16, 30, 30, 30];
        for base in expected {
            let mut low = Backoff {
                failures: backoff.failures,
                restarts: 0,
            };
            let lowest = low.next_delay(failed, None, 0.0);
            let highest = backoff.next_delay(failed, None, 0.999_999);
            let base = Duration::from_secs(base);
            assert_eq!(lowest, base / 2, "lowest delay for base {base:?}");
            assert!(
                highest < base && highest > base.mul_f64(0.99),
                "{highest:?} for {base:?}"
            );
        }
        // A connection that stayed up 30 s starts over, even when it ended in
        // an error (a write failure, silence).
        let after_stable = backoff.next_delay(failed, Some(STABLE_AFTER), 0.999_999);
        assert!(after_stable < MIN_BACKOFF, "{after_stable:?}");
        // A short connection keeps growing.
        let mut short = Backoff {
            failures: 2,
            restarts: 0,
        };
        assert_eq!(
            short.next_delay(failed, Some(Duration::from_secs(5)), 0.0),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn a_relay_restart_reconnects_within_the_jitter_and_counts_no_failure() {
        for unit in [0.0, 0.5, 0.999_999] {
            let mut backoff = Backoff {
                failures: 4,
                restarts: 0,
            };
            let delay = backoff.next_delay(
                LinkEnd::Restarting(RESTART_JITTER),
                Some(Duration::from_secs(1)),
                unit,
            );
            assert!(delay <= RESTART_JITTER, "{delay:?}");
            assert_eq!(backoff.failures, 4, "a restart is not a failure");
        }
    }

    /// A relay with thousands of daemons asks them to return over a longer time.
    #[test]
    fn a_large_relay_spreads_its_daemons_out() {
        assert_eq!(restart_spread("relay_restarting"), RESTART_JITTER);
        assert_eq!(restart_spread("relay_restarting spread=1"), RESTART_JITTER);
        let spread = restart_spread("relay_restarting spread=50");
        assert_eq!(spread, Duration::from_secs(50));
        for (unit, wait) in [(0.0, 0), (0.5, 25)] {
            let mut backoff = Backoff::default();
            let delay = backoff.next_delay(LinkEnd::Restarting(spread), Some(STABLE_AFTER), unit);
            assert_eq!(delay, Duration::from_secs(wait));
            assert_eq!(backoff.failures, 0, "a restart is not a failure");
        }
    }

    #[test]
    fn a_relay_that_keeps_restarting_is_backed_off_like_a_failure() {
        let mut backoff = Backoff::default();
        let mut delays = Vec::new();
        // The relay closes with 1012, then answers every redial with a 503
        // "restarting" for a while.
        for _ in 0..8 {
            delays.push(backoff.next_delay(LinkEnd::Restarting(RESTART_JITTER), None, 0.999_999));
        }
        assert!(delays[0] <= RESTART_JITTER);
        assert!(
            delays.last().unwrap() >= &(MAX_BACKOFF / 2),
            "repeated restarts must grow the delay: {delays:?}"
        );
        assert!(
            delays.windows(2).all(|pair| pair[1] >= pair[0]),
            "{delays:?}"
        );
        // A stable connection starts over: the next restart is a restart.
        let after =
            backoff.next_delay(LinkEnd::Restarting(RESTART_JITTER), Some(STABLE_AFTER), 0.0);
        assert_eq!(after, Duration::ZERO);
        assert_eq!(backoff.failures, 0);
    }

    #[test]
    fn a_failed_refresh_waits_at_least_the_floor() {
        let mut backoff = Backoff::default();
        let refresh = LinkEnd::Failed(RelayLinkError::RefreshFailed, None);
        for _ in 0..3 {
            assert!(backoff.next_delay(refresh, None, 0.0) >= REFRESH_RETRY_FLOOR);
        }
        // It still grows past the floor.
        for _ in 0..4 {
            backoff.next_delay(refresh, None, 0.0);
        }
        assert!(backoff.next_delay(refresh, None, 0.0) >= MAX_BACKOFF / 2);
    }

    #[test]
    fn only_a_refused_session_stops_the_loop() {
        let dir = tempfile::tempdir().expect("dir");
        session(dir.path(), 0).save(dir.path()).expect("save");
        let identity = rein_transport::keys::DeviceIdentity::generate().expect("identity");
        let client = ConnectClient::new(
            dir.path(),
            identity.clone(),
            crate::remote::ProofKey::ephemeral(identity),
        )
        .expect("client");
        let refused = |status, code| {
            anyhow::Error::new(super::super::ConnectStatusError::for_test(status, code))
                .context("refresh the connect session")
        };
        assert_eq!(
            session_failure(&client, &refused(401, Some("invalid_grant"))),
            DialFailure::SignedOut
        );
        assert_eq!(
            session_failure(&client, &refused(403, Some("device_revoked"))),
            DialFailure::SignedOut
        );
        assert_eq!(
            session_failure(&client, &refused(503, None)),
            DialFailure::failed(RelayLinkError::RefreshFailed)
        );
        assert_eq!(
            session_failure(&client, &anyhow::anyhow!("connection refused")),
            DialFailure::failed(RelayLinkError::RefreshFailed)
        );

        let response = |status: u16| {
            WsError::Http(Box::new(
                axum::http::Response::builder()
                    .status(status)
                    .body(None)
                    .expect("response"),
            ))
        };
        assert_eq!(upgrade_failure(&response(401)), DialFailure::Unauthorized);
        // A computer waiting for approval (ADR-121) is refused until one of
        // the person's apps lets it in; the link keeps trying, so it comes
        // online within one backoff of the approval.
        assert_eq!(
            session_failure(&client, &refused(403, Some("device_approval_pending"))),
            DialFailure::failed(RelayLinkError::RefreshFailed)
        );
        let waiting = upgrade_failure(&response(403));
        assert_eq!(
            waiting,
            DialFailure::Failed {
                reason: RelayLinkError::Refused,
                http_status: Some(403)
            }
        );
        assert!(!matches!(
            LinkEnd::from(waiting),
            LinkEnd::SignedOut | LinkEnd::NotSignedIn
        ));
        assert_eq!(
            upgrade_failure(&response(502)),
            DialFailure::Failed {
                reason: RelayLinkError::Refused,
                http_status: Some(502)
            }
        );
        let restarting = WsError::Http(Box::new(
            axum::http::Response::builder()
                .status(503)
                .body(Some(
                    br#"{"code":"relay_restarting","message":"restarting"}"#.to_vec(),
                ))
                .expect("response"),
        ));
        assert_eq!(upgrade_failure(&restarting), DialFailure::Restarting);
        assert_eq!(
            LinkEnd::from(DialFailure::Restarting),
            LinkEnd::Restarting(RESTART_JITTER),
            "a restarting relay's 503 reconnects like close code 1012"
        );
        assert_eq!(
            upgrade_failure(&response(503)),
            DialFailure::Failed {
                reason: RelayLinkError::Refused,
                http_status: Some(503)
            }
        );
        assert_eq!(
            upgrade_failure(&WsError::ConnectionClosed),
            DialFailure::failed(RelayLinkError::Unreachable)
        );
    }

    #[tokio::test]
    async fn a_silent_relay_is_dropped_and_redialled_within_thirty_seconds() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut first = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut first).await;
        assert_eq!(harness.status().state, RelayLinkState::Connected);
        let connected = tokio::time::Instant::now();
        // The relay never answers again: a half-open socket.
        let _second = next_socket(&mut servers, Duration::from_secs(60)).await;
        assert_redialled_after_silence(connected.elapsed());
        assert_eq!(dial.dials(), 2);
        drop(first);
        task.abort();
    }

    #[tokio::test]
    async fn a_sleep_watch_sees_only_a_wall_clock_jump_past_the_gap() {
        tokio::time::pause();
        let wall = Arc::new(Mutex::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1 << 30),
        ));
        let read = Arc::clone(&wall);
        let clock: WallClock = Arc::new(move || *read.lock().expect("clock"));
        let mut watch = SleepWatch::new(clock);
        let jump = |by: Duration| *wall.lock().expect("clock") += by;
        // Both clocks moving together is no sleep, however far.
        tokio::time::advance(Duration::from_secs(60)).await;
        jump(Duration::from_secs(60));
        assert!(!watch.slept());
        // A wall clock a little ahead (an NTP slew) is no sleep either.
        tokio::time::advance(WAKE_CHECK).await;
        jump(WAKE_CHECK + SLEEP_GAP);
        assert!(!watch.slept());
        // A wall clock set back is no sleep.
        *wall.lock().expect("clock") -= Duration::from_secs(3600);
        assert!(!watch.slept());
        // Minutes of wall clock in two seconds of monotonic time: a suspend.
        tokio::time::advance(WAKE_CHECK).await;
        jump(Duration::from_secs(600));
        assert!(watch.slept());
        // Each look starts the next one from now.
        assert!(!watch.slept());
    }

    #[tokio::test]
    async fn a_relay_that_goes_quiet_while_the_computer_sleeps_is_redialled_soon_after_it_wakes() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut first = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut first).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        // The relay forgot this socket during the suspend and answers nothing.
        harness.sleep_computer(Duration::from_secs(3600));
        let woke = tokio::time::Instant::now();
        let _second = next_socket(&mut servers, SILENCE_LIMIT).await;
        let waited = woke.elapsed();
        assert!(
            waited <= WAKE_CHECK + WAKE_PROBE_DEADLINE + Duration::from_millis(100),
            "redialled {waited:?} after the wake"
        );
        assert_eq!(dial.dials(), 2);
        drop(first);
        task.abort();
    }

    #[tokio::test]
    async fn a_relay_that_answers_after_a_wake_keeps_the_socket() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut socket = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut socket).await;
        let relay = echo_pings(socket);
        tokio::time::sleep(Duration::from_secs(1)).await;
        harness.sleep_computer(Duration::from_secs(3600));
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(dial.dials(), 1, "a relay that answers is never redialled");
        assert_eq!(harness.status().state, RelayLinkState::Connected);
        task.abort();
        relay.abort();
    }

    #[tokio::test]
    async fn a_wake_cuts_a_long_backoff_short() {
        let harness = Harness::new(true).await;
        let unreachable = || Some(DialFailure::failed(RelayLinkError::Unreachable));
        let (dial, mut servers) = FakeDial::new(vec![
            unreachable(),
            unreachable(),
            unreachable(),
            unreachable(),
        ]);
        let task = harness.start(Arc::clone(&dial));
        // Four failures: the fifth attempt waits 4–8 s.
        loop {
            if dial.dials() == 4 && harness.status().next_retry_at.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        harness.sleep_computer(Duration::from_secs(3600));
        let woke = tokio::time::Instant::now();
        let _socket = next_socket(&mut servers, Duration::from_secs(20)).await;
        let waited = woke.elapsed();
        assert!(
            waited <= WAKE_CHECK + Duration::from_millis(100),
            "dialled {waited:?} after the wake"
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_relay_that_answers_pings_keeps_the_socket() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut socket = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut socket).await;
        let relay = echo_pings(socket);
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(dial.dials(), 1, "a live relay is never redialled");
        let status = harness.status();
        assert_eq!(status.state, RelayLinkState::Connected);
        assert!(status.connected_since.is_some());
        task.abort();
        relay.abort();
    }

    #[tokio::test]
    async fn a_restarting_relay_is_redialled_within_three_seconds_without_growing_the_backoff() {
        let harness = Harness::new(true).await;
        let unreachable = || Some(DialFailure::failed(RelayLinkError::Unreachable));
        let (dial, mut servers) = FakeDial::new(vec![unreachable(), unreachable(), unreachable()]);
        let task = harness.start(Arc::clone(&dial));
        // Three failures first, so the backoff has grown to an 8 s base.
        let mut socket = next_socket(&mut servers, Duration::from_secs(10)).await;
        read_hello(&mut socket).await;
        assert_eq!(dial.dials(), 4);

        close_with(&mut socket, CLOSE_SERVICE_RESTART).await;
        let closed = tokio::time::Instant::now();
        let mut socket = next_socket(&mut servers, Duration::from_secs(10)).await;
        let waited = closed.elapsed();
        assert!(waited <= RESTART_JITTER, "redialled after {waited:?}");
        read_hello(&mut socket).await;

        // An ordinary close right after is the fourth failure: base 8 s, so
        // 4–8 s. Had the restart counted, the base would be 16 s.
        close_with(&mut socket, 1000).await;
        let closed = tokio::time::Instant::now();
        let status = loop {
            let status = harness.status();
            if status.next_retry_at.is_some() {
                break status;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(status.last_error, Some(RelayLinkError::Closed));
        let _socket = next_socket(&mut servers, Duration::from_secs(20)).await;
        let waited = closed.elapsed();
        assert!(
            waited >= Duration::from_secs(4) && waited <= Duration::from_secs(8),
            "redialled after {waited:?}"
        );
        task.abort();
    }

    #[tokio::test]
    async fn signing_in_starts_the_connector_and_signing_out_stops_it() {
        let harness = Harness::new(false).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(harness.status().state, RelayLinkState::NotSignedIn);
        assert_eq!(dial.dials(), 0, "nothing is dialled while signed out");

        // `reind login` in another process writes the session file.
        session(harness.dir.path(), 1)
            .save(harness.dir.path())
            .expect("save session");
        let signed_in = tokio::time::Instant::now();
        let mut socket = next_socket(&mut servers, CREDENTIALS_POLL + Duration::from_secs(1)).await;
        assert!(signed_in.elapsed() <= CREDENTIALS_POLL);
        read_hello(&mut socket).await;
        assert_eq!(harness.status().state, RelayLinkState::Connected);

        // `reind logout` removes it: the daemon leaves the relay by itself.
        Credentials::remove(harness.dir.path()).expect("remove session");
        let ended = tokio::time::timeout(CREDENTIALS_POLL + Duration::from_secs(1), async {
            loop {
                match socket.next().await {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await;
        assert!(
            ended.is_ok(),
            "the daemon closes the socket after a sign-out"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(harness.status().state, RelayLinkState::NotSignedIn);
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(dial.dials(), 1, "no redial while signed out");
        task.abort();
    }

    #[tokio::test]
    async fn a_refused_session_stops_the_loop_with_a_status_until_a_new_sign_in() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(vec![Some(DialFailure::Unauthorized)]);
        dial.refreshes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(Err(DialFailure::SignedOut));
        let task = harness.start(Arc::clone(&dial));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(harness.status().state, RelayLinkState::SignedOut);
        // No retry every 30 s forever.
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(dial.dials(), 1);
        assert_eq!(harness.status().state, RelayLinkState::SignedOut);

        // Signing in again brings it back.
        session(harness.dir.path(), 2)
            .save(harness.dir.path())
            .expect("save session");
        let mut socket = next_socket(&mut servers, CREDENTIALS_POLL + Duration::from_secs(1)).await;
        read_hello(&mut socket).await;
        assert_eq!(harness.status().state, RelayLinkState::Connected);
        task.abort();
    }

    #[tokio::test]
    async fn a_stale_token_is_refreshed_and_the_dial_retried_once() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(vec![Some(DialFailure::Unauthorized)]);
        let task = harness.start(Arc::clone(&dial));
        let mut socket = next_socket(&mut servers, Duration::from_millis(10)).await;
        read_hello(&mut socket).await;
        assert_eq!(
            dial.dials(),
            2,
            "one refused dial, one retry with the new token"
        );
        task.abort();
    }

    fn relay_error(conn_id: &str, code: &str) -> RelayServerEvent {
        RelayServerEvent::Error {
            conn_id: Some(conn_id.to_owned()),
            error: rein_protocol::ConnectErrorBody {
                code: code.to_owned(),
                message: "test".to_owned(),
                hint: None,
            },
        }
    }

    #[tokio::test]
    async fn backpressure_keeps_the_session_and_peer_offline_ends_it() {
        let harness = Harness::new(true).await;
        let context = &harness.context;
        let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
        let (session_tx, mut session_rx) = mpsc::channel(4);
        connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert("c1".to_owned(), session_tx);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let guests = GuestRelay::new(FakeSurface::new(Vec::new()), out_tx.clone());
        let handle = |event| {
            handle_event(
                event,
                &context.state,
                &context.service,
                &context.client,
                &context.registry,
                &connections,
                &out_tx,
                &guests,
            )
        };

        handle(relay_error("c1", "relay_backpressure"))
            .await
            .expect("handled");
        handle(relay_error("c1", "some_future_advisory"))
            .await
            .expect("handled");
        assert!(
            session_rx.try_recv().is_err(),
            "nothing reached the session"
        );
        handle(RelayServerEvent::Frame {
            frame: RelayFrame::data("c1", b"still here".to_vec()),
        })
        .await
        .expect("handled");
        match session_rx.recv().await {
            Some(RelayInbound::Data(packet)) => assert_eq!(packet, b"still here"),
            _ => panic!("the session must still receive data"),
        }

        handle(relay_error("c1", "peer_offline"))
            .await
            .expect("handled");
        assert!(matches!(
            session_rx.recv().await,
            Some(RelayInbound::Error(_))
        ));
        assert!(session_rx.recv().await.is_none(), "the session ends");
    }

    #[tokio::test]
    async fn a_full_session_queue_stalls_neither_other_sessions_nor_pings() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;

        let request = |byte: u8| RelayRequest {
            endpoint: String::new(),
            session_id: [byte; rein_transport::wire::SESSION_ID_LEN],
            role: RelayRole::Client,
            token: None,
        };
        // A session nobody reads: its queue fills and stays full.
        let _stuck = harness
            .context
            .dialer
            .dial("machine-peer", RelayService::SecureMcp, request(1))
            .await
            .expect("dial stuck");
        let mut live = harness
            .context
            .dialer
            .dial("machine-peer", RelayService::SecureMcp, request(2))
            .await
            .expect("dial live");
        let mut opens = Vec::new();
        while opens.len() < 2 {
            if let Some(Ok(Message::Text(text))) = relay.next().await {
                let frame: RelayFrame = serde_json::from_str(&text).expect("frame");
                if frame.kind == RelayFrameKind::Open {
                    opens.push(frame.conn_id);
                }
            }
        }
        let send = |conn_id: &str, packet: &[u8]| {
            Message::Text(
                serde_json::to_string(&RelayServerEvent::Frame {
                    frame: RelayFrame::data(conn_id, packet.to_vec()),
                })
                .expect("json")
                .into(),
            )
        };
        for _ in 0..400 {
            relay.send(send(&opens[0], b"flood")).await.expect("flood");
        }
        relay
            .send(send(&opens[1], b"through"))
            .await
            .expect("live frame");
        let received = tokio::time::timeout(Duration::from_secs(1), live.recv())
            .await
            .expect("the live session is not stuck behind the full one")
            .expect("recv");
        match received {
            Some(LinkFrame::Data { packet, .. }) => assert_eq!(packet, b"through"),
            other => panic!("unexpected {other:?}"),
        }
        // The loop still pings on time.
        let pinged = tokio::time::timeout(PING_INTERVAL + Duration::from_secs(1), async {
            loop {
                match relay.next().await {
                    Some(Ok(Message::Ping(_))) => break,
                    Some(Ok(_)) => {}
                    other => panic!("socket ended: {other:?}"),
                }
            }
        })
        .await;
        assert!(
            pinged.is_ok(),
            "the ping went out while a session queue was full"
        );
        assert_eq!(dial.dials(), 1);
        task.abort();
    }

    /// The next data frame the daemon wrote, in whichever form it used.
    async fn next_data(relay: &mut ServerSocket) -> (bool, RelayFrame) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match relay.next().await {
                    Some(Ok(Message::Binary(bytes))) => {
                        break (
                            true,
                            RelayFrame::decode_binary(&bytes).expect("binary frame"),
                        );
                    }
                    Some(Ok(Message::Text(text))) => {
                        let frame: RelayFrame = serde_json::from_str(&text).expect("frame");
                        if frame.kind == RelayFrameKind::Data {
                            break (false, frame);
                        }
                    }
                    Some(Ok(_)) => {}
                    other => panic!("socket ended: {other:?}"),
                }
            }
        })
        .await
        .expect("a data frame in time")
    }

    #[tokio::test]
    async fn data_goes_binary_once_the_relay_sends_binary_and_both_forms_are_read() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        let mut link = harness
            .context
            .dialer
            .dial(
                "machine-peer",
                RelayService::SecureMcp,
                RelayRequest {
                    endpoint: String::new(),
                    session_id: [5; rein_transport::wire::SESSION_ID_LEN],
                    role: RelayRole::Client,
                    token: None,
                },
            )
            .await
            .expect("dial");
        let conn_id = loop {
            if let Some(Ok(Message::Text(text))) = relay.next().await {
                let frame: RelayFrame = serde_json::from_str(&text).expect("frame");
                if frame.kind == RelayFrameKind::Open {
                    break frame.conn_id;
                }
            }
        };
        let packet = |bytes: &[u8]| LinkFrame::Data {
            session_id: [5; rein_transport::wire::SESSION_ID_LEN],
            packet: bytes.to_vec(),
        };

        // Until the relay has written a binary frame, data goes as JSON: an
        // older relay refuses binary messages.
        link.send(packet(b"first")).await.expect("send");
        assert_eq!(
            next_data(&mut relay).await,
            (false, RelayFrame::data(conn_id.clone(), b"first".to_vec()))
        );

        // A JSON data frame from the relay is read as before.
        relay
            .send(Message::Text(
                serde_json::to_string(&RelayServerEvent::Frame {
                    frame: RelayFrame::data(conn_id.clone(), b"json in".to_vec()),
                })
                .expect("json")
                .into(),
            ))
            .await
            .expect("json in");
        match link.recv().await.expect("recv") {
            Some(LinkFrame::Data { packet, .. }) => assert_eq!(packet, b"json in"),
            other => panic!("unexpected {other:?}"),
        }

        // A binary one is read too, and says the relay takes them.
        relay
            .send(Message::Binary(
                RelayFrame::data(conn_id.clone(), b"binary in".to_vec())
                    .encode_binary()
                    .expect("data")
                    .into(),
            ))
            .await
            .expect("binary in");
        match link.recv().await.expect("recv") {
            Some(LinkFrame::Data { packet, .. }) => assert_eq!(packet, b"binary in"),
            other => panic!("unexpected {other:?}"),
        }
        link.send(packet(b"second")).await.expect("send");
        assert_eq!(
            next_data(&mut relay).await,
            (true, RelayFrame::data(conn_id.clone(), b"second".to_vec()))
        );
        task.abort();
    }

    /// The same session under another account.
    fn other_account(dir: &std::path::Path) -> Credentials {
        Credentials {
            user_id: "user-2".to_owned(),
            device_id: "device-2".to_owned(),
            ..session(dir, 9)
        }
    }

    /// Waits (in virtual time) until `check` holds.
    async fn until(what: &str, check: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !check() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen"));
    }

    fn snapshot_message(devices: Vec<ConnectDevice>) -> Message {
        Message::Text(
            serde_json::to_string(&RelayServerEvent::Snapshot {
                machine_id: "machine-1".to_owned(),
                devices,
            })
            .expect("json")
            .into(),
        )
    }

    /// Whether `key` may make a request that needs `scope` over the LAN.
    fn lan_allows(registry: &DeviceRegistry, key: [u8; KEY_LEN], scope: PairScope) -> bool {
        crate::remote::authorize_scope(registry, &SessionOrigin::secure(key), scope).is_ok()
    }

    /// The computer switches from account A to account B while B's relay
    /// cannot be reached. A's phone loses access the moment the switch
    /// commits, over the LAN too, and a late list from A's old socket cannot
    /// bring it back. A phone paired directly keeps working throughout.
    #[tokio::test]
    async fn switching_the_account_drops_the_previous_accounts_devices_at_once() {
        let harness = Harness::new(true).await;
        let context = &harness.context;
        let (registry, service) = (&context.registry, &context.service);
        let direct = [21u8; KEY_LEN];
        registry
            .insert_direct(direct, PairScope::DEFAULT.to_vec())
            .expect("persist");
        service.allow(direct);
        let a_phone = [22u8; KEY_LEN];
        let a = context.client.credentials().expect("signed in").identity();

        // A's relay answers once; every later dial (B's relay) fails.
        let mut script = vec![None];
        script.extend((0..50).map(|_| Some(DialFailure::failed(RelayLinkError::Unreachable))));
        let (dial, mut servers) = FakeDial::new(script);
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        relay
            .send(snapshot_message(vec![trusted("a-phone", 22)]))
            .await
            .expect("send A's list");
        until("A's phone admitted", || {
            registry.authorization(&a_phone).is_some()
        })
        .await;
        assert!(lan_allows(registry, a_phone, PairScope::Terminal));

        // The switch to B commits.
        let b = other_account(harness.dir.path());
        let b_identity = b.identity();
        context
            .client
            .commit_device_grant(super::super::connect::ApprovedGrant::for_tests(b), None)
            .expect("commit B");
        assert!(registry.authorization(&a_phone).is_none());
        assert!(!service.is_allowed(&a_phone));
        assert!(!lan_allows(registry, a_phone, PairScope::View));
        assert!(lan_allows(registry, direct, PairScope::Terminal));
        assert!(service.is_allowed(&direct));

        // A late list from A's old socket is not applied, however it lands.
        let _ = relay
            .send(snapshot_message(vec![trusted("a-phone", 22)]))
            .await;
        assert!(registry.as_owner(&a, || ()).is_none());
        assert!(registry.as_owner(&b_identity, || ()).is_some());

        // B's relay stays unreachable for a while; nothing changes.
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert!(dial.dials() > 1, "the connector tried B's relay");
        assert!(registry.authorization(&a_phone).is_none());
        assert!(!service.is_allowed(&a_phone));
        assert!(lan_allows(registry, direct, PairScope::Terminal));
        task.abort();
    }

    /// `reind logout` (picked up from disk) and a session rein-connect
    /// refuses each drop the account's devices; signing in again lets the
    /// relay list them again.
    #[tokio::test]
    async fn signing_out_or_a_refused_session_drops_the_accounts_devices() {
        let harness = Harness::new(true).await;
        let context = &harness.context;
        let (registry, service) = (&context.registry, &context.service);
        let phone = [23u8; KEY_LEN];
        let a = context.client.credentials().expect("signed in").identity();
        let list = || {
            registry
                .as_owner(&a, || {
                    apply_snapshot(service, registry, &[trusted("a-phone", 23)]);
                })
                .is_some()
        };
        assert!(list());
        assert!(service.is_allowed(&phone));

        // `reind logout` in another process, picked up by this one.
        Credentials::remove(harness.dir.path()).expect("logout");
        assert!(context.client.reload_credentials());
        assert!(registry.authorization(&phone).is_none());
        assert!(!service.is_allowed(&phone));
        assert!(!list(), "nothing applies while signed out");

        // Signed in again to the same computer entry: its list applies.
        session(harness.dir.path(), 1)
            .save(harness.dir.path())
            .expect("sign in");
        assert!(context.client.reload_credentials());
        assert!(list());
        assert!(service.is_allowed(&phone));

        // rein-connect refuses the session.
        context.client.mark_refused(&a, None);
        assert!(registry.authorization(&phone).is_none());
        assert!(!service.is_allowed(&phone));
        assert!(!list());
    }

    #[tokio::test]
    async fn the_daemon_revoked_while_online_leaves_the_relay_signed_out() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        assert!(harness.context.dialer.session().is_some());

        // Another device in the account removes this computer.
        let revoked = serde_json::to_string(&RelayServerEvent::DeviceRevoked {
            machine_id: "machine-1".to_owned(),
            device_id: "device-1".to_owned(),
        })
        .expect("json");
        relay
            .send(Message::Text(revoked.into()))
            .await
            .expect("send revoke");
        let closed = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match relay.next().await {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await;
        assert!(
            closed.is_ok(),
            "the socket does not stay up as if still signed in"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(harness.status().state, RelayLinkState::SignedOut);
        assert!(
            harness.context.dialer.session().is_none(),
            "a revoked session owns nothing, held alerts included"
        );
        assert!(
            harness.context.client.is_refused(),
            "usage, presence and peer sync stop calling connect with it"
        );
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(dial.dials(), 1, "no redial with a revoked session");
        task.abort();
    }

    #[tokio::test]
    async fn another_devices_revocation_keeps_the_socket() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        let revoked = serde_json::to_string(&RelayServerEvent::DeviceRevoked {
            machine_id: "machine-1".to_owned(),
            device_id: "a-phone".to_owned(),
        })
        .expect("json");
        relay
            .send(Message::Text(revoked.into()))
            .await
            .expect("send revoke");
        let relay = echo_pings(relay);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(harness.status().state, RelayLinkState::Connected);
        assert_eq!(dial.dials(), 1);
        task.abort();
        relay.abort();
    }

    #[tokio::test]
    async fn a_dial_that_finishes_after_another_sign_in_is_never_attached() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        // While the first dial (as account 1) is in flight, `reind login`
        // signs the computer in as account 2.
        let dir = harness.dir.path().to_path_buf();
        *dial.during_dial.lock().unwrap() = Some(Box::new(move || {
            other_account(&dir)
                .save(&dir)
                .expect("save the new account");
        }));
        let task = harness.start(Arc::clone(&dial));
        let mut stale = next_socket(&mut servers, Duration::from_secs(1)).await;
        // The stale socket is dropped without a hello: nothing ran on it.
        match tokio::time::timeout(Duration::from_secs(1), stale.next()).await {
            Ok(None) | Ok(Some(Err(_))) | Ok(Some(Ok(Message::Close(_)))) => {}
            other => panic!("the stale socket carried {other:?}"),
        }
        // The connector dials again at once, as the new account.
        let mut fresh = next_socket(&mut servers, Duration::from_millis(100)).await;
        read_hello(&mut fresh).await;
        assert_eq!(
            harness.context.dialer.session(),
            Some(other_account(harness.dir.path()).identity())
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_stalled_write_never_delays_the_silence_deadline() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        // Enough for the hello, not for the first ping: the relay stops
        // reading and the daemon's next write blocks.
        dial.buffer.store(160, Ordering::SeqCst);
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        let connected = tokio::time::Instant::now();
        let _second = next_socket(&mut servers, Duration::from_secs(60)).await;
        // The read deadline alone, not the write's timeout after it.
        assert_redialled_after_silence(connected.elapsed());
        drop(relay);
        task.abort();
    }

    #[tokio::test]
    async fn a_sign_out_during_a_stalled_write_is_seen_within_the_poll() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        dial.buffer.store(160, Ordering::SeqCst);
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        tokio::time::sleep(PING_INTERVAL + Duration::from_secs(1)).await;
        Credentials::remove(harness.dir.path()).expect("sign out");
        let signed_out = tokio::time::Instant::now();
        while harness.status().state != RelayLinkState::NotSignedIn {
            assert!(
                signed_out.elapsed() <= CREDENTIALS_POLL + Duration::from_secs(3),
                "the sign-out waited for the stalled write"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        drop(relay);
        task.abort();
    }

    fn activity() -> rein_protocol::AgentActivity {
        rein_protocol::AgentActivity {
            thread_id: rein_protocol::ThreadId::new("th_1"),
            thread_title: "Fix the thing".to_owned(),
            project_name: "rein".to_owned(),
            state: rein_protocol::AgentAlertState::Completed,
            at: chrono::Utc::now(),
            transition: uuid::Uuid::now_v7().to_string(),
        }
    }

    #[tokio::test]
    async fn an_alert_counts_as_sent_only_once_written_on_its_own_sessions_socket() {
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        let dialer = &harness.context.dialer;
        let mine = dialer.session().expect("signed in");

        let other = other_account(harness.dir.path()).identity();
        assert!(
            !dialer.publish_activity(activity(), Some(&other)).await,
            "another account's alert never uses this socket"
        );
        assert!(dialer.publish_activity(activity(), Some(&mine)).await);
        let written = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(Ok(Message::Text(text))) = relay.next().await
                    && text.contains("\"activity\"")
                {
                    break;
                }
            }
        })
        .await;
        assert!(written.is_ok(), "the alert frame reached the relay");
        task.abort();
    }

    #[tokio::test]
    async fn an_alert_the_socket_never_writes_is_not_claimed() {
        // A relay that stops reading: the frame is never written, so the
        // alert is not claimed and its caller keeps it.
        let harness = Harness::new(true).await;
        let (dial, mut servers) = FakeDial::new(Vec::new());
        dial.buffer.store(160, Ordering::SeqCst);
        let task = harness.start(Arc::clone(&dial));
        let mut relay = next_socket(&mut servers, Duration::from_secs(1)).await;
        read_hello(&mut relay).await;
        let dialer = &harness.context.dialer;
        let mine = dialer.session().expect("signed in");
        assert!(!dialer.publish_activity(activity(), Some(&mine)).await);
        task.abort();
    }

    #[tokio::test]
    async fn the_status_names_the_connect_url_for_the_sign_in_hint() {
        let harness = Harness::new(true).await;
        let unreachable = Some(DialFailure::failed(RelayLinkError::Unreachable));
        let (dial, _servers) = FakeDial::new(vec![unreachable]);
        let task = harness.start(Arc::clone(&dial));
        tokio::time::sleep(Duration::from_millis(10)).await;
        let status = harness.status();
        assert_eq!(status.state, RelayLinkState::Connecting);
        assert_eq!(status.last_error, Some(RelayLinkError::Unreachable));
        assert!(status.next_retry_at.is_some());
        assert_eq!(
            status.connect_url.as_deref(),
            Some("https://connect.invalid")
        );

        // Signed out by connect: the URL is still there to sign in again.
        Credentials::remove(harness.dir.path()).expect("sign out");
        tokio::time::sleep(CREDENTIALS_POLL * 2).await;
        assert_eq!(harness.status().state, RelayLinkState::NotSignedIn);
        task.abort();
    }

    /// Counts the skill pulls a daemon makes.
    #[derive(Default)]
    struct CountingSkillSync {
        pulls: std::sync::atomic::AtomicUsize,
    }

    /// The session [`CountingSkillSync`] is signed in with.
    fn notice_session(user_id: &str) -> SessionIdentity {
        SessionIdentity {
            sign_in_id: "sign-in-1".into(),
            connect_url: "https://connect.test".to_owned(),
            user_id: user_id.to_owned(),
            device_id: "device-1".to_owned(),
            machine_id: "machine-1".to_owned(),
        }
    }

    #[async_trait::async_trait]
    impl rein_skills::SkillSyncApi for CountingSkillSync {
        async fn push(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPush,
            _revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, rein_skills::SkillError> {
            Ok(rein_protocol::SkillSyncPushResponse {
                enablement: true,
                accepted: Vec::new(),
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: None,
                server_time: chrono::Utc::now(),
            })
        }

        async fn pull(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, rein_skills::SkillError> {
            self.pulls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(rein_protocol::SkillSyncPullResponse {
                enablement: true,
                entries: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("7".into()),
                server_time: chrono::Utc::now(),
                library_sync: None,
            })
        }

        fn session(&self) -> Option<String> {
            Some(notice_session("user-1").sync_session())
        }
    }

    // ADR-135: rein-connect's "another machine changed your skills" makes
    // the daemon pull once, at once (well before its own first sync, which
    // waits for the debounce); an MCP notice has nothing to wake yet, and a
    // notice for a change this daemon already pulled pulls nothing.
    #[tokio::test]
    async fn a_sync_notice_pulls_once_at_once() {
        let data = tempfile::tempdir().expect("data dir");
        let api = Arc::new(CountingSkillSync::default());
        let skills = Arc::new(
            rein_skills::SkillsService::with_layouts(
                data.path(),
                rein_protocol::HostId::new("host_test"),
                Vec::new(),
                Some(Arc::clone(&api) as Arc<dyn rein_skills::SkillSyncApi>),
            )
            .await
            .expect("skills"),
        );
        let task = tokio::spawn(Arc::clone(&skills).run_sync());
        let pulls = || api.pulls.load(std::sync::atomic::Ordering::SeqCst);
        let session = notice_session("user-1");

        sync_notice(
            &skills,
            None,
            &session,
            rein_protocol::LibrarySyncKind::Skills,
            None,
            None,
            None,
        );
        // Until that sync is done (its cursor recorded), not just until its
        // pull went out: a notice before then is one more pull, by design.
        tokio::time::timeout(Duration::from_millis(1500), async {
            while skills.sync_status().state != rein_protocol::SkillSyncState::Synced {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the notice did not pull before the timer would have");
        assert_eq!(pulls(), 1);
        sync_notice(
            &skills,
            None,
            &session,
            rein_protocol::LibrarySyncKind::Mcp,
            None,
            None,
            None,
        );
        sync_notice(
            &skills,
            None,
            &session,
            rein_protocol::LibrarySyncKind::Skills,
            Some("7".into()),
            None,
            None,
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pulls(), 1, "one notice, one pull");

        // The account's switch goes off: the status says so at once and
        // nothing is pulled; on again, it pulls at once.
        sync_notice(
            &skills,
            None,
            &session,
            rein_protocol::LibrarySyncKind::Skills,
            None,
            Some(false),
            Some(1),
        );
        assert_eq!(
            skills.sync_status().state,
            rein_protocol::SkillSyncState::Off
        );
        assert_eq!(skills.library_sync_cached(), Some(false));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pulls(), 1, "off pulls nothing");
        sync_notice(
            &skills,
            None,
            &session,
            rein_protocol::LibrarySyncKind::Skills,
            None,
            Some(true),
            Some(2),
        );
        tokio::time::timeout(Duration::from_millis(1500), async {
            while pulls() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("on again did not pull");

        // Round 4: a notice that came over another account's session (a
        // socket still open across a sign-in) changes nothing here.
        sync_notice(
            &skills,
            None,
            &notice_session("user-2"),
            rein_protocol::LibrarySyncKind::Skills,
            None,
            Some(false),
            Some(9),
        );
        assert_eq!(skills.library_sync_cached(), Some(true));
        assert_ne!(
            skills.sync_status().state,
            rein_protocol::SkillSyncState::Off
        );
        task.abort();
    }
}
