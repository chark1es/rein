//! Preview tunnels: one connection's byte streams to the dev servers its
//! threads list (ADR-139).
//!
//! A tunnel is a TCP connection the daemon opens to `127.0.0.1` (or `::1`) on
//! a port its discovery lists for the thread the client named. It is never a
//! general proxy: the client names a port, not a host, and a port that is not
//! one of the thread's servers is refused before anything is dialled.
//!
//! Bytes travel as `tunnel_data` binary frames. Each direction has a credit
//! window of [`TUNNEL_WINDOW`] bytes: the receiver acknowledges what it
//! consumed with a `tunnel_ack` frame whose `seq` is its running total. The
//! daemon sends the server's bytes only after the client's first ack, which
//! the client sends once it has the stream id, so no byte can arrive before
//! the answer that names its stream. A client that sends past its window has
//! broken the protocol and its tunnel closes.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rein_protocol::{
    BinaryFrame, BinaryKind, ProtoError, ProtoErrorCode, ServerFrame, TUNNEL_CHUNK, TUNNEL_WINDOW,
    ThreadId, TunnelCloseReason,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::LocalServerService;
use crate::server::Outbound;

/// How long a dial may take before the port counts as dead.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Open tunnels one connection may hold. A browser opens about six per page.
pub(crate) const MAX_TUNNELS: usize = 64;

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

