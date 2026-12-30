//! Preview tunnels: one connection's byte streams to the dev servers its
//! threads list (ADR-158).
//!
//! A tunnel is a TCP connection the daemon opens to `127.0.0.1` or `::1` on
//! a port its discovery lists for the thread the client named. It is never a
//! general proxy: the client names a port, not a host, and the port is
//! checked against a current scan right before the dial
//! ([`LocalServerService::verified_endpoints`]). Only the loopback addresses
//! that thread's own sockets listen on are dialled, so a thread on `::1` is
//! never reached through whatever holds `127.0.0.1` on the same port.
//!
//! Bytes travel as `tunnel_data` binary frames. Each direction has a credit
//! window of [`TUNNEL_WINDOW`] bytes: the receiver acknowledges what it
//! consumed with a `tunnel_ack` frame whose `seq` is its running total. The
//! daemon sends the server's bytes only after the client's first ack, which
//! the client sends once it has the stream id, so no byte can arrive before
//! the answer that names its stream. A client that breaks the protocol (sends
//! past its window, queues too many frames, sends after its EOF, or
//! acknowledges bytes it was never sent) loses its tunnel.
//!
//! Server bytes, and the close that follows them, go to the connection's
//! tunnel queue, a queue of their own the writer drains after the main one
//! (ADR-205): a page load never sits in front of a thread's events, and it
//! cannot fill the main queue, whose overflow drops the connection. Acks and
//! the closes the daemon decides on its own stay on the main queue. Acks
//! coalesce: the writer reads a tunnel's latest total when it builds the frame
//! ([`TunnelAck`]), so each tunnel has at most one ack waiting there.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use rein_protocol::{
    BinaryFrame, BinaryKind, ProtoError, ProtoErrorCode, ServerFrame, TUNNEL_CHUNK, TUNNEL_WINDOW,
    ThreadId, TunnelCloseReason,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::LocalServerService;
use crate::server::{Outbound, TunnelAck};

/// How long a dial may take before the port counts as dead.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Open tunnels one connection may hold, counting the ones still opening.
/// A browser opens about six per page.
pub(crate) const MAX_TUNNELS: usize = 64;

/// Client frames one tunnel may have waiting for its server. The window
/// bounds their bytes; this bounds their count, so empty or one-byte frames
/// cannot pile up while the server does not read.
pub(crate) const MAX_QUEUED_FRAMES: usize = 1024;

/// How long a tunnel may carry no byte before a new tunnel may take its place
/// when the connection is at [`MAX_TUNNELS`] (ADR-205). Browsers keep idle
/// sockets open, and they would otherwise hold places for good. An idle tunnel
/// is never closed while there is room: a dev server's quiet HMR socket ends
/// in a page reload when it closes.
pub(crate) const IDLE_RECLAIM: Duration = Duration::from_secs(5 * 60);

/// The error a request gets while the setting is off.
pub(crate) fn tunnel_off() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Forbidden,
        "the preview tunnel is turned off on this computer",
        "Turn on Settings → Sharing & access → Preview tunnel on that computer",
    )
}

fn not_listed(port: u16) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Forbidden,
        format!("port {port} is not a server this thread started"),
        "Open a server from the thread's Servers list",
    )
}

fn not_checked(port: u16) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Internal,
        format!("this computer could not check who listens on port {port} right now"),
        "Try again in a moment",
    )
}

fn connection_gone() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Internal,
        "the connection closed before the tunnel opened",
        "Open the preview again",
    )
}

/// Dials the first of `endpoints` that answers. Each is a loopback address a
/// scan just saw the thread's server listen on; anything else is skipped.
pub(crate) async fn dial(port: u16, endpoints: &[SocketAddr]) -> Result<TcpStream, ProtoError> {
    let mut last = None;
    for &address in endpoints {
        if !address.ip().is_loopback() || address.port() != port {
            continue;
        }
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(error)) => last = Some(error.to_string()),
            Err(_) => last = Some("the connection timed out".into()),
        }
    }
    Err(ProtoError::new(
        ProtoErrorCode::NotFound,
        format!(
            "nothing accepted a connection on port {port}: {}",
            last.unwrap_or_default()
        ),
        "Check that the server is still running, then reload",
    ))
}

/// Resolves once the setting is off (or the service is gone).
async fn turned_off(enabled: &mut watch::Receiver<bool>) {
    loop {
        if !*enabled.borrow_and_update() {
            return;
        }
        if enabled.changed().await.is_err() {
            return;
        }
    }
}

struct TunnelEntry {
    /// Client bytes for the server; an empty chunk is the client's EOF.
    to_server: mpsc::Sender<Vec<u8>>,
    /// Client bytes received on this tunnel.
    received: u64,
    /// The client sent its EOF; nothing may follow it.
    eof: bool,
    /// Client bytes the writer has handed to the server.
    written: Arc<AtomicU64>,
    /// Server bytes sent to the client so far; no ack may pass it.
    sent: Arc<AtomicU64>,
    /// The client's running total of server bytes it consumed.
    client_acked: watch::Sender<Option<u64>>,
    /// When a byte last crossed, in milliseconds since [`Inner::epoch`].
    active: Arc<AtomicU64>,
    task: JoinHandle<()>,
}

struct Inner {
    next: u32,
    open: HashMap<u32, TunnelEntry>,
    /// Opens still checking or dialling; they count toward [`MAX_TUNNELS`].
    pending: usize,
    /// What [`TunnelEntry::active`] counts from.
    epoch: Instant,
    /// [`IDLE_RECLAIM`], shorter in tests.
    idle_reclaim: Duration,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            next: 0,
            open: HashMap::new(),
            pending: 0,
            epoch: Instant::now(),
            idle_reclaim: IDLE_RECLAIM,
        }
    }
}