/// Dials a loopback port: IPv4 first, then IPv6 (a server bound to `::1`
/// only, as Vite does on some systems).
pub(crate) async fn dial(port: u16) -> Result<TcpStream, ProtoError> {
    let addresses = [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ];
    let mut last = None;
    for address in addresses {
        debug_assert!(address.ip().is_loopback());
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

struct TunnelEntry {
    /// Client bytes for the server; an empty chunk is the client's EOF.
    to_server: mpsc::UnboundedSender<Vec<u8>>,
    /// Client bytes received on this tunnel.
    received: u64,
    /// Client bytes the writer has handed to the server.
    written: Arc<AtomicU64>,
    /// The client's running total of server bytes it consumed.
    client_acked: watch::Sender<Option<u64>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    next: u32,
    open: HashMap<u32, TunnelEntry>,
}

/// The tunnels one connection opened. Dropping it ends them all.
pub(crate) struct ConnectionTunnels {
    inner: Arc<Mutex<Inner>>,
    tx: mpsc::Sender<Outbound>,
}

impl ConnectionTunnels {
    pub(crate) fn new(tx: mpsc::Sender<Outbound>) -> Self {
        Self {
            inner: Arc::default(),
            tx,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Opens a tunnel to one of `thread_id`'s listed ports.
    ///
    /// The scope check is the caller's (the request's `terminal` scope).
    pub(crate) async fn open(
        &self,
        service: &LocalServerService,
        thread_id: &ThreadId,
        port: u16,
    ) -> Result<u32, ProtoError> {
        if !service.tunnel_enabled() {
            return Err(tunnel_off());
        }
        if self.lock().open.len() >= MAX_TUNNELS {
            return Err(ProtoError::new(
                ProtoErrorCode::RateLimited,
                "this connection has too many preview tunnels open",
                "Close a preview, then try again",
            ));
        }
        // A server that just started may not be in the last scan yet.
        let listed = |servers: &[rein_protocol::LocalServer]| {
            servers.iter().any(|server| server.port == port)
        };
        if !listed(&service.servers(thread_id)) && !listed(&service.fresh(thread_id).await) {
            return Err(not_listed(port));
        }
        let stream = dial(port).await?;
        // The setting may have changed during the dial.
        let mut turned_off = service.tunnel_watch();
        if !*turned_off.borrow_and_update() {
            return Err(tunnel_off());
        }
        Ok(self.start(stream, turned_off))
    }

    /// Runs a connected stream as a tunnel and returns its stream id.
    pub(crate) fn start(&self, stream: TcpStream, enabled: watch::Receiver<bool>) -> u32 {
        let (to_server, from_client) = mpsc::unbounded_channel();
        let written = Arc::new(AtomicU64::new(0));
        let (client_acked, acks) = watch::channel(None);
        let mut inner = self.lock();
        inner.next = inner.next.wrapping_add(1).max(1);
        let stream_id = inner.next;
        let task = tokio::spawn(run(
            stream_id,
            stream,
            Pumps {
                from_client,
                written: Arc::clone(&written),
                acks,
                enabled,
            },
            self.tx.clone(),
            Arc::downgrade(&self.inner),
        ));
        inner.open.insert(
            stream_id,
            TunnelEntry {
                to_server,
                received: 0,
                written,
                client_acked,
                task,
            },
        );
        stream_id
    }

    /// Closes a tunnel this connection opened. Unknown ids are already closed.
    pub(crate) fn close(&self, stream_id: u32) {
        let entry = self.lock().open.remove(&stream_id);
        if let Some(entry) = entry {
            entry.task.abort();
            let frame = closed_frame(stream_id, TunnelCloseReason::Closed);
            let _ = self.tx.try_send(Outbound::Text(frame));
        }
    }

    /// Client bytes for a tunnel's server.
    pub(crate) fn data(&self, stream_id: u32, payload: Vec<u8>) -> Result<(), ProtoError> {
        let mut inner = self.lock();
        let Some(entry) = inner.open.get_mut(&stream_id) else {
            return Err(ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("tunnel {stream_id} is not open on this connection"),
                "Open the preview again",
            ));
        };
        entry.received += payload.len() as u64;
        let in_flight = entry
            .received
            .saturating_sub(entry.written.load(Ordering::SeqCst));
        if in_flight > TUNNEL_WINDOW {
            let entry = inner.open.remove(&stream_id).expect("present above");
            drop(inner);
            entry.task.abort();
            let frame = closed_frame(stream_id, TunnelCloseReason::ProtocolError);
            let _ = self.tx.try_send(Outbound::Text(frame));
            return Ok(());
        }
        // The writer only stops once the tunnel is gone; its close frame says so.
        let _ = entry.to_server.send(payload);
        Ok(())
    }

    /// The client's running total of server bytes it consumed.
    pub(crate) fn ack(&self, stream_id: u32, total: u64) {
        if let Some(entry) = self.lock().open.get(&stream_id) {
            entry.client_acked.send_modify(|acked| {
                // Totals only grow; a stale or reordered ack changes nothing.
                *acked = Some(acked.map_or(total, |current| current.max(total)));
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn open_count(&self) -> usize {
        self.lock().open.len()
    }
}

impl Drop for ConnectionTunnels {
    fn drop(&mut self) {
        for (_, entry) in self.lock().open.drain() {
            entry.task.abort();
        }
    }
}

fn closed_frame(stream_id: u32, reason: TunnelCloseReason) -> String {
    serde_json::to_string(&ServerFrame::TunnelClosed { stream_id, reason })
        .expect("a close frame serialises")
}

struct Pumps {
    from_client: mpsc::UnboundedReceiver<Vec<u8>>,
    written: Arc<AtomicU64>,
    acks: watch::Receiver<Option<u64>>,
    enabled: watch::Receiver<bool>,
}

/// Why one direction stopped early.
enum Stop {
    /// The connection to the client is gone; nothing can be told.
    ClientGone,
    Failed(String),
}

async fn run(
    stream_id: u32,
    stream: TcpStream,
    pumps: Pumps,
    tx: mpsc::Sender<Outbound>,
    tunnels: Weak<Mutex<Inner>>,
) {
    let Pumps {
        mut from_client,
        written,
        mut acks,
        mut enabled,
    } = pumps;
    let (mut read, mut write) = stream.into_split();

    let to_client = {
        let tx = tx.clone();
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
                if tx.send(Outbound::Binary(frame.encode())).await.is_err() {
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
        let tx = tx.clone();
        async move {
            let mut total: u64 = 0;
            while let Some(chunk) = from_client.recv().await {
                if chunk.is_empty() {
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
                let frame = BinaryFrame::new(BinaryKind::TunnelAck, stream_id, total);
                if tx.send(Outbound::Binary(frame.encode())).await.is_err() {
                    return Err(Stop::ClientGone);
                }
            }
            // The entry was removed: the tunnel is closing.
            Ok(())
        }
    };

    let turned_off = async move {
        loop {
            if !*enabled.borrow_and_update() {
                return;
            }
            if enabled.changed().await.is_err() {
                // The service is gone; so is the daemon.
                return;
            }
        }
    };

    let reason = tokio::select! {
        result = async { tokio::try_join!(to_client, to_server) } => match result {
            Ok(_) => Some(TunnelCloseReason::Closed),
            Err(Stop::ClientGone) => None,
            Err(Stop::Failed(message)) => Some(TunnelCloseReason::Failed { message }),
        },
        () = turned_off => Some(TunnelCloseReason::TurnedOff),
    };
    if let Some(tunnels) = tunnels.upgrade() {
        tunnels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .open
            .remove(&stream_id);
    }
    if let Some(reason) = reason {
        let _ = tx
            .send(Outbound::Text(closed_frame(stream_id, reason)))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{agent_root, service_with, vite_probe};
    use super::*;
    use tokio::net::TcpListener;

    async fn next_frame(rx: &mut mpsc::Receiver<Outbound>) -> Outbound {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a frame in time")
            .expect("the connection is open")
    }

    fn binary(outbound: Outbound) -> BinaryFrame {
        match outbound {
            Outbound::Binary(bytes) => BinaryFrame::decode(&bytes).unwrap(),
            Outbound::Text(text) => panic!("expected binary, got {text}"),
        }
    }

    fn closed(outbound: Outbound) -> TunnelCloseReason {
        match outbound {
            Outbound::Text(text) => match serde_json::from_str::<ServerFrame>(&text).unwrap() {
                ServerFrame::TunnelClosed { reason, .. } => reason,
                other => panic!("expected tunnel_closed, got {other:?}"),
            },
            Outbound::Binary(_) => panic!("expected a close frame"),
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
                Outbound::Binary(_) => continue,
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
    async fn dial_reaches_only_loopback() {
        // A port nothing listens on fails cleanly, on both families.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let error = dial(port).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::NotFound);
    }
}