impl Inner {
    fn now(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The open tunnel idle the longest, if it has been idle long enough to
    /// give its place to a new one.
    fn reclaimable(&self) -> Option<u32> {
        let now = self.now();
        let limit = u64::try_from(self.idle_reclaim.as_millis()).unwrap_or(u64::MAX);
        self.open
            .iter()
            .map(|(id, entry)| {
                (
                    *id,
                    now.saturating_sub(entry.active.load(Ordering::Relaxed)),
                )
            })
            .filter(|(_, idle)| *idle >= limit)
            .max_by_key(|(_, idle)| *idle)
            .map(|(id, _)| id)
    }
}

/// Marks a tunnel active now.
fn touch(active: &AtomicU64, epoch: Instant) {
    let now = u64::try_from(epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
    active.store(now, Ordering::Relaxed);
}

/// A place among a connection's tunnels, held while one opens.
struct Reservation {
    inner: Arc<Mutex<Inner>>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.pending = inner.pending.saturating_sub(1);
    }
}

/// The tunnels one connection opened. Dropping it ends them all.
pub(crate) struct ConnectionTunnels {
    inner: Arc<Mutex<Inner>>,
    /// The connection's main queue: acks and the daemon's own closes.
    tx: mpsc::Sender<Outbound>,
    /// The connection's tunnel queue: server bytes and the close after them.
    tunnel: mpsc::Sender<Outbound>,
    /// Set once the connection's socket stops reading. The connection's
    /// writer may still be draining (and a pending open holds a sender of its
    /// queue), so a closed queue cannot be what tells an open to give up.
    gone: watch::Sender<bool>,
}

impl ConnectionTunnels {
    /// Tunnels whose bytes share the main queue, as before ADR-205.
    #[cfg(test)]
    pub(crate) fn new(tx: mpsc::Sender<Outbound>) -> Self {
        Self::with_tunnel_queue(tx.clone(), tx)
    }

    pub(crate) fn with_tunnel_queue(
        tx: mpsc::Sender<Outbound>,
        tunnel: mpsc::Sender<Outbound>,
    ) -> Self {
        Self {
            inner: Arc::default(),
            tx,
            tunnel,
            gone: watch::channel(false).0,
        }
    }

    /// The connection's socket closed: opens still checking or dialling give
    /// up, and none starts after this.
    pub(crate) fn connection_closed(&self) {
        self.gone.send_replace(true);
    }

    /// Resolves once [`Self::connection_closed`] was called.
    async fn closed(&self) {
        let mut gone = self.gone.subscribe();
        let _ = gone.wait_for(|gone| *gone).await;
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn reserve(&self) -> Result<Reservation, ProtoError> {
        let mut inner = self.lock();
        if inner.open.len() + inner.pending >= MAX_TUNNELS {
            // A tunnel idle for long gives its place up (ADR-205).
            if let Some(idle) = inner.reclaimable() {
                if let Some(entry) = inner.open.remove(&idle) {
                    entry.task.abort();
                    self.tell_closed(idle, TunnelCloseReason::Closed);
                }
            }
        }
        if inner.open.len() + inner.pending >= MAX_TUNNELS {
            return Err(ProtoError::new(
                ProtoErrorCode::RateLimited,
                "this connection has too many preview tunnels open",
                "Close a preview, then try again",
            ));
        }
        inner.pending += 1;
        Ok(Reservation {
            inner: Arc::clone(&self.inner),
        })
    }

    /// Opens a tunnel to one of `thread_id`'s listed ports.
    ///
    /// The scope check is the caller's (the request's `terminal` scope). The
    /// open takes its place among the connection's tunnels before it waits
    /// for anything, and gives up as soon as the setting turns off or the
    /// connection's socket closes, so no dial starts after either.
    pub(crate) async fn open_waiting(
        &self,
        service: &LocalServerService,
        thread_id: &ThreadId,
        port: u16,
    ) -> Result<(u32, oneshot::Sender<()>), ProtoError> {
        let mut enabled = service.tunnel_watch();
        if !*enabled.borrow_and_update() {
            return Err(tunnel_off());
        }
        if *self.gone.borrow() {
            return Err(connection_gone());
        }
        let reservation = self.reserve()?;
        let connect = async {
            let Some(endpoints) = service.verified_endpoints(thread_id, port).await else {
                return Err(not_checked(port));
            };
            if endpoints.is_empty() {
                return Err(not_listed(port));
            }
            crate::server::check_effect()?;
            dial(port, &endpoints).await
        };
        let stream = tokio::select! {
            biased;
            () = turned_off(&mut enabled) => return Err(tunnel_off()),
            () = self.closed() => return Err(connection_gone()),
            () = self.tx.closed() => return Err(connection_gone()),
            stream = connect => stream?,
        };
        // The setting or the connection may have changed during the dial.
        if !*enabled.borrow_and_update() {
            return Err(tunnel_off());
        }
        if *self.gone.borrow() {
            return Err(connection_gone());
        }
        crate::server::check_effect()?;
        let waiting = self.start_waiting(stream, enabled);
        drop(reservation);
        Ok(waiting)
    }

    #[cfg(test)]
    pub(crate) async fn open(
        &self,
        service: &LocalServerService,
        thread_id: &ThreadId,
        port: u16,
    ) -> Result<u32, ProtoError> {
        let (id, start) = self.open_waiting(service, thread_id, port).await?;
        let _ = start.send(());
        Ok(id)
    }

    #[cfg(test)]
    pub(crate) fn start(&self, stream: TcpStream, enabled: watch::Receiver<bool>) -> u32 {
        let (id, start) = self.start_waiting(stream, enabled);
        let _ = start.send(());
        id
    }

    /// Keep even unsolicited server bytes behind the reply naming this tunnel.
    fn start_waiting(
        &self,
        stream: TcpStream,
        enabled: watch::Receiver<bool>,
    ) -> (u32, oneshot::Sender<()>) {
        let (to_server, from_client) = mpsc::channel(MAX_QUEUED_FRAMES);
        let written = Arc::new(AtomicU64::new(0));
        let sent = Arc::new(AtomicU64::new(0));
        let (client_acked, acks) = watch::channel(None);
        let mut inner = self.lock();
        inner.next = inner.next.wrapping_add(1).max(1);
        let stream_id = inner.next;
        let active = Arc::new(AtomicU64::new(inner.now()));
        let (start, opened) = oneshot::channel::<()>();
        let pumps = run(
            stream_id,
            stream,
            Pumps {
                from_client,
                written: Arc::clone(&written),
                sent: Arc::clone(&sent),
                acks,
                enabled,
                active: Arc::clone(&active),
                epoch: inner.epoch,
            },
            Queues {
                main: self.tx.clone(),
                tunnel: self.tunnel.clone(),
            },
            Arc::downgrade(&self.inner),
        );
        let task = tokio::spawn(async move {
            if opened.await.is_ok() {
                pumps.await;
            }
        });
        inner.open.insert(
            stream_id,
            TunnelEntry {
                to_server,
                received: 0,
                eof: false,
                written,
                sent,
                client_acked,
                active,
                task,
            },
        );
        (stream_id, start)
    }

    /// No close notice is due to a client that never received the id.
    pub(crate) fn discard(&self, stream_id: u32) {
        if let Some(entry) = self.lock().open.remove(&stream_id) {
            entry.task.abort();
        }
    }

    /// Retire the previous engine's streams without reusing their ids.
    pub(crate) fn end_streams(&self) {
        for (_, entry) in self.lock().open.drain() {
            entry.task.abort();
        }
    }

    /// Tells the client a tunnel closed. The frame waits for room rather than
    /// being dropped when the connection's queue is full.
    fn tell_closed(&self, stream_id: u32, reason: TunnelCloseReason) {
        let frame = Outbound::Text(closed_frame(stream_id, reason));
        if let Err(mpsc::error::TrySendError::Full(frame)) = self.tx.try_send(frame) {
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let _ = tx.send(frame).await;
            });
        }
    }

    /// Ends a tunnel whose client broke the protocol.
    fn fail(&self, mut inner: MutexGuard<'_, Inner>, stream_id: u32) {
        let entry = inner.open.remove(&stream_id);
        drop(inner);
        if let Some(entry) = entry {
            entry.task.abort();
            self.tell_closed(stream_id, TunnelCloseReason::ProtocolError);
        }
    }

    /// Closes a tunnel this connection opened. Unknown ids are already closed.
    pub(crate) fn close(&self, stream_id: u32) {
        let entry = self.lock().open.remove(&stream_id);
        if let Some(entry) = entry {
            entry.task.abort();
            self.tell_closed(stream_id, TunnelCloseReason::Closed);
        }
    }

    /// Client bytes for a tunnel's server; an empty payload is its EOF.
    pub(crate) fn data(&self, stream_id: u32, payload: Vec<u8>) -> Result<(), ProtoError> {
        let mut inner = self.lock();
        let epoch = inner.epoch;
        let Some(entry) = inner.open.get_mut(&stream_id) else {
            return Err(ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("tunnel {stream_id} is not open on this connection"),
                "Open the preview again",
            ));
        };
        touch(&entry.active, epoch);
        // Nothing may follow the client's EOF, not even a second one.
        let mut broken = entry.eof;
        entry.eof |= payload.is_empty();
        entry.received += payload.len() as u64;
        let in_flight = entry
            .received
            .saturating_sub(entry.written.load(Ordering::SeqCst));
        broken |= in_flight > TUNNEL_WINDOW;
        if !broken {
            match entry.to_server.try_send(payload) {
                Ok(()) => {}
                // Frames past the queue's bound, however small.
                Err(mpsc::error::TrySendError::Full(_)) => broken = true,
                // The writer is done: the tunnel is closing and says so.
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        if broken {
            self.fail(inner, stream_id);
        }
        Ok(())
    }

    /// The client's running total of server bytes it consumed. A total past
    /// what was sent would give the server credit for bytes the client never
    /// had, so it ends the tunnel.
    pub(crate) fn ack(&self, stream_id: u32, total: u64) {
        let inner = self.lock();
        let Some(entry) = inner.open.get(&stream_id) else {
            return;
        };
        if total > entry.sent.load(Ordering::SeqCst) {
            self.fail(inner, stream_id);
            return;
        }
        entry.client_acked.send_modify(|acked| {
            // Totals only grow; a stale or reordered ack changes nothing.
            *acked = Some(acked.map_or(total, |current| current.max(total)));
        });
    }

    #[cfg(test)]
    fn set_idle_reclaim(&self, after: Duration) {
        self.lock().idle_reclaim = after;
    }

    #[cfg(test)]
    pub(crate) fn open_count(&self) -> usize {
        self.lock().open.len()
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.lock().pending
    }
}

impl Drop for ConnectionTunnels {
    fn drop(&mut self) {
        self.end_streams();
    }
}

fn closed_frame(stream_id: u32, reason: TunnelCloseReason) -> String {
    serde_json::to_string(&ServerFrame::TunnelClosed { stream_id, reason })
        .expect("a close frame serialises")
}

struct Pumps {
    from_client: mpsc::Receiver<Vec<u8>>,
    written: Arc<AtomicU64>,
    sent: Arc<AtomicU64>,
    acks: watch::Receiver<Option<u64>>,
    enabled: watch::Receiver<bool>,
    active: Arc<AtomicU64>,
    epoch: Instant,
}

/// Where a tunnel's frames go (see the module docs).
struct Queues {
    main: mpsc::Sender<Outbound>,
    tunnel: mpsc::Sender<Outbound>,
}

/// Why one direction stopped early.
enum Stop {
    /// The connection to the client is gone; nothing can be told.
    ClientGone,
    Failed(String),
}

/// When a tunnel acks the client bytes its server took: at the end of each
/// burst, and inside a long one once half a window is unacknowledged, so the
/// client's window slides instead of stopping once per window.
#[derive(Default)]
struct AckPace {
    acked: u64,
}

impl AckPace {
    /// After a write inside a burst: the total to ack now, if any.
    fn mid_burst(&mut self, total: u64) -> Option<u64> {
        (total.saturating_sub(self.acked) >= TUNNEL_WINDOW / 2).then(|| self.take(total))
    }

    /// The burst ended (or the client's EOF came): the total to ack, if any.
    fn burst_end(&mut self, total: u64) -> Option<u64> {
        (total > self.acked).then(|| self.take(total))
    }

    fn take(&mut self, total: u64) -> u64 {
        self.acked = total;
        total
    }
}

/// Puts `total` in the tunnel's ack, queueing it on the main queue unless an
/// ack of this tunnel already waits there (it will carry `total`).
async fn queue_ack(
    main: &mpsc::Sender<Outbound>,
    ack: &Arc<TunnelAck>,
    total: u64,
) -> Result<(), Stop> {
    if ack.offer(total)
        && main
            .send(Outbound::TunnelAck(Arc::clone(ack)))
            .await
            .is_err()
    {
        return Err(Stop::ClientGone);
    }
    Ok(())
}

async fn run(
    stream_id: u32,
    stream: TcpStream,
    pumps: Pumps,
    queues: Queues,
    tunnels: Weak<Mutex<Inner>>,
) {
    let Pumps {
        mut from_client,
        written,
        sent: sent_total,
        mut acks,
        mut enabled,
        active,
        epoch,
    } = pumps;
    let Queues { main, tunnel } = queues;
    let (mut read, mut write) = stream.into_split();

    let to_client = {
        let tunnel = tunnel.clone();
        let active = Arc::clone(&active);
        async move {
            // Nothing goes out before the client's first ack: it proves the
            // client has the stream id.
            let mut acked = loop {
                if let Some(total) = *acks.borrow_and_update() {
                    break total;
                }
                if acks.changed().await.is_err() {
                    return Err(Stop::ClientGone);
                }
            };
            let mut sent: u64 = 0;
            let mut buffer = vec![0u8; TUNNEL_CHUNK];
            loop {
                while sent.saturating_sub(acked) >= TUNNEL_WINDOW {
                    if acks.changed().await.is_err() {
                        return Err(Stop::ClientGone);
                    }
                    acked = acks.borrow_and_update().unwrap_or(acked);
                }
                let room = (TUNNEL_WINDOW - sent.saturating_sub(acked)).min(TUNNEL_CHUNK as u64);
                let read_bytes = read
                    .read(&mut buffer[..room as usize])
                    .await
                    .map_err(|error| Stop::Failed(error.to_string()))?;
                let mut frame = BinaryFrame::new(BinaryKind::TunnelData, stream_id, sent);
                frame.payload = buffer[..read_bytes].to_vec();
                // Counted before it goes, so an ack for it is never early.
                sent_total.store(sent + read_bytes as u64, Ordering::SeqCst);
                touch(&active, epoch);
                if tunnel.send(Outbound::Binary(frame.encode())).await.is_err() {
                    return Err(Stop::ClientGone);
                }
                if read_bytes == 0 {
                    // The server's EOF went out as an empty frame.
                    return Ok(());
                }
                sent += read_bytes as u64;
                acked = acks.borrow_and_update().unwrap_or(acked);
            }
        }
    };

    let to_server = {
        let main = main.clone();
        async move {
            let ack = TunnelAck::new(stream_id);
            let mut total: u64 = 0;
            let mut pace = AckPace::default();
            while let Some(mut chunk) = from_client.recv().await {
                // Every chunk already waiting is written before one ack
                // covers them all; a long burst also acks each half window,
                // so a client that sends without pause keeps its credit.
                loop {
                    if chunk.is_empty() {
                        if let Some(total) = pace.burst_end(total) {
                            queue_ack(&main, &ack, total).await?;
                        }
                        write
                            .shutdown()
                            .await
                            .map_err(|error| Stop::Failed(error.to_string()))?;
                        return Ok(());
                    }
                    write
                        .write_all(&chunk)
                        .await
                        .map_err(|error| Stop::Failed(error.to_string()))?;
                    total += chunk.len() as u64;
                    written.store(total, Ordering::SeqCst);
                    touch(&active, epoch);
                    if let Some(total) = pace.mid_burst(total) {
                        queue_ack(&main, &ack, total).await?;
                    }
                    match from_client.try_recv() {
                        Ok(next) => chunk = next,
                        Err(_) => break,
                    }
                }
                if let Some(total) = pace.burst_end(total) {
                    queue_ack(&main, &ack, total).await?;
                }
            }
            // The entry was removed: the tunnel is closing.
            Ok(())
        }
    };

    let reason = tokio::select! {
        result = async { tokio::try_join!(to_client, to_server) } => match result {
            Ok(_) => Some(TunnelCloseReason::Closed),
            Err(Stop::ClientGone) => None,
            Err(Stop::Failed(message)) => Some(TunnelCloseReason::Failed { message }),
        },
        () = turned_off(&mut enabled) => Some(TunnelCloseReason::TurnedOff),
    };
    if let Some(tunnels) = tunnels.upgrade() {
        tunnels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .open
            .remove(&stream_id);
    }
    if let Some(reason) = reason {
        // On the tunnel queue, behind the server's last bytes, so the client never
        // hears of the close before it has everything.
        let _ = tunnel
            .send(Outbound::Text(closed_frame(stream_id, reason)))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::scan::{Bind, Listening};
    use super::super::tests::{agent_root, root, service_with, two_thread_probe, vite_probe};
    use super::*;
    use std::sync::atomic::Ordering;
    use tokio::net::TcpListener;

    async fn next_frame(rx: &mut mpsc::Receiver<Outbound>) -> Outbound {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a frame in time")
            .expect("the connection is open")
    }

    fn binary(outbound: Outbound) -> BinaryFrame {
        match outbound {
            Outbound::Screen(bytes, _) | Outbound::Binary(bytes) => {
                BinaryFrame::decode(&bytes).unwrap()
            }
            Outbound::TunnelAck(ack) => BinaryFrame::decode(&ack.frame()).unwrap(),
            Outbound::Text(text) | Outbound::Bulk(text) | Outbound::Reply { text, .. } => {
                panic!("expected binary, got {text}")
            }
        }
    }

    fn closed(outbound: Outbound) -> TunnelCloseReason {
        match outbound {
            Outbound::Text(text) => match serde_json::from_str::<ServerFrame>(&text).unwrap() {
                ServerFrame::TunnelClosed { reason, .. } => reason,
                other => panic!("expected tunnel_closed, got {other:?}"),
            },
            Outbound::Screen(..)
            | Outbound::Binary(_)
            | Outbound::TunnelAck(_)
            | Outbound::Bulk(_)
            | Outbound::Reply { .. } => {
                panic!("expected a close frame")
            }
        }
    }

    /// A one-request HTTP-ish echo server: reads until the client's EOF,
    /// answers with what it read, then closes.
    async fn echo_server() -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            socket.read_to_end(&mut request).await.unwrap();
            socket.write_all(b"echo:").await.unwrap();
            socket.write_all(&request).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        (port, task)
    }

    #[tokio::test]
    async fn a_discarded_open_never_starts_its_pumps_or_reuses_the_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let tunnels = ConnectionTunnels::new(tx);
        let (_enabled, enabled) = watch::channel(true);
        let stream = TcpStream::connect(address).await.unwrap();
        let (id, mut start) = tunnels.start_waiting(stream, enabled.clone());
        tunnels.discard(id);
        start.closed().await;
        assert_eq!(tunnels.open_count(), 0);
        assert!(rx.try_recv().is_err());

        let stream = TcpStream::connect(address).await.unwrap();
        let (next, mut start) = tunnels.start_waiting(stream, enabled);
        assert_ne!(id, next);
        tunnels.end_streams();
        start.closed().await;
        assert_eq!(tunnels.open_count(), 0);
    }

    #[tokio::test]
    async fn bytes_cross_both_ways_and_the_server_s_wait_for_the_first_ack() {
        let (port, server) = echo_server().await;
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, mut rx) = mpsc::channel(64);
        let tunnels = ConnectionTunnels::new(tx);
        let id = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        tunnels
            .data(id, b"GET / HTTP/1.1\r\n\r\n".to_vec())
            .unwrap();
        tunnels.data(id, Vec::new()).unwrap();
        // The write is acknowledged with the running total.
        let ack = binary(next_frame(&mut rx).await);
        assert_eq!(ack.kind, BinaryKind::TunnelAck);
        assert_eq!(ack.seq, 18);
        server.await.unwrap();
        // The server has answered and closed, but nothing came out yet.
        assert!(rx.try_recv().is_err());
        tunnels.ack(id, 0);
        let mut body = Vec::new();
        loop {
            let frame = binary(next_frame(&mut rx).await);
            assert_eq!(frame.kind, BinaryKind::TunnelData);
            assert_eq!(frame.stream_id, id);
            if frame.payload.is_empty() {
                break;
            }
            body.extend_from_slice(&frame.payload);
        }
        assert_eq!(body, b"echo:GET / HTTP/1.1\r\n\r\n");
        assert_eq!(closed(next_frame(&mut rx).await), TunnelCloseReason::Closed);
        assert_eq!(tunnels.open_count(), 0);
        service.stop();
    }

    #[tokio::test]
    async fn a_port_the_thread_did_not_start_is_refused_before_any_dial() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        // The thread's only server is on another port.
        let service = service_with(
            dir.path(),
            vite_probe(other.wrapping_add(1)),
            vec![agent_root("t1")],
        );
        service.start();
        let (tx, _rx) = mpsc::channel(8);
        let tunnels = ConnectionTunnels::new(tx);
        let error = tunnels
            .open(&service, &ThreadId::new("t1"), other)
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Forbidden);
        assert!(error.message.contains("not a server this thread started"));
        // Nothing connected to it.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), listener.accept())
                .await
                .is_err()
        );
        // Another thread cannot borrow t1's server either.
        let error = tunnels
            .open(&service, &ThreadId::new("t2"), other.wrapping_add(1))
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Forbidden);
        service.stop();
    }

    #[tokio::test]
    async fn the_setting_off_refuses_new_tunnels_and_closes_open_ones() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _accept = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(socket);
        });
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, mut rx) = mpsc::channel(8);
        let tunnels = ConnectionTunnels::new(tx);
        tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        service.set_tunnel_enabled(false).unwrap();
        assert_eq!(
            closed(next_frame(&mut rx).await),
            TunnelCloseReason::TurnedOff
        );
        let error = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap_err();
        assert_eq!(error.message, tunnel_off().message);
        service.stop();
    }

    #[tokio::test]
    async fn a_client_past_its_window_loses_the_tunnel() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accepts and never reads, so nothing the client sends is written.
        let _accept = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(socket);
        });
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, mut rx) = mpsc::channel(64);
        let tunnels = ConnectionTunnels::new(tx);
        let id = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        // The sender is ahead of the writer no matter how fast it runs:
        // one window plus a byte arrives in one call.
        tunnels
            .data(id, vec![0u8; TUNNEL_WINDOW as usize + 1])
            .unwrap();
        loop {
            match next_frame(&mut rx).await {
                Outbound::Screen(..)
                | Outbound::Binary(_)
                | Outbound::TunnelAck(_)
                | Outbound::Bulk(_)
                | Outbound::Reply { .. } => continue,
                text => {
                    assert_eq!(closed(text), TunnelCloseReason::ProtocolError);
                    break;
                }
            }
        }
        assert_eq!(tunnels.open_count(), 0);
        service.stop();
    }

    #[tokio::test]
    async fn dial_reaches_only_the_loopback_addresses_it_is_given() {
        // A port nothing listens on fails cleanly.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let v4 = SocketAddr::from(([127, 0, 0, 1], port));
        let error = dial(port, &[v4]).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::NotFound);
        // A listener is not reached through an address that is not loopback,
        // or that names another port.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let lan = SocketAddr::from(([10, 0, 0, 1], port));
        let other = SocketAddr::from(([127, 0, 0, 1], port.wrapping_add(1)));
        assert!(dial(port, &[lan, other]).await.is_err());
        assert!(dial(port, &[]).await.is_err());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }

    /// A listener that accepts and holds each connection without reading.
    async fn holding_listener(listener: TcpListener) -> mpsc::UnboundedReceiver<TcpStream> {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                if tx.send(socket).is_err() {
                    break;
                }
            }
        });
        rx
    }

    fn nothing_accepted(accepted: &mut mpsc::UnboundedReceiver<TcpStream>) -> bool {
        matches!(
            accepted.try_recv(),
            Err(mpsc::error::TryRecvError::Empty | mpsc::error::TryRecvError::Disconnected)
        )
    }

    #[tokio::test]
    async fn a_port_another_thread_took_after_the_watch_ended_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut accepted = holding_listener(listener).await;
        let dir = tempfile::tempdir().unwrap();
        let probe = two_thread_probe(port);
        let service = service_with(
            dir.path(),
            Arc::clone(&probe),
            vec![root("t1", 100), root("t2", 200)],
        );
        service.start();
        let t1 = ThreadId::new("t1");
        // The panel watched t1 and saw its server, then stopped watching,
        // and that scan is past the trust window by now.
        let (guard, _rx) = service.watch();
        assert_eq!(service.fresh(&t1).await[0].port, port);
        drop(guard);
        service.age_last_scan();
        // t1's server exits and t2's takes the port.
        *probe.listening.lock().unwrap() = vec![Listening {
            pid: 201,
            port,
            bind: Bind::Loopback4,
        }];
        let (tx, _out) = mpsc::channel(8);
        let tunnels = ConnectionTunnels::new(tx);
        let error = tunnels.open(&service, &t1, port).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Forbidden);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(nothing_accepted(&mut accepted));
        // A scan that fails refuses too, rather than trusting the old list.
        service.age_last_scan();
        probe.fail.store(true, Ordering::SeqCst);
        let error = tunnels
            .open(&service, &ThreadId::new("t2"), port)
            .await
            .unwrap_err();
        assert!(error.message.contains("could not check"), "{error:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(nothing_accepted(&mut accepted));
        service.stop();
    }

    #[tokio::test]
    async fn each_thread_is_dialled_on_its_own_family() {
        // One port on both families, held by two different threads.
        let v4 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = v4.local_addr().unwrap().port();
        let Ok(v6) = TcpListener::bind(("::1", port)).await else {
            eprintln!("no IPv6 loopback here; skipped");
            return;
        };
        let mut on_v4 = holding_listener(v4).await;
        let mut on_v6 = holding_listener(v6).await;
        let dir = tempfile::tempdir().unwrap();
        let probe = two_thread_probe(port);
        *probe.listening.lock().unwrap() = vec![
            Listening {
                pid: 101,
                port,
                bind: Bind::Loopback6,
            },
            Listening {
                pid: 201,
                port,
                bind: Bind::Loopback4,
            },
        ];
        let service = service_with(dir.path(), probe, vec![root("t1", 100), root("t2", 200)]);
        service.start();
        let (tx, _out) = mpsc::channel(8);
        let tunnels = ConnectionTunnels::new(tx);
        // t1 listens on ::1 only: it is reached there, never on 127.0.0.1.
        tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        let socket = tokio::time::timeout(Duration::from_secs(5), on_v6.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(socket.local_addr().unwrap().is_ipv6());
        assert!(nothing_accepted(&mut on_v4));
        tunnels
            .open(&service, &ThreadId::new("t2"), port)
            .await
            .unwrap();
        let socket = tokio::time::timeout(Duration::from_secs(5), on_v4.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(socket.local_addr().unwrap().is_ipv4());
        assert!(nothing_accepted(&mut on_v6));
        service.stop();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opens_waiting_on_a_scan_hold_the_cap_and_end_when_the_setting_turns_off() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut accepted = holding_listener(listener).await;
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(port);
        probe.paused.store(true, Ordering::SeqCst);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let (tx, _out) = mpsc::channel(8);
        let tunnels = Arc::new(ConnectionTunnels::new(tx));
        let mut opens = Vec::new();
        for _ in 0..MAX_TUNNELS {
            let tunnels = Arc::clone(&tunnels);
            let service = Arc::clone(&service);
            opens.push(tokio::spawn(async move {
                tunnels.open(&service, &ThreadId::new("t1"), port).await
            }));
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tunnels.pending_count() < MAX_TUNNELS {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the opens did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Every place is taken by an open that has not dialled yet.
        let error = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::RateLimited);
        service.set_tunnel_enabled(false).unwrap();
        for open in opens {
            let error = tokio::time::timeout(Duration::from_secs(5), open)
                .await
                .expect("a pending open ends when the setting turns off")
                .unwrap()
                .unwrap_err();
            assert_eq!(error.message, tunnel_off().message);
        }
        assert_eq!(tunnels.pending_count(), 0);
        probe.paused.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(nothing_accepted(&mut accepted));
        assert_eq!(tunnels.open_count(), 0);
        service.stop();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_open_ends_when_its_connection_closes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut accepted = holding_listener(listener).await;
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(port);
        probe.paused.store(true, Ordering::SeqCst);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        let (tx, out) = mpsc::channel(8);
        let tunnels = Arc::new(ConnectionTunnels::new(tx));
        let open = {
            let tunnels = Arc::clone(&tunnels);
            let service = Arc::clone(&service);
            tokio::spawn(async move { tunnels.open(&service, &ThreadId::new("t1"), port).await })
        };
        while tunnels.pending_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(out);
        let error = tokio::time::timeout(Duration::from_secs(5), open)
            .await
            .expect("the open ends with its connection")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.message, connection_gone().message);
        assert_eq!(tunnels.pending_count(), 0);
        probe.paused.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(nothing_accepted(&mut accepted));
        service.stop();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_disconnect_cancels_a_pending_open_while_the_writer_still_runs() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut accepted = holding_listener(listener).await;
        let dir = tempfile::tempdir().unwrap();
        let probe = vite_probe(port);
        probe.paused.store(true, Ordering::SeqCst);
        let service = service_with(dir.path(), Arc::clone(&probe), vec![agent_root("t1")]);
        service.start();
        // The writer's queue stays open, as it does while the connection's
        // writer drains: only the socket's end can stop the open.
        let (tx, _writer) = mpsc::channel(8);
        let servers = Arc::new(crate::local_servers::ConnectionServers::new(tx));
        let open = {
            let servers = Arc::clone(&servers);
            let service = Arc::clone(&service);
            tokio::spawn(async move {
                servers
                    .tunnels
                    .open(&service, &ThreadId::new("t1"), port)
                    .await
            })
        };
        while servers.tunnels.pending_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        servers.close();
        let error = tokio::time::timeout(Duration::from_secs(5), open)
            .await
            .expect("the open ends when the socket closes")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.message, connection_gone().message);
        assert_eq!(servers.tunnels.pending_count(), 0);
        probe.paused.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(nothing_accepted(&mut accepted));
        // And no open starts after it.
        let error = servers
            .tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap_err();
        assert_eq!(error.message, connection_gone().message);
        assert!(nothing_accepted(&mut accepted));
        service.stop();
    }

    /// Opens a tunnel to a server that accepts and never reads or writes.
    async fn stalled_server_tunnel() -> (
        ConnectionTunnels,
        u32,
        mpsc::Receiver<Outbound>,
        mpsc::UnboundedReceiver<TcpStream>,
        Arc<LocalServerService>,
        tempfile::TempDir,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = holding_listener(listener).await;
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, rx) = mpsc::channel(4096);
        let tunnels = ConnectionTunnels::new(tx);
        let id = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        (tunnels, id, rx, accepted, service, dir)
    }

    /// Skips binary frames until a close frame.
    async fn close_reason(rx: &mut mpsc::Receiver<Outbound>) -> TunnelCloseReason {
        loop {
            match next_frame(rx).await {
                Outbound::Screen(..)
                | Outbound::Binary(_)
                | Outbound::TunnelAck(_)
                | Outbound::Bulk(_)
                | Outbound::Reply { .. } => continue,
                text => return closed(text),
            }
        }
    }

    #[tokio::test]
    async fn a_second_eof_or_data_after_eof_ends_the_tunnel() {
        let (tunnels, id, mut rx, _accepted, service, _dir) = stalled_server_tunnel().await;
        tunnels.data(id, b"GET /".to_vec()).unwrap();
        tunnels.data(id, Vec::new()).unwrap();
        assert_eq!(tunnels.open_count(), 1);
        tunnels.data(id, Vec::new()).unwrap();
        assert_eq!(
            close_reason(&mut rx).await,
            TunnelCloseReason::ProtocolError
        );
        assert_eq!(tunnels.open_count(), 0);

        let (tunnels, id, mut rx, _accepted, _service, _dir) = stalled_server_tunnel().await;
        tunnels.data(id, Vec::new()).unwrap();
        tunnels.data(id, b"late".to_vec()).unwrap();
        assert_eq!(
            close_reason(&mut rx).await,
            TunnelCloseReason::ProtocolError
        );
        assert_eq!(tunnels.open_count(), 0);
        service.stop();
    }

    #[tokio::test]
    async fn queued_frames_are_bounded_while_the_server_does_not_read() {
        let (tunnels, id, mut rx, _accepted, service, _dir) = stalled_server_tunnel().await;
        // One-byte frames stay far inside the window; their count is what is
        // bounded. Nothing awaits between them, so the writer drains none.
        for _ in 0..=MAX_QUEUED_FRAMES {
            tunnels.data(id, vec![b'x']).unwrap();
        }
        assert_eq!(
            close_reason(&mut rx).await,
            TunnelCloseReason::ProtocolError
        );
        assert_eq!(tunnels.open_count(), 0);
        service.stop();
    }

    #[tokio::test]
    async fn a_stalled_client_gets_one_window_and_cannot_ack_ahead() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // A server with far more to say than one window.
        let _server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket
                .write_all(&vec![7u8; 4 * TUNNEL_WINDOW as usize])
                .await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, mut rx) = mpsc::channel(4096);
        let tunnels = ConnectionTunnels::new(tx);
        let id = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        // Before anything was sent, only an ack of nothing is valid.
        tunnels.ack(id, 0);
        let mut received = 0u64;
        // The client never acks again: the daemon stops at one window.
        while let Ok(Some(frame)) =
            tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
        {
            let frame = binary(frame);
            assert_eq!(frame.kind, BinaryKind::TunnelData);
            received += frame.payload.len() as u64;
        }
        assert_eq!(received, TUNNEL_WINDOW);
        // Credit for bytes it never had would let the server run ahead.
        tunnels.ack(id, received + 1);
        assert_eq!(
            close_reason(&mut rx).await,
            TunnelCloseReason::ProtocolError
        );
        assert_eq!(tunnels.open_count(), 0);
        service.stop();
    }

    /// Waits until a tunnel's server has taken `total` client bytes.
    async fn written(tunnels: &ConnectionTunnels, id: u32, total: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let now = tunnels
                .lock()
                .open
                .get(&id)
                .map(|entry| entry.written.load(Ordering::SeqCst));
            if now == Some(total) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the server never took {total} bytes"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn acks_coalesce_while_the_writer_is_busy() {
        let (tunnels, id, mut rx, _accepted, service, _dir) = stalled_server_tunnel().await;
        // Separate bursts while nothing drains the main queue.
        let mut total = 0u64;
        for size in 1..=20u64 {
            tunnels.data(id, vec![b'x'; size as usize]).unwrap();
            total += size;
            written(&tunnels, id, total).await;
        }
        // One ack waits, and it carries the latest total.
        assert_eq!(rx.len(), 1);
        let ack = binary(next_frame(&mut rx).await);
        assert_eq!((ack.kind, ack.seq), (BinaryKind::TunnelAck, total));
        // Once it went out, the next burst queues a new one.
        tunnels.data(id, b"more".to_vec()).unwrap();
        written(&tunnels, id, total + 4).await;
        let ack = binary(next_frame(&mut rx).await);
        assert_eq!(ack.seq, total + 4);
        assert!(rx.try_recv().is_err());
        service.stop();
    }

    #[test]
    fn a_long_burst_acks_each_half_window() {
        let chunk = TUNNEL_CHUNK as u64;
        let mut pace = AckPace::default();
        let mut acks = Vec::new();
        let mut total = 0;
        // A full window in chunks, all waiting at once: one burst.
        while total < TUNNEL_WINDOW {
            total += chunk;
            acks.extend(pace.mid_burst(total));
        }
        acks.extend(pace.burst_end(total));
        assert_eq!(acks, vec![TUNNEL_WINDOW / 2, TUNNEL_WINDOW]);
        // A short burst acks once, at its end.
        assert_eq!(pace.mid_burst(total + 1), None);
        assert_eq!(pace.burst_end(total + 1), Some(total + 1));
        assert_eq!(pace.burst_end(total + 1), None);
    }

    /// A server that writes `bytes` to each connection, then holds it.
    async fn talker(bytes: usize) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = socket.write_all(&vec![3u8; bytes]).await;
                    let _ = socket.shutdown().await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn server_bytes_and_their_close_take_the_tunnel_queue_and_acks_the_main_queue() {
        let (port, server) = echo_server().await;
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, mut main) = mpsc::channel(64);
        let (tunnel_tx, mut tunnel) = mpsc::channel(64);
        let tunnels = ConnectionTunnels::with_tunnel_queue(tx, tunnel_tx);
        let id = tunnels
            .open(&service, &ThreadId::new("t1"), port)
            .await
            .unwrap();
        tunnels.data(id, b"ping".to_vec()).unwrap();
        tunnels.data(id, Vec::new()).unwrap();
        let ack = binary(next_frame(&mut main).await);
        assert_eq!((ack.kind, ack.seq), (BinaryKind::TunnelAck, 4));
        server.await.unwrap();
        tunnels.ack(id, 0);
        let mut body = Vec::new();
        loop {
            let frame = binary(next_frame(&mut tunnel).await);
            assert_eq!(frame.kind, BinaryKind::TunnelData);
            if frame.payload.is_empty() {
                break;
            }
            body.extend_from_slice(&frame.payload);
        }
        assert_eq!(body, b"echo:ping");
        // The close follows the last bytes on the same queue.
        assert_eq!(
            closed(next_frame(&mut tunnel).await),
            TunnelCloseReason::Closed
        );
        assert!(main.try_recv().is_err(), "nothing else on the main queue");
        service.stop();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn page_bytes_never_fill_the_main_queue() {
        // Twenty tunnels each with a megabyte to send, and a writer that has
        // stopped draining: before ADR-205 their frames filled the queue the
        // journal forwarder overflows on.
        let port = talker(1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, main) = mpsc::channel(crate::server::OUTBOUND_CAPACITY);
        let (tunnel_tx, mut tunnel) = mpsc::channel(crate::server::TUNNEL_QUEUE_CAPACITY);
        let tunnels = ConnectionTunnels::with_tunnel_queue(tx.clone(), tunnel_tx);
        for _ in 0..20 {
            let id = tunnels
                .open(&service, &ThreadId::new("t1"), port)
                .await
                .unwrap();
            tunnels.ack(id, 0);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tunnel.capacity() > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the tunnel queue never filled"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(main.len(), 0, "page bytes waited on the main queue");
        // A thread event still finds room.
        assert!(tx.try_send(Outbound::Text("event".into())).is_ok());
        // And the tunnel queue still moves once the writer drains it.
        assert!(matches!(tunnel.recv().await, Some(Outbound::Binary(_))));
        service.stop();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_idle_tunnel_gives_its_place_to_a_new_one_only_at_the_cap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _accepted = holding_listener(listener).await;
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(port), vec![agent_root("t1")]);
        service.start();
        let (tx, mut main) = mpsc::channel(4096);
        let tunnels = ConnectionTunnels::new(tx);
        let t1 = ThreadId::new("t1");
        let mut first = None;
        for _ in 0..MAX_TUNNELS {
            let id = tunnels.open(&service, &t1, port).await.unwrap();
            first.get_or_insert(id);
        }
        // None is idle long enough: the cap holds.
        let error = tunnels.open(&service, &t1, port).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::RateLimited);
        assert_eq!(tunnels.open_count(), MAX_TUNNELS);
        // Every tunnel is idle past the limit; the one idle longest goes.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let busy = first.unwrap();
        tunnels.data(busy, b"x".to_vec()).unwrap();
        tunnels.set_idle_reclaim(Duration::from_millis(10));
        tokio::time::sleep(Duration::from_millis(20)).await;
        tunnels.data(busy, b"y".to_vec()).unwrap();
        let id = tunnels.open(&service, &t1, port).await.unwrap();
        assert_eq!(tunnels.open_count(), MAX_TUNNELS);
        let reclaimed = loop {
            match next_frame(&mut main).await {
                Outbound::Text(text) => match serde_json::from_str(&text).unwrap() {
                    ServerFrame::TunnelClosed { stream_id, reason } => {
                        assert_eq!(reason, TunnelCloseReason::Closed);
                        break stream_id;
                    }
                    other => panic!("unexpected {other:?}"),
                },
                Outbound::Screen(..)
                | Outbound::Binary(_)
                | Outbound::TunnelAck(_)
                | Outbound::Bulk(_)
                | Outbound::Reply { .. } => continue,
            }
        };
        assert_ne!(reclaimed, busy, "a tunnel in use keeps its place");
        assert_ne!(reclaimed, id);
        service.stop();
    }
}
